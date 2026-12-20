//! Owner-side peer claim hand-over, stolen-job sync, lease renewals, timeout fallback, and
//! reconnect completion reconciliation (P5) matching `models/peer-steal` and `docs/peer-contract.md`.

use crate::{
    peer_blob::{sha256_bytes, PeerBlobRegistry, DEFAULT_MAX_PEER_LOG_BYTES},
    peer_executor::{MAX_PEER_GRANT_AHEAD_MS, PEER_CLOCK_STOP_BOUND_MS},
    peer_queue_sync::{opaque_entry_id, OwnerQueueCandidate, PeerQueuePublisher},
    Coordinator, Store,
};
use anyhow::{ensure, Context, Result};
use iroh_base::EndpointId;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};
use wrq_api::peer::types::{
    Accepted, Attempt, ClaimRefusalReason, ClaimReply, ClaimRequest, CompleteReply,
    CompleteRequest, CompleteStatus, Grant, Kind as PeerKind, Offer, Outcome as PeerOutcome,
    RefusalDetail, Renew, SourceFacts,
};
use wrq_core::JobId;
use wrq_runner::{Outcome, Phase};

/// Lease renewal cadence on the owner site (15 s per `docs/peer-contract.md`).
pub const PEER_RENEW_INTERVAL_MS: u64 = 15_000;
/// Connectivity-loss take-back grace after last issued grant deadline (90 s per `docs/peer-contract.md`).
pub const PEER_TAKE_BACK_GRACE_MS: u64 = 90_000;

/// Metadata required by the owner to build an `Offer` and authorize archive fetch on claim grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimableJobMeta {
    /// Queue candidate summary (resource specs and v1 leave-policy flags).
    pub candidate: OwnerQueueCandidate,
    /// Content hash (`sha256:<64-hex>`) of the self-sufficient job archive.
    pub archive_hash: String,
    /// Local path to the compressed `.tar.gz` job archive on the owner site.
    pub archive_path: PathBuf,
    /// Opaque peer-scoped policy selectors.
    pub project_selector: String,
    /// Opaque peer-scoped job selector.
    pub job_selector: String,
}

fn default_peer_kind() -> PeerKind {
    PeerKind::Container
}

/// Timed-out peer attempt retained for late pre-expiry `complete` reconciliation on reconnect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimedOutPeerAttempt {
    /// Authenticated peer `EndpointId` string that held this attempt.
    pub peer_id: String,
    /// Attempt and lease identity.
    pub attempt: Attempt,
    /// All grants issued by the owner for this attempt.
    pub issued_grants: Vec<Grant>,
    /// Job kind of the timed-out attempt (used to preserve `tla`/`quint` checkpoint pins on late `Paused`).
    #[serde(default = "default_peer_kind")]
    pub kind: PeerKind,
    /// Opaque executing host identity on the peer, if acceptance was confirmed before timeout.
    #[serde(default)]
    pub host_id: Option<String>,
}

/// Active peer hand-over details while a job is `Offered` or `Stolen`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActivePeerAttempt {
    /// Authenticated peer `EndpointId` string.
    pub peer_id: String,
    /// Claim identity bound to this offer.
    pub claim_id: String,
    /// Attempt and lease identity.
    pub attempt: Attempt,
    /// Opaque executing host identity once accepted (`Stolen`).
    pub host_id: Option<String>,
    /// Original immutable `Offer` (resent with refreshed grant while `Offered`).
    pub offer: Offer,
    /// Local path of the archive (re-authorized on grant renewals).
    pub archive_path: PathBuf,
    /// Cumulative timeout deadline (`offered_at_ms + timeout_secs * 1000`).
    pub max_expires_at_ms: u64,
    /// Every grant journaled before sending for this attempt.
    pub issued_grants: Vec<Grant>,
    /// Highest grant deadline issued for this attempt (drives the 90 s take-back grace).
    pub last_issued_deadline_ms: u64,
    /// Highest grant deadline acknowledged by the peer via `Offer` acceptance or `Renew`.
    #[serde(default)]
    pub acked_deadline_ms: Option<u64>,
    /// Whether owner-requested cancellation has stopped further 15 s lease renewals.
    #[serde(default)]
    pub cancelling: bool,
    /// Next Unix ms when a 15 s renewal should be sent.
    pub next_renew_ms: u64,
}

/// Owner-side sync phase for one job (matches `models/peer-steal` and `design.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum OwnerJobSyncPhase {
    /// Queued and eligible for local/elastic admission, peer stealing, or late-result acceptance.
    Queued,
    /// Claim granted and `Offer` sent; awaiting confirmed acceptance before `deadline - 5 s`.
    Offered(Box<ActivePeerAttempt>),
    /// Offer accepted by peer; working state until full outcome + logs return or 90 s timeout.
    Stolen(Box<ActivePeerAttempt>),
    /// Admitted on an own local or elastic host; rejects any late peer `complete`.
    RunningOwn,
    /// Settled with final outcome; rejects any late peer `complete`.
    Finished {
        /// Final outcome recorded on the owner site.
        outcome: PeerOutcome,
        /// Optional container exit code.
        exit_code: Option<i32>,
    },
}

/// Durable pin tying a paused `tla`/`quint` checkpoint to the stealing site and executing host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerCheckpointPin {
    /// Authenticated peer `EndpointId` string holding the checkpoint.
    pub peer_id: String,
    /// Opaque executing host identity on `peer_id` where the checkpoint lives.
    pub host_id: String,
}

/// Durable owner-side record for one job participating in peer work stealing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwnerJobSyncRecord {
    /// Local coordinator job ID.
    pub job_id: String,
    /// Current sync phase.
    pub phase: OwnerJobSyncPhase,
    /// Prior timed-out attempts retained for reconnect `complete` reconciliation.
    #[serde(default)]
    pub timed_out_attempts: Vec<TimedOutPeerAttempt>,
    /// Monotonic attempt epoch for fresh attempt IDs on re-steal.
    #[serde(default)]
    pub next_epoch: u64,
    /// Executing peer/host pin for a paused `tla`/`quint` checkpoint (refuses migration elsewhere).
    #[serde(default)]
    pub checkpoint_pin: Option<PeerCheckpointPin>,
}

/// Outbound renewal action produced by [`PeerOwnerState::due_renewals`].
#[derive(Clone, Debug, PartialEq)]
pub enum OwnerRenewalAction {
    /// Resend full `Offer` with refreshed grant while acceptance is still unconfirmed.
    ResendOffer {
        /// Target peer `EndpointId`.
        peer_id: EndpointId,
        /// Job ID.
        job_id: String,
        /// Full `Offer` with refreshed grant.
        offer: Offer,
    },
    /// Send `Renew` with refreshed grant while `Stolen`.
    SendRenew {
        /// Target peer `EndpointId`.
        peer_id: EndpointId,
        /// Job ID.
        job_id: String,
        /// `Renew` payload.
        renew: Renew,
    },
}

/// Durable owner-side coordinator state for peer hand-over and stolen-job sync.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PeerOwnerState {
    /// Sync records keyed by local job ID.
    #[serde(default)]
    pub jobs: BTreeMap<String, OwnerJobSyncRecord>,
}

impl PeerOwnerState {
    /// Create empty owner sync state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Serialize competing claims on a pushed entry: grants at most one claim while `Queued` and
    /// eligible, journaling the first grant (at most 60 s ahead, bounded by job timeout) before
    /// returning the `Offer` to send, and authorizing `caller` to fetch the archive.
    pub fn handle_claim(
        &mut self,
        publisher: &PeerQueuePublisher,
        blob_registry: &PeerBlobRegistry,
        caller: EndpointId,
        req: &ClaimRequest,
        claimables: &[ClaimableJobMeta],
        now_ms: u64,
    ) -> Result<(ClaimReply, Option<Offer>)> {
        let Some(meta) = claimables
            .iter()
            .find(|m| opaque_entry_id(caller, &m.candidate.job_id) == req.entry_id)
        else {
            return Ok((
                ClaimReply {
                    granted: false,
                    claim_id: None,
                    refusal: Some(ClaimRefusalReason::Expired),
                },
                None,
            ));
        };

        let job_id = &meta.candidate.job_id;
        if let Some(existing) = self.jobs.get(job_id) {
            match &existing.phase {
                OwnerJobSyncPhase::Offered(_) | OwnerJobSyncPhase::Stolen(_) => {
                    return Ok((
                        ClaimReply {
                            granted: false,
                            claim_id: None,
                            refusal: Some(ClaimRefusalReason::Taken),
                        },
                        None,
                    ));
                }
                OwnerJobSyncPhase::RunningOwn | OwnerJobSyncPhase::Finished { .. } => {
                    return Ok((
                        ClaimReply {
                            granted: false,
                            claim_id: None,
                            refusal: Some(ClaimRefusalReason::Started),
                        },
                        None,
                    ));
                }
                OwnerJobSyncPhase::Queued => {}
            }
        }

        let timeout_ms = meta.candidate.timeout_secs.saturating_mul(1000);
        let horizon = MAX_PEER_GRANT_AHEAD_MS.min(timeout_ms);
        let checkpoint_pin = self
            .jobs
            .get(job_id)
            .and_then(|r| r.checkpoint_pin.as_ref());
        let caller_str = caller.to_string();
        let pinned_to_caller = checkpoint_pin.is_some_and(|pin| pin.peer_id == caller_str);
        let pin_mismatch = checkpoint_pin.is_some_and(|pin| pin.peer_id != caller_str);
        if (!pinned_to_caller && !publisher.peer_can_steal_job(job_id, caller))
            || !publisher.allows_kind(&meta.candidate.kind)
            || pin_mismatch
            || (!pinned_to_caller && meta.candidate.wait_secs < publisher.peer_after_secs())
            || meta.candidate.held
            || meta.candidate.pinned
            || meta.candidate.privileged
            || meta.candidate.requires_host_local
            || horizon <= PEER_CLOCK_STOP_BOUND_MS
        {
            return Ok((
                ClaimReply {
                    granted: false,
                    claim_id: None,
                    refusal: Some(ClaimRefusalReason::Policy),
                },
                None,
            ));
        }

        let next_epoch = self
            .jobs
            .get(job_id)
            .map_or(0, |r| r.next_epoch)
            .saturating_add(1);
        let claim_id = format!("claim-{}-{next_epoch}", req.entry_id);
        let attempt = Attempt {
            attempt_id: format!("peer-att-{}-{next_epoch}", req.entry_id),
            lease_id: format!("lease-{next_epoch}"),
        };
        let expires_at_ms = now_ms.saturating_add(horizon);
        let grant = Grant {
            sequence: 1,
            expires_at_ms,
        };
        let offer = Offer {
            attempt: attempt.clone(),
            grant: grant.clone(),
            claim_id: Some(claim_id.clone()),
            kind: meta.candidate.kind.clone(),
            size: None,
            platform: meta.candidate.platform.clone(),
            cpus: meta.candidate.cpus,
            memory_mib: meta.candidate.memory_mib,
            source: SourceFacts {
                project_selector: meta.project_selector.clone(),
                job_selector: meta.job_selector.clone(),
                privileged: false,
                forge: None,
            },
            archive_hash: meta.archive_hash.clone(),
        };

        blob_registry.authorize_archive(
            caller,
            &attempt.attempt_id,
            &meta.archive_hash,
            meta.archive_path.clone(),
            expires_at_ms,
        )?;

        let record = self
            .jobs
            .entry(job_id.clone())
            .or_insert_with(|| OwnerJobSyncRecord {
                job_id: job_id.clone(),
                phase: OwnerJobSyncPhase::Queued,
                timed_out_attempts: Vec::new(),
                next_epoch: 0,
                checkpoint_pin: None,
            });
        record.next_epoch = next_epoch;
        record.phase = OwnerJobSyncPhase::Offered(Box::new(ActivePeerAttempt {
            peer_id: caller.to_string(),
            claim_id: claim_id.clone(),
            attempt,
            host_id: None,
            offer: offer.clone(),
            archive_path: meta.archive_path.clone(),
            max_expires_at_ms: now_ms.saturating_add(timeout_ms),
            issued_grants: vec![grant],
            last_issued_deadline_ms: expires_at_ms,
            acked_deadline_ms: None,
            cancelling: false,
            next_renew_ms: now_ms.saturating_add(PEER_RENEW_INTERVAL_MS),
        }));

        Ok((
            ClaimReply {
                granted: true,
                claim_id: Some(claim_id),
                refusal: None,
            },
            Some(offer),
        ))
    }

    /// Process an executor's `Offer` reply, enforcing `deadline - 5 s` fencing on both acceptance
    /// and definitive refusal (`decision_grant`). Returns `true` if the job state transitioned.
    pub fn apply_offer_reply(
        &mut self,
        blob_registry: &PeerBlobRegistry,
        job_id: &str,
        reply: &std::result::Result<Accepted, RefusalDetail>,
        now_ms: u64,
    ) -> bool {
        let Some(record) = self.jobs.get_mut(job_id) else {
            return false;
        };
        let OwnerJobSyncPhase::Offered(active) = &mut record.phase else {
            return false;
        };
        match reply {
            Ok(accepted) => {
                if !grant_issued_and_fresh(&active.issued_grants, &accepted.grant, now_ms) {
                    return false;
                }
                let mut stolen = active.clone();
                stolen.host_id = Some(accepted.host_id.clone());
                stolen.acked_deadline_ms = Some(accepted.grant.expires_at_ms);
                record.phase = OwnerJobSyncPhase::Stolen(stolen);
                true
            }
            Err(refusal) => {
                let Some(decision_grant) = &refusal.decision_grant else {
                    return false;
                };
                if !grant_issued_and_fresh(&active.issued_grants, decision_grant, now_ms) {
                    return false;
                }
                blob_registry.revoke_archive(&active.attempt.attempt_id);
                record.phase = OwnerJobSyncPhase::Queued;
                true
            }
        }
    }

    /// Process a peer's `Renew` reply, recording the acknowledged grant deadline for `Stolen` jobs.
    pub fn apply_renew_reply(
        &mut self,
        job_id: &str,
        reply: &std::result::Result<Grant, RefusalDetail>,
    ) -> bool {
        let Some(record) = self.jobs.get_mut(job_id) else {
            return false;
        };
        let OwnerJobSyncPhase::Stolen(active) = &mut record.phase else {
            return false;
        };
        let Ok(grant) = reply else {
            return false;
        };
        if !active.issued_grants.contains(grant) {
            return false;
        }
        active.acked_deadline_ms = Some(
            active
                .acked_deadline_ms
                .map_or(grant.expires_at_ms, |prev| prev.max(grant.expires_at_ms)),
        );
        true
    }

    /// Stop further 15 s lease renewals and return the `cancel` RPC target for an active `Offered`
    /// or `Stolen` attempt without settling the job locally until the peer reports completion or
    /// the 90 s take-back grace elapses.
    pub fn cancel_attempt(&mut self, job_id: &str) -> Option<(EndpointId, Attempt)> {
        let record = self.jobs.get_mut(job_id)?;
        let active = match &mut record.phase {
            OwnerJobSyncPhase::Offered(active) | OwnerJobSyncPhase::Stolen(active) => active,
            OwnerJobSyncPhase::Queued
            | OwnerJobSyncPhase::RunningOwn
            | OwnerJobSyncPhase::Finished { .. } => return None,
        };
        let peer_id = active.peer_id.parse::<EndpointId>().ok()?;
        active.cancelling = true;
        Some((peer_id, active.attempt.clone()))
    }

    /// Journal and emit 15 s lease renewals for all `Offered` (full-offer resend) and `Stolen`
    /// (`Renew`) attempts due at `now_ms`.
    pub fn due_renewals(
        &mut self,
        blob_registry: &PeerBlobRegistry,
        now_ms: u64,
    ) -> Result<Vec<OwnerRenewalAction>> {
        let mut actions = Vec::new();
        for record in self.jobs.values_mut() {
            let (is_offered, active) = match &mut record.phase {
                OwnerJobSyncPhase::Offered(active) => (true, active),
                OwnerJobSyncPhase::Stolen(active) => (false, active),
                OwnerJobSyncPhase::Queued
                | OwnerJobSyncPhase::RunningOwn
                | OwnerJobSyncPhase::Finished { .. } => continue,
            };
            if active.cancelling
                || now_ms < active.next_renew_ms
                || now_ms >= active.last_issued_deadline_ms
            {
                continue;
            }
            let Ok(peer_id) = active.peer_id.parse::<EndpointId>() else {
                continue;
            };
            let next_deadline = now_ms
                .saturating_add(MAX_PEER_GRANT_AHEAD_MS)
                .min(active.max_expires_at_ms);
            let grant = if next_deadline > active.last_issued_deadline_ms {
                let next_seq = active
                    .issued_grants
                    .last()
                    .map_or(1, |g| g.sequence.saturating_add(1));
                let grant = Grant {
                    sequence: next_seq,
                    expires_at_ms: next_deadline,
                };
                blob_registry.authorize_archive(
                    peer_id,
                    &active.attempt.attempt_id,
                    &active.offer.archive_hash,
                    active.archive_path.clone(),
                    next_deadline,
                )?;
                active.issued_grants.push(grant.clone());
                active.last_issued_deadline_ms = next_deadline;
                active.next_renew_ms = now_ms.saturating_add(PEER_RENEW_INTERVAL_MS);
                grant
            } else if is_offered {
                let Some(last) = active.issued_grants.last().cloned() else {
                    continue;
                };
                active.next_renew_ms = now_ms.saturating_add(PEER_RENEW_INTERVAL_MS);
                last
            } else {
                active.next_renew_ms = active.last_issued_deadline_ms;
                continue;
            };
            if is_offered {
                let mut resent = active.offer.clone();
                resent.grant = grant;
                actions.push(OwnerRenewalAction::ResendOffer {
                    peer_id,
                    job_id: record.job_id.clone(),
                    offer: resent,
                });
            } else {
                actions.push(OwnerRenewalAction::SendRenew {
                    peer_id,
                    job_id: record.job_id.clone(),
                    renew: Renew {
                        attempt: active.attempt.clone(),
                        grant,
                    },
                });
            }
        }
        Ok(actions)
    }

    /// Return timed-out `Offered` or `Stolen` jobs to `Queued` 90 s after `last_issued_deadline_ms`
    /// without requiring `rerun_on_loss = true`, incrementing the peer's per-job failure counter
    /// and preserving the timed-out attempt for reconnect `complete` reconciliation.
    pub fn expire_timed_out_steals(
        &mut self,
        publisher: &mut PeerQueuePublisher,
        blob_registry: &PeerBlobRegistry,
        now_ms: u64,
    ) -> Vec<String> {
        let mut timed_out = Vec::new();
        for record in self.jobs.values_mut() {
            let active = match &record.phase {
                OwnerJobSyncPhase::Offered(active) | OwnerJobSyncPhase::Stolen(active) => active,
                OwnerJobSyncPhase::Queued
                | OwnerJobSyncPhase::RunningOwn
                | OwnerJobSyncPhase::Finished { .. } => continue,
            };
            let take_back_at = active
                .last_issued_deadline_ms
                .saturating_add(PEER_TAKE_BACK_GRACE_MS);
            if now_ms < take_back_at {
                continue;
            }
            blob_registry.revoke_archive(&active.attempt.attempt_id);
            if let Ok(peer_id) = active.peer_id.parse::<EndpointId>() {
                publisher.record_peer_failure(&record.job_id, peer_id);
            }
            record.timed_out_attempts.push(TimedOutPeerAttempt {
                peer_id: active.peer_id.clone(),
                attempt: active.attempt.clone(),
                issued_grants: active.issued_grants.clone(),
                kind: active.offer.kind.clone(),
                host_id: active.host_id.clone(),
            });
            record.phase = OwnerJobSyncPhase::Queued;
            timed_out.push(record.job_id.clone());
        }
        timed_out
    }

    /// Whether `job_id` is allowed to start on an own local or elastic host (false while `Offered`
    /// or `Stolen` on a peer, or while its unported `tla`/`quint` checkpoint is pinned to a peer).
    #[must_use]
    pub fn can_start_locally(&self, job_id: &str) -> bool {
        self.jobs.get(job_id).is_none_or(|r| {
            r.checkpoint_pin.is_none()
                && !matches!(
                    r.phase,
                    OwnerJobSyncPhase::Offered(_) | OwnerJobSyncPhase::Stolen(_)
                )
        })
    }

    /// Route a paused `tla`/`quint` job whose checkpoint is pinned to a peer back to that peer
    /// for resume, returning the pinned peer's `EndpointId` and configuring `publisher` to expose
    /// the job exclusively to that peer.
    pub fn resume_pinned_peer_job(
        &mut self,
        publisher: &mut PeerQueuePublisher,
        job_id: &str,
    ) -> Result<EndpointId> {
        let record = self
            .jobs
            .get_mut(job_id)
            .with_context(|| format!("unknown peer job `{job_id}` for pinned resume"))?;
        let pin = record
            .checkpoint_pin
            .as_ref()
            .with_context(|| format!("job `{job_id}` has no pinned peer checkpoint"))?;
        ensure!(
            matches!(
                record.phase,
                OwnerJobSyncPhase::Finished {
                    outcome: PeerOutcome::Paused,
                    ..
                }
            ),
            "job `{job_id}` is not paused on a peer"
        );
        let peer_id = pin
            .peer_id
            .parse::<EndpointId>()
            .context("invalid pinned peer EndpointId")?;
        record.phase = OwnerJobSyncPhase::Queued;
        publisher.pin_job_to_peer(job_id, peer_id);
        Ok(peer_id)
    }

    /// Mark a job as started on an own local or elastic host (blocks competing claims with
    /// `Started` and rejects any late peer `complete` pushes). Refuses if an unported checkpoint
    /// is pinned to a peer site.
    pub fn try_mark_started_locally(&mut self, job_id: &str) -> Result<()> {
        ensure!(
            self.can_start_locally(job_id),
            "cannot start job `{job_id}` locally while pinned to or working on a peer"
        );
        self.mark_started_locally(job_id);
        Ok(())
    }

    /// Mark a job as started on an own local or elastic host (blocks competing claims with
    /// `Started` and rejects any late peer `complete` pushes).
    pub fn mark_started_locally(&mut self, job_id: &str) {
        let record = self
            .jobs
            .entry(job_id.to_owned())
            .or_insert_with(|| OwnerJobSyncRecord {
                job_id: job_id.to_owned(),
                phase: OwnerJobSyncPhase::Queued,
                timed_out_attempts: Vec::new(),
                next_epoch: 0,
                checkpoint_pin: None,
            });
        if matches!(record.phase, OwnerJobSyncPhase::Queued) && record.checkpoint_pin.is_none() {
            record.phase = OwnerJobSyncPhase::RunningOwn;
        }
    }

    /// Read-only pre-check for an inbound `complete` push from authenticated `caller`. Returns
    /// the matching local `job_id` without mutating state so the owner can fetch/verify the log
    /// blob and call [`settle_stolen_job_on_owner`] before committing acceptance via
    /// [`Self::commit_complete`].
    #[must_use]
    pub fn match_complete(&self, caller: EndpointId, req: &CompleteRequest) -> Option<String> {
        let caller_str = caller.to_string();
        for record in self.jobs.values() {
            match &record.phase {
                OwnerJobSyncPhase::Stolen(active)
                    if active.peer_id == caller_str
                        && active.attempt == req.attempt
                        && active.issued_grants.contains(&req.grant) =>
                {
                    return Some(record.job_id.clone());
                }
                OwnerJobSyncPhase::Queued
                    if record.timed_out_attempts.iter().any(|old| {
                        old.peer_id == caller_str
                            && old.attempt == req.attempt
                            && old.issued_grants.contains(&req.grant)
                    }) =>
                {
                    return Some(record.job_id.clone());
                }
                OwnerJobSyncPhase::Offered(_)
                | OwnerJobSyncPhase::Stolen(_)
                | OwnerJobSyncPhase::Queued
                | OwnerJobSyncPhase::RunningOwn
                | OwnerJobSyncPhase::Finished { .. } => {}
            }
        }
        None
    }

    /// Commit an inbound `complete` push after any required log blob verification and local
    /// settlement have succeeded.
    pub fn commit_complete(
        &mut self,
        blob_registry: &PeerBlobRegistry,
        caller: EndpointId,
        req: &CompleteRequest,
    ) -> (CompleteReply, Option<String>) {
        let Some(job_id) = self.match_complete(caller, req) else {
            return (
                CompleteReply {
                    status: CompleteStatus::Rejected,
                },
                None,
            );
        };
        if let Some(record) = self.jobs.get_mut(&job_id) {
            let caller_str = caller.to_string();
            let mut next_pin = record.checkpoint_pin.clone();
            match &record.phase {
                OwnerJobSyncPhase::Stolen(active) => {
                    blob_registry.revoke_archive(&active.attempt.attempt_id);
                    if matches!(active.offer.kind, PeerKind::Tla | PeerKind::Quint) {
                        next_pin = if req.outcome == PeerOutcome::Paused {
                            Some(PeerCheckpointPin {
                                peer_id: active.peer_id.clone(),
                                host_id: active.host_id.clone().unwrap_or_default(),
                            })
                        } else {
                            None
                        };
                    }
                }
                OwnerJobSyncPhase::Queued => {
                    let matched = record.timed_out_attempts.iter().find(|old| {
                        old.peer_id == caller_str
                            && old.attempt == req.attempt
                            && old.issued_grants.contains(&req.grant)
                    });
                    if let Some(old) = matched {
                        if matches!(old.kind, PeerKind::Tla | PeerKind::Quint) {
                            next_pin = if req.outcome == PeerOutcome::Paused {
                                Some(PeerCheckpointPin {
                                    peer_id: old.peer_id.clone(),
                                    host_id: old.host_id.clone().unwrap_or_default(),
                                })
                            } else {
                                None
                            };
                        }
                    }
                }
                OwnerJobSyncPhase::Offered(_)
                | OwnerJobSyncPhase::RunningOwn
                | OwnerJobSyncPhase::Finished { .. } => {}
            }
            record.checkpoint_pin = next_pin;
            record.phase = OwnerJobSyncPhase::Finished {
                outcome: req.outcome.clone(),
                exit_code: req.exit_code,
            };
        }
        (
            CompleteReply {
                status: CompleteStatus::Accepted,
            },
            Some(job_id),
        )
    }

    /// Handle an inbound `complete` push directly (convenience wrapper over [`Self::commit_complete`]
    /// when no separate log-blob transfer precedes settlement).
    pub fn handle_complete(
        &mut self,
        blob_registry: &PeerBlobRegistry,
        caller: EndpointId,
        req: &CompleteRequest,
    ) -> (CompleteReply, Option<String>) {
        self.commit_complete(blob_registry, caller, req)
    }

    /// Whether `job_id` is currently `Offered` or `Stolen` (working on a peer, not queued).
    #[must_use]
    pub fn is_peer_working(&self, job_id: &str) -> bool {
        self.jobs.get(job_id).is_some_and(|r| {
            matches!(
                r.phase,
                OwnerJobSyncPhase::Offered(_) | OwnerJobSyncPhase::Stolen(_)
            )
        })
    }
}

/// Atomically verify an inbound `complete` push, validate and persist its bounded final job log
/// blob, transition `coordinator.state.peer_owner` to `Finished`, settle the local `Coordinator`
/// job and pool state, and save once to durable storage.
pub fn accept_peer_complete<S: Store>(
    coordinator: &mut Coordinator<S>,
    blob_registry: &PeerBlobRegistry,
    caller: EndpointId,
    req: &CompleteRequest,
    log_bytes: Option<&[u8]>,
    now_ms: u64,
) -> Result<CompleteReply> {
    let Some(job_id) = coordinator.state.peer_owner.match_complete(caller, req) else {
        return Ok(CompleteReply {
            status: CompleteStatus::Rejected,
        });
    };
    validate_owner_settlement(coordinator, &job_id, req, log_bytes)?;
    write_peer_log_atomic(&coordinator.root, &job_id, log_bytes)?;
    let (reply, _) = coordinator
        .state
        .peer_owner
        .commit_complete(blob_registry, caller, req);
    apply_local_settlement(coordinator, &job_id, req, now_ms)?;
    Ok(reply)
}

/// Settle a stolen job in the owner's local coordinator state and store its verified final job log
/// blob as if it ran locally.
pub fn settle_stolen_job_on_owner<S: Store>(
    coordinator: &mut Coordinator<S>,
    job_id: &str,
    req: &CompleteRequest,
    log_bytes: Option<&[u8]>,
    now_ms: u64,
) -> Result<()> {
    validate_owner_settlement(coordinator, job_id, req, log_bytes)?;
    write_peer_log_atomic(&coordinator.root, job_id, log_bytes)?;
    apply_local_settlement(coordinator, job_id, req, now_ms)
}

fn validate_owner_settlement<S: Store>(
    coordinator: &Coordinator<S>,
    job_id: &str,
    req: &CompleteRequest,
    log_bytes: Option<&[u8]>,
) -> Result<()> {
    ensure!(
        is_safe_job_id(job_id),
        "invalid owner job id `{job_id}` for peer completion"
    );
    ensure!(
        coordinator.state.jobs.contains_key(job_id),
        "unknown owner job `{job_id}` for peer completion"
    );
    if let Some(expected_hash) = &req.log_blob_hash {
        let bytes = log_bytes.context("missing peer log blob for advertised log_blob_hash")?;
        let actual_len = bytes.len() as u64;
        ensure!(
            actual_len <= DEFAULT_MAX_PEER_LOG_BYTES,
            "peer log blob exceeds cap ({actual_len} > {DEFAULT_MAX_PEER_LOG_BYTES})"
        );
        if let Some(expected_bytes) = req.log_blob_bytes {
            ensure!(
                actual_len == expected_bytes,
                "peer log blob length mismatch ({actual_len} != {expected_bytes})"
            );
        }
        ensure!(
            sha256_bytes(bytes) == *expected_hash,
            "peer log blob sha256 mismatch"
        );
    } else if let Some(bytes) = log_bytes {
        ensure!(
            (bytes.len() as u64) <= DEFAULT_MAX_PEER_LOG_BYTES,
            "peer log blob exceeds cap"
        );
    }
    Ok(())
}

fn write_peer_log_atomic(
    root: &std::path::Path,
    job_id: &str,
    log_bytes: Option<&[u8]>,
) -> Result<()> {
    let Some(bytes) = log_bytes else {
        return Ok(());
    };
    let log_dir = root.join("peer-logs");
    std::fs::create_dir_all(&log_dir)?;
    let tmp_path = log_dir.join(format!("{job_id}.log.tmp"));
    let final_path = log_dir.join(format!("{job_id}.log"));
    std::fs::write(&tmp_path, bytes)?;
    std::fs::rename(&tmp_path, &final_path)?;
    Ok(())
}

fn apply_local_settlement<S: Store>(
    coordinator: &mut Coordinator<S>,
    job_id: &str,
    req: &CompleteRequest,
    now_ms: u64,
) -> Result<()> {
    let outcome = map_peer_outcome(&req.outcome, req.exit_code);
    if let Some(pool) = coordinator.state.pool.as_mut() {
        let id = JobId::new(job_id);
        let _ = pool.withdraw(&id);
        let _ = pool.finish(&id);
    }
    let job = coordinator
        .state
        .jobs
        .get_mut(job_id)
        .with_context(|| format!("unknown owner job `{job_id}` for peer completion"))?;
    job.phase = Phase::Ended;
    job.outcome = Some(outcome);
    job.ended_ms = Some(now_ms);
    coordinator
        .store
        .save_as(&coordinator.state, "peer_complete")?;
    coordinator.unsaved = false;
    Ok(())
}

fn is_safe_job_id(job_id: &str) -> bool {
    !job_id.is_empty()
        && job_id != "."
        && job_id != ".."
        && !job_id.contains(['/', '\\', '\0'])
        && !job_id.contains("..")
}

fn grant_issued_and_fresh(issued: &[Grant], reported: &Grant, now_ms: u64) -> bool {
    issued.contains(reported)
        && now_ms.saturating_add(PEER_CLOCK_STOP_BOUND_MS) < reported.expires_at_ms
}

fn map_peer_outcome(outcome: &PeerOutcome, exit_code: Option<i32>) -> Outcome {
    match outcome {
        PeerOutcome::Passed => Outcome::Passed,
        PeerOutcome::Failed => Outcome::Failed(exit_code.unwrap_or(1)),
        PeerOutcome::Oom => Outcome::Oom,
        PeerOutcome::Timeout => Outcome::Timeout,
        PeerOutcome::Cancelled => Outcome::Cancelled,
        PeerOutcome::Error => Outcome::Error("peer execution error".into()),
        PeerOutcome::Paused => Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::Requested,
            "paused on peer",
        )),
        PeerOutcome::Unexpected => Outcome::Unexpected,
    }
}

//! Owner-side peer claim hand-over, stolen-job sync, lease renewals, timeout fallback, and
//! reconnect completion reconciliation (P5) matching `models/peer-steal` and `mdbook/reference/peer-contract.md`.

use crate::{
    peer_blob::{sha256_bytes, PeerBlobRegistry, DEFAULT_MAX_PEER_LOG_BYTES},
    peer_executor::{MAX_PEER_GRANT_AHEAD_MS, PEER_CLOCK_STOP_BOUND_MS},
    peer_queue_sync::{opaque_entry_id, OwnerQueueCandidate, PeerQueuePublisher},
    Manager, Store,
};
use anyhow::{ensure, Context, Result};
use iroh_base::EndpointId;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, time::Duration};
use wrq_api::peer::types::{
    Accepted, Attempt, ClaimRefusalReason, ClaimReply, ClaimRequest, CompleteReply,
    CompleteRequest, CompleteStatus, Grant, Kind as PeerKind, Offer, Outcome as PeerOutcome,
    RefusalDetail, Renew, SourceFacts,
};
use wrq_core::{JobId, UnixMillis};
use wrq_runner::{Outcome, Phase};

mod claims;
mod settlement;
pub use settlement::{accept_peer_complete, settle_stolen_job_on_owner};

/// Lease renewal cadence on the owner site (15 s per `mdbook/reference/peer-contract.md`).
pub const PEER_RENEW_INTERVAL_MS: u64 = 15_000;
/// Connectivity-loss take-back grace after last issued grant deadline (90 s per `mdbook/reference/peer-contract.md`).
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

// The generated peer type carries wire UTC text. The durable grant keeps its original numeric key.
#[derive(Serialize, Deserialize)]
#[serde(remote = "Grant")]
struct GrantRecord {
    sequence: u64,
    #[serde(rename = "expires_at_ms", with = "grant_expiry")]
    expires_at: String,
}

impl crate::db_records::Stored for Grant {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        GrantRecord::serialize(self, serializer)
    }

    fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        GrantRecord::deserialize(deserializer)
    }
}

mod grant_expiry {
    use serde::{de::Error as _, ser::Error as _, Deserialize, Deserializer, Serializer};
    use wrq_core::UnixMillis;

    pub(super) fn serialize<S: Serializer>(text: &str, serializer: S) -> Result<S::Ok, S::Error> {
        let expiry = UnixMillis::from_utc_text(text)
            .ok_or_else(|| S::Error::custom("invalid peer grant expiry"))?;
        serializer.serialize_u64(expiry.as_millis())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<String, D::Error> {
        UnixMillis::deserialize(deserializer)?
            .to_utc_text()
            .ok_or_else(|| D::Error::custom("peer grant expiry outside UTC text range"))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Offer")]
struct OfferRecord {
    attempt: Attempt,
    #[serde(with = "crate::db_records")]
    grant: Grant,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claim_id: Option<String>,
    kind: PeerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    size: Option<wrq_api::peer::types::Size>,
    platform: String,
    cpus: u32,
    memory_mib: u64,
    source: SourceFacts,
    archive_hash: String,
}

stored_record! {
    {
        /// Timed-out peer attempt retained for late pre-expiry `complete` reconciliation on reconnect.
        #[derive(Clone, Debug, PartialEq)]
    }
    pub struct TimedOutPeerAttempt as TimedOutPeerAttemptRecord : "TimedOutPeerAttempt" {
        /// Authenticated peer `EndpointId` string that held this attempt.
        pub peer_id: String,
        /// Attempt and lease identity.
        pub attempt: Attempt,
        /// All grants issued by the owner for this attempt.
        ~[serde(with = "crate::db_records::sequence")]
        pub issued_grants: Vec<Grant>,
        /// Job kind of the timed-out attempt (used to preserve `tla`/`quint` checkpoint pins on late `Paused`).
        #[serde(default = "default_peer_kind")]
        pub kind: PeerKind,
        /// Opaque executing host identity on the peer, if acceptance was confirmed before timeout.
        #[serde(default)]
        pub host_id: Option<String>,
    }
}

stored_record! {
    {
        /// Active peer hand-over details while a job is `Offered` or `Stolen`.
        #[derive(Clone, Debug, PartialEq)]
    }
    pub struct ActivePeerAttempt as ActivePeerAttemptRecord : "ActivePeerAttempt" {
        /// Authenticated peer `EndpointId` string.
        pub peer_id: String,
        /// Claim identity bound to this offer.
        pub claim_id: String,
        /// Attempt and lease identity.
        pub attempt: Attempt,
        /// Opaque executing host identity once accepted (`Stolen`).
        pub host_id: Option<String>,
        /// Original immutable `Offer` (resent with refreshed grant while `Offered`).
        ~[serde(with = "OfferRecord")]
        pub offer: Offer,
        /// Local path of the archive (re-authorized on grant renewals).
        pub archive_path: PathBuf,
        /// Cumulative timeout deadline (`offered_at_ms + timeout_secs * 1000`).
        pub max_expires_at_ms: UnixMillis,
        /// Every grant journaled before sending for this attempt.
        ~[serde(with = "crate::db_records::sequence")]
        pub issued_grants: Vec<Grant>,
        /// Highest grant deadline issued for this attempt (drives the 90 s take-back grace).
        pub last_issued_deadline_ms: UnixMillis,
        /// Highest grant deadline acknowledged by the peer via `Offer` acceptance or `Renew`.
        #[serde(default)]
        pub acked_deadline_ms: Option<UnixMillis>,
        /// Whether owner-requested cancellation has stopped further 15 s lease renewals.
        #[serde(default)]
        pub cancelling: bool,
        /// Time of the next scheduled renewal.
        pub next_renew_ms: UnixMillis,
    }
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

#[derive(Serialize, Deserialize)]
#[serde(remote = "OwnerJobSyncPhase", tag = "phase", rename_all = "snake_case")]
enum OwnerJobSyncPhaseRecord {
    Queued,
    Offered(#[serde(with = "crate::db_records")] Box<ActivePeerAttempt>),
    Stolen(#[serde(with = "crate::db_records")] Box<ActivePeerAttempt>),
    RunningOwn,
    Finished {
        outcome: PeerOutcome,
        exit_code: Option<i32>,
    },
}

impl crate::db_records::Stored for Box<ActivePeerAttempt> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        crate::db_records::serialize(self.as_ref(), serializer)
    }

    fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::db_records::deserialize(deserializer).map(Box::new)
    }
}

/// Durable pin tying a paused `tla`/`quint` checkpoint to the stealing site and executing host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerCheckpointPin {
    /// Authenticated peer `EndpointId` string holding the checkpoint.
    pub peer_id: String,
    /// Opaque executing host identity on `peer_id` where the checkpoint lives.
    pub host_id: String,
}

stored_record! {
    {
        /// Durable owner-side record for one job participating in peer work stealing.
        #[derive(Clone, Debug, PartialEq)]
    }
    pub struct OwnerJobSyncRecord as StoredOwnerJobSyncRecord : "OwnerJobSyncRecord" {
        /// Local coordinator job ID.
        pub job_id: String,
        /// Current sync phase.
        ~[serde(with = "OwnerJobSyncPhaseRecord")]
        pub phase: OwnerJobSyncPhase,
        /// Prior timed-out attempts retained for reconnect `complete` reconciliation.
        #[serde(default)]
        ~[serde(with = "crate::db_records::sequence")]
        pub timed_out_attempts: Vec<TimedOutPeerAttempt>,
        /// Monotonic attempt epoch for fresh attempt IDs on re-steal.
        #[serde(default)]
        pub next_epoch: u64,
        /// Executing peer/host pin for a paused `tla`/`quint` checkpoint (refuses migration elsewhere).
        #[serde(default)]
        pub checkpoint_pin: Option<PeerCheckpointPin>,
    }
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

stored_record! {
    {
        /// Durable owner-side coordinator state for peer hand-over and stolen-job sync.
        #[derive(Clone, Debug, Default, PartialEq)]
    }
    pub struct PeerOwnerState as PeerOwnerStateRecord : "PeerOwnerState" {
        /// Sync records keyed by local job ID.
        #[serde(default)]
        ~[serde(with = "crate::db_records::map")]
        pub jobs: BTreeMap<String, OwnerJobSyncRecord>,
    }
}

impl PeerOwnerState {
    /// Create empty owner sync state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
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

fn grant_issued_and_fresh(issued: &[Grant], reported: &Grant, now: UnixMillis) -> bool {
    issued.contains(reported)
        && UnixMillis::from_utc_text(&reported.expires_at).is_some_and(|deadline| {
            now.saturating_add(Duration::from_millis(PEER_CLOCK_STOP_BOUND_MS)) < deadline
        })
}

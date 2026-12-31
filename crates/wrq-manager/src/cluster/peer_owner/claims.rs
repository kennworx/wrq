//! Grants peer claims and renews or expires stolen attempts.
//! Tracks offer acknowledgements and issued grants before taking timed-out work back.

use super::{
    grant_issued_and_fresh, opaque_entry_id, Accepted, ActivePeerAttempt, Attempt,
    ClaimRefusalReason, ClaimReply, ClaimRequest, ClaimableJobMeta, EndpointId, Grant, Offer,
    OwnerJobSyncPhase, OwnerJobSyncRecord, OwnerRenewalAction, PeerBlobRegistry, PeerOwnerState,
    PeerQueuePublisher, RefusalDetail, Renew, Result, SourceFacts, TimedOutPeerAttempt,
    MAX_PEER_GRANT_AHEAD_MS, PEER_CLOCK_STOP_BOUND_MS, PEER_RENEW_INTERVAL_MS,
    PEER_TAKE_BACK_GRACE_MS,
};
use std::time::Duration;
use wrq_core::UnixMillis;

impl PeerOwnerState {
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

        let timeout = Duration::from_secs(meta.candidate.timeout_secs);
        let horizon = Duration::from_millis(MAX_PEER_GRANT_AHEAD_MS).min(timeout);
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
            || horizon <= Duration::from_millis(PEER_CLOCK_STOP_BOUND_MS)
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
        let now = UnixMillis::from_millis(now_ms);
        let expires_at = now.saturating_add(horizon);
        let grant = Grant {
            sequence: 1,
            expires_at: expires_at
                .to_utc_text()
                .ok_or_else(|| anyhow::anyhow!("peer grant deadline is outside the UTC range"))?,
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
            expires_at.as_millis(),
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
            max_expires_at_ms: now.saturating_add(timeout),
            issued_grants: vec![grant],
            last_issued_deadline_ms: expires_at,
            acked_deadline_ms: None,
            cancelling: false,
            next_renew_ms: now.saturating_add(Duration::from_millis(PEER_RENEW_INTERVAL_MS)),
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
        let now = UnixMillis::from_millis(now_ms);
        match reply {
            Ok(accepted) => {
                if !grant_issued_and_fresh(&active.issued_grants, &accepted.grant, now) {
                    return false;
                }
                let mut stolen = active.clone();
                stolen.host_id = Some(accepted.host_id.clone());
                stolen.acked_deadline_ms = UnixMillis::from_utc_text(&accepted.grant.expires_at);
                record.phase = OwnerJobSyncPhase::Stolen(stolen);
                true
            }
            Err(refusal) => {
                let Some(decision_grant) = &refusal.decision_grant else {
                    return false;
                };
                if !grant_issued_and_fresh(&active.issued_grants, decision_grant, now) {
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
        let Some(acknowledged) = UnixMillis::from_utc_text(&grant.expires_at) else {
            return false;
        };
        active.acked_deadline_ms = Some(
            active
                .acked_deadline_ms
                .map_or(acknowledged, |prev| prev.max(acknowledged)),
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
        let now = UnixMillis::from_millis(now_ms);
        let renew_at = now.saturating_add(Duration::from_millis(PEER_RENEW_INTERVAL_MS));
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
                || now < active.next_renew_ms
                || now >= active.last_issued_deadline_ms
            {
                continue;
            }
            let Ok(peer_id) = active.peer_id.parse::<EndpointId>() else {
                continue;
            };
            let next_deadline = now
                .saturating_add(Duration::from_millis(MAX_PEER_GRANT_AHEAD_MS))
                .min(active.max_expires_at_ms);
            let grant = if next_deadline > active.last_issued_deadline_ms {
                let next_seq = active
                    .issued_grants
                    .last()
                    .map_or(1, |g| g.sequence.saturating_add(1));
                let grant = Grant {
                    sequence: next_seq,
                    expires_at: next_deadline.to_utc_text().ok_or_else(|| {
                        anyhow::anyhow!("peer grant deadline is outside the UTC range")
                    })?,
                };
                blob_registry.authorize_archive(
                    peer_id,
                    &active.attempt.attempt_id,
                    &active.offer.archive_hash,
                    active.archive_path.clone(),
                    next_deadline.as_millis(),
                )?;
                active.issued_grants.push(grant.clone());
                active.last_issued_deadline_ms = next_deadline;
                active.next_renew_ms = renew_at;
                grant
            } else if is_offered {
                let Some(last) = active.issued_grants.last().cloned() else {
                    continue;
                };
                active.next_renew_ms = renew_at;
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
        let now = UnixMillis::from_millis(now_ms);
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
                .saturating_add(Duration::from_millis(PEER_TAKE_BACK_GRACE_MS));
            if now < take_back_at {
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
}

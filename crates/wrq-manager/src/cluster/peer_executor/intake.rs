//! Validates peer offers and advances accepted attempt grants.
//! Binds checked offers to placeholders and fences renew, status and cancel requests.

use super::{
    attempt_key, opaque_host_id, parse_sha256_digest, validate_restricted_offer, Accepted, Attempt,
    CheckedRestrictedJob, DefinitiveRefusal, EndpointId, ExecutorAttemptRecord, Grant,
    ImmutableOfferFacts, Offer, PeerExecutorState, PeerIntakeMode, PeerReason, PeerState,
    PeerStatus, RefusalDetail, Renew, RestrictedIntakePolicy, RestrictedRefusal, StealPlaceholder,
    StealPlaceholderStage, MAX_PEER_GRANT_AHEAD_MS, PEER_CLOCK_STOP_BOUND_MS,
};
use std::time::Duration;
use wrq_core::UnixMillis;

impl PeerExecutorState {
    /// Handle an inbound ordinary `Offer` RPC from authenticated `caller` per `mdbook/reference/peer-contract.md`.
    /// Refuses unconditionally after cutover to restricted intake (never falls back).
    pub fn handle_offer(
        &mut self,
        caller: EndpointId,
        offer: &Offer,
        now_ms: u64,
    ) -> std::result::Result<Accepted, RefusalDetail> {
        if self.intake_mode == PeerIntakeMode::Restricted {
            return Err(RefusalDetail {
                reason: PeerReason::Policy,
                decision_grant: None,
            });
        }
        self.accept_checked_offer(caller, offer, None, now_ms)
    }

    /// Handle an inbound `Offer` RPC after cutover to restricted intake (`mdbook/reference/guest-job-sandbox.md`),
    /// validating the offered Compose YAML bytes, quota bounds, approved digest-pinned image, and
    /// opted-in sandbox host eligibility before admitting. Never falls back to the ordinary path.
    pub fn handle_restricted_offer(
        &mut self,
        caller: EndpointId,
        offer: &Offer,
        compose_bytes: &[u8],
        policy: &RestrictedIntakePolicy,
        now_ms: u64,
    ) -> std::result::Result<Accepted, (RefusalDetail, Option<RestrictedRefusal>)> {
        if self.intake_mode != PeerIntakeMode::Restricted {
            return Err((
                RefusalDetail {
                    reason: PeerReason::Policy,
                    decision_grant: None,
                },
                None,
            ));
        }
        let key = attempt_key(caller, &offer.attempt);
        if self.refusals.contains_key(&key) || self.attempts.contains_key(&key) {
            return self
                .accept_checked_offer(caller, offer, None, now_ms)
                .map_err(|detail| (detail, None));
        }
        let Some(ph_id) = self.find_claimed_placeholder(caller, offer) else {
            return Err((
                RefusalDetail {
                    reason: PeerReason::Policy,
                    decision_grant: None,
                },
                None,
            ));
        };
        let ph = &self.placeholders[&ph_id];
        if let Some(reason) = validate_new_offer(offer, ph, UnixMillis::from_millis(now_ms)) {
            if reason == PeerReason::StaleLease {
                return Err((
                    RefusalDetail {
                        reason,
                        decision_grant: None,
                    },
                    None,
                ));
            }
            return Err((self.record_definitive_refusal(caller, offer, reason), None));
        }
        let checked = match validate_restricted_offer(
            offer,
            &ph.host,
            ph.timeout_secs,
            compose_bytes,
            policy,
        ) {
            Ok(checked) => checked,
            Err(restricted_refusal) => {
                let detail = self.record_definitive_refusal(caller, offer, PeerReason::Policy);
                return Err((detail, Some(restricted_refusal)));
            }
        };
        self.accept_checked_offer(caller, offer, Some(checked), now_ms)
            .map_err(|detail| (detail, None))
    }

    pub(super) fn find_claimed_placeholder(
        &self,
        caller: EndpointId,
        offer: &Offer,
    ) -> Option<String> {
        let claim_id = offer.claim_id.as_deref().filter(|id| !id.is_empty())?;
        let caller_str = caller.to_string();
        self.placeholders
            .values()
            .find(|ph| {
                ph.stage == StealPlaceholderStage::Claimed
                    && ph.peer_id == caller_str
                    && ph.claim_id.as_deref() == Some(claim_id)
            })
            .map(|ph| ph.placeholder_id.clone())
    }

    pub(super) fn record_definitive_refusal(
        &mut self,
        caller: EndpointId,
        offer: &Offer,
        reason: PeerReason,
    ) -> RefusalDetail {
        let key = attempt_key(caller, &offer.attempt);
        self.refusals.insert(
            key,
            DefinitiveRefusal {
                owner_id: caller.to_string(),
                attempt: offer.attempt.clone(),
                reason: reason.clone(),
                decision_grant: offer.grant.clone(),
                facts: ImmutableOfferFacts::from_offer(offer),
            },
        );
        RefusalDetail {
            reason,
            decision_grant: Some(offer.grant.clone()),
        }
    }

    pub(super) fn accept_checked_offer(
        &mut self,
        caller: EndpointId,
        offer: &Offer,
        restricted_job: Option<CheckedRestrictedJob>,
        now_ms: u64,
    ) -> std::result::Result<Accepted, RefusalDetail> {
        let key = attempt_key(caller, &offer.attempt);
        if let Some(refusal) = self.refusals.get(&key) {
            if refusal.facts != ImmutableOfferFacts::from_offer(offer) {
                return Err(RefusalDetail {
                    reason: PeerReason::Conflict,
                    decision_grant: None,
                });
            }
            return Err(RefusalDetail {
                reason: refusal.reason.clone(),
                decision_grant: Some(refusal.decision_grant.clone()),
            });
        }
        if let Some(record) = self.attempts.get_mut(&key) {
            return handle_repeated_offer(record, offer, now_ms);
        }

        let Some(ph_id) = self.find_claimed_placeholder(caller, offer) else {
            return Err(RefusalDetail {
                reason: PeerReason::Policy,
                decision_grant: None,
            });
        };

        let ph = &self.placeholders[&ph_id];
        if let Some(reason) = validate_new_offer(offer, ph, UnixMillis::from_millis(now_ms)) {
            if reason == PeerReason::StaleLease {
                return Err(RefusalDetail {
                    reason,
                    decision_grant: None,
                });
            }
            return Err(self.record_definitive_refusal(caller, offer, reason));
        }

        let caller_str = caller.to_string();
        let local_host = ph.host.clone();
        let timeout_secs = ph.timeout_secs;
        let max_expires_at_ms =
            UnixMillis::from_millis(now_ms).saturating_add(Duration::from_secs(timeout_secs));
        let host_id = opaque_host_id(&self.local_mgr_id, &local_host);
        if let Some(ph_mut) = self.placeholders.get_mut(&ph_id) {
            ph_mut.stage = StealPlaceholderStage::Accepted;
            ph_mut.attempt = Some(offer.attempt.clone());
        }
        self.attempts.insert(
            key,
            ExecutorAttemptRecord {
                owner_id: caller_str,
                attempt: offer.attempt.clone(),
                placeholder_id: ph_id,
                host_id: host_id.clone(),
                local_host,
                state: PeerState::Leased,
                held_grant: offer.grant.clone(),
                timeout_secs,
                max_expires_at_ms,
                facts: ImmutableOfferFacts::from_offer(offer),
                outcome: None,
                restricted_job,
            },
        );
        Ok(Accepted {
            host_id,
            grant: offer.grant.clone(),
        })
    }

    /// Handle an inbound `Renew` RPC from authenticated `caller`.
    pub fn handle_renew(
        &mut self,
        caller: EndpointId,
        renew: &Renew,
        now_ms: u64,
    ) -> std::result::Result<Grant, RefusalDetail> {
        let key = attempt_key(caller, &renew.attempt);
        let Some(record) = self.attempts.get_mut(&key) else {
            return Err(RefusalDetail {
                reason: PeerReason::UnknownAttempt,
                decision_grant: None,
            });
        };
        apply_grant_renewal(record, &renew.grant, UnixMillis::from_millis(now_ms))?;
        Ok(record.held_grant.clone())
    }

    /// Handle an inbound `Status` RPC from authenticated `caller`.
    pub fn handle_status(
        &mut self,
        caller: EndpointId,
        attempt: &Attempt,
        now_ms: u64,
    ) -> std::result::Result<PeerStatus, RefusalDetail> {
        let key = attempt_key(caller, attempt);
        let Some(record) = self.attempts.get_mut(&key) else {
            return Err(RefusalDetail {
                reason: PeerReason::UnknownAttempt,
                decision_grant: None,
            });
        };
        expire_if_past_deadline(record, UnixMillis::from_millis(now_ms));
        Ok(PeerStatus {
            state: record.state.clone(),
            grant: record.held_grant.clone(),
            outcome: if record.state == PeerState::Finished {
                record.outcome.clone()
            } else {
                None
            },
        })
    }

    /// Handle an inbound `Cancel` RPC from authenticated `caller`.
    pub fn handle_cancel(
        &mut self,
        caller: EndpointId,
        attempt: &Attempt,
        now_ms: u64,
    ) -> std::result::Result<PeerStatus, RefusalDetail> {
        let key = attempt_key(caller, attempt);
        let Some(record) = self.attempts.get_mut(&key) else {
            return Err(RefusalDetail {
                reason: PeerReason::UnknownAttempt,
                decision_grant: None,
            });
        };
        expire_if_past_deadline(record, UnixMillis::from_millis(now_ms));
        if matches!(
            record.state,
            PeerState::Accepted | PeerState::Leased | PeerState::Running
        ) {
            record.state = PeerState::Cancelling;
        }
        Ok(PeerStatus {
            state: record.state.clone(),
            grant: record.held_grant.clone(),
            outcome: if record.state == PeerState::Finished {
                record.outcome.clone()
            } else {
                None
            },
        })
    }
}

fn handle_repeated_offer(
    record: &mut ExecutorAttemptRecord,
    offer: &Offer,
    now_ms: u64,
) -> std::result::Result<Accepted, RefusalDetail> {
    if record.facts != ImmutableOfferFacts::from_offer(offer) {
        return Err(RefusalDetail {
            reason: PeerReason::Conflict,
            decision_grant: None,
        });
    }
    apply_grant_renewal(record, &offer.grant, UnixMillis::from_millis(now_ms))?;
    Ok(Accepted {
        host_id: record.host_id.clone(),
        grant: record.held_grant.clone(),
    })
}

fn validate_new_offer(offer: &Offer, ph: &StealPlaceholder, now: UnixMillis) -> Option<PeerReason> {
    // Definitive refusals retain the offered grant, so validate its persisted time first.
    let Some(deadline) = UnixMillis::from_utc_text(&offer.grant.expires_at) else {
        return Some(PeerReason::StaleLease);
    };
    if offer.kind != ph.kind {
        return Some(PeerReason::Unsupported);
    }
    if offer.source.privileged
        || offer.platform != ph.platform
        || offer.cpus != ph.cpus
        || offer.memory_mib != ph.memory_mib
        || parse_sha256_digest(&offer.archive_hash).is_err()
    {
        return Some(PeerReason::Policy);
    }
    let max_horizon =
        Duration::from_millis(MAX_PEER_GRANT_AHEAD_MS).min(Duration::from_secs(ph.timeout_secs));
    let min_deadline = now.saturating_add(Duration::from_millis(PEER_CLOCK_STOP_BOUND_MS));
    let max_deadline = now.saturating_add(max_horizon);
    if deadline <= min_deadline || deadline > max_deadline {
        return Some(PeerReason::StaleLease);
    }
    None
}

fn expire_if_past_deadline(record: &mut ExecutorAttemptRecord, now: UnixMillis) {
    let stop_by = now.saturating_add(Duration::from_millis(PEER_CLOCK_STOP_BOUND_MS));
    if !matches!(record.state, PeerState::Finished | PeerState::Lost)
        && UnixMillis::from_utc_text(&record.held_grant.expires_at)
            .is_none_or(|deadline| stop_by >= deadline)
    {
        record.state = PeerState::Lost;
    }
}

fn apply_grant_renewal(
    record: &mut ExecutorAttemptRecord,
    grant: &Grant,
    now: UnixMillis,
) -> std::result::Result<(), RefusalDetail> {
    if matches!(record.state, PeerState::Cancelling | PeerState::Finished) {
        return Err(RefusalDetail {
            reason: PeerReason::Terminal,
            decision_grant: None,
        });
    }
    let held_deadline = UnixMillis::from_utc_text(&record.held_grant.expires_at);
    if record.state == PeerState::Lost
        || held_deadline.is_none_or(|deadline| {
            now.saturating_add(Duration::from_millis(PEER_CLOCK_STOP_BOUND_MS)) >= deadline
        })
    {
        record.state = PeerState::Lost;
        return Err(RefusalDetail {
            reason: PeerReason::StaleLease,
            decision_grant: None,
        });
    }
    if grant == &record.held_grant {
        return Ok(());
    }
    let max_horizon = Duration::from_millis(MAX_PEER_GRANT_AHEAD_MS)
        .min(Duration::from_secs(record.timeout_secs));
    let max_deadline = now
        .saturating_add(max_horizon)
        .min(record.max_expires_at_ms);
    if grant.sequence <= record.held_grant.sequence
        || !UnixMillis::from_utc_text(&grant.expires_at)
            .is_some_and(|deadline| Some(deadline) > held_deadline && deadline <= max_deadline)
    {
        return Err(RefusalDetail {
            reason: PeerReason::Conflict,
            decision_grant: None,
        });
    }
    record.held_grant = grant.clone();
    Ok(())
}

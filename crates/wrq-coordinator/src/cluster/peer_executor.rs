//! Steal placeholder lifecycle, priority-tiered random-order entry selection, and executor intake
//! state machine (P4) enforcing `docs/peer-contract.md` and `models/peer-steal`.

use crate::{
    archive::{store_archive_bytes, ArchiveLimits},
    peer_blob::{parse_sha256_digest, sha256_bytes, sha256_file, PeerBlobRegistry, VerifiedBlob},
    peer_restricted::{
        validate_restricted_offer, CheckedRestrictedJob, PeerIntakeMode, RestrictedIntakePolicy,
        RestrictedRefusal,
    },
    pool_config::StealConfig,
};
use anyhow::{ensure, Context, Result};
use iroh_base::EndpointId;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use wrq_api::{
    peer::types::{
        Accepted, Attempt, CompleteReply, CompleteRequest, CompleteStatus, Grant, Kind as PeerKind,
        Offer, Outcome as PeerOutcome, Reason as PeerReason, RefusalDetail, Renew,
        Size as PeerSize, SourceFacts, State as PeerState, Status as PeerStatus,
    },
    types::{PeerQueueEntry, PeerQueueView, StealPlaceholderView},
};
use wrq_core::{JobKind, Pool};

/// Maximum grant horizon ahead of current time permitted by `docs/peer-contract.md` (60 s).
pub const MAX_PEER_GRANT_AHEAD_MS: u64 = 60_000;
/// Clock error and expiry-stop fencing bound from `docs/peer-contract.md` (5 s).
pub const PEER_CLOCK_STOP_BOUND_MS: u64 = 5_000;

/// Lifecycle stage of a durable local steal placeholder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StealPlaceholderStage {
    /// Local host CPUs and MiB are reserved before sending `claim`.
    Reserved,
    /// `claim` sent and granted; waiting for matching `Offer` within `steal_claim_timeout_secs`.
    Claimed,
    /// Matching `Offer` accepted and lease grant installed.
    Accepted,
    /// Fetching and verifying the self-sufficient job archive over `wrq/peer-blob/1`.
    Fetching,
    /// Verified archive admitted and running on the reserved local host.
    Running,
    /// Execution ended and cleanup confirmed; host reservation released.
    Finished,
    /// Released after refusal, claim timeout, cancel, archive failure, lease expiry, or restart.
    Released,
}

impl StealPlaceholderStage {
    /// Wire/UI display string for this stage.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Claimed => "claimed",
            Self::Accepted => "accepted",
            Self::Fetching => "fetching",
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Released => "released",
        }
    }

    /// Whether this placeholder still holds local host ledger CPUs and MiB.
    #[must_use]
    pub const fn holds_capacity(self) -> bool {
        matches!(
            self,
            Self::Reserved | Self::Claimed | Self::Accepted | Self::Fetching | Self::Running
        )
    }
}

/// Durable local steal placeholder reserving capacity on one local host for a remote peer entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StealPlaceholder {
    /// Unique local placeholder identity.
    pub placeholder_id: String,
    /// Authenticated owner peer `EndpointId` string.
    pub peer_id: String,
    /// Operator display name for the owner peer.
    pub peer_name: String,
    /// Opaque entry identity from the owner's `queue_sync`.
    pub entry_id: String,
    /// Canonical project display string (forge URL + path, or bare project name).
    pub project: String,
    /// Job display name.
    pub job_name: String,
    /// Optional branch display name.
    pub branch: Option<String>,
    /// Job kind (`Container` in v1).
    pub kind: PeerKind,
    /// Target platform.
    pub platform: String,
    /// Local host holding the ledger reservation.
    pub host: String,
    /// Reserved CPUs on `host`.
    pub cpus: u32,
    /// Reserved memory in MiB on `host`.
    pub memory_mib: u64,
    /// Job timeout cap in seconds.
    pub timeout_secs: u64,
    /// Current lifecycle stage.
    pub stage: StealPlaceholderStage,
    /// Claim identity returned by the owner when `Claimed`.
    pub claim_id: Option<String>,
    /// Bound attempt identity once `Offer` is accepted.
    pub attempt: Option<Attempt>,
    /// Unix milliseconds when `Claimed` began (for `steal_claim_timeout_secs`).
    pub claimed_at_ms: Option<u64>,
    /// Physical CPU IDs reserved in the local host ledger.
    pub cpu_ids: Vec<u32>,
}

/// Candidate selected from fresh peer queues by `[steal_priority]` and random tie-breaking.
#[derive(Clone, Debug, PartialEq)]
pub struct StealCandidate {
    /// Owner peer `EndpointId` string.
    pub peer_id: String,
    /// Owner peer display name.
    pub peer_name: String,
    /// Matching peer queue entry.
    pub entry: PeerQueueEntry,
    /// Eligible local host with free capacity and no waiting local jobs.
    pub host: String,
    /// Resolved `[steal_priority]` score for `entry.project`.
    pub priority: i32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ImmutableOfferFacts {
    claim_id: Option<String>,
    kind: PeerKind,
    size: Option<PeerSize>,
    platform: String,
    cpus: u32,
    memory_mib: u64,
    archive_hash: String,
    source: SourceFacts,
}

impl ImmutableOfferFacts {
    fn from_offer(offer: &Offer) -> Self {
        Self {
            claim_id: offer.claim_id.clone(),
            kind: offer.kind.clone(),
            size: offer.size.clone(),
            platform: offer.platform.clone(),
            cpus: offer.cpus,
            memory_mib: offer.memory_mib,
            archive_hash: offer.archive_hash.clone(),
            source: offer.source.clone(),
        }
    }
}

/// Durable executor-side record of an accepted peer attempt and its lease state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExecutorAttemptRecord {
    /// Authenticated owner `EndpointId` string.
    pub owner_id: String,
    /// Bound attempt and lease identity.
    pub attempt: Attempt,
    /// Local steal placeholder identity backing this attempt.
    pub placeholder_id: String,
    /// Opaque host identity disclosed to the owner (never the raw local hostname).
    pub host_id: String,
    /// Local executing host name.
    pub local_host: String,
    /// Current contract state (`Leased`, `Running`, `Cancelling`, `Finished`, `Lost`).
    pub state: PeerState,
    /// Currently held lease grant.
    pub held_grant: Grant,
    /// Job timeout cap in seconds from the placeholder.
    pub timeout_secs: u64,
    /// Cumulative job-timeout deadline (`accepted_at_ms + timeout_secs * 1000`).
    #[serde(default)]
    pub max_expires_at_ms: u64,
    facts: ImmutableOfferFacts,
    /// Terminal execution outcome when `state == PeerState::Finished`.
    pub outcome: Option<PeerOutcome>,
    /// Checked restricted-intake values bound at admission (post-cutover P6 only).
    #[serde(default)]
    pub restricted_job: Option<CheckedRestrictedJob>,
}

/// Durable record of a definitive `Offer` refusal carrying its `decision_grant`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DefinitiveRefusal {
    /// Authenticated owner `EndpointId` string.
    pub owner_id: String,
    /// Refused attempt identity.
    pub attempt: Attempt,
    /// Bounded refusal reason.
    pub reason: PeerReason,
    /// Grant recorded with the definitive refusal decision.
    pub decision_grant: Grant,
    facts: ImmutableOfferFacts,
}

/// Durably retained pre-expiry completion waiting for `complete` acknowledgement from the owner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RetainedCompletion {
    /// Authenticated owner `EndpointId` string.
    pub owner_id: String,
    /// `complete` RPC payload pushed on completion and reconnect reconciliation.
    pub request: CompleteRequest,
    /// Local path of the bounded final job log blob (for `PeerBlobRegistry` authorization).
    pub log_blob_path: Option<PathBuf>,
    /// Unix milliseconds when execution finished.
    pub finished_at_ms: u64,
}

/// Durable executor-side state for steal placeholders, accepted peer attempts, definitive refusals,
/// and retained completions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PeerExecutorState {
    /// Local mgr identity string (used to derive opaque `host_id` values).
    #[serde(default)]
    pub local_mgr_id: String,
    /// One-way per-receiver intake mode (`Ordinary` or `Restricted`).
    #[serde(default)]
    intake_mode: PeerIntakeMode,
    /// Steal placeholders keyed by `placeholder_id`.
    #[serde(default)]
    pub placeholders: BTreeMap<String, StealPlaceholder>,
    /// Accepted attempts keyed by `"{owner_id}:{attempt_id}:{lease_id}"`.
    #[serde(default)]
    pub attempts: BTreeMap<String, ExecutorAttemptRecord>,
    /// Definitive `Offer` refusals keyed by `"{owner_id}:{attempt_id}:{lease_id}"`.
    #[serde(default)]
    pub refusals: BTreeMap<String, DefinitiveRefusal>,
    /// Durably retained pre-expiry completions keyed by `"{owner_id}:{attempt_id}"`.
    #[serde(default)]
    pub retained_completions: BTreeMap<String, RetainedCompletion>,
    /// Local host pins for paused `tla`/`quint` checkpoints keyed by `"{owner_id}:{entry_id}"`.
    #[serde(default)]
    pub checkpoint_hosts: BTreeMap<String, String>,
}

fn attempt_key(owner: EndpointId, attempt: &Attempt) -> String {
    format!("{owner}:{}:{}", attempt.attempt_id, attempt.lease_id)
}

fn completion_key(owner: EndpointId, attempt_id: &str) -> String {
    format!("{owner}:{attempt_id}")
}

fn opaque_host_id(local_mgr_id: &str, host: &str) -> String {
    let digest = wrq_core::sha256(format!("{local_mgr_id}:{host}").as_bytes());
    digest.chars().take(16).collect()
}

/// Select one fitting remote entry from fresh (non-stale) peer queues ranked by `[steal_priority]`
/// (higher numeric priority first) with random tie-breaking within the top tier, skipping entries
/// that already have a live steal placeholder. Returns `None` once cut over to restricted intake
/// (use [`select_steal_candidate_for_sandbox`] instead).
#[must_use]
pub fn select_steal_candidate(
    pool: &Pool,
    views: &[PeerQueueView],
    config: &StealConfig,
    executor: &PeerExecutorState,
    random_seed: u64,
) -> Option<StealCandidate> {
    if executor.intake_mode == PeerIntakeMode::Restricted {
        return None;
    }
    select_steal_candidate_filtered(pool, views, config, executor, None, random_seed)
}

/// Select one fitting remote entry for a restricted-intake receiver, restricting candidate hosts
/// strictly to opted-in `sandbox_hosts`.
#[must_use]
pub fn select_steal_candidate_for_sandbox(
    pool: &Pool,
    views: &[PeerQueueView],
    config: &StealConfig,
    executor: &PeerExecutorState,
    sandbox_hosts: &BTreeSet<String>,
    random_seed: u64,
) -> Option<StealCandidate> {
    select_steal_candidate_filtered(
        pool,
        views,
        config,
        executor,
        Some(sandbox_hosts),
        random_seed,
    )
}

fn checkpoint_key(owner_id: &str, entry_id: &str) -> String {
    format!("{owner_id}:{entry_id}")
}

fn parse_steal_kind(kind: &str, allow_model_checks: bool) -> Option<(JobKind, PeerKind)> {
    match kind {
        "container" => Some((JobKind::Container, PeerKind::Container)),
        "tla" if allow_model_checks => Some((JobKind::Tla, PeerKind::Tla)),
        "quint" if allow_model_checks => Some((JobKind::Quint, PeerKind::Quint)),
        _ => None,
    }
}

fn select_steal_candidate_filtered(
    pool: &Pool,
    views: &[PeerQueueView],
    config: &StealConfig,
    executor: &PeerExecutorState,
    sandbox_hosts: Option<&BTreeSet<String>>,
    random_seed: u64,
) -> Option<StealCandidate> {
    let active_steal_cpus = executor.active_steal_cpus();
    let mut best_priority: Option<i32> = None;
    let mut tier: Vec<StealCandidate> = Vec::new();

    for view in views {
        if view.stale {
            continue;
        }
        for entry in &view.entries {
            let Some((job_kind, _)) = parse_steal_kind(&entry.kind, config.allow_model_checks)
            else {
                continue;
            };
            if sandbox_hosts.is_some() && job_kind != JobKind::Container {
                continue;
            }
            if entry.cpus == 0
                || entry.timeout_secs > config.max_timeout_secs
                || active_steal_cpus.saturating_add(entry.cpus) > config.max_cpus
                || executor.has_live_placeholder_for(&view.peer_id, &entry.entry_id)
            {
                continue;
            }
            let pinned_host = executor.checkpoint_host_for(&view.peer_id, &entry.entry_id);
            let Some(host) = find_fitting_steal_host(
                pool,
                job_kind,
                &entry.platform,
                entry.cpus,
                entry.memory_mib,
                sandbox_hosts,
                pinned_host,
            ) else {
                continue;
            };
            let priority = config.priority.get(&entry.project).copied().unwrap_or(0);
            match best_priority {
                Some(best) if priority < best => continue,
                Some(best) if priority > best => {
                    best_priority = Some(priority);
                    tier.clear();
                }
                None => best_priority = Some(priority),
                Some(_) => {}
            }
            tier.push(StealCandidate {
                peer_id: view.peer_id.clone(),
                peer_name: view.peer_name.clone(),
                entry: entry.clone(),
                host,
                priority,
            });
        }
    }
    if tier.is_empty() {
        return None;
    }
    let idx = usize::try_from(random_seed % (tier.len() as u64)).unwrap_or(0);
    tier.into_iter().nth(idx)
}

fn find_fitting_steal_host(
    pool: &Pool,
    kind: JobKind,
    platform: &str,
    cpus: u32,
    memory_mib: u64,
    sandbox_hosts: Option<&BTreeSet<String>>,
    pinned_host: Option<&str>,
) -> Option<String> {
    pool.steal_eligible_hosts(kind, platform, cpus, memory_mib)
        .into_iter()
        .find(|host| {
            sandbox_hosts.is_none_or(|allowed| allowed.contains(host))
                && pinned_host.is_none_or(|pinned| pinned == host)
        })
}

impl PeerExecutorState {
    /// Create empty executor state bound to `local_mgr_id`.
    #[must_use]
    pub fn new(local_mgr_id: impl Into<String>) -> Self {
        Self {
            local_mgr_id: local_mgr_id.into(),
            ..Self::default()
        }
    }

    /// Total CPUs currently held across all live steal placeholders.
    #[must_use]
    pub fn active_steal_cpus(&self) -> u32 {
        self.placeholders
            .values()
            .filter(|ph| ph.stage.holds_capacity())
            .fold(0u32, |acc, ph| acc.saturating_add(ph.cpus))
    }

    /// Whether a live steal placeholder already reserves capacity for `(peer_id, entry_id)`.
    #[must_use]
    pub fn has_live_placeholder_for(&self, peer_id: &str, entry_id: &str) -> bool {
        self.placeholders
            .values()
            .any(|ph| ph.stage.holds_capacity() && ph.peer_id == peer_id && ph.entry_id == entry_id)
    }

    /// Return the local executing host pinned to a paused `tla`/`quint` checkpoint for
    /// `(owner_id, entry_id)`, if any.
    #[must_use]
    pub fn checkpoint_host_for(&self, owner_id: &str, entry_id: &str) -> Option<&str> {
        self.checkpoint_hosts
            .get(&checkpoint_key(owner_id, entry_id))
            .map(String::as_str)
    }

    /// Reserve local host ledger capacity first and record a durable `Reserved` steal placeholder.
    pub fn reserve_placeholder(
        &mut self,
        pool: &mut Pool,
        config: &StealConfig,
        candidate: &StealCandidate,
        placeholder_id: impl Into<String>,
    ) -> Option<StealPlaceholder> {
        let placeholder_id = placeholder_id.into();
        let (job_kind, peer_kind) =
            parse_steal_kind(&candidate.entry.kind, config.allow_model_checks)?;
        if self
            .checkpoint_host_for(&candidate.peer_id, &candidate.entry.entry_id)
            .is_some_and(|pinned| pinned != candidate.host)
        {
            return None;
        }
        if self.placeholders.contains_key(&placeholder_id)
            || candidate.entry.timeout_secs > config.max_timeout_secs
            || self
                .active_steal_cpus()
                .saturating_add(candidate.entry.cpus)
                > config.max_cpus
        {
            return None;
        }
        let admission = pool.reserve_steal_placeholder(
            &candidate.host,
            &placeholder_id,
            job_kind,
            &candidate.entry.platform,
            candidate.entry.cpus,
            candidate.entry.memory_mib,
        )?;
        let ph = StealPlaceholder {
            placeholder_id: placeholder_id.clone(),
            peer_id: candidate.peer_id.clone(),
            peer_name: candidate.peer_name.clone(),
            entry_id: candidate.entry.entry_id.clone(),
            project: candidate.entry.project.clone(),
            job_name: candidate.entry.job_name.clone(),
            branch: candidate.entry.branch.clone(),
            kind: peer_kind,
            platform: candidate.entry.platform.clone(),
            host: candidate.host.clone(),
            cpus: candidate.entry.cpus,
            memory_mib: candidate.entry.memory_mib,
            timeout_secs: candidate.entry.timeout_secs,
            stage: StealPlaceholderStage::Reserved,
            claim_id: None,
            attempt: None,
            claimed_at_ms: None,
            cpu_ids: admission.cpus,
        };
        self.placeholders.insert(placeholder_id, ph.clone());
        Some(ph)
    }

    /// Transition a `Reserved` placeholder to `Claimed` after the owner grants `claim_id`.
    pub fn mark_claimed(
        &mut self,
        placeholder_id: &str,
        claim_id: impl Into<String>,
        now_ms: u64,
    ) -> Result<()> {
        let ph = self
            .placeholders
            .get_mut(placeholder_id)
            .with_context(|| format!("unknown steal placeholder `{placeholder_id}`"))?;
        ensure!(
            ph.stage == StealPlaceholderStage::Reserved,
            "cannot mark placeholder `{placeholder_id}` claimed from {:?}",
            ph.stage
        );
        ph.stage = StealPlaceholderStage::Claimed;
        ph.claim_id = Some(claim_id.into());
        ph.claimed_at_ms = Some(now_ms);
        Ok(())
    }

    /// Release a `Reserved` or `Claimed` placeholder (e.g. on claim refusal or cancellation) and
    /// free its local host ledger reservation.
    pub fn release_unaccepted(&mut self, pool: &mut Pool, placeholder_id: &str) -> bool {
        let Some(ph) = self.placeholders.get_mut(placeholder_id) else {
            return false;
        };
        if !matches!(
            ph.stage,
            StealPlaceholderStage::Reserved | StealPlaceholderStage::Claimed
        ) {
            return false;
        }
        let _ = pool.release_steal_placeholder(&ph.host, placeholder_id);
        ph.stage = StealPlaceholderStage::Released;
        true
    }

    /// Release any `Claimed` placeholder that received no matching `Offer` within
    /// `claim_timeout_secs`.
    pub fn expire_claim_timeouts(
        &mut self,
        pool: &mut Pool,
        claim_timeout_secs: u64,
        now_ms: u64,
    ) -> Vec<String> {
        let limit_ms = claim_timeout_secs.saturating_mul(1000);
        let expired: Vec<String> = self
            .placeholders
            .values()
            .filter(|ph| {
                ph.stage == StealPlaceholderStage::Claimed
                    && ph
                        .claimed_at_ms
                        .is_some_and(|at| now_ms.saturating_sub(at) >= limit_ms)
            })
            .map(|ph| ph.placeholder_id.clone())
            .collect();
        for id in &expired {
            let _ = self.release_unaccepted(pool, id);
        }
        expired
    }

    /// On coordinator restart, release all unaccepted (`Reserved` / `Claimed`) placeholders while
    /// keeping accepted/running attempts, definitive refusals, and retained completions intact, and
    /// re-authorize any retained log blobs on `blob_registry` so reconnect reconciliation can fetch them.
    pub fn recover_after_restart(
        &mut self,
        pool: &mut Pool,
        blob_registry: Option<&PeerBlobRegistry>,
    ) -> Vec<String> {
        let unaccepted: Vec<String> = self
            .placeholders
            .values()
            .filter(|ph| {
                matches!(
                    ph.stage,
                    StealPlaceholderStage::Reserved | StealPlaceholderStage::Claimed
                )
            })
            .map(|ph| ph.placeholder_id.clone())
            .collect();
        for id in &unaccepted {
            let _ = self.release_unaccepted(pool, id);
        }
        if let Some(registry) = blob_registry {
            for retained in self.retained_completions.values() {
                if let (Ok(owner), Some(hash), Some(path)) = (
                    retained.owner_id.parse::<EndpointId>(),
                    retained.request.log_blob_hash.as_deref(),
                    retained.log_blob_path.as_deref(),
                ) {
                    if path.is_file() {
                        let _ = registry.authorize_log(
                            owner,
                            &retained.request.attempt.attempt_id,
                            hash,
                            path.to_path_buf(),
                        );
                    }
                }
            }
        }
        unaccepted
    }

    /// Current one-way per-receiver peer intake mode (`Ordinary` or `Restricted`).
    #[must_use]
    pub const fn intake_mode(&self) -> PeerIntakeMode {
        self.intake_mode
    }

    /// Perform a one-way per-receiver cutover from ordinary peer intake to restricted guest intake
    /// (`docs/guest-job-sandbox.md`). Fails if any ordinary peer attempt or steal placeholder is
    /// still active; idempotent once cut over.
    pub fn cut_over_to_restricted(&mut self) -> Result<()> {
        if self.intake_mode == PeerIntakeMode::Restricted {
            return Ok(());
        }
        ensure!(
            self.placeholders
                .values()
                .all(|ph| !ph.stage.holds_capacity()),
            "cannot cut over to restricted intake while steal placeholders are still active"
        );
        ensure!(
            self.attempts
                .values()
                .all(|a| matches!(a.state, PeerState::Finished | PeerState::Lost)),
            "cannot cut over to restricted intake while ordinary peer attempts are still active"
        );
        self.intake_mode = PeerIntakeMode::Restricted;
        Ok(())
    }

    /// Handle an inbound ordinary `Offer` RPC from authenticated `caller` per `docs/peer-contract.md`.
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

    /// Handle an inbound `Offer` RPC after cutover to restricted intake (`docs/guest-job-sandbox.md`),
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
        if let Some(reason) = validate_new_offer(offer, ph, now_ms) {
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

    fn find_claimed_placeholder(&self, caller: EndpointId, offer: &Offer) -> Option<String> {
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

    fn record_definitive_refusal(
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

    fn accept_checked_offer(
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
        if let Some(reason) = validate_new_offer(offer, ph, now_ms) {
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
        let max_expires_at_ms = now_ms.saturating_add(timeout_secs.saturating_mul(1000));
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
        apply_grant_renewal(record, &renew.grant, now_ms)?;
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
        expire_if_past_deadline(record, now_ms);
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
        expire_if_past_deadline(record, now_ms);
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

    /// Transition an accepted attempt to `Fetching` while its lease is live.
    pub fn begin_fetching(
        &mut self,
        owner: EndpointId,
        attempt: &Attempt,
        now_ms: u64,
    ) -> Result<()> {
        let key = attempt_key(owner, attempt);
        let record = self
            .attempts
            .get_mut(&key)
            .context("unknown peer attempt for archive fetch")?;
        ensure!(
            record.state == PeerState::Leased
                && now_ms.saturating_add(PEER_CLOCK_STOP_BOUND_MS)
                    < record.held_grant.expires_at_ms,
            "cannot start archive fetch: lease is not live"
        );
        let ph = self
            .placeholders
            .get_mut(&record.placeholder_id)
            .context("missing steal placeholder for archive fetch")?;
        ensure!(
            ph.stage == StealPlaceholderStage::Accepted,
            "cannot begin fetching from placeholder stage {:?}",
            ph.stage
        );
        ph.stage = StealPlaceholderStage::Fetching;
        Ok(())
    }

    /// Transition a `Fetching` attempt to `Running` after archive hash verification succeeds.
    pub fn begin_running(
        &mut self,
        owner: EndpointId,
        attempt: &Attempt,
        now_ms: u64,
    ) -> Result<()> {
        let key = attempt_key(owner, attempt);
        let record = self
            .attempts
            .get_mut(&key)
            .context("unknown peer attempt for execution start")?;
        ensure!(
            record.state == PeerState::Leased
                && now_ms.saturating_add(PEER_CLOCK_STOP_BOUND_MS)
                    < record.held_grant.expires_at_ms,
            "cannot start execution: lease expired or cancelled"
        );
        let ph = self
            .placeholders
            .get_mut(&record.placeholder_id)
            .context("missing steal placeholder for execution start")?;
        ensure!(
            ph.stage == StealPlaceholderStage::Fetching,
            "cannot begin running from placeholder stage {:?}",
            ph.stage
        );
        record.state = PeerState::Running;
        ph.stage = StealPlaceholderStage::Running;
        Ok(())
    }

    /// Verify and unpack a fetched self-sufficient job archive (`VerifiedBlob`) into `root`,
    /// returning the unpacked job tree ready for local container/Compose execution.
    pub fn unpack_verified_archive(
        root: &Path,
        blob: &VerifiedBlob,
        limits: ArchiveLimits,
    ) -> Result<PathBuf> {
        let bytes = std::fs::read(&blob.path)
            .with_context(|| format!("read verified archive {}", blob.path.display()))?;
        let actual_hash = sha256_bytes(&bytes);
        ensure!(
            actual_hash == blob.content_hash,
            "unpacked archive hash mismatch: expected {}, got {actual_hash}",
            blob.content_hash
        );
        store_archive_bytes(root, &bytes, limits)
    }

    /// Record pre-expiry execution completion after container cleanup is confirmed: releases the
    /// placeholder's local host ledger reservation, authorizes the owner to fetch the bounded
    /// final job log blob, and durably retains the `CompleteRequest` across disconnects/restarts.
    #[expect(
        clippy::too_many_arguments,
        reason = "records full terminal attempt facts, log blob path, and cleanup release atomically"
    )]
    pub fn finish_and_retain(
        &mut self,
        pool: &mut Pool,
        blob_registry: &PeerBlobRegistry,
        owner: EndpointId,
        attempt: &Attempt,
        outcome: PeerOutcome,
        exit_code: Option<i32>,
        log_blob_path: Option<&Path>,
        now_ms: u64,
    ) -> Result<CompleteRequest> {
        let key = attempt_key(owner, attempt);
        let record = self
            .attempts
            .get_mut(&key)
            .context("unknown peer attempt for completion")?;
        ensure!(
            matches!(record.state, PeerState::Running | PeerState::Cancelling)
                && now_ms.saturating_add(PEER_CLOCK_STOP_BOUND_MS)
                    < record.held_grant.expires_at_ms,
            "cannot record pre-expiry completion after lease expiry"
        );
        let (log_blob_hash, log_blob_bytes) = match log_blob_path {
            Some(path) => {
                let (hash, len) = sha256_file(path)?;
                blob_registry.authorize_log(
                    owner,
                    &attempt.attempt_id,
                    &hash,
                    path.to_path_buf(),
                )?;
                (Some(hash), Some(len))
            }
            None => (None, None),
        };
        record.state = PeerState::Finished;
        record.outcome = Some(outcome.clone());
        let ph_id = record.placeholder_id.clone();
        let local_host = record.local_host.clone();
        let grant = record.held_grant.clone();
        let is_model_check = matches!(record.facts.kind, PeerKind::Tla | PeerKind::Quint);

        let _ = pool.release_steal_placeholder(&local_host, &ph_id);
        let entry_id = if let Some(ph) = self.placeholders.get_mut(&ph_id) {
            ph.stage = StealPlaceholderStage::Finished;
            Some(ph.entry_id.clone())
        } else {
            None
        };
        if is_model_check {
            if let Some(entry_id) = entry_id {
                let ck = checkpoint_key(&owner.to_string(), &entry_id);
                if outcome == PeerOutcome::Paused {
                    self.checkpoint_hosts.insert(ck, local_host);
                } else {
                    self.checkpoint_hosts.remove(&ck);
                }
            }
        }

        let request = CompleteRequest {
            attempt: attempt.clone(),
            grant,
            outcome,
            exit_code,
            log_blob_hash,
            log_blob_bytes,
        };
        self.retained_completions.insert(
            completion_key(owner, &attempt.attempt_id),
            RetainedCompletion {
                owner_id: owner.to_string(),
                request: request.clone(),
                log_blob_path: log_blob_path.map(Path::to_path_buf),
                finished_at_ms: now_ms,
            },
        );
        Ok(request)
    }

    /// Release a placeholder's host ledger reservation after stop and cleanup are confirmed on
    /// lease expiry, archive failure, or cancellation.
    pub fn confirm_stop_and_release(
        &mut self,
        pool: &mut Pool,
        owner: EndpointId,
        attempt: &Attempt,
    ) -> bool {
        let key = attempt_key(owner, attempt);
        let Some(record) = self.attempts.get_mut(&key) else {
            return false;
        };
        if !matches!(record.state, PeerState::Finished) {
            record.state = PeerState::Lost;
        }
        let ph_id = record.placeholder_id.clone();
        let local_host = record.local_host.clone();
        let _ = pool.release_steal_placeholder(&local_host, &ph_id);
        if let Some(ph) = self.placeholders.get_mut(&ph_id) {
            ph.stage = StealPlaceholderStage::Released;
        }
        true
    }

    /// Pending durably retained `complete` requests to push to `owner` on completion or reconnect.
    #[must_use]
    pub fn pending_completions_for(&self, owner: EndpointId) -> Vec<CompleteRequest> {
        let owner_str = owner.to_string();
        self.retained_completions
            .values()
            .filter(|c| c.owner_id == owner_str)
            .map(|c| c.request.clone())
            .collect()
    }

    /// Clear a retained completion and revoke its log blob grant after the owner replies
    /// `Accepted` or `Rejected`.
    pub fn acknowledge_completion(
        &mut self,
        blob_registry: &PeerBlobRegistry,
        owner: EndpointId,
        attempt_id: &str,
        reply: &CompleteReply,
    ) -> bool {
        let _status: &CompleteStatus = &reply.status;
        blob_registry.revoke_log(attempt_id);
        self.retained_completions
            .remove(&completion_key(owner, attempt_id))
            .is_some()
    }

    /// Active steal placeholders (holding local capacity) formatted for `/api/v1/status` and UI.
    #[must_use]
    pub fn placeholder_views(&self) -> Vec<StealPlaceholderView> {
        self.placeholders
            .values()
            .filter(|ph| ph.stage.holds_capacity())
            .map(|ph| StealPlaceholderView {
                placeholder_id: ph.placeholder_id.clone(),
                peer_id: ph.peer_id.clone(),
                peer_name: ph.peer_name.clone(),
                project: ph.project.clone(),
                job_name: ph.job_name.clone(),
                branch: ph.branch.clone(),
                kind: match ph.kind {
                    PeerKind::Container => "container".into(),
                    PeerKind::Tla => "tla".into(),
                    PeerKind::Quint => "quint".into(),
                },
                host: ph.host.clone(),
                cpus: ph.cpus,
                memory_mib: ph.memory_mib,
                stage: ph.stage.as_str().to_owned(),
            })
            .collect()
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
    apply_grant_renewal(record, &offer.grant, now_ms)?;
    Ok(Accepted {
        host_id: record.host_id.clone(),
        grant: record.held_grant.clone(),
    })
}

fn validate_new_offer(offer: &Offer, ph: &StealPlaceholder, now_ms: u64) -> Option<PeerReason> {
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
    let max_horizon = MAX_PEER_GRANT_AHEAD_MS.min(ph.timeout_secs.saturating_mul(1000));
    let min_deadline = now_ms.saturating_add(PEER_CLOCK_STOP_BOUND_MS);
    let max_deadline = now_ms.saturating_add(max_horizon);
    if offer.grant.expires_at_ms <= min_deadline || offer.grant.expires_at_ms > max_deadline {
        return Some(PeerReason::StaleLease);
    }
    None
}

fn expire_if_past_deadline(record: &mut ExecutorAttemptRecord, now_ms: u64) {
    if !matches!(record.state, PeerState::Finished | PeerState::Lost)
        && now_ms.saturating_add(PEER_CLOCK_STOP_BOUND_MS) >= record.held_grant.expires_at_ms
    {
        record.state = PeerState::Lost;
    }
}

fn apply_grant_renewal(
    record: &mut ExecutorAttemptRecord,
    grant: &Grant,
    now_ms: u64,
) -> std::result::Result<(), RefusalDetail> {
    if matches!(record.state, PeerState::Cancelling | PeerState::Finished) {
        return Err(RefusalDetail {
            reason: PeerReason::Terminal,
            decision_grant: None,
        });
    }
    if record.state == PeerState::Lost
        || now_ms.saturating_add(PEER_CLOCK_STOP_BOUND_MS) >= record.held_grant.expires_at_ms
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
    let max_horizon = MAX_PEER_GRANT_AHEAD_MS.min(record.timeout_secs.saturating_mul(1000));
    let mut max_deadline = now_ms.saturating_add(max_horizon);
    if record.max_expires_at_ms > 0 {
        max_deadline = max_deadline.min(record.max_expires_at_ms);
    }
    if grant.sequence <= record.held_grant.sequence
        || grant.expires_at_ms <= record.held_grant.expires_at_ms
        || grant.expires_at_ms > max_deadline
    {
        return Err(RefusalDetail {
            reason: PeerReason::Conflict,
            decision_grant: None,
        });
    }
    record.held_grant = grant.clone();
    Ok(())
}

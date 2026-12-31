//! Selects fitting peer queue entries and reserves steal placeholders.
//! Ranks fresh offers, checks host capacity and recovers unaccepted claims.

use super::{
    ensure, BTreeSet, Context, EndpointId, JobKind, PeerBlobRegistry, PeerExecutorState,
    PeerIntakeMode, PeerKind, PeerQueueView, Pool, Result, StealCandidate, StealConfig,
    StealPlaceholder, StealPlaceholderStage,
};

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

pub(super) fn checkpoint_key(owner_id: &str, entry_id: &str) -> String {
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
        let limit = std::time::Duration::from_secs(claim_timeout_secs)
            .min(std::time::Duration::from_millis(u64::MAX));
        let now = wrq_core::UnixMillis::from_millis(now_ms);
        let expired: Vec<String> = self
            .placeholders
            .values()
            .filter(|ph| {
                ph.stage == StealPlaceholderStage::Claimed
                    && ph.claimed_at_ms.is_some_and(|at| {
                        now.saturating_duration_since(wrq_core::UnixMillis::from_millis(at))
                            >= limit
                    })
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
}

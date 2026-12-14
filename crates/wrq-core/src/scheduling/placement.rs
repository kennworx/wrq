//! Pure sans-IO placement state machine over [`Pool`].
//!
//! All external inputs (submitted jobs, owner labels, policy updates, admissions, completions,
//! cancellations, host availability, and explicit timestamps) enter through [`PlacementEvent`],
//! and every decision exits as a pure [`PlacementEffect`] with no clock, filesystem, network, or
//! Docker I/O.

use crate::{JobId, Pool, PoolError, PoolJob, Side};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Host-selection strategy for [`PlacementPolicy`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementStrategy {
    /// Spread container jobs by general-side + memory pressure; best-fit pack TLA/Quint jobs.
    #[default]
    PerKind,
    /// Spread all job kinds across least-loaded hosts.
    Spread,
    /// Pack jobs tightly to keep other hosts free for large workloads.
    Pack,
}

/// Per-owner placement rule applied to a named owner or as the fallback for all other users.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerPolicy {
    /// Priority adjustment added to jobs from this owner (positive prioritizes).
    #[serde(default)]
    pub priority_boost: i32,
    /// Optional allowlist of host names this owner may run on (`None` means any host).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_hosts: Option<BTreeSet<String>>,
    /// Host names this owner is never allowed to run on.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub denied_hosts: BTreeSet<String>,
    /// Optional cap on total concurrent CPUs held by this owner's running jobs across the pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cpus: Option<u32>,
    /// Optional per-host CPU ID allowlist for this owner.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub allowed_cpus: BTreeMap<String, BTreeSet<u32>>,
}

impl OwnerPolicy {
    /// Whether this policy permits running on `host`.
    #[must_use]
    pub fn allows_host(&self, host: &str) -> bool {
        if self.denied_hosts.contains(host) {
            return false;
        }
        self.allowed_hosts
            .as_ref()
            .is_none_or(|allowed| allowed.contains(host))
    }

    /// Whether adding `additional_cpus` stays within `max_cpus`.
    #[must_use]
    pub fn allows_cpus(&self, current_cpus: u32, additional_cpus: u32) -> bool {
        self.max_cpus
            .is_none_or(|cap| current_cpus.saturating_add(additional_cpus) <= cap)
    }
}

fn default_true() -> bool {
    true
}

/// Flexible, composable sans-IO placement policy for multi-user, multi-machine pools.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlacementPolicy {
    /// Named per-owner rules (e.g. prioritizing the host owner's jobs).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub owners: BTreeMap<String, OwnerPolicy>,
    /// Fallback rule for any owner not listed in `owners`.
    #[serde(default)]
    pub others: OwnerPolicy,
    /// Priority adjustment added to CI jobs.
    #[serde(default)]
    pub ci_priority_boost: i32,
    /// Host-selection strategy.
    #[serde(default)]
    pub strategy: PlacementStrategy,
    /// Automatically establish a TLA lent pool for container jobs on hosts with both
    /// `general` and `tla` CPUs whenever no model (TLA/Quint) job is waiting in the queue.
    #[serde(default = "default_true")]
    pub lend_tla_when_no_models_queued: bool,
    /// Optional anti-starvation wait threshold in milliseconds (`0` disables aging).
    /// An aged waiting job promotes ahead of fresh non-critical jobs and stops skip-ahead
    /// on its eligible hosts without holding any CPU or memory reservation.
    #[serde(default)]
    pub age_threshold_ms: u64,
}

impl Default for PlacementPolicy {
    fn default() -> Self {
        Self {
            owners: BTreeMap::new(),
            others: OwnerPolicy::default(),
            ci_priority_boost: 0,
            strategy: PlacementStrategy::default(),
            lend_tla_when_no_models_queued: true,
            age_threshold_ms: 0,
        }
    }
}

impl PlacementPolicy {
    /// Look up the [`OwnerPolicy`] governing `owner` (or [`Self::others`] if unlisted).
    #[must_use]
    pub fn rule_for(&self, owner: Option<&str>) -> &OwnerPolicy {
        owner
            .and_then(|name| self.owners.get(name))
            .unwrap_or(&self.others)
    }

    /// Effective priority for a job given its `owner`, `ci` flag, and base priority.
    #[must_use]
    pub fn effective_priority(&self, owner: Option<&str>, ci: bool, base: i32) -> i32 {
        let owner_boost = self.rule_for(owner).priority_boost;
        let ci_boost = if ci { self.ci_priority_boost } else { 0 };
        base.saturating_add(owner_boost).saturating_add(ci_boost)
    }

    /// Whether `owner` may place a job on `host`.
    #[must_use]
    pub fn host_allowed(&self, owner: Option<&str>, host: &str) -> bool {
        self.rule_for(owner).allows_host(host)
    }

    /// Whether `owner` may hold `additional_cpus` on top of `current_cpus`.
    #[must_use]
    pub fn cpus_within_cap(
        &self,
        owner: Option<&str>,
        current_cpus: u32,
        additional_cpus: u32,
    ) -> bool {
        self.rule_for(owner)
            .allows_cpus(current_cpus, additional_cpus)
    }
}

/// Pure sans-IO input event for [`PlacementEngine`].
#[derive(Debug, Clone)]
pub enum PlacementEvent {
    /// Submit a job into the global waiting queue (without an owner label).
    Submit(PoolJob),
    /// Submit a job with an explicit owner label, applying [`PlacementPolicy`] priority boosts.
    SubmitOwned {
        /// Job to submit.
        job: PoolJob,
        /// Optional submitter owner label (e.g. `"me"`, `"other"`).
        owner: Option<String>,
    },
    /// Replace the active [`PlacementPolicy`].
    SetPolicy(PlacementPolicy),
    /// Attempt to admit the next eligible job onto the best-scoring available host.
    Admit,
    /// Mark a running job finished and release its host resources.
    Finish {
        /// Identifier of the finished job.
        id: JobId,
    },
    /// Withdraw a queued job from the waiting queue.
    Cancel {
        /// Identifier of the queued job to cancel.
        id: JobId,
    },
    /// Mark a host available or unavailable for new placements.
    SetHostAvailable {
        /// Name of the host whose availability changed.
        host: String,
        /// Whether the host can accept new placements.
        available: bool,
    },
    /// Refresh memory reservations at an explicit timestamp `now_ms`.
    RefreshReservations {
        /// Explicit current time in Unix milliseconds.
        now_ms: u64,
        /// Explicit submission/readiness timestamp for waiting jobs in Unix milliseconds.
        ready_since_ms: u64,
    },
}

/// Pure sans-IO output effect returned by [`PlacementEngine::step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementEffect {
    /// Job was accepted into the global waiting queue.
    Submitted {
        /// Identifier of the submitted job.
        id: JobId,
    },
    /// Active placement policy was updated.
    PolicyUpdated,
    /// Job was admitted to `host` with the given CPUs and memory.
    Admitted {
        /// Selected host name.
        host: String,
        /// Admitted job identifier.
        id: JobId,
        /// Assigned CPU IDs.
        cpus: Vec<u32>,
        /// Admitted memory quota in MiB.
        memory_mib: u64,
    },
    /// Running job finished and released its resources.
    Finished {
        /// Identifier of the finished job.
        id: JobId,
    },
    /// Queued job was withdrawn from the waiting queue.
    Cancelled {
        /// Identifier of the cancelled job.
        id: JobId,
    },
    /// Host availability was updated.
    HostAvailabilityChanged {
        /// Name of the updated host.
        host: String,
        /// New availability state.
        available: bool,
    },
    /// Memory reservations were refreshed.
    ReservationsRefreshed {
        /// Whether any durable memory reservation changed.
        changed: bool,
    },
    /// Event produced no state change.
    NoOp,
}

/// Read-only per-host projection of [`PlacementEngine`] state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSnapshot {
    /// Whether the host is available for new placements.
    pub available: bool,
    /// Running job IDs on this host.
    pub running: BTreeSet<String>,
    /// Number of TLA-side CPUs currently held.
    pub tla_cpus_used: usize,
    /// Number of general-side CPUs currently held.
    pub general_cpus_used: usize,
    /// Total memory currently held in MiB.
    pub memory_used_mib: u64,
    /// Job IDs currently holding a memory reservation on this host.
    pub memory_reservations: BTreeSet<String>,
}

/// Read-only whole-pool projection of [`PlacementEngine`] state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementSnapshot {
    /// Waiting job IDs in the global queue.
    pub waiting: BTreeSet<String>,
    /// Per-host projections keyed by host name.
    pub hosts: BTreeMap<String, HostSnapshot>,
}

/// Pure sans-IO placement state machine wrapping [`Pool`] and [`PlacementPolicy`].
#[derive(Debug, Clone)]
pub struct PlacementEngine {
    pool: Pool,
    policy: PlacementPolicy,
    owners: BTreeMap<JobId, String>,
    job_cpus: BTreeMap<JobId, u32>,
}

impl PlacementEngine {
    /// Construct a sans-IO placement engine with the default [`PlacementPolicy`].
    #[must_use]
    pub fn new(pool: Pool) -> Self {
        Self::with_policy(pool, PlacementPolicy::default())
    }

    /// Construct a sans-IO placement engine with an explicit [`PlacementPolicy`].
    #[must_use]
    pub fn with_policy(mut pool: Pool, policy: PlacementPolicy) -> Self {
        if policy.lend_tla_when_no_models_queued {
            for host in pool.hosts.values_mut() {
                let mut cfg = host.ledger.config().clone();
                if !cfg.home(Side::Tla).is_empty() && !cfg.home(Side::General).is_empty() {
                    cfg.lend_tla_as_pool = true;
                    cfg.lend_ci_as_pool = true;
                    host.ledger.reload(cfg);
                }
            }
        }
        Self {
            pool,
            policy,
            owners: BTreeMap::new(),
            job_cpus: BTreeMap::new(),
        }
    }

    /// Borrow the underlying [`Pool`].
    #[must_use]
    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    /// Borrow the active [`PlacementPolicy`].
    #[must_use]
    pub fn policy(&self) -> &PlacementPolicy {
        &self.policy
    }

    fn running_cpus_for_owner(&self, owner: Option<&str>) -> u32 {
        self.pool
            .hosts
            .values()
            .flat_map(|host| host.ledger.running())
            .filter(|admission| self.owners.get(&admission.id).map(String::as_str) == owner)
            .map(|admission| u32::try_from(admission.cpu_count()).unwrap_or(u32::MAX))
            .fold(0u32, u32::saturating_add)
    }

    fn policy_allows(&self, id: &JobId, host: &str) -> bool {
        let owner = self.owners.get(id).map(String::as_str);
        if !self.policy.host_allowed(owner, host) {
            return false;
        }
        let needed = self.job_cpus.get(id).copied().unwrap_or(0);
        let current = self.running_cpus_for_owner(owner);
        self.policy.cpus_within_cap(owner, current, needed)
    }

    fn resolve_cpus(&self, job: &PoolJob) -> u32 {
        job.request.cpus.unwrap_or_else(|| {
            job.request
                .size
                .and_then(|size| {
                    self.pool
                        .hosts
                        .values()
                        .next()
                        .map(|host| host.ledger.config().size(size).cpus)
                })
                .unwrap_or(1)
        })
    }

    fn submit_job(&mut self, mut job: PoolJob, owner: Option<String>) -> Result<JobId, PoolError> {
        let base = job
            .request
            .priority
            .unwrap_or_else(|| job.request.kind.default_priority());
        job.request.priority = Some(
            self.policy
                .effective_priority(owner.as_deref(), job.ci, base),
        );
        let id = job.request.id.clone();
        let cpus = self.resolve_cpus(&job);
        self.pool.submit(job)?;
        if let Some(owner) = owner {
            self.owners.insert(id.clone(), owner);
        }
        self.job_cpus.insert(id.clone(), cpus);
        Ok(id)
    }

    /// Advance the placement state machine by one pure [`PlacementEvent`].
    pub fn step(&mut self, event: PlacementEvent) -> Result<PlacementEffect, PoolError> {
        match event {
            PlacementEvent::Submit(job) => {
                let id = self.submit_job(job, None)?;
                Ok(PlacementEffect::Submitted { id })
            }
            PlacementEvent::SubmitOwned { job, owner } => {
                let id = self.submit_job(job, owner)?;
                Ok(PlacementEffect::Submitted { id })
            }
            PlacementEvent::SetPolicy(policy) => {
                self.policy = policy;
                Ok(PlacementEffect::PolicyUpdated)
            }
            PlacementEvent::Admit => {
                let policy = self.policy.clone();
                let owners = self.owners.clone();
                let job_cpus = self.job_cpus.clone();
                let running_by_owner = self.running_cpus_by_owner();
                let placed = self.pool.admit_selected_on(
                    |id, host| {
                        let owner = owners.get(id).map(String::as_str);
                        if !policy.host_allowed(owner, host) {
                            return false;
                        }
                        let needed = job_cpus.get(id).copied().unwrap_or(0);
                        let current = owner
                            .and_then(|o| running_by_owner.get(o).copied())
                            .unwrap_or(0);
                        policy.cpus_within_cap(owner, current, needed)
                    },
                    |_, _| true,
                );
                Ok(match placed {
                    Some(placed) => PlacementEffect::Admitted {
                        host: placed.host,
                        id: placed.admission.id,
                        cpus: placed.admission.cpus,
                        memory_mib: placed.admission.memory_mib,
                    },
                    None => PlacementEffect::NoOp,
                })
            }
            PlacementEvent::Finish { id } => {
                if self.pool.finish(&id) {
                    self.owners.remove(&id);
                    self.job_cpus.remove(&id);
                    Ok(PlacementEffect::Finished { id })
                } else {
                    Ok(PlacementEffect::NoOp)
                }
            }
            PlacementEvent::Cancel { id } => {
                if self.pool.withdraw(&id) {
                    self.owners.remove(&id);
                    self.job_cpus.remove(&id);
                    Ok(PlacementEffect::Cancelled { id })
                } else {
                    Ok(PlacementEffect::NoOp)
                }
            }
            PlacementEvent::SetHostAvailable { host, available } => {
                if let Some(entry) = self.pool.hosts.get_mut(&host) {
                    entry.available = available;
                    Ok(PlacementEffect::HostAvailabilityChanged { host, available })
                } else {
                    Ok(PlacementEffect::NoOp)
                }
            }
            PlacementEvent::RefreshReservations {
                now_ms,
                ready_since_ms,
            } => {
                let policy = self.policy.clone();
                let owners = self.owners.clone();
                let changed = self.pool.refresh_reservations(
                    now_ms,
                    |id, host| {
                        let owner = owners.get(id).map(String::as_str);
                        policy.host_allowed(owner, host)
                    },
                    |_, _| Some(ready_since_ms),
                );
                Ok(PlacementEffect::ReservationsRefreshed { changed })
            }
        }
    }

    fn running_cpus_by_owner(&self) -> BTreeMap<String, u32> {
        let mut totals = BTreeMap::new();
        for admission in self
            .pool
            .hosts
            .values()
            .flat_map(|host| host.ledger.running())
        {
            if let Some(owner) = self.owners.get(&admission.id) {
                let entry = totals.entry(owner.clone()).or_insert(0u32);
                *entry =
                    entry.saturating_add(u32::try_from(admission.cpu_count()).unwrap_or(u32::MAX));
            }
        }
        totals
    }

    /// Check whether `id` is currently permitted by [`PlacementPolicy`] to run on `host`.
    #[must_use]
    pub fn allows(&self, id: &JobId, host: &str) -> bool {
        self.policy_allows(id, host)
    }

    /// Capture a pure read-only [`PlacementSnapshot`] of the current state.
    #[must_use]
    pub fn snapshot(&self) -> PlacementSnapshot {
        let waiting_ids = self.pool.waiting_ids();
        let waiting: BTreeSet<String> = waiting_ids.iter().map(ToString::to_string).collect();
        let mut hosts = BTreeMap::new();
        for (name, host) in &self.pool.hosts {
            let config = host.ledger.config();
            let tla_home = config.home(Side::Tla);
            let general_home = config.home(Side::General);
            let running: BTreeSet<String> = host
                .ledger
                .running()
                .iter()
                .map(|a| a.id.to_string())
                .collect();
            let tla_cpus_used: usize = host
                .ledger
                .running()
                .iter()
                .map(|a| {
                    if let Some(share) = a.tests_pool.as_ref() {
                        if share.lent {
                            share.cpus as usize
                        } else {
                            0
                        }
                    } else {
                        a.cpus.iter().filter(|cpu| tla_home.contains(cpu)).count()
                    }
                })
                .sum();
            let general_cpus_used: usize = host
                .ledger
                .running()
                .iter()
                .map(|a| {
                    if let Some(share) = a.tests_pool.as_ref() {
                        if share.lent {
                            0
                        } else {
                            share.cpus as usize
                        }
                    } else {
                        a.cpus
                            .iter()
                            .filter(|cpu| general_home.contains(cpu))
                            .count()
                    }
                })
                .sum();
            let memory_reservations: BTreeSet<String> = waiting_ids
                .iter()
                .filter(|id| host.ledger.memory_reservation_active(id))
                .map(ToString::to_string)
                .collect();
            hosts.insert(
                name.clone(),
                HostSnapshot {
                    available: host.available,
                    running,
                    tla_cpus_used,
                    general_cpus_used,
                    memory_used_mib: host.ledger.held_memory_mib(),
                    memory_reservations,
                },
            );
        }
        PlacementSnapshot { waiting, hosts }
    }
}

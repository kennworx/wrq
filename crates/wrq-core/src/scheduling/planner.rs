//! Pure sans-IO placement planner: `(machines, waiting, policy, now_ms) -> Plan { order, actions }`.
//!
//! Only running jobs hold CPUs and memory. Queued jobs hold no reservations; they are simply
//! ranked into a deterministic `order`, and the planner emits explicit [`PlanAction`] values
//! (`Place`, `EstablishLentPool`, `DropLentPool`, `ReclaimLentPool`, `Freeze`, `Unfreeze`).

use crate::{CpuId, JobId, JobKind, PlacementPolicy, PlacementStrategy, Side, UnixMillis};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

/// A job currently executing on a machine. Only running jobs consume CPUs and memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningJob {
    /// Unique job identifier.
    pub id: JobId,
    /// Job kind (`Container`, `Tla`, `Quint`).
    pub kind: JobKind,
    /// Optional submitter owner label.
    pub owner: Option<String>,
    /// Effective numeric priority.
    pub priority: i32,
    /// Whether the job was submitted as critical.
    pub critical: bool,
    /// Concrete CPU IDs held (empty when sharing a pool without exclusive pins).
    pub cpus: Vec<CpuId>,
    /// Declared CPU count of this job.
    pub cpu_demand: u32,
    /// Memory quota held in MiB.
    pub memory_mib: u64,
    /// Whether this job is currently running on the host's TLA lent pool.
    pub on_lent_pool: bool,
    /// Whether this job is currently paused by overload freeze.
    pub frozen: bool,
    /// Whether this job opted into overload freeze (`freeze = true`).
    pub freeze_ready: bool,
    /// Unix timestamp in milliseconds when the job started.
    pub started_ms: u64,
}

impl RunningJob {
    fn started_at(&self) -> UnixMillis {
        UnixMillis::from_millis(self.started_ms)
    }
}

/// Snapshot of one machine's capacity, CPU sets, live load, and running jobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineState {
    /// Host name.
    pub host: String,
    /// Whether the host can accept new placements.
    pub available: bool,
    /// General-side CPU IDs (container tests pool).
    pub general_cpus: Vec<CpuId>,
    /// TLA/Quint-side CPU IDs (also used for the lent pool when idle).
    pub tla_cpus: Vec<CpuId>,
    /// Usable host memory in MiB (total minus host reserve).
    pub usable_memory_mib: u64,
    /// Whether a TLA lent pool is currently established on this host.
    pub lent_pool_active: bool,
    /// Current live general-pool CPU load percentage (0..=100).
    pub live_general_load_pct: u32,
    /// Overload freeze trigger percentage (0 disables overload freeze).
    pub freeze_threshold_pct: u32,
    /// Overload thaw percentage (must be `< freeze_threshold_pct` when enabled).
    pub thaw_threshold_pct: u32,
    /// Currently running (including frozen) jobs on this machine.
    pub running: Vec<RunningJob>,
}

impl MachineState {
    fn used_memory_mib(&self) -> u64 {
        self.running
            .iter()
            .fold(0u64, |acc, job| acc.saturating_add(job.memory_mib))
    }

    fn free_memory_mib(&self) -> u64 {
        self.usable_memory_mib
            .saturating_sub(self.used_memory_mib())
    }

    fn general_cpu_demand(&self) -> u32 {
        self.running
            .iter()
            .filter(|job| !job.frozen && !job.on_lent_pool && job.kind.side() == Side::General)
            .fold(0u32, |acc, job| acc.saturating_add(job.cpu_demand))
    }

    fn lent_cpu_demand(&self) -> u32 {
        self.running
            .iter()
            .filter(|job| !job.frozen && job.on_lent_pool)
            .fold(0u32, |acc, job| acc.saturating_add(job.cpu_demand))
    }

    fn occupied_tla_cpus(&self) -> BTreeSet<CpuId> {
        let tla_set: BTreeSet<CpuId> = self.tla_cpus.iter().copied().collect();
        self.running
            .iter()
            .filter(|job| !job.on_lent_pool)
            .flat_map(|job| job.cpus.iter().copied())
            .filter(|cpu| tla_set.contains(cpu))
            .collect()
    }

    fn idle_tla_cpus(&self) -> Vec<CpuId> {
        let occupied = self.occupied_tla_cpus();
        self.tla_cpus
            .iter()
            .copied()
            .filter(|cpu| !occupied.contains(cpu))
            .collect()
    }

    fn lent_borrowers(&self) -> Vec<JobId> {
        self.running
            .iter()
            .filter(|job| job.on_lent_pool)
            .map(|job| job.id.clone())
            .collect()
    }
}

/// A queued job waiting to be scheduled. Holds no CPUs or memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingJob {
    /// Unique job identifier.
    pub id: JobId,
    /// Job kind (`Container`, `Tla`, `Quint`).
    pub kind: JobKind,
    /// Optional submitter owner label.
    pub owner: Option<String>,
    /// Whether this is a CI job.
    pub ci: bool,
    /// Critical jobs bypass numeric priority and anti-starvation holds, and block non-critical skip-ahead.
    pub critical: bool,
    /// Base numeric priority before owner/CI policy boosts.
    pub priority: i32,
    /// Requested CPU count.
    pub cpus: u32,
    /// Requested memory in MiB.
    pub memory_mib: u64,
    /// Unix timestamp in milliseconds when submitted.
    pub submitted_ms: u64,
    /// Optional host allowlist (e.g. platform or pinning constraint).
    pub affinity_hosts: Option<BTreeSet<String>>,
    /// Optional CPU ID allowlist (e.g. core-kind affinity).
    pub affinity_cpus: Option<BTreeSet<CpuId>>,
    /// Explicitly held jobs stay in the queue order but are skipped by placement.
    pub held: bool,
}

impl WaitingJob {
    fn submitted_at(&self) -> UnixMillis {
        UnixMillis::from_millis(self.submitted_ms)
    }
}

/// Concrete CPU/pool target chosen for a placed job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlacementTarget {
    /// General-side container pool with the given CPU count.
    TestsPool {
        /// Declared CPU limit.
        cpus: u32,
    },
    /// TLA lent pool with the given CPU count and current lent CPU IDs.
    LentPool {
        /// Declared CPU limit.
        cpus: u32,
        /// Idle TLA CPU IDs backing the lent pool.
        cpu_ids: Vec<CpuId>,
    },
    /// Exclusive concrete CPU IDs (used for TLA/Quint model jobs).
    ExclusiveCpus(Vec<CpuId>),
}

/// Explicit action emitted by [`plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanAction {
    /// Establish a TLA lent pool for container jobs on `host` using idle TLA CPUs.
    EstablishLentPool {
        /// Target host name.
        host: String,
        /// Idle TLA CPU IDs forming the lent pool.
        cpus: Vec<CpuId>,
    },
    /// Drop an empty TLA lent pool on `host` because a model job is queued.
    DropLentPool {
        /// Target host name.
        host: String,
    },
    /// Move lent-pool borrowers off TLA CPUs so a queued model job can run.
    ReclaimLentPool {
        /// Target host name.
        host: String,
        /// Running borrower job IDs to move back to the general pool.
        borrowers: Vec<JobId>,
        /// Queued model job ID waiting for those TLA CPUs.
        for_job: JobId,
    },
    /// Pause a running container job on `host` due to overload.
    Freeze {
        /// Target host name.
        host: String,
        /// Running job ID to pause.
        job: JobId,
    },
    /// Resume a paused container job on `host` once load has subsided.
    Unfreeze {
        /// Target host name.
        host: String,
        /// Paused job ID to unpause.
        job: JobId,
    },
    /// Place a waiting job onto `host` using `target`.
    Place {
        /// Queued job ID to start.
        job: JobId,
        /// Selected host name.
        host: String,
        /// Concrete pool or exclusive CPU target.
        target: PlacementTarget,
    },
}

/// Output of the pure sans-IO [`plan`] function.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Plan {
    /// Deterministic queue order of all waiting jobs.
    pub order: Vec<JobId>,
    /// Explicit actions to execute against the machines.
    pub actions: Vec<PlanAction>,
}

/// Pure sans-IO scheduling step: `(machines, waiting, policy, now_ms) -> Plan { order, actions }`.
#[must_use]
pub fn plan(
    machines: &[MachineState],
    waiting: &[WaitingJob],
    policy: &PlacementPolicy,
    now_ms: u64,
) -> Plan {
    plan_at(machines, waiting, policy, UnixMillis::from_millis(now_ms))
}

fn plan_at(
    machines: &[MachineState],
    waiting: &[WaitingJob],
    policy: &PlacementPolicy,
    now: UnixMillis,
) -> Plan {
    let mut state: Vec<MachineState> = machines.to_vec();
    let age_threshold = Duration::from_millis(policy.age_threshold_ms);
    let ordered_refs = rank_waiting(waiting, policy, age_threshold, now);
    let order: Vec<JobId> = ordered_refs.iter().map(|job| job.id.clone()).collect();
    let mut actions = Vec::new();

    // 1. Overload freeze / thaw actions per machine.
    plan_overload(&mut state, &mut actions);

    // 2. Establish or drop TLA lent pools based on queued model jobs.
    let model_waiting = ordered_refs
        .iter()
        .any(|job| !job.held && job.kind.side() == Side::Tla);
    let critical_container_waiting = ordered_refs
        .iter()
        .any(|job| !job.held && job.critical && job.kind.side() == Side::General);
    plan_lent_pools(
        &mut state,
        policy,
        model_waiting,
        critical_container_waiting,
        &mut actions,
    );

    // 3. Track owner running CPUs across all machines.
    let mut owner_cpus = running_cpus_by_owner(&state);

    // 4. Walk ordered queue: place jobs or reclaim lent pools for blocked models.
    //    No queued job reserves CPUs or memory; anti-starvation simply stops non-critical
    //    skip-ahead on hosts where a critical or aged job is blocked.
    let mut blocked_no_skip: BTreeMap<String, bool> = BTreeMap::new();
    let mut smallest_blocked: BTreeMap<(String, bool), u32> = BTreeMap::new();
    let mut reclaimed_hosts: BTreeSet<String> = BTreeSet::new();

    for job in ordered_refs {
        if job.held {
            continue;
        }
        let owner = job.owner.as_deref();
        let current_owner_cpus = owner
            .and_then(|name| owner_cpus.get(name).copied())
            .unwrap_or(0);
        if !policy.cpus_within_cap(owner, current_owner_cpus, job.cpus) {
            continue;
        }
        let aged = is_aged(job, age_threshold, now);
        let eligible_indices: Vec<usize> = state
            .iter()
            .enumerate()
            .filter(|(_, m)| host_eligible(m, job, policy))
            .map(|(idx, _)| idx)
            .collect();

        if let Some((host_idx, target)) = select_host(
            &state,
            &eligible_indices,
            job,
            policy,
            model_waiting,
            &blocked_no_skip,
            &smallest_blocked,
        ) {
            let host = state[host_idx].host.clone();
            apply_placement(&mut state[host_idx], job, &target, now);
            if let Some(name) = owner {
                let entry = owner_cpus.entry(name.to_owned()).or_insert(0);
                *entry = entry.saturating_add(job.cpus);
            }
            actions.push(PlanAction::Place {
                job: job.id.clone(),
                host,
                target,
            });
            continue;
        }

        // If a model job is blocked only because lent-pool borrowers hold TLA CPUs, emit reclaim.
        if job.kind.side() == Side::Tla {
            if let Some(host_idx) = eligible_indices.iter().copied().find(|&idx| {
                let m = &state[idx];
                !reclaimed_hosts.contains(&m.host)
                    && !m.lent_borrowers().is_empty()
                    && m.free_memory_mib() >= job.memory_mib
                    && pick_contiguous_cpus(
                        &m.idle_tla_cpus(),
                        job.cpus,
                        job.affinity_cpus.as_ref(),
                    )
                    .is_some()
            }) {
                let host = state[host_idx].host.clone();
                let borrowers = state[host_idx].lent_borrowers();
                reclaimed_hosts.insert(host.clone());
                actions.push(PlanAction::ReclaimLentPool {
                    host,
                    borrowers,
                    for_job: job.id.clone(),
                });
            }
        }

        // Record skip-ahead bounds on eligible hosts without reserving any CPUs/memory.
        for &idx in &eligible_indices {
            let host = state[idx].host.clone();
            if job.critical || aged {
                blocked_no_skip.insert(host.clone(), true);
            }
            let key = (host, job.kind.side() == Side::Tla);
            smallest_blocked
                .entry(key)
                .and_modify(|min| *min = (*min).min(job.cpus))
                .or_insert(job.cpus);
        }
    }

    Plan { order, actions }
}

fn is_aged(job: &WaitingJob, age_threshold: Duration, now: UnixMillis) -> bool {
    !age_threshold.is_zero() && now.saturating_duration_since(job.submitted_at()) >= age_threshold
}

fn rank_waiting<'a>(
    waiting: &'a [WaitingJob],
    policy: &PlacementPolicy,
    age_threshold: Duration,
    now: UnixMillis,
) -> Vec<&'a WaitingJob> {
    let mut ranked: Vec<&'a WaitingJob> = waiting.iter().collect();
    ranked.sort_by_key(|job| {
        let eff_prio = policy.effective_priority(job.owner.as_deref(), job.ci, job.priority);
        let aged = !job.critical && is_aged(job, age_threshold, now);
        (
            Reverse(job.critical),
            Reverse(aged),
            Reverse(eff_prio),
            job.submitted_at(),
            job.id.clone(),
        )
    });
    ranked
}

fn plan_overload(state: &mut [MachineState], actions: &mut Vec<PlanAction>) {
    for machine in state.iter_mut() {
        if machine.freeze_threshold_pct == 0 {
            continue;
        }
        if machine.live_general_load_pct >= machine.freeze_threshold_pct {
            // Freeze lowest-priority, most-recently-started non-critical freeze-ready container.
            if let Some(victim) = machine
                .running
                .iter_mut()
                .filter(|job| {
                    !job.frozen
                        && !job.critical
                        && job.freeze_ready
                        && job.kind.side() == Side::General
                })
                .min_by_key(|job| (job.priority, Reverse(job.started_at()), job.id.clone()))
            {
                victim.frozen = true;
                actions.push(PlanAction::Freeze {
                    host: machine.host.clone(),
                    job: victim.id.clone(),
                });
            }
        } else if machine.live_general_load_pct < machine.thaw_threshold_pct {
            // Unfreeze highest-priority, earliest-started frozen job.
            if let Some(target) = machine
                .running
                .iter_mut()
                .filter(|job| job.frozen)
                .max_by_key(|job| (job.priority, Reverse(job.started_at())))
            {
                target.frozen = false;
                actions.push(PlanAction::Unfreeze {
                    host: machine.host.clone(),
                    job: target.id.clone(),
                });
            }
        }
    }
}

fn plan_lent_pools(
    state: &mut [MachineState],
    policy: &PlacementPolicy,
    model_waiting: bool,
    critical_container_waiting: bool,
    actions: &mut Vec<PlanAction>,
) {
    if !policy.lend_tla_when_no_models_queued {
        return;
    }
    for machine in state.iter_mut() {
        if !machine.available || machine.tla_cpus.is_empty() || machine.general_cpus.is_empty() {
            continue;
        }
        let idle_tla = machine.idle_tla_cpus();
        let allow_lent = !model_waiting || critical_container_waiting;
        if allow_lent && !machine.lent_pool_active && !idle_tla.is_empty() {
            machine.lent_pool_active = true;
            actions.push(PlanAction::EstablishLentPool {
                host: machine.host.clone(),
                cpus: idle_tla,
            });
        } else if !allow_lent && machine.lent_pool_active && machine.lent_borrowers().is_empty() {
            machine.lent_pool_active = false;
            actions.push(PlanAction::DropLentPool {
                host: machine.host.clone(),
            });
        }
    }
}

fn running_cpus_by_owner(state: &[MachineState]) -> BTreeMap<String, u32> {
    let mut totals = BTreeMap::new();
    for job in state.iter().flat_map(|m| m.running.iter()) {
        if let Some(owner) = &job.owner {
            let entry = totals.entry(owner.clone()).or_insert(0u32);
            *entry = entry.saturating_add(job.cpu_demand);
        }
    }
    totals
}

fn host_eligible(machine: &MachineState, job: &WaitingJob, policy: &PlacementPolicy) -> bool {
    if !machine.available {
        return false;
    }
    if !policy.host_allowed(job.owner.as_deref(), &machine.host) {
        return false;
    }
    if job
        .affinity_hosts
        .as_ref()
        .is_some_and(|allowed| !allowed.contains(&machine.host))
    {
        return false;
    }
    true
}

fn select_host(
    state: &[MachineState],
    eligible_indices: &[usize],
    job: &WaitingJob,
    policy: &PlacementPolicy,
    model_waiting: bool,
    blocked_no_skip: &BTreeMap<String, bool>,
    smallest_blocked: &BTreeMap<(String, bool), u32>,
) -> Option<(usize, PlacementTarget)> {
    let owner_rule = policy.rule_for(job.owner.as_deref());
    let mut best: Option<((u64, u64, String), usize, PlacementTarget)> = None;

    for &idx in eligible_indices {
        let machine = &state[idx];
        // Critical or aged blocker on this host stops non-critical skip-ahead.
        if !job.critical && blocked_no_skip.get(&machine.host).copied().unwrap_or(false) {
            continue;
        }
        // Standard skip-ahead: only strictly smaller jobs may skip a blocked job on the same side.
        if !job.critical {
            if let Some(&smallest) =
                smallest_blocked.get(&(machine.host.clone(), job.kind.side() == Side::Tla))
            {
                if job.cpus >= smallest {
                    continue;
                }
            }
        }
        if machine.free_memory_mib() < job.memory_mib {
            continue;
        }
        let owner_cpu_filter = owner_rule.allowed_cpus.get(&machine.host);
        let Some(target) = fit_on_machine(machine, job, model_waiting, owner_cpu_filter) else {
            continue;
        };
        let score = score_machine(machine, job, &target, policy.strategy);
        let key = (score.0, score.1, machine.host.clone());
        if best.as_ref().is_none_or(|(best_key, _, _)| key < *best_key) {
            best = Some((key, idx, target));
        }
    }

    best.map(|(_, idx, target)| (idx, target))
}

fn fit_on_machine(
    machine: &MachineState,
    job: &WaitingJob,
    model_waiting: bool,
    owner_cpu_filter: Option<&BTreeSet<CpuId>>,
) -> Option<PlacementTarget> {
    let combined_affinity = merge_cpu_filters(job.affinity_cpus.as_ref(), owner_cpu_filter);
    match job.kind.side() {
        Side::Tla => {
            // Model jobs take exclusive contiguous TLA CPUs; cannot overlap lent borrowers.
            if !machine.lent_borrowers().is_empty() {
                return None;
            }
            let idle = machine.idle_tla_cpus();
            let picked = pick_contiguous_cpus(&idle, job.cpus, combined_affinity.as_ref())?;
            Some(PlacementTarget::ExclusiveCpus(picked))
        }
        Side::General => {
            // 1. Try general-side tests pool first.
            let gen_allowed: Vec<CpuId> =
                filter_cpus(&machine.general_cpus, combined_affinity.as_ref());
            let gen_cap = u32::try_from(gen_allowed.len()).unwrap_or(u32::MAX);
            if machine.general_cpu_demand().saturating_add(job.cpus) <= gen_cap && job.cpus > 0 {
                return Some(PlacementTarget::TestsPool { cpus: job.cpus });
            }
            // 2. Spill over to the TLA lent pool when active and permitted.
            if machine.lent_pool_active && (!model_waiting || job.critical) {
                let lent_allowed =
                    filter_cpus(&machine.idle_tla_cpus(), combined_affinity.as_ref());
                let lent_cap = u32::try_from(lent_allowed.len()).unwrap_or(u32::MAX);
                if machine.lent_cpu_demand().saturating_add(job.cpus) <= lent_cap && job.cpus > 0 {
                    return Some(PlacementTarget::LentPool {
                        cpus: job.cpus,
                        cpu_ids: lent_allowed,
                    });
                }
            }
            None
        }
    }
}

pub(crate) fn merge_cpu_filters(
    a: Option<&BTreeSet<CpuId>>,
    b: Option<&BTreeSet<CpuId>>,
) -> Option<BTreeSet<CpuId>> {
    match (a, b) {
        (None, None) => None,
        (Some(set), None) | (None, Some(set)) => Some(set.clone()),
        (Some(x), Some(y)) => Some(x.intersection(y).copied().collect()),
    }
}

fn filter_cpus(cpus: &[CpuId], filter: Option<&BTreeSet<CpuId>>) -> Vec<CpuId> {
    cpus.iter()
        .copied()
        .filter(|cpu| filter.is_none_or(|allowed| allowed.contains(cpu)))
        .collect()
}

fn pick_contiguous_cpus(
    idle: &[CpuId],
    need: u32,
    filter: Option<&BTreeSet<CpuId>>,
) -> Option<Vec<CpuId>> {
    let need_usize = usize::try_from(need).ok()?;
    if need_usize == 0 {
        return None;
    }
    let mut allowed = filter_cpus(idle, filter);
    allowed.sort_unstable();
    if allowed.len() < need_usize {
        return None;
    }
    // Split into contiguous runs and pick the smallest run that fits (best-fit).
    let mut runs: Vec<&[CpuId]> = Vec::new();
    let mut start = 0;
    for i in 1..allowed.len() {
        if allowed[i] != allowed[i - 1].saturating_add(1) {
            runs.push(&allowed[start..i]);
            start = i;
        }
    }
    runs.push(&allowed[start..]);
    if let Some(best_run) = runs
        .iter()
        .filter(|run| run.len() >= need_usize)
        .min_by_key(|run| run.len())
    {
        return Some(best_run[..need_usize].to_vec());
    }
    // Otherwise take from the largest runs first.
    runs.sort_by_key(|run| Reverse(run.len()));
    let mut picked = Vec::with_capacity(need_usize);
    for run in runs {
        let take = run.len().min(need_usize - picked.len());
        picked.extend_from_slice(&run[..take]);
        if picked.len() == need_usize {
            break;
        }
    }
    Some(picked)
}

fn score_machine(
    machine: &MachineState,
    job: &WaitingJob,
    target: &PlacementTarget,
    strategy: PlacementStrategy,
) -> (u64, u64) {
    let mem_used_pct = machine
        .used_memory_mib()
        .saturating_mul(1000)
        .checked_div(machine.usable_memory_mib)
        .unwrap_or(1000);
    let gen_cap = u64::try_from(machine.general_cpus.len())
        .unwrap_or(1)
        .max(1);
    let gen_used_pct = u64::from(machine.general_cpu_demand()).saturating_mul(1000) / gen_cap;
    let tla_free = u64::try_from(machine.idle_tla_cpus().len()).unwrap_or(0);
    let lent_penalty = u64::from(matches!(target, PlacementTarget::LentPool { .. }));

    match strategy {
        PlacementStrategy::PerKind => match job.kind.side() {
            Side::General => (lent_penalty, gen_used_pct.saturating_add(mem_used_pct)),
            Side::Tla => (tla_free, mem_used_pct),
        },
        PlacementStrategy::Spread => (lent_penalty, gen_used_pct.saturating_add(mem_used_pct)),
        PlacementStrategy::Pack => (
            lent_penalty,
            2000u64.saturating_sub(gen_used_pct.saturating_add(mem_used_pct)),
        ),
    }
}

fn apply_placement(
    machine: &mut MachineState,
    job: &WaitingJob,
    target: &PlacementTarget,
    now: UnixMillis,
) {
    let (cpus, on_lent_pool) = match target {
        PlacementTarget::TestsPool { .. } => (Vec::new(), false),
        PlacementTarget::LentPool { .. } => (Vec::new(), true),
        PlacementTarget::ExclusiveCpus(ids) => (ids.clone(), false),
    };
    machine.running.push(RunningJob {
        id: job.id.clone(),
        kind: job.kind,
        owner: job.owner.clone(),
        priority: job.priority,
        critical: job.critical,
        cpus,
        cpu_demand: job.cpus,
        memory_mib: job.memory_mib,
        on_lent_pool,
        frozen: false,
        freeze_ready: false,
        started_ms: now.as_millis(),
    });
}

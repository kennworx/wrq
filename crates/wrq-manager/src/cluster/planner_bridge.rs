//! Bridge between live coordinator [`State`] (single-host standalone or multi-host [`wrq_core::Pool`])
//! and the pure sans-IO [`wrq_core::plan`] scheduler.
//!
//! Both standalone single-host runners and multi-host pool managers build [`MachineState`] and
//! [`WaitingJob`] snapshots through this module so global and local queue ordering and placement
//! actions stay strictly consistent for the same [`PlacementPolicy`].

use crate::model::{Job, State};
use std::collections::BTreeMap;
use wrq_core::{
    plan, JobId, JobKind, Ledger, MachineState, PlacementPolicy, Plan, RunningJob, Side, WaitingJob,
};
use wrq_runner::Phase;

/// Build one [`MachineState`] from a host's [`Ledger`], job metadata table, and live load reading.
#[must_use]
pub fn snapshot_machine_from_ledger(
    host: &str,
    available: bool,
    ledger: &Ledger,
    jobs: &crate::jobs::Jobs,
    live_general_load_pct: u32,
) -> MachineState {
    let config = ledger.config();
    let lent_pool_active = !ledger.lent_pool_ids().is_empty();
    let (freeze_threshold_pct, thaw_threshold_pct) = if config.freeze_on_overload {
        (
            config.overload_freeze.freeze_percent,
            config.overload_freeze.unfreeze_percent,
        )
    } else {
        (0, 0)
    };
    let running = ledger
        .running()
        .iter()
        .map(|admission| {
            let job = jobs.get(&admission.id.to_string());
            let kind = job.map_or(JobKind::Container, job_kind);
            let on_lent_pool = job.is_some_and(|j| j.lent_placement.is_some());
            RunningJob {
                id: admission.id.clone(),
                kind,
                owner: job.and_then(|j| j.source.owner.clone()),
                priority: job.and_then(|j| j.priority).unwrap_or(0),
                critical: job.is_some_and(|j| j.critical),
                cpus: admission.cpus.clone(),
                cpu_demand: u32::try_from(admission.cpu_count()).unwrap_or(u32::MAX),
                memory_mib: admission.memory_mib,
                on_lent_pool,
                frozen: job.is_some_and(|j| j.frozen),
                freeze_ready: job.is_some_and(|j| j.ci_freeze_ready),
                started_ms: job.map_or(0, |j| j.submitted_ms),
            }
        })
        .collect();
    MachineState {
        host: host.to_owned(),
        available,
        general_cpus: config.home(Side::General).to_vec(),
        tla_cpus: config.home(Side::Tla).to_vec(),
        usable_memory_mib: config.usable_memory_mib(),
        lent_pool_active,
        live_general_load_pct,
        freeze_threshold_pct,
        thaw_threshold_pct,
        running,
    }
}

/// Snapshot every machine managed by `state` (all pool hosts in manager mode, or `local_host`
/// in standalone single-host mode).
#[must_use]
pub fn snapshot_machines(
    state: &State,
    local_host: &str,
    live_loads_pct: &BTreeMap<String, u32>,
) -> Vec<MachineState> {
    if let Some(pool) = &state.pool {
        pool.hosts
            .values()
            .map(|host| {
                let load = live_loads_pct.get(&host.name).copied().unwrap_or(0);
                snapshot_machine_from_ledger(
                    &host.name,
                    host.available,
                    &host.ledger,
                    &state.jobs,
                    load,
                )
            })
            .collect()
    } else {
        let load = live_loads_pct.get(local_host).copied().unwrap_or(0);
        vec![snapshot_machine_from_ledger(
            local_host,
            true,
            &state.ledger,
            &state.jobs,
            load,
        )]
    }
}

/// Snapshot every queued job in `state` into [`WaitingJob`] inputs for [`wrq_core::plan`].
#[must_use]
pub fn snapshot_waiting(state: &State) -> Vec<WaitingJob> {
    let mut out = Vec::new();
    if let Some(pool) = &state.pool {
        for req in pool.waiting_requests() {
            let job = state.jobs.get(&req.id.to_string());
            let cpus = req.cpus.unwrap_or_else(|| {
                req.size
                    .map_or(1, |size| state.ledger.config().size(size).cpus)
            });
            let memory_mib = req.memory_mib.unwrap_or_else(|| {
                req.size
                    .map_or(0, |size| state.ledger.config().size(size).memory_mib)
            });
            out.push(WaitingJob {
                id: req.id.clone(),
                kind: req.kind,
                owner: job.and_then(|j| j.source.owner.clone()),
                ci: job.is_some_and(|j| j.forgejo.is_some()),
                critical: job.is_some_and(|j| j.critical),
                priority: job.and_then(|j| j.priority).or(req.priority).unwrap_or(0),
                cpus,
                memory_mib,
                submitted_ms: job.map_or(0, |j| j.submitted_ms),
                affinity_hosts: job
                    .and_then(|j| j.host.as_ref())
                    .map(|h| [h.clone()].into_iter().collect()),
                affinity_cpus: None,
                held: job.is_some_and(|j| j.held.is_some()),
            });
        }
        return out;
    }

    for id in state.ledger.waiting_ids() {
        let job = state.jobs.get(&id.to_string());
        let size = state.ledger.queued_size(&id);
        let cpus = state
            .ledger
            .waiting_declared_cpus(&id)
            .or_else(|| size.map(|s| state.ledger.config().size(s).cpus))
            .unwrap_or(1);
        let memory_mib = state
            .ledger
            .waiting_declared_memory_mib(&id)
            .or_else(|| size.map(|s| state.ledger.config().size(s).memory_mib))
            .unwrap_or(0);
        out.push(WaitingJob {
            id: id.clone(),
            kind: job.map_or(JobKind::Container, job_kind),
            owner: job.and_then(|j| j.source.owner.clone()),
            ci: job.is_some_and(|j| j.forgejo.is_some()),
            critical: job.is_some_and(|j| j.critical),
            priority: job.and_then(|j| j.priority).unwrap_or(0),
            cpus,
            memory_mib,
            submitted_ms: job.map_or(0, |j| j.submitted_ms),
            affinity_hosts: None,
            affinity_cpus: None,
            held: job.is_some_and(|j| j.held.is_some()),
        });
    }
    out
}

/// Compute the deterministic sans-IO [`Plan`] for live coordinator `state`.
#[must_use]
pub fn plan_state(
    state: &State,
    local_host: &str,
    live_loads_pct: &BTreeMap<String, u32>,
    policy: &PlacementPolicy,
    now_ms: u64,
) -> Plan {
    let machines = snapshot_machines(state, local_host, live_loads_pct);
    let waiting = snapshot_waiting(state);
    plan(&machines, &waiting, policy, now_ms)
}

/// Compute the ordered waiting [`JobId`]s for `state` under `policy` at `now_ms`.
#[must_use]
pub fn ordered_waiting_ids(
    state: &State,
    local_host: &str,
    policy: &PlacementPolicy,
    now_ms: u64,
) -> Vec<JobId> {
    plan_state(state, local_host, &BTreeMap::new(), policy, now_ms).order
}

fn job_kind(job: &Job) -> JobKind {
    if job.tla.is_some() || (job.phase == Phase::Queued && job.size.is_some()) {
        JobKind::Tla
    } else {
        JobKind::Container
    }
}

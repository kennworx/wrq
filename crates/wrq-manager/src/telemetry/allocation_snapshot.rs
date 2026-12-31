//! Pure host and tests-pool allocation observations.
#[cfg(test)]
use crate::State;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use wrq_core::{Ledger, Side, UnixMillis};

/// Figures for admitted jobs. CPU use is in thousandths and memory in bytes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct AllocationFigures {
    pub declared_cpus: usize,
    pub declared_memory_mib: u64,
    pub used_cpu_millis: u64,
    pub used_memory: u64,
    pub ratio: Option<f64>,
    pub frozen_usec: u64,
    pub reclaims: u64,
    pub failed_reclaims: u64,
    pub freezes: u64,
    pub brake_held_ms: u64,
    pub brake_held_admissions: u64,
    pub overbooked_ms: u64,
    pub overbooked_admissions: u64,
    #[serde(default)]
    pub pool_loads: Option<PoolLoads>,
}

/// Pool readings attached to the host row; absent when both readings are unknown.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PoolLoads {
    pub tests: Option<wrq_core::PoolLoad>,
    pub lent: Option<wrq_core::PoolLoad>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub members: BTreeMap<String, PoolMember>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PoolMember {
    pub lent: bool,
    pub since_ms: u64,
}

fn record_member(
    loads: &mut PoolLoads,
    job: &crate::Job,
    share: &wrq_core::TestsShare,
    ledger: &Ledger,
) {
    if job.lent_placement_unknown
        || job
            .pool_placement_stale
            .load(std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    let confirmed = job
        .lent_move
        .as_ref()
        .map(|m| &m.cpu_ids)
        .or(job.lent_launch_cpus.as_ref());
    let ids = confirmed.unwrap_or(&share.ids);
    let on_tests = ledger.config().tests_pool().is_some_and(|p| p.cpus == *ids);
    let lent = share.lent && !on_tests;
    // A lent borrower may use fewer CPUs than the pool offers.
    if (lent && (job.lent_growth_pending.is_some() || *ids != share.ids)) || (!lent && !on_tests) {
        return;
    }
    loads.members.insert(
        job.attempt_id(),
        PoolMember {
            lent,
            since_ms: job.lent_move.as_ref().map_or(0, |m| m.at_ms),
        },
    );
}

fn pool_loads(ledger: &Ledger, now: UnixMillis) -> Option<PoolLoads> {
    let tests = ledger
        .config()
        .tests_pool()
        .and_then(|pool| ledger.pool_load(&pool.cpus, now.as_millis()));
    let lent = ledger.pool_load(&ledger.lent_pool_ids(), now.as_millis());
    (tests.is_some() || lent.is_some()).then_some(PoolLoads {
        tests,
        lent,
        members: BTreeMap::new(),
    })
}

/// A host's figures and optional tests-pool figures. Waiting counts are host candidates only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct AllocationSnapshot {
    pub ts_ms: u64,
    pub host_name: String,
    pub host: AllocationFigures,
    pub pool: Option<AllocationFigures>,
    pub cpu_waiting: usize,
    pub memory_waiting: usize,
}

fn host(
    pool: Option<&wrq_core::Pool>,
    waiting: &[wrq_core::JobId],
    jobs: &BTreeMap<&str, &crate::Job>,
    name: &str,
    ledger: &Ledger,
    now: UnixMillis,
) -> AllocationSnapshot {
    let mut result = AllocationSnapshot {
        ts_ms: now.as_millis(),
        host_name: name.into(),
        host: AllocationFigures {
            pool_loads: pool_loads(ledger, now),
            ..Default::default()
        },
        pool: ledger
            .config()
            .tests_pool()
            .map(|_| AllocationFigures::default()),
        cpu_waiting: 0,
        memory_waiting: 0,
    };
    result.host.reclaims = ledger.reclaims();
    result.host.failed_reclaims = ledger.failed_reclaims();
    result.host.freezes = ledger.freezes();
    (result.host.brake_held_ms, result.host.brake_held_admissions) = ledger.brake_totals();
    if let Some(pool) = &mut result.pool {
        (pool.overbooked_ms, pool.overbooked_admissions) = ledger.overbooking_totals();
    }
    if let Some(pool) = &mut result.pool {
        pool.freezes = ledger.freezes();
    }
    for id in waiting {
        let reason = pool.map_or_else(
            || ledger.waiting_reason(id),
            |pool| pool.waiting_reason(name, id),
        );
        match reason.as_deref().and_then(crate::meter::bound) {
            Some(true) => result.memory_waiting += 1,
            Some(false) => result.cpu_waiting += 1,
            None => {}
        }
    }
    for (admission, frozen) in ledger
        .running()
        .iter()
        .map(|item| (item, false))
        .chain(ledger.frozen().map(|item| (item, true)))
    {
        let cpus = if frozen {
            0
        } else {
            admission
                .cpu_rounded_from
                .map_or_else(|| admission.cpu_count(), |n| n as usize)
        };
        let job = jobs.get(admission.id.to_string().as_str());
        let usage = job.and_then(|job| job.attempt.as_ref().map(|attempt| &attempt.usage));
        if let (false, Some(loads), Some(job), Some(share)) = (
            frozen,
            &mut result.host.pool_loads,
            job,
            &admission.tests_pool,
        ) {
            record_member(loads, job, share, ledger);
        }
        let add = |figures: &mut AllocationFigures| {
            figures.declared_cpus += cpus;
            figures.declared_memory_mib = figures
                .declared_memory_mib
                .saturating_add(admission.memory_mib);
            if let Some(usage) = usage {
                if !frozen {
                    figures.used_cpu_millis =
                        figures.used_cpu_millis.saturating_add(usage.cpu_millis);
                }
                figures.used_memory = figures.used_memory.saturating_add(usage.memory);
            }
        };
        add(&mut result.host);
        if admission.tests_pool.is_some() {
            if let Some(pool) = &mut result.pool {
                add(pool);
            }
        }
    }
    let general = ledger.config().home(Side::General).len();
    let size = ledger
        .config()
        .tests_pool()
        .map_or(general, |pool| pool.cpus.len());
    if size > 0 {
        #[expect(clippy::cast_precision_loss, reason = "CPU counts are small")]
        let ratio = |declared: usize| declared as f64 / size as f64;
        result.host.ratio = Some(ratio(result.host.declared_cpus));
        if let Some(pool) = &mut result.pool {
            pool.ratio = Some(ratio(pool.declared_cpus));
        }
    }
    result
}

fn capture_inputs<'a>(
    pool: Option<&wrq_core::Pool>,
    ledger: &Ledger,
    jobs: impl Iterator<Item = &'a crate::Job>,
    local_host: &str,
    now: UnixMillis,
) -> Vec<AllocationSnapshot> {
    let jobs = jobs.map(|job| (job.id.as_str(), job)).collect();
    let waiting = pool.map_or_else(|| ledger.waiting_ids(), wrq_core::Pool::waiting_ids);
    pool.map_or_else(
        || vec![host(None, &waiting, &jobs, local_host, ledger, now)],
        |pool| {
            pool.hosts
                .values()
                .map(|item| host(Some(pool), &waiting, &jobs, &item.name, &item.ledger, now))
                .collect()
        },
    )
}

pub(crate) fn capture_snapshot(
    snapshot: &crate::jobs::ListSnapshot,
    local_host: &str,
    now: u64,
) -> Vec<AllocationSnapshot> {
    capture_inputs(
        snapshot.pool.as_ref(),
        &snapshot.ledger,
        snapshot.client_jobs.iter().map(AsRef::as_ref),
        local_host,
        UnixMillis::from_millis(now),
    )
}

#[cfg(test)]
pub(crate) fn capture(state: &State, local_host: &str, now: u64) -> Vec<AllocationSnapshot> {
    capture_inputs(
        state.pool.as_ref(),
        &state.ledger,
        state.jobs.values(),
        local_host,
        UnixMillis::from_millis(now),
    )
}

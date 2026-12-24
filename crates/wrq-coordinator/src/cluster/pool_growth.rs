//! Journal host-local growth before asking the owning runner to move a borrower.
use crate::{
    pool_service::Tasks,
    runner_transport::{PlacementMove, RunnerReply, RunnerRequest, Runners, MOVE_CPUSET},
    Coordinator, Store,
};
use anyhow::{Context, Result};
use wrq_core::JobId;

pub(crate) fn refresh<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    now: u64,
) -> Result<()> {
    let pool = coordinator.state.pool.as_mut().context("missing pool")?;
    // Growth generations only increase. Do not shrink a surviving borrower's cpuset
    // or dispatch a pending growth onto IDs now held after losing another attempt.
    let held: std::collections::BTreeSet<_> = coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.host_lost_cpu_hold)
        .filter_map(|job| job.host.clone())
        .collect();
    let can_grow = |host: &wrq_core::PoolHost| host.available && !held.contains(&host.name);
    let mut widened = false;
    for host in pool.hosts.values_mut().filter(|host| can_grow(host)) {
        widened |= crate::lend_reclaim::widen(&mut host.ledger, &mut coordinator.state.jobs);
    }
    if widened {
        coordinator.save_when_due(true, now)?;
    }
    let pool = coordinator.state.pool.as_ref().context("missing pool")?;
    for host in pool.hosts.values().filter(|host| can_grow(host)) {
        let Some((remote, coverage)) = remotes
            .get(&host.name)
            .zip(coordinator.coverage.get(&host.name))
        else {
            continue;
        };
        for borrower in host.ledger.running() {
            let id = borrower.id.to_string();
            let Some(job) = coordinator.state.jobs.get(&id) else {
                continue;
            };
            let Some(share) = borrower.tests_pool.as_ref().filter(|s| s.lent) else {
                continue;
            };
            let stale = job
                .pool_placement_stale
                .load(std::sync::atomic::Ordering::SeqCst);
            if job.host.as_deref() != Some(&host.name)
                || job.attempt.is_none()
                || host.ledger.starts_on_lent_cpus(&borrower.id)
                || tasks.contains_key(&id)
                || !(job.lent_growth_pending.is_some() || job.lent_launch_cpus.is_some() || stale)
            {
                continue;
            }
            // Reclaim uses the final generation, so a delayed growth cannot undo it.
            let generation = share.ids.len() as u64;
            let key = format!("^{generation}:{}", job.id);
            tasks.entry(key).or_insert_with(|| {
                let mut request = RunnerRequest::new(MOVE_CPUSET, &job.attempt_id());
                request.expected_host = Some(host.name.clone());
                request.placement_move = Some(PlacementMove {
                    instance: coverage.instance.clone(),
                    generation,
                    cpus: share.ids.clone(),
                    lent: true,
                });
                let remote = remote.clone();
                wrq_runner::spawn_named("pool-grow", move || remote.call(&request))
            });
        }
    }
    Ok(())
}

pub(crate) fn settle<S: Store>(
    coordinator: &mut Coordinator<S>,
    key: &str,
    result: Result<RunnerReply>,
    now: u64,
) {
    let Some((generation, id)) = key.split_once(':') else {
        return;
    };
    let Ok(reply) = result else { return };
    let Some(job) = coordinator
        .state
        .jobs
        .get_mut(id)
        .filter(|job| job.host == reply.host)
    else {
        return;
    };
    let Some(ledger) = coordinator
        .state
        .pool
        .as_mut()
        .and_then(|pool| pool.hosts.get_mut(job.host.as_deref()?))
        .map(|host| &mut host.ledger)
    else {
        return;
    };
    let id = JobId::new(id);
    let Some(share) = ledger
        .running()
        .iter()
        .find(|a| a.id == id)
        .and_then(|a| a.tests_pool.as_ref())
        .filter(|s| s.lent && generation.parse::<usize>() == Ok(s.ids.len()))
    else {
        return;
    };
    job.lent_move = Some(crate::model::LentMove {
        at_ms: now,
        cpu_ids: share.ids.clone(),
    });
    job.lent_growth_pending = None;
    if job.lent_launch_cpus.take().is_some() {
        ledger.confirm_pool_start(&id, now);
    }
    job.pool_placement_stale = Default::default();
    coordinator.unsaved = true;
}

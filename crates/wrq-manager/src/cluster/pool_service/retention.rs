//! Refreshes retained runner attempts and checkpoint references.
//! Sends bounded retention snapshots to each host's owning runner.

use super::{
    cleanup_held, observing, remote_for, Context, JoinHandle, Manager, Phase, Result, RunnerReply,
    Runners, Store, Tasks,
};

// Bound full-record reads both at dispatch and when completed replies settle on the loop.
const RETENTION_BATCH: usize = 32;

pub(super) fn refresh_retention<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
) {
    let outstanding = tasks.keys().filter(|id| id.starts_with('~')).count();
    let mut slots = RETENTION_BATCH.saturating_sub(outstanding);
    if slots == 0 {
        return;
    }
    // The jobs map gives candidates in id order. Resume after the last tried id, including
    // failures, so retained logs and unreadable rows cannot starve later ids.
    let mut ids = retention_targets(coordinator);
    if let Some(after) = &coordinator.retention_after {
        let split = ids.partition_point(|id| id <= after);
        ids.rotate_left(split);
    }
    for id in ids {
        let key = format!("~{id}");
        if let std::collections::btree_map::Entry::Vacant(entry) = tasks.entry(key) {
            slots -= 1;
            match retention_task(coordinator, remotes, &id) {
                Ok(task) => {
                    entry.insert(task);
                }
                Err(error) => {
                    eprintln!("wrq: cannot dispatch retention refresh for {id}: {error:#}")
                }
            }
            coordinator.retention_after = Some(id);
            if slots == 0 {
                break;
            }
        }
    }
}

fn retention_task<S: Store>(
    coordinator: &Manager<S>,
    remotes: &Runners,
    id: &str,
) -> Result<JoinHandle<Result<RunnerReply>>> {
    let job = coordinator
        .job_by_id(id)?
        .context("missing retention job")?;
    let remote = remote_for(remotes, &job)?.clone();
    let request = observing(coordinator, "runner-recover", &job)?;
    Ok(wrq_runner::spawn_named("runner-recover", move || {
        remote.call(&request)
    }))
}

pub(crate) fn retention_targets<S: Store>(coordinator: &Manager<S>) -> Vec<String> {
    coordinator
        .state
        .jobs
        .values()
        .filter(|job| {
            matches!(job.phase, Phase::Ended | Phase::Paused)
                && !(job.placement_lease.is_some() && job.contact == wrq_core::JobContact::HostLost)
                && job.attempt.is_some()
                && !job.host_lost_cpu_hold
        })
        .filter(|job| {
            coordinator.state.retains_lost_load_hold(job)
                || wrq_runner::attempt_version_readonly(
                    &coordinator.root.join("attempts"),
                    &job.attempt_id(),
                )
                .is_some()
        })
        .map(|job| job.id.clone())
        .collect()
}

pub(crate) fn runner_live_attempts<S: Store>(
    coordinator: &Manager<S>,
    host: &str,
) -> std::collections::BTreeSet<String> {
    coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.host.as_deref() == Some(host))
        .filter(|job| {
            cleanup_held(coordinator, job)
                || !matches!(job.phase, Phase::Ended | Phase::Paused | Phase::Queued)
        })
        .map(crate::Job::attempt_id)
        .chain(coordinator.state.pool.iter().flat_map(|pool| {
            pool.retired_placements
                .iter()
                .filter(move |(_, retired)| retired.host == host)
                .map(|(attempt, _)| attempt.clone())
        }))
        .collect()
}

pub(crate) fn runner_checkpoint_refs<S: Store>(
    coordinator: &Manager<S>,
    host: &str,
) -> std::collections::BTreeSet<String> {
    coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.host.as_deref() == Some(host))
        .flat_map(|job| {
            let mut references = std::collections::BTreeSet::new();
            if cleanup_held(coordinator, job) || !matches!(job.phase, Phase::Ended | Phase::Paused)
            {
                references.insert(job.attempt_id());
            }
            if let Some(checkpoint) = job.kept_checkpoint() {
                references.insert(checkpoint.attempt.clone());
            }
            references
        })
        .collect()
}

pub(crate) fn retired_attempts<S: Store>(
    coordinator: &Manager<S>,
    host: &str,
) -> std::collections::BTreeSet<String> {
    coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.host.as_deref() == Some(host))
        .flat_map(|job| {
            (0..=job.attempt_number).filter_map(|number| {
                let id = job.attempt_id_at(number);
                let active = number == job.attempt_number
                    && (cleanup_held(coordinator, job)
                        || !matches!(job.phase, Phase::Ended | Phase::Paused));
                let kept = job
                    .kept_checkpoint()
                    .is_some_and(|checkpoint| checkpoint.attempt == id);
                if active || kept {
                    None
                } else {
                    Some(id)
                }
            })
        })
        .collect()
}

//! Refreshes retained runner attempts and checkpoint references.
//! Sends bounded retention snapshots to each host's owning runner.

use super::{
    cleanup_held, observing, remote_for, Arc, Context, Duration, Instant, Manager, Phase, Result,
    RunnerRequest, Runners, Store, Task, Tasks,
};
use std::collections::BTreeSet;

// Bound full-record reads both at dispatch and when completed replies settle on the loop.
const RETENTION_BATCH: usize = 32;

fn same_versions<S: Store>(coordinator: &Manager<S>, host: &str, last: &RunnerRequest) -> bool {
    coordinator.cached_attempts.get(host).map_or_else(
        || last.cached_attempts.is_empty(),
        |versions| versions == &last.cached_attempts,
    )
}

/// Outside idle inventory, frozen reservations and retired placements can change
/// protections independently of jobs. Late recovery replies can change the cache
/// even after a job leaves the ledger, so compare both sides before skipping pruning.
pub(super) fn prepare<S: Store>(coordinator: &mut Manager<S>, remotes: &Runners, idle: bool) {
    coordinator
        .last_retention
        .retain(|name, _| remotes.contains_key(name));
    if idle
        && coordinator
            .retention_scan
            .is_some_and(|(jobs, _)| jobs == coordinator.state.jobs.version())
        && coordinator
            .cached_attempts
            .keys()
            .all(|host| remotes.contains_key(host))
        && remotes.keys().all(|host| {
            coordinator
                .last_retention
                .get(host)
                .is_some_and(|(_, last)| {
                    last.live_attempts.is_empty()
                        && last.coverage.as_ref() == coordinator.coverage.get(host)
                        && same_versions(coordinator, host, last)
                })
        })
    {
        return;
    }
    coordinator.retention_scan = None;
    prune_cached_attempts(coordinator);
}

/// Keep checking for runner-side expiry and late log changes even when idle.
pub(super) fn snapshot_due<S: Store>(
    coordinator: &mut Manager<S>,
    host: &str,
    now: Instant,
) -> Option<Arc<RunnerRequest>> {
    let coverage = coordinator.coverage.get(host);
    let instance = coordinator
        .model_runners
        .get(host)
        .and_then(|(id, _)| id.as_ref());
    let current = |sent| {
        coverage.is_some_and(|seen| Some(&seen.instance) == instance)
            && now.saturating_duration_since(sent) < Duration::from_mins(1)
    };
    if let (Some(_), Some((sent, last))) = (
        coordinator.retention_scan,
        coordinator.last_retention.get_mut(host),
    ) {
        if current(*sent) {
            return None;
        }
        *sent = now;
        return Some(Arc::clone(last));
    }
    let mut request = RunnerRequest::new("runner-retain", "");
    request.checkpoint_refs = runner_checkpoint_refs(coordinator, host);
    request.retired_attempts = retired_attempts(coordinator, host);
    request.live_attempts = runner_live_attempts(coordinator, host);
    if request.live_attempts.is_empty()
        && coordinator
            .last_retention
            .get(host)
            .is_some_and(|(sent, last)| {
                current(*sent)
                    && last.coverage.as_ref() == coverage
                    && last.live_attempts.is_empty()
                    && last.checkpoint_refs == request.checkpoint_refs
                    && last.retired_attempts == request.retired_attempts
                    && same_versions(coordinator, host, last)
            })
    {
        return None;
    }
    if let Some(versions) = coordinator.cached_attempts.get(host) {
        request.cached_attempts.clone_from(versions);
    }
    request.coverage = coverage.cloned();
    let request = Arc::new(request);
    coordinator
        .last_retention
        .insert(host.to_owned(), (now, Arc::clone(&request)));
    Some(request)
}

/// Only probe attempts still in the working ledger, not the entire durable history.
fn prune_cached_attempts<S: Store>(coordinator: &mut Manager<S>) {
    if coordinator.cached_attempts.is_empty() {
        return;
    }
    let retained: std::collections::BTreeMap<_, _> = coordinator
        .state
        .jobs
        .values()
        .filter(|job| matches!(job.phase, Phase::Ended | Phase::Paused))
        .filter_map(|job| Some((job.attempt_id(), job.host.as_ref()?)))
        .collect();
    coordinator.cached_attempts.retain(|host, versions| {
        versions.retain(|id, _| retained.get(id) == Some(&host));
        !versions.is_empty()
    });
}

pub(super) fn refresh_retention<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    complete: bool,
    disconnected: &BTreeSet<&str>,
) {
    if disconnected.len() == remotes.len() || matches!(coordinator.retention_scan, Some((_, true)))
    {
        return;
    }
    let outstanding = tasks.keys().filter(|id| id.starts_with('~')).count();
    let mut slots = RETENTION_BATCH.saturating_sub(outstanding);
    if slots == 0 {
        return;
    }
    // The jobs map gives candidates in id order. Resume after the last tried id, including
    // failures, so retained logs and unreadable rows cannot starve later ids.
    let (mut ids, all_known) = scan_targets(coordinator, disconnected);
    if complete {
        coordinator.retention_scan = Some((coordinator.state.jobs.version(), all_known));
    }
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

fn retention_task<S: Store>(coordinator: &Manager<S>, remotes: &Runners, id: &str) -> Result<Task> {
    let job = coordinator
        .job_by_id(id)?
        .context("missing retention job")?;
    let remote = remote_for(remotes, &job)?.clone();
    let mut request = observing(coordinator, "runner-recover", &job)?;
    // A held reservation still needs the ordinary recovery path and its ownership proof.
    request.retention_refresh =
        retention_candidate(&job) && !coordinator.state.retains_lost_load_hold(&job);
    Ok(Task::periodic(
        coordinator.background_wake.clone(),
        move || remote.call(&request),
    ))
}

pub(super) fn retention_candidate(job: &crate::Job) -> bool {
    matches!(job.phase, Phase::Ended | Phase::Paused)
        && !(job.placement_lease.is_some() && job.contact == wrq_core::JobContact::HostLost)
        && job.attempt.is_some()
        && !job.host_lost_cpu_hold
}

#[cfg(test)]
pub(crate) fn retention_targets<S: Store>(coordinator: &Manager<S>) -> Vec<String> {
    scan_targets(coordinator, &BTreeSet::new()).0
}

fn scan_targets<S: Store>(
    coordinator: &Manager<S>,
    disconnected: &BTreeSet<&str>,
) -> (Vec<String>, bool) {
    let mut all_known = true;
    let ids = coordinator
        .state
        .jobs
        .values()
        .filter(|job| retention_candidate(job))
        .filter(|job| {
            !job.host
                .as_deref()
                .is_some_and(|host| disconnected.contains(host))
        })
        .filter(|job| {
            if coordinator.state.retains_lost_load_hold(job) {
                all_known = false;
                return true;
            }
            let id = job.attempt_id();
            let known = job
                .host
                .as_ref()
                .and_then(|host| coordinator.cached_attempts.get(host))
                .is_some_and(|versions| versions.contains_key(&id));
            // A missing or unreadable local row can appear on the next pass.
            all_known &= known;
            !known
                && wrq_runner::attempt_version_readonly(&coordinator.root.join("attempts"), &id)
                    .is_some()
        })
        .map(|job| job.id.clone())
        .collect();
    (ids, all_known)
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

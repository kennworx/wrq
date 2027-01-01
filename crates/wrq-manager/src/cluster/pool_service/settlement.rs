//! Settles completed remote calls and resolves host-loss reservations.
//! Verifies runner ownership and cleanup proof before releasing held capacity.

use super::{
    is_departed_elastic_host, observe, observe_load, observe_retention,
    settle_retired_placement_at, Context, Error, Job, Manager, Phase, Result, RunnerFault,
    RunnerReply, Store,
};

use wrq_core::UnixMillis;

fn settle_image_release<S: Store>(
    coordinator: &mut Manager<S>,
    result: Result<RunnerReply>,
    now: UnixMillis,
) -> Result<()> {
    if let Some((id, proved)) = held_release(coordinator, &result, now) {
        // Older runners may close the epoch without reporting whether the start was accepted.
        if !proved {
            return Ok(());
        }
        crate::pool_contact::release_lost_cpu_hold(coordinator, &id);
        // Replay the runner proof after a crash until the ledger release is durable.
        coordinator.save_now(now.as_millis(), "host_loss_image_release")?;
    }
    coordinator.pool_fence.released(&coordinator.root, result)
}

fn held_release<S: Store>(
    coordinator: &Manager<S>,
    result: &Result<RunnerReply>,
    now: UnixMillis,
) -> Option<(String, bool)> {
    let (attempt, host) = coordinator.pool_fence.release_target()?;
    let job = coordinator.state.jobs.values().find(|job| {
        job.host_lost_cpu_hold
            && job.host.as_deref() == Some(host)
            && job.attempt_id() == attempt
            && !coordinator.start_proof_due(job, now.as_millis())
    })?;
    let proved = result.as_ref().is_ok_and(|reply| {
        reply.host.as_deref() == Some(host) && reply.error.is_none() && reply.not_accepted
    });
    Some((job.id.clone(), proved))
}

fn rejects_start_reply<S: Store>(
    coordinator: &Manager<S>,
    id: &str,
    reply: Option<&RunnerReply>,
) -> bool {
    let Some(job) = coordinator.state.jobs.get(id) else {
        return false;
    };
    let attempt = reply.and_then(|reply| reply.attempt.as_ref());
    if job.placement_successor
        && (job.host.is_none() || attempt.is_some_and(|attempt| attempt.id != job.attempt_id()))
    {
        return true;
    }
    let Some((reply, attempt)) = reply.zip(attempt) else {
        return false;
    };
    coordinator.rejects_start_observation(id, attempt)
        && crate::pool_placement_lease::preparation_status(job, reply).is_none()
}

/// Count a finished runner call as contact, after settling any hold on an ended host-lost job.
#[cfg(test)]
pub(crate) fn settle_task<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    result: Result<RunnerReply>,
    now: u64,
) -> Result<()> {
    settle_task_at(coordinator, id, result, UnixMillis::from_millis(now))
}

pub(super) fn settle_task_at<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    result: Result<RunnerReply>,
    now: UnixMillis,
) -> Result<()> {
    if let Some(key) = id.strip_prefix('^') {
        crate::pool_growth::settle(coordinator, key, result, now.as_millis());
        return Ok(());
    }
    if let Some(attempt) = id.strip_prefix("!lost:") {
        return settle_retired_placement_at(coordinator, attempt, result, now);
    }
    if rejects_start_reply(coordinator, id, result.as_ref().ok()) {
        // Do not let an old reply record execution or a fault on the successor.
        return Ok(());
    }
    if id == crate::pool_image_fence::RELEASE_TASK {
        return settle_image_release(coordinator, result, now);
    }
    if let Some(name) = id.strip_prefix("%load:") {
        // A telemetry failure does not change host contact or discard a still-fresh reading.
        if let Ok(reply) = result {
            if let Some(host) = coordinator
                .state
                .pool
                .as_mut()
                .and_then(|pool| pool.hosts.get_mut(name))
            {
                observe_load(&mut host.ledger, name, reply, now, &mut coordinator.unsaved);
            } else if !is_departed_elastic_host(coordinator, name) {
                anyhow::bail!("unknown runner host");
            }
        }
        return Ok(());
    }
    // No runner call was attempted. This is neither a missing host nor an ambiguous start.
    match result {
        Err(error) if error.is::<crate::forge::bootstrap::NotSent>() => {
            coordinator.receive_observation(id, Err(error), true)
        }
        reply => settle_runner_reply(coordinator, id, reply, now),
    }
}

fn settle_runner_reply<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    result: Result<RunnerReply>,
    now: UnixMillis,
) -> Result<()> {
    let ended_host_lost = coordinator.ended_host_lost(id);
    let dispatch_refused = result
        .as_ref()
        .is_ok_and(|reply| reply.model_dispatch_refused);
    let retention_job = id.strip_prefix('~').filter(|_| !dispatch_refused);
    if let Some(job_id) = retention_job {
        // Recovery can clear a shared load hold before this answer enables placement.
        settle_lost_load_hold(coordinator, job_id, &result, true);
    }
    let mut cleanup_host = None;
    if let Some((host, answered)) = crate::pool_contact::answer_of(coordinator, id, &result) {
        if id.starts_with('@') {
            let superseded = answered
                && result.as_ref().is_ok_and(|reply| {
                    coordinator
                        .model_info_contact
                        .remove(&host)
                        .is_some_and(|seen| {
                            seen.iter().any(|id| reply.instance.as_ref() != Some(id))
                        })
                });
            if let Some(info) = coordinator.inventory.get_mut(&host) {
                if answered
                    && !superseded
                    && result
                        .as_ref()
                        .is_ok_and(|reply| reply.volumes_error.is_none())
                {
                    info.deferred = false;
                } else {
                    // Retry at the ordinary interval; do not spin on a waiting job.
                    info.reusable = false;
                }
            }
            if superseded {
                return Ok(());
            }
        }
        if answered {
            let instance = match &result {
                Ok(reply) => reply.instance.as_ref(),
                Err(error) => error
                    .downcast_ref::<RunnerFault>()
                    .and_then(|fault| fault.instance.as_ref()),
            };
            if let Some(instance) = instance.filter(|_| !id.starts_with('@')) {
                if coordinator
                    .start_fence_runners
                    .get(&host)
                    .is_some_and(|cached| cached != instance)
                {
                    coordinator.start_fence_runners.remove(&host);
                }
                coordinator
                    .model_info_contact
                    .entry(host.clone())
                    .or_default()
                    .insert(instance.clone());
                if coordinator
                    .lease_runners
                    .get(&host)
                    .is_some_and(|(cached, _)| cached != instance)
                {
                    coordinator.lease_runners.remove(&host);
                }
                if coordinator
                    .model_runners
                    .get(&host)
                    .is_some_and(|(cached, _)| cached.as_ref() != Some(instance))
                {
                    coordinator.model_runners.remove(&host);
                }
            }
            if ended_host_lost {
                cleanup_host = Some(host);
            } else {
                coordinator.host_answered_at(&host, now);
            }
        } else {
            coordinator.retention_policies.remove(&host);
        }
    }
    if coordinator
        .state
        .jobs
        .get(id)
        .is_some_and(|job| coordinator.start_proof_due(job, now.as_millis()))
    {
        return Ok(());
    }
    if ended_host_lost {
        settle_ended_host_lost(coordinator, id, result, dispatch_refused);
        // Use the ledger after cleanup to decide whether this answer enables placement.
        if let Some(host) = cleanup_host {
            coordinator.host_answered_at(&host, now);
        }
        return Ok(());
    }
    if result
        .as_ref()
        .is_ok_and(|reply| reply.prepared_start_refused)
    {
        return retry_prepared_start(coordinator, id, now);
    }
    if dispatch_refused {
        return coordinator.receive_observation(
            id,
            Err(anyhow::anyhow!(
                "runner refused model start before acceptance"
            )),
            true,
        );
    }
    if let Some(job_id) = retention_job {
        observe_retention(coordinator, job_id, result);
        Ok(())
    } else if let Some((reply, attempt)) = result
        .as_ref()
        .ok()
        .and_then(|reply| Some((reply, reply.placement_cleaning_up.as_deref()?)))
    {
        if coordinator.state.jobs.get(id).is_some_and(|job| {
            crate::pool_placement_lease::cleanup_visible(job, reply, attempt, now.as_millis())
        }) {
            coordinator
                .state
                .jobs
                .get_mut(id)
                .expect("tracked job")
                .cleaning_up = true;
        }
        Ok(())
    } else {
        observe(coordinator, id, result, now)
    }
}

fn retry_prepared_start<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    now: UnixMillis,
) -> Result<()> {
    use crate::image_admission::MAX_PREPARED_START_RETRIES;

    let job = coordinator
        .state
        .jobs
        .get_mut(id)
        .context("missing start job")?;
    let stopping = job.phase == Phase::Stopping;
    let retries = job.prepared_start_retries.unwrap_or_default();
    if !stopping && retries >= MAX_PREPARED_START_RETRIES {
        let reason = format!("prepared image claim is stale after {retries} re-preparations");
        eprintln!("wrq: job {id}: {reason}");
        return coordinator.receive_observation(id, Err(anyhow::anyhow!(reason)), true);
    }
    let pool = coordinator.state.pool.as_mut().context("missing pool")?;
    let key = wrq_core::JobId::new(id);
    anyhow::ensure!(
        pool.retry_refused_start(&key),
        "missing pending pool start for {id}"
    );
    job.phase = Phase::Queued;
    job.sync_queued_host(Some(pool), &key);
    job.admitted = None;
    job.admitted_ms = None;
    job.cpu_ids.clear();
    job.direct_lent_launch_cpus = None;
    job.fault = None;
    job.stopping_ms = None;
    if stopping {
        job.progress = None;
        coordinator.cancel(id, now.as_millis())?;
    } else {
        let retry = retries + 1;
        job.prepared_start_retries = Some(retry);
        let reason = crate::image_admission::STALE_CLAIM_WAIT;
        eprintln!("wrq: job {id}: {reason} ({retry}/{MAX_PREPARED_START_RETRIES})");
        job.progress = Some(crate::Progress {
            waiting_for: Some(reason.into()),
            ..Default::default()
        });
    }
    // Commit the restored queue entry and released grant together, including during drain.
    coordinator.save_now(now.as_millis(), "retry_prepared_start")
}

/// Cleanup can release a ledger hold but cannot change the terminal outcome.
fn settle_ended_host_lost<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    result: Result<RunnerReply>,
    dispatch_refused: bool,
) {
    let Some(job) = coordinator.state.jobs.get(id) else {
        return;
    };
    let held = job.host_lost_cpu_hold;
    if dispatch_refused {
        if held {
            crate::pool_contact::release_lost_cpu_hold(coordinator, id);
        }
        return;
    }
    let placement_owner = job
        .placement_lease
        .as_ref()
        .map(|lease| &lease.grant.instance)
        .or_else(|| {
            job.placement_preparation
                .as_ref()
                .map(|pending| &pending.instance)
        });
    if let Some(instance) = placement_owner {
        if result.is_ok_and(|reply| {
            reply.placement_cleaned
                && reply.host == job.host
                && reply.instance.as_ref() == Some(instance)
        }) {
            if held {
                crate::pool_contact::release_lost_cpu_hold(coordinator, id);
            } else if coordinator.state.retains_lost_load_hold(job)
                && load_hold_runner(coordinator, job).is_none_or(|owner| owner == instance)
            {
                coordinator.state.finish(&wrq_core::JobId::new(id));
                coordinator.urgent_unsaved = true;
            }
        }
        return;
    }
    settle_lost_load_hold(coordinator, id, &result, false);
    if let Ok(reply) = result {
        crate::pool_contact::settle_lost_cpu_hold(coordinator, id, reply);
    } else if held {
        let absence = coordinator.state.jobs.get(id).map(|job| {
            let require_refusal = wrq_core::host_lost_requires_start_refusal(job.attempt.is_some());
            let proved = result.as_ref().is_err_and(|error| {
                proves_absence(
                    job,
                    error,
                    job.model_dispatch_instance.as_deref(),
                    require_refusal,
                )
            });
            let escalate_cancel = !proved
                && job.attempt.is_some()
                && result.as_ref().is_err_and(|error| {
                    error.downcast_ref::<RunnerFault>().is_some_and(|fault| {
                        !fault.safe_to_release
                            && job.host.is_some()
                            && fault.host == job.host
                            && job
                                .model_dispatch_instance
                                .as_deref()
                                .is_none_or(|instance| fault.instance.as_deref() == Some(instance))
                    })
                });
            (proved, escalate_cancel)
        });
        if let Some((true, _)) = absence {
            crate::pool_contact::release_lost_cpu_hold(coordinator, id);
        } else if let Some((_, true)) = absence {
            if let Some(job) = coordinator.state.jobs.get_mut(id) {
                job.cleaning_up = true;
            }
        }
    }
}

fn settle_lost_load_hold<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    result: &Result<RunnerReply>,
    recovery: bool,
) {
    let Some(job) = coordinator.state.jobs.get(id) else {
        return;
    };
    let owner = load_hold_runner(coordinator, job);
    let settled = match result {
        Ok(reply) => {
            reply.named_host() == job.host.as_deref()
                && owner.is_none_or(|instance| reply.instance.as_deref() == Some(instance))
                && reply.attempt.as_ref().is_some_and(|attempt| {
                    attempt.phase == Phase::Ended
                        && attempt.cleaned
                        && Some(attempt.host.as_str()) == job.host.as_deref()
                        && attempt.id == job.attempt_id()
                })
        }
        // Only the fresh runner-recover request is bound to the exact lost attempt.
        // An older in-flight control or poll may also return a fault with no snapshot.
        Err(error) => recovery && owner.is_some() && proves_absence(job, error, owner, false),
    };
    if settled && coordinator.state.retains_lost_load_hold(job) {
        coordinator.state.finish(&wrq_core::JobId::new(id));
        coordinator.unsaved = true;
    }
}

pub(super) fn cleanup_held<S: Store>(coordinator: &Manager<S>, job: &Job) -> bool {
    job.host_lost_cpu_hold
        || ((job.placement_lease.is_some() || job.placement_preparation.is_some())
            && coordinator.state.retains_lost_load_hold(job))
}

pub(super) fn load_hold_runner<'a, S: Store>(
    coordinator: &'a Manager<S>,
    job: &crate::Job,
) -> Option<&'a str> {
    coordinator
        .state
        .pool
        .as_ref()?
        .hosts
        .get(job.host.as_deref()?)?
        .ledger
        .load_freeze_runner(&wrq_core::JobId::new(&job.id))
}

pub(super) fn proves_absence(
    job: &Job,
    error: &Error,
    owner: Option<&str>,
    require_refusal: bool,
) -> bool {
    error.downcast_ref::<RunnerFault>().is_some_and(|fault| {
        fault.safe_to_release
            && (!require_refusal || fault.start_refused)
            && job.host.is_some()
            && fault.host == job.host
            && owner.is_none_or(|instance| fault.instance.as_deref() == Some(instance))
    })
}

//! Fetches remote attempt observations and updates cached history.
//! Merges runner load, telemetry, retention and attempt facts into manager state.

use super::{
    ensure_observed_host_present, load_hold_runner, proves_absence, update_runner_capabilities,
    Context, Duration, Manager, Path, Phase, Result, RunnerReply, Store, UnixMillis,
};

pub(super) fn observe_load(
    ledger: &mut wrq_core::Ledger,
    name: &str,
    reply: RunnerReply,
    now: UnixMillis,
    unsaved: &mut bool,
) {
    // Both an RPC and a stream acknowledgement precede the runner measuring age.
    // Subtracting it from send time bounds the window end without comparing clocks.
    let end = reply
        .cpu_load_requested
        .zip(reply.cpu_load_age)
        .and_then(|(started, age)| started.checked_sub(age))
        .filter(|_| reply.host.as_deref() == Some(name));
    // Keep the millisecond resolution for both freshness and backdating.
    let lag = end.map_or(Duration::ZERO, |end| {
        Duration::from_millis(u64::try_from(end.elapsed().as_millis()).unwrap_or(u64::MAX))
    });
    let loads = if reply.host.as_deref() == Some(name)
        && (reply.cpu_load_age.is_none() || end.is_some())
        && lag <= Duration::from_secs(5)
    {
        reply.cpu_loads
    } else {
        wrq_core::CpuLoads::new()
    };
    ledger.note_load_sample_end(end);
    let before = ledger.brake_totals();
    let sampled = now.saturating_sub(lag);
    ledger.observe_cpu_loads_at(loads, sampled.as_millis(), now.as_millis());
    *unsaved |= ledger.brake_totals() != before;
}

pub(super) fn observe<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    result: Result<RunnerReply>,
    now: UnixMillis,
) -> Result<()> {
    if let Some(name) = id.strip_prefix('$') {
        match result {
            Ok(reply) => {
                if let Some(versions) = coordinator.cached_attempts.get_mut(name) {
                    for attempt in reply.changed_attempts {
                        versions.remove(&attempt);
                    }
                }
                match reply.coverage {
                    Some(coverage) => coordinator.coverage.insert(name.into(), coverage),
                    None => coordinator.coverage.remove(name),
                }
            }
            Err(error) => {
                coordinator.last_retention.remove(name);
                eprintln!("wrq: runner {name} retention update: {error}");
                None
            }
        };
        return Ok(());
    }
    if let Some(name) = id.strip_prefix('@') {
        coordinator.retention_policies.remove(name);
        coordinator.model_runners.remove(name);
        coordinator.lease_runners.remove(name);
        if !ensure_observed_host_present(coordinator, name)? {
            return Ok(());
        }
        update_runner_capabilities(coordinator, name, &result);
        let host = coordinator
            .state
            .pool
            .as_mut()
            .and_then(|pool| pool.hosts.get_mut(name))
            .context("unknown runner host")?;
        host.ledger.cpu_pressure = result
            .as_ref()
            .ok()
            .filter(|reply| reply.host.as_deref() == Some(name))
            .and_then(|reply| reply.cpu_pressure);
        host.ledger.state_volume = result
            .as_ref()
            .ok()
            .filter(|reply| reply.host.as_deref() == Some(name))
            .and_then(|reply| reply.state_volume.clone());
        if let Err(error) = &result {
            host.ledger.observe_disk_writes(None, now.as_millis());
            eprintln!("wrq: runner {name}: {error}");
        }
        if let Ok(reply) = &result {
            if reply.host.as_deref() != Some(name) {
                host.ledger.observe_disk_writes(None, now.as_millis());
                eprintln!("wrq: runner {name} reports host {:?}", reply.host);
            }
        }
        if let Ok(reply) = result {
            if let Some(error) = &reply.volumes_error {
                eprintln!("wrq: runner {name}: {error}");
            } else {
                let volumes_changed = host.volumes != reply.volumes;
                coordinator.unsaved |= volumes_changed;
                coordinator.urgent_unsaved |= volumes_changed;
                host.volumes = reply.volumes;
            }
            host.ledger.observe_disk(reply.disk);
            if reply.host.as_deref() == Some(name) {
                host.ledger.image_report = reply.image_report;
                host.ledger
                    .observe_disk_writes(reply.disk_writes, now.as_millis());
                let topology_changed = host.ledger.topology() != reply.topology.as_ref();
                coordinator.unsaved |= topology_changed;
                coordinator.urgent_unsaved |= topology_changed;
                host.ledger.observe_topology(reply.topology);
                if let (Some(version), Some(pool)) =
                    (reply.runner_version, &mut coordinator.state.pool)
                {
                    if pool.runner_versions.get(name) != Some(&version) {
                        pool.runner_versions.insert(name.to_owned(), version);
                        coordinator.unsaved = true;
                        coordinator.urgent_unsaved = true;
                    }
                }
            }
        }
        return Ok(());
    }
    let job = coordinator
        .state
        .jobs
        .get(id)
        .context("observed unknown job")?;
    let preparation = job.placement_preparation.as_ref();
    if let Some(ready) = result
        .as_ref()
        .ok()
        .and_then(|reply| crate::pool_placement_lease::preparation_status(job, reply))
    {
        coordinator
            .state
            .jobs
            .get_mut(id)
            .expect("observed job")
            .placement_preparation
            .as_mut()
            .expect("placement preparation")
            .ready = ready;
        return Ok(());
    }
    let fenced = job.checks_launch_settlement();
    let proof = fenced
        && result
            .as_ref()
            .is_ok_and(|reply| reply.lent_create_settled && reply.host == job.host);
    let owner = load_hold_runner(coordinator, job);
    let model_proof = result
        .as_ref()
        .is_ok_and(|reply| crate::pool_contact::model_non_start(job, reply));
    if model_proof {
        return coordinator.receive_observation(
            id,
            Err(anyhow::anyhow!("runner fenced model attempt before start")),
            true,
        );
    }
    let lease = job.placement_lease.as_ref();
    let awaits_start = job.host.as_deref().is_some_and(|host| {
        coordinator
            .state
            .pool
            .as_ref()
            .and_then(|pool| pool.hosts.get(host))
            .is_some_and(|entry| {
                entry
                    .ledger
                    .awaits_start_confirmation(&wrq_core::JobId::new(id))
            })
    });
    let start_unsettled = awaits_start || job.attempt.is_none();
    let launch_owner = job
        .start_confirmation_instance
        .as_deref()
        .filter(|_| awaits_start)
        .or(job.model_dispatch_instance.as_deref())
        .or_else(|| lease.map(|issued| issued.grant.instance.as_str()))
        .or_else(|| preparation.map(|pending| pending.instance.as_str()));
    let safe = result.as_ref().err().is_some_and(|error| {
        // A bound or unsettled start needs explicit refusal proof from its owning runner.
        proves_absence(
            job,
            error,
            launch_owner.or(owner),
            (fenced && start_unsettled) || launch_owner.is_some(),
        )
    });
    let missing_after_cleanup =
        lease.is_none() && proof && result.as_ref().is_ok_and(|reply| reply.attempt.is_none());
    let mut acknowledged = None;
    let result = result.and_then(|reply| {
        let deadline =
            crate::pool_placement_lease::observed_deadline(job, &reply, now.as_millis())?;
        anyhow::ensure!(
            preparation.is_none_or(|pending| reply.instance.as_ref() == Some(&pending.instance)),
            "placement preparation owner mismatch"
        );
        anyhow::ensure!(!fenced || proof, "runner did not settle fenced launch");
        anyhow::ensure!(
            reply.named_host() == job.host.as_deref(),
            "runner host does not match placement"
        );
        anyhow::ensure!(
            owner.is_none_or(|instance| reply.instance.as_deref() == Some(instance)),
            "runner instance does not own the load hold"
        );
        anyhow::ensure!(
            job.start_confirmation_instance
                .as_ref()
                .filter(|_| awaits_start)
                .is_none_or(|owner| reply.instance.as_ref() == Some(owner))
                && crate::pool_contact::model_owner_matches(job, &reply),
            "runner instance does not own the attempt"
        );
        let mut attempt = reply.attempt.context("runner reply missing attempt")?;
        anyhow::ensure!(
            crate::pool_placement_lease::may_report_execution(job, &attempt),
            "execution observation without a placement grant"
        );
        attempt.observed_instance = reply.instance;
        attempt.unfreeze_ack = reply.unfreeze_ack && reply.host == job.host;
        anyhow::ensure!(
            (!fenced && job.model_dispatch_instance.is_none() && lease.is_none())
                || attempt.phase != Phase::Queued,
            "runner start is not confirmed"
        );
        anyhow::ensure!(
            attempt.id == job.attempt_id(),
            "runner returned a different attempt"
        );
        let host = job.host.as_ref().context("observed job without host")?;
        anyhow::ensure!(
            &attempt.host == host,
            "runner host does not match placement"
        );
        cache(&coordinator.root, &attempt, reply.expired)?;
        acknowledged = deadline;
        Ok(attempt)
    });
    if let Some(deadline) = acknowledged {
        coordinator
            .state
            .jobs
            .get_mut(id)
            .expect("observed job")
            .placement_lease
            .as_mut()
            .expect("observed leased job")
            .acknowledged = deadline;
    }
    if let Some(ledger) = result.as_ref().ok().and_then(|attempt| {
        coordinator
            .state
            .pool
            .as_mut()?
            .hosts
            .get_mut(&attempt.host)
            .map(|host| &mut host.ledger)
    }) {
        coordinator.unsaved |=
            crate::start_confirmation::confirm_pooled(ledger, id, proof, now.as_millis());
    }
    coordinator.receive_observation(id, result, safe || missing_after_cleanup)
}

pub(crate) fn observe_retention<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    result: Result<RunnerReply>,
) {
    if let Err(error) = refresh_snapshot(coordinator, id, result) {
        eprintln!("wrq: runner retention refresh for {id}: {error}");
    }
}

fn refresh_snapshot<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    result: Result<RunnerReply>,
) -> Result<()> {
    let reply = result?;
    if let Some(attempt) = reply.missing_attempt {
        // Absence is only a hint for the next retain batch, never authority to
        // change a snapshot or release anything, even on a replacement runner.
        let Some(job) = coordinator.state.jobs.get(id) else {
            return Ok(());
        };
        let host = reply.host.context("missing history host")?;
        let instance = reply.instance.context("missing history runner instance")?;
        if super::retention::retention_candidate(job)
            && !coordinator.state.retains_lost_load_hold(job)
            && job.host.as_ref() == Some(&host)
            && job.attempt_id() == attempt
            && wrq_runner::try_attempt_version_readonly(
                &coordinator.root.join("attempts"),
                &attempt,
            )?
            .is_some()
        {
            coordinator.cached_attempts.entry(host).or_default().insert(
                attempt,
                crate::runner_transport::AttemptVersion {
                    instance,
                    stamp: None,
                },
            );
        }
        return Ok(());
    }
    let job = coordinator
        .job_by_id(id)?
        .context("unknown refreshed job")?;
    if let Some(issued) = &job.placement_lease {
        anyhow::ensure!(
            job.settled_lease_history() && reply.instance.as_ref() == Some(&issued.grant.instance),
            "not the settled placement's history"
        );
    }
    let attempt = reply.attempt.context("runner reply missing attempt")?;
    anyhow::ensure!(
        attempt.id == job.attempt_id(),
        "runner returned a different attempt"
    );
    let host = job.host.as_ref().context("refreshed job without host")?;
    anyhow::ensure!(
        &attempt.host == host,
        "runner host does not match placement"
    );
    cache(&coordinator.root, &attempt, reply.expired)?;
    if let Some(version) = reply.attempt_version.filter(|version| {
        version.stamp.is_some()
            && !reply.expired
            && attempt.cleaned
            && matches!(attempt.phase, Phase::Ended | Phase::Paused)
    }) {
        coordinator
            .cached_attempts
            .entry(attempt.host)
            .or_default()
            .insert(attempt.id, version);
    }
    Ok(())
}

pub(crate) fn cache(root: &Path, attempt: &wrq_runner::Attempt, expired: bool) -> Result<()> {
    let attempts = root.join("attempts");
    if expired {
        wrq_runner::expired::save(&attempts, attempt)?;
        wrq_runner::delete_attempt_from_db(&attempts, &attempt.id)?;
    } else {
        wrq_runner::save_attempt_to_db(&attempts, attempt)?;
        attempt.publish_log(&attempts.join(&attempt.id));
    }
    Ok(())
}

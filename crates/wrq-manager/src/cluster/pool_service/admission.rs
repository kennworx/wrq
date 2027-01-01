//! Selects and starts pool admissions and requests start-confirmation proofs.
//! Binds each start to its chosen host and settles remote calls before advancing work.

use super::{
    bind_expected_host, cleanup_held, fs, image_probe, inventory, join, observing, refresh_images,
    refresh_reservations_at, remote_for, settle_task_at, thread, BTreeMap, Context, Duration,
    Engine, Instant, Manager, Phase, Result, RunnerClient, RunnerFault, RunnerReply, RunnerRequest,
    Runners, Step, Store, Tasks, UnixMillis, STANDARD,
};

pub(crate) const SUCCESSOR_WAIT: &str = "waiting for a runner that supports fenced successors";

fn select_admissions(
    pool: &mut wrq_core::Pool,
    jobs: &crate::jobs::Jobs,
    checks: &crate::image_admission::Checks,
    probes: &mut BTreeMap<String, Option<String>>,
    fence: &crate::pool_image_fence::PoolFence,
    compatible: impl Fn(&crate::Job, &str) -> bool,
    reclaim: &mut crate::pool_reclaim::Confirmation<'_>,
    now: UnixMillis,
) -> (Vec<wrq_core::PoolAdmission>, bool) {
    let eligible = |id: &wrq_core::JobId, host: &str| {
        jobs.get(&id.to_string())
            .is_some_and(|job| fence.allows(job, host) && compatible(job, host))
    };
    let mut memory_hold_changed = false;
    let admissions = pool.admit_reclaiming_on(
        |pool| memory_hold_changed |= refresh_reservations_at(pool, jobs, checks, eligible, now),
        eligible,
        |id, host| {
            jobs.get(&id.to_string()).is_some_and(|job| {
                let ready = checks.admission_on(job, Some(host));
                if ready != Some(true) {
                    probes
                        .entry(id.to_string())
                        .or_insert_with(|| ready.is_none().then(|| host.to_owned()));
                }
                ready == Some(true)
            })
        },
        |host, ledger, plan| reclaim.confirm(jobs, host, ledger, plan),
    );
    (admissions, memory_hold_changed)
}

fn record_image_waits<S: Store>(
    coordinator: &mut Manager<S>,
    probes: &BTreeMap<String, Option<String>>,
) -> Result<bool> {
    let mut needs_save = false;
    let state = &mut coordinator.state;
    for (id, host) in probes {
        let key = wrq_core::JobId::new(id);
        let job = state.jobs.get(id).context("image probe without job")?;
        // A released host's log publication can outlast the probe. Persist a
        // replacement assignment even when the new probe must wait for that log.
        let job: &crate::Job = if job.host.is_none() {
            let job = state.jobs.get_mut(id).expect("image probe job");
            job.sync_queued_host(state.pool.as_ref(), &key);
            job.host.as_ref().context("missing image assignment")?;
            needs_save = true;
            job
        } else {
            needs_save |= host.is_some();
            job
        };
        state
            .service_waits
            .insert(key, crate::image_admission::admission_wait(job));
    }
    Ok(needs_save)
}

fn dispatch_image_probes<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    probes: BTreeMap<String, Option<String>>,
) -> Result<()> {
    for (id, host) in probes {
        let Some(host) = host else { continue };
        let job = coordinator
            .state
            .jobs
            .get(&id)
            .context("image probe without job")?;
        coordinator.image_checks.track_on(job, Some(&host), || {
            image_probe(
                remotes,
                Some(&host),
                job,
                None,
                crate::image_admission::cursors(&coordinator.root, job),
                coordinator
                    .pool_fence
                    .token(&job.attempt_id(), &host)
                    .map(str::to_owned),
            )
        });
    }
    Ok(())
}

fn settle_finished<S: Store>(
    coordinator: &mut Manager<S>,
    tasks: &mut Tasks,
    now: UnixMillis,
) -> Result<()> {
    let finished: Vec<_> = tasks
        .iter()
        .filter(|(_, task)| task.is_finished())
        .map(|(id, _)| id.clone())
        .collect();
    for id in finished {
        if let Some(task) = tasks.remove(&id) {
            settle_task_at(coordinator, &id, join(task), now)?;
        }
    }
    Ok(())
}

fn call_start(remote: &dyn RunnerClient, request: &RunnerRequest) -> Result<RunnerReply> {
    let result = remote.call(request);
    // An ordinary bound dispatch can use its own refusal under the runner's attempt lock.
    // A later absence report cannot stand in for that reply, nor can this replace lent proof.
    if request.verb == "runner-start"
        && request.start_confirmation_instance.is_some()
        && request
            .job
            .as_ref()
            .is_some_and(|job| !job.checks_launch_settlement())
    {
        return result.map_err(|mut error| {
            if let Some(fault) = error.downcast_mut::<RunnerFault>() {
                fault.start_refused |= fault.safe_to_release;
            }
            error
        });
    }
    result
}

fn release_settled<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    now: Instant,
) {
    if !coordinator.unsaved {
        coordinator
            .pool_fence
            .release(&coordinator.state.jobs, remotes, tasks, now);
    }
}

pub(crate) fn poll_request<S: Store>(
    coordinator: &Manager<S>,
    job: &crate::Job,
) -> Result<RunnerRequest> {
    use crate::runner_transport::{LOAD_FREEZE, LOAD_THAW};
    let host = job.host.as_deref().context("job has no placement")?;
    let ledger = &coordinator
        .state
        .pool
        .as_ref()
        .context("missing pool")?
        .hosts[host]
        .ledger;
    let load_freeze = ledger
        .load_frozen_pct(&wrq_core::JobId::new(&job.id))
        .is_some();
    if job.model_dispatch_instance.is_some() && job.attempt.is_none() {
        return observing(coordinator, "runner-recover", job);
    }
    let verb = match crate::overload_freeze::step(ledger, job) {
        Step::Cancel => "runner-cancel",
        Step::Freeze(true) if load_freeze => LOAD_FREEZE,
        Step::Freeze(false) if load_freeze => LOAD_THAW,
        Step::Freeze(true) => "runner-freeze",
        Step::Freeze(false) => "runner-unfreeze",
        Step::Pause => "runner-pause",
        Step::Poll => "runner-poll",
    };
    let mut request = observing(coordinator, verb, job)?;
    if matches!(verb, LOAD_FREEZE | LOAD_THAW) {
        request.expected_host.clone_from(&job.host);
        request.freeze_revision = Some(
            job.attempt
                .as_ref()
                .and_then(|a| a.overload_freeze.as_ref()?.control_revision)
                .unwrap_or(0),
        );
    }
    Ok(request)
}

pub(crate) fn request_start_proofs<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    now: UnixMillis,
) {
    coordinator.request_start_proofs(now.as_millis(), |_, request| {
        let remote = remotes.get(request.expected_host.as_deref()?)?.clone();
        let request = request.clone();
        Some(wrq_runner::spawn_named("runner-close-start", move || {
            remote.call(&request)
        }))
    });
}

#[cfg(test)]
pub(crate) fn tick<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    now: u64,
) -> Result<()> {
    tick_unix(coordinator, remotes, tasks, UnixMillis::from_millis(now))
}

pub(super) fn tick_unix<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    now: UnixMillis,
) -> Result<()> {
    tick_at(coordinator, remotes, tasks, now, Instant::now())
}

pub(crate) fn tick_at<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    now: UnixMillis,
    reclaim_at: Instant,
) -> Result<()> {
    // A final job reply still needs the normal cleanup pass. Only bypass placement
    // when the pool was already quiet before collecting the observations.
    let quiet = coordinator
        .last_sample_refresh_ms
        .is_some_and(|last| now.saturating_duration_since(last) < super::INVENTORY_INTERVAL)
        && !super::needs_scheduling(coordinator)
        && coordinator.pool_reclaims.is_empty()
        && coordinator.image_checks.idle()
        && tasks
            .values()
            .all(|task| matches!(task, super::Task::Periodic(_)));
    for id in coordinator.collect_start_proofs(now.as_millis())? {
        tasks.remove(&id);
    }
    settle_finished(coordinator, tasks, now)?;
    request_start_proofs(coordinator, remotes, now);
    coordinator.collect_forgejo_ends()?;
    coordinator.advance_pool_intake_at(remotes, now)?;
    coordinator.cancel_expired(now.as_millis())?;
    inventory::check_changes(coordinator, remotes, tasks);
    if quiet && !super::needs_scheduling(coordinator) {
        coordinator.contact_tick_at(now)?;
        coordinator.save_when_due(false, now.as_millis())?;
        release_settled(coordinator, remotes, tasks, reclaim_at);
        return dispatch_observations(coordinator, remotes, tasks, now);
    }
    let placement_changed = refresh_images(coordinator, remotes, now)?;
    if coordinator
        .last_sample_refresh_ms
        .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(1))
    {
        coordinator.last_sample_refresh_ms = Some(now);
        crate::admission_cpu::refresh_pool(coordinator, now.as_millis());
        crate::admission_memory::refresh_pool_memory(coordinator, now.as_millis());
    }
    let mut dispatch = crate::pool_reclaim::Dispatch::default();
    let reclaimed = crate::pool_reclaim::thaws(
        coordinator,
        remotes,
        now.as_millis(),
        reclaim_at,
        &mut dispatch,
    )?;
    let thawed = coordinator.thaw();
    let freeze_changed = crate::overload_freeze::refresh(coordinator, now.as_millis());
    let pool = coordinator.state.pool.as_mut().context("missing pool")?;
    let brake_holds = |pool: &wrq_core::Pool| -> u64 {
        pool.hosts
            .values()
            .map(|host| host.ledger.brake_totals().1)
            .sum()
    };
    let before = brake_holds(pool);
    let mut probes = BTreeMap::new();
    let mut reclaim = crate::pool_reclaim::Confirmation {
        pending: &mut coordinator.pool_reclaims,
        dispatch: &mut dispatch,
        deadlines: &mut coordinator.reclaim_deadlines,
        at: reclaim_at,
        remotes,
        coverage: &coordinator.coverage,
        applied: Vec::new(),
        changed: false,
    };
    let successor_hosts: BTreeMap<_, _> = coordinator
        .lease_runners
        .iter()
        .filter_map(|(name, (_, successors))| {
            let config = pool.hosts.get(name)?.ledger.config();
            (*successors
                && Duration::from_secs(pool.placement_lease.lease_secs) < config.contact.lost_grace)
                .then_some((name.as_str(), config.storage.scratch_dir.is_some()))
        })
        .collect();
    let successor_compatible = |job: &crate::Job, host: &str| {
        !coordinator
            .image_checks
            .has_prepared_images_on(&job.id, host)
            && coordinator
                .pool_fence
                .token(&job.attempt_id(), host)
                .is_none()
            && successor_hosts
                .get(host)
                .is_some_and(|&scratch| crate::pool_placement_lease::eligible(job, scratch))
    };
    coordinator.state.service_waits = pool
        .waiting_requests()
        .filter_map(|request| {
            let job = coordinator.state.jobs.get(&request.id.to_string())?;
            (job.placement_successor
                && !pool
                    .has_eligible_waiting_host(&request.id, |host| successor_compatible(job, host)))
            .then(|| (request.id.clone(), SUCCESSOR_WAIT.into()))
        })
        .collect();
    let (admissions, memory_hold_changed) = select_admissions(
        pool,
        &coordinator.state.jobs,
        &coordinator.image_checks,
        &mut probes,
        &coordinator.pool_fence,
        |job, host| {
            if coordinator
                .inventory
                .get(host)
                .is_some_and(|info| info.deferred)
            {
                return false;
            }
            if job.placement_successor {
                !tasks.contains_key(&job.id)
                    && !tasks.keys().any(|key| {
                        key.starts_with('^')
                            && key.split_once(':').is_some_and(|(_, id)| id == job.id)
                    })
                    && successor_compatible(job, host)
            } else {
                job.tla.is_none() || coordinator.model_runners.contains_key(host)
            }
        },
        &mut reclaim,
        now,
    );
    coordinator.unsaved |= reclaim.changed || brake_holds(pool) != before;
    for plan in reclaim.applied {
        crate::pool_reclaim::record(&mut coordinator.state.jobs, plan, now.as_millis());
    }
    coordinator.reclaim_deadlines.finish_round();
    for placed in &admissions {
        let job = coordinator
            .state
            .jobs
            .get_mut(&placed.admission.id.to_string())
            .context("admission without job")?;
        job.host = Some(placed.host.clone());
        let size = job.size.and_then(|size| {
            pool.hosts
                .get(&placed.host)
                .map(|host| host.ledger.config().size(size))
        });
        let (cap_secs, disk_cap_mib) = (
            size.map(|size| size.time_cap_secs),
            size.and_then(|size| size.disk_cap_mib),
        );
        job.record_admission(&placed.admission, cap_secs, disk_cap_mib);
        let ledger = &mut pool
            .hosts
            .get_mut(&placed.host)
            .expect("admitted host")
            .ledger;
        ledger.commit_start_confirmation(&placed.admission.id, now.as_millis());
        crate::start_confirmation::bind_grant(
            ledger,
            job,
            coordinator
                .start_fence_runners
                .get(&placed.host)
                .map(String::as_str),
        );
        crate::lend_reclaim::record_launch_cpus(job, &placed.admission);
        job.model_dispatch_instance = coordinator
            .model_runners
            .get(&placed.host)
            .filter(|(_, capable)| job.tla.is_some() && *capable)
            .and_then(|(instance, _)| instance.clone());
        job.phase = Phase::Running;
        let lease_runner = coordinator.lease_runners.get(&placed.host).filter(|_| {
            !coordinator
                .image_checks
                .has_prepared_images_on(&job.id, &placed.host)
                && coordinator
                    .pool_fence
                    .token(&job.attempt_id(), &placed.host)
                    .is_none()
                && pool.hosts.get(&placed.host).is_some_and(|host| {
                    let config = host.ledger.config();
                    Duration::from_secs(pool.placement_lease.lease_secs) < config.contact.lost_grace
                        && crate::pool_placement_lease::eligible(
                            job,
                            config.storage.scratch_dir.is_some(),
                        )
                })
        });
        if let Some((instance, _)) = lease_runner {
            job.placement_preparation = Some(crate::pool_placement_lease::Preparation::new(
                instance.clone(),
                now.as_millis(),
            ));
        }
        eprintln!(
            "phase job={} name=admitted ms={}",
            job.id,
            crate::service::now()
        );
    }
    let image_assigned = record_image_waits(coordinator, &probes)?;
    coordinator.note_waits(now.as_millis());
    coordinator.save_when_due(
        [
            thawed > 0,
            reclaimed,
            freeze_changed,
            placement_changed,
            memory_hold_changed,
            image_assigned,
            !admissions.is_empty(),
            dispatch.needs_save(),
        ]
        .contains(&true),
        now.as_millis(),
    )?;
    // Drop unsent batches on a failed save; a later tick can select them again.
    dispatch.send(&mut coordinator.pool_reclaims);
    release_settled(coordinator, remotes, tasks, reclaim_at);
    // A first probe may start a build; persist queue/reservation state before dispatch.
    dispatch_image_probes(coordinator, remotes, probes)?;
    for placed in admissions {
        let id = placed.admission.id.to_string();
        let job = coordinator
            .state
            .jobs
            .get(&id)
            .context("admission without job")?;
        let remote = remote_for(remotes, job)?.clone();
        let mut request = RunnerRequest::new("runner-start", &job.attempt_id());
        request.bind_image_reservation(
            coordinator
                .pool_fence
                .token(&request.id, &placed.host)
                .map(str::to_owned),
        );
        if let Some(instance) = &job.model_dispatch_instance {
            request.verb = crate::runner_transport::MODEL_START.into();
            request.model_dispatch_instance = Some(instance.clone());
        }
        if let Some(preparation) = &job.placement_preparation {
            request.verb = crate::runner_transport::PLACEMENT_PREPARE.into();
            request.expected_host.clone_from(&job.host);
            request.placement_prepare_instance = Some(preparation.instance.clone());
            request.placement_prepare_until_ms = Some(preparation.until_ms);
        }
        request.archive = Some(STANDARD.encode(fs::read(job.tree.with_extension("tar.gz"))?));
        request.size = job
            .size
            .map(|size| {
                coordinator
                    .state
                    .pool
                    .as_ref()
                    .and_then(|pool| pool.hosts.get(&placed.host))
                    .map(|host| host.ledger.config().size(size).clone())
                    .context("missing admitted host")
            })
            .transpose()?;
        request.admission = Some(placed.admission);
        bind_expected_host(&mut request, job);
        request.images = coordinator.image_checks.take_on(&id, Some(&placed.host));
        // Runners need the declaration but not the foreground lease or the origin journal.
        let mut execution = job.clone();
        execution.lease = None;
        execution.placement_preparation = None;
        execution.placement_lease = None;
        request.job = Some(execution);
        let owner = job.start_confirmation_instance.clone();
        if request.prepared_start_owner().is_some() {
            request.expected_host.clone_from(&job.host);
        }
        let deadline = coordinator.state.pool.as_ref().expect("pool").hosts[&placed.host]
            .ledger
            .start_confirmation_deadline(&wrq_core::JobId::new(&id));
        tasks.insert(
            id,
            wrq_runner::spawn_named("pool-start", move || {
                use crate::forge::bootstrap;
                let execution = request.job.as_mut().expect("start carries execution");
                if let Some(ci) = &mut execution.ci {
                    ci.load_registration_for_runner(&execution.tree)
                        .map_err(bootstrap::NotSent)?;
                }
                bootstrap::prepare(execution).map_err(bootstrap::NotSent)?;
                let manager_path = bootstrap::attach(&mut request);
                crate::start_confirmation::bind_start(
                    &mut request,
                    owner,
                    deadline,
                    crate::service::now(),
                );
                let result = call_start(remote.as_ref(), &request);
                if let Some(job) = &mut request.job {
                    if result.as_ref().is_err_and(|error| {
                        super::proves_absence(
                            job,
                            error,
                            job.start_confirmation_instance.as_deref(),
                            false,
                        )
                    }) {
                        bootstrap::restore(job, manager_path, None);
                        bootstrap::failed_start(job);
                    }
                }
                let mut reply = result?;
                // Only this one-shot call can prove its own refusal. Recovery never replays it.
                reply.model_dispatch_refused = request.verb == crate::runner_transport::MODEL_START
                    && reply.not_accepted
                    && reply.attempt.is_none()
                    && request.expected_host == reply.host
                    && reply.instance.is_some();
                reply.prepared_start_refused =
                    request.prepared_start_owner().is_some_and(|owner| {
                        reply.not_accepted
                            && reply.error.is_none()
                            && reply.attempt.is_none()
                            && request.expected_host == reply.host
                            && reply.instance.as_deref() == Some(owner)
                    });
                Ok(reply)
            })
            .into(),
        );
    }
    crate::pool_growth::refresh(coordinator, remotes, tasks, now.as_millis())?;
    // Only admit using readiness received this pass. If capacity was taken in the meantime,
    // a fresh probe is required when the job next fits.
    coordinator.image_checks.discard_ready();
    dispatch_observations(coordinator, remotes, tasks, now)
}

fn dispatch_observations<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    now: UnixMillis,
) -> Result<()> {
    let held = coordinator
        .state
        .jobs
        .values()
        .filter(|job| cleanup_held(coordinator, job));
    let policy = coordinator
        .state
        .pool
        .as_ref()
        .context("missing pool")?
        .placement_lease;
    let mut launches = Vec::new();
    let mut renewals = Vec::new();
    for job in coordinator.pollable_jobs().chain(held) {
        if !tasks.contains_key(&job.id) {
            let remote = remote_for(remotes, job)?.clone();
            let request = if cleanup_held(coordinator, job) {
                let verb = if job.host_lost_cpu_hold && job.attempt.is_some() && job.cleaning_up {
                    "runner-cancel"
                } else {
                    "runner-recover"
                };
                observing(coordinator, verb, job)?
            } else {
                poll_request(coordinator, job)?
            };
            let instance = job
                .host
                .as_ref()
                .and_then(|host| coordinator.lease_runners.get(host))
                .map(|(instance, _)| instance);
            if request.verb == "runner-poll"
                && job.phase == Phase::Running
                && !coordinator.start_proof_due(job, now.as_millis())
            {
                if let Some((launch, issued)) = crate::pool_placement_lease::authorization(
                    job,
                    instance,
                    policy,
                    now.as_millis(),
                ) {
                    launches.push((job.id.clone(), remote, launch, issued));
                    continue;
                }
                if let Some(deadline) = job.placement_lease.as_ref().and_then(|lease| {
                    lease.renewal_deadline(job, instance, policy, now.as_millis())
                }) {
                    renewals.push((job.id.clone(), remote, request, deadline));
                    continue;
                }
            }
            tasks.insert(
                job.id.clone(),
                wrq_runner::spawn_named("pool-observe", move || remote.call(&request)).into(),
            );
        }
    }
    let mut issuing = false;
    for (id, _, _, issued) in &launches {
        let job = coordinator
            .state
            .jobs
            .get_mut(id)
            .context("missing prepared job")?;
        if job.placement_lease.is_none() {
            job.placement_lease = Some(issued.clone());
            issuing = true;
        }
    }
    // save_when_due already flushed any urgent journal save that failed on a previous tick.
    if issuing {
        coordinator.save_now(now.as_millis(), "placement_launch")?;
    }
    for (id, remote, launch, _) in launches {
        tasks.insert(id, thread::spawn(move || remote.call(&launch)).into());
    }
    if renewals.is_empty() {
        return Ok(());
    }
    let mut batch = Vec::with_capacity(renewals.len());
    for (id, remote, poll, deadline) in renewals {
        let job = coordinator
            .state
            .jobs
            .get_mut(&id)
            .context("missing renewing job")?;
        let mut request = RunnerRequest::new(crate::runner_transport::PLACEMENT_RENEW, &poll.id);
        request.expected_host.clone_from(&job.host);
        job.placement_lease
            .as_mut()
            .context("missing issued grant")?
            .renew(policy, &mut request, now.as_millis(), deadline);
        batch.push((id, remote, request, poll));
    }
    coordinator.save_now(now.as_millis(), "placement_renew")?;
    for (id, remote, request, poll) in batch {
        tasks.insert(
            id,
            wrq_runner::spawn_named("pool-renew", move || {
                // The poll establishes the actual grant the runner holds, even after a lost reply.
                if let Err(error) = remote.call(&request) {
                    eprintln!("wrq: placement renewal {}: {error}", request.id);
                }
                remote.call(&poll)
            })
            .into(),
        );
    }
    Ok(())
}

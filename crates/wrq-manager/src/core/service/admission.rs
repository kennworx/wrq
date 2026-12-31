//! Coordinates admission guards and local attempt poll rounds.
//! Applies maintenance exclusions, start proofs and prepared-start retries.

use super::{
    join, now, observe_running, poll_due, start_local_job, std_instant, Arc, Attempt, BTreeMap,
    Context, Duration, Instant, JoinHandle, Manager, Phase, Result, Runner, Step, Store,
};

pub(crate) fn admission_guard(
    lock: &std::sync::RwLock<()>,
) -> Result<std::sync::RwLockReadGuard<'_, ()>> {
    lock.read()
        .map_err(|_poison| anyhow::anyhow!("admission lock poisoned"))
}

pub(crate) fn maintenance_guard(
    lock: &std::sync::RwLock<()>,
) -> Result<std::sync::RwLockWriteGuard<'_, ()>> {
    lock.write()
        .map_err(|_poison| anyhow::anyhow!("admission lock poisoned"))
}

pub(crate) struct AdmissionWait {
    reason: &'static str,
    pass: String,
    pub(super) since: Instant,
}

impl AdmissionWait {
    const UPKEEP: &'static str = "waiting for maintenance";
    pub(crate) const PREFIX: &'static str = "Not building: ";

    pub(super) fn line(&self, at: Instant) -> String {
        let age = crate::image_admission::elapsed(at.duration_since(self.since));
        format!("{}{} ({}, {age})", Self::PREFIX, self.reason, self.pass)
    }
}

pub(super) fn admission_blocker<S: Store>(
    coordinator: &mut Manager<S>,
    launch: bool,
    busy: bool,
) -> Option<(String, bool)> {
    if launch {
        coordinator.upkeep_admission_used = false;
        coordinator.upkeep_controls.clear();
    }
    let blocker = if let Some(version) = &coordinator.switching_to {
        Some(("waiting for runner version switch", version.as_str()))
    } else if coordinator.job_image_apply.strong_count() != 0 {
        Some(("waiting for image cleanup", "job image cleanup"))
    } else if launch || (busy && !std::mem::replace(&mut coordinator.upkeep_admission_used, true)) {
        // Only the first due pass can introduce starts into the drain.
        None
    } else {
        Some((AdmissionWait::UPKEEP, "runner upkeep"))
    };
    let Some((reason, pass)) = blocker else {
        coordinator.admission_wait = None;
        return None;
    };
    let at = std_instant();
    let wait = &mut coordinator.admission_wait;
    if wait
        .as_ref()
        .is_some_and(|old| (old.reason, old.pass.as_str()) != (reason, pass))
    {
        *wait = None;
    }
    let wait = wait.get_or_insert_with(|| AdmissionWait {
        reason,
        pass: pass.to_owned(),
        since: at,
    });
    Some((wait.line(at), reason == AdmissionWait::UPKEEP))
}

pub(crate) fn tick<S: Store>(
    coordinator: &mut Manager<S>,
    runner: &Arc<Runner>,
    tasks: &mut BTreeMap<String, JoinHandle<Result<Attempt>>>,
    polled: &mut Option<Instant>,
    launch: bool,
    poll_interval: Duration,
) -> Result<()> {
    tick_with_load(
        coordinator,
        runner,
        tasks,
        polled,
        launch,
        poll_interval,
        || runner.cpu_loads(),
    )
}

/// Report the saved end while the poll or recovery call still owns cleanup and the grant.
pub(super) fn note_local_cleanup(
    jobs: &mut crate::Jobs,
    runner: &Runner,
    ids: impl IntoIterator<Item = impl AsRef<str>>,
) {
    for id in ids {
        let id = id.as_ref();
        if jobs
            .get(id)
            .is_some_and(|job| !job.cleaning_up && runner.cleaning_up(&job.attempt_id()))
        {
            jobs.get_mut(id).expect("tracked job").cleaning_up = true;
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "the admission and poll round remain one tick"
)]
pub(crate) fn tick_with_load<S: Store>(
    coordinator: &mut Manager<S>,
    runner: &Arc<Runner>,
    tasks: &mut BTreeMap<String, JoinHandle<Result<Attempt>>>,
    polled: &mut Option<Instant>,
    launch: bool,
    poll_interval: Duration,
    read_load: impl Fn() -> wrq_core::CpuLoads,
) -> Result<()> {
    let at = now();
    coordinator.collect_start_proofs(at)?;
    note_local_cleanup(&mut coordinator.state.jobs, runner, tasks.keys());
    collect_attempt_calls(coordinator, runner, tasks)?;
    request_local_start_proofs(coordinator, runner, tasks, at);
    coordinator.collect_forgejo_ends()?;
    coordinator.cancel_expired(now())?;
    let refresh_now = crate::service::now_unix();
    let sample_refresh_due = coordinator
        .last_sample_refresh_ms
        .is_none_or(|last| refresh_now.saturating_duration_since(last) >= Duration::from_secs(1));
    if sample_refresh_due {
        coordinator.last_sample_refresh_ms = Some(refresh_now);
        crate::admission_cpu::refresh_running(coordinator, refresh_now.as_millis());
        crate::admission_memory::refresh_memory(coordinator, refresh_now.as_millis());
    }
    let mut thawed = coordinator.thaw() > 0;
    coordinator.state.service_waits.clear();
    let busy = !tasks.is_empty() || !coordinator.start_proofs.is_empty();
    if let Some((reason, upkeep)) = admission_blocker(coordinator, launch, busy) {
        coordinator.state.service_waits.extend(
            coordinator
                .state
                .ledger
                .waiting_ids()
                .into_iter()
                .map(|id| (id, reason.clone())),
        );
        coordinator.save_when_due(thawed, now())?;
        // Controls can still make progress while calls drain, but once idle the
        // maintenance slot takes precedence. Keep version/image fences exclusive.
        if upkeep && busy {
            poll_attempts(coordinator, runner, tasks, polled, None)?;
        }
        return Ok(());
    }
    let brake_before = coordinator.state.ledger.brake_totals();
    let freeze_changed = crate::overload_freeze::refresh(coordinator, now());
    crate::image_admission::refresh(
        coordinator,
        |_, job, images, cursors| {
            crate::image_admission::local(
                Arc::clone(runner),
                job.clone(),
                Some(images),
                cursors,
                None,
            )
        },
        now(),
    )?;
    let jobs = &coordinator.state.jobs;
    let checks = &coordinator.image_checks;
    coordinator.urgent_unsaved |= coordinator.state.ledger.refresh_reservation_ages(
        now(),
        |id| checks.cpu_queue_age_start(jobs.get(&id.to_string())?),
        |id| checks.ready_queue_age_start(jobs.get(&id.to_string())?),
    );
    let tests_cpus = coordinator
        .state
        .ledger
        .config()
        .tests_pool()
        .map(|p| crate::lend_reclaim::cpuset(&p.cpus));
    let mut move_job = |job: &crate::Job, cpuset: &str| {
        crate::lend_reclaim::move_job(runner, job, cpuset, tests_cpus.as_deref() != Some(cpuset))
    };
    // A model job held back only by lent ids is admitted at once, after its borrowers moved.
    let (reclaimed, reclaim_changed) =
        crate::lend_reclaim::reclaim_with_changes(coordinator, &mut move_job);
    if reclaim_changed {
        thawed |= coordinator.thaw() > 0;
    }
    let mut admissions: Vec<_> = reclaimed.into_iter().map(|a| (a, None)).collect();
    if sample_refresh_due {
        crate::admission_cpu::refresh_load_demand(coordinator, refresh_now);
    }
    admissions.extend(std::iter::from_fn(|| {
        admit_ready(coordinator, runner, &read_load).map(|(a, entry)| (a, Some(entry)))
    }));
    for (admission, _) in &admissions {
        let job = coordinator
            .state
            .jobs
            .get_mut(&admission.id.to_string())
            .context("admission without job")?;
        job.phase = Phase::Running;
        let size = job
            .size
            .map(|size| coordinator.state.ledger.config().size(size));
        let (cap_secs, disk_cap_mib) = (
            size.map(|size| size.time_cap_secs),
            size.and_then(|size| size.disk_cap_mib),
        );
        job.record_admission(admission, cap_secs, disk_cap_mib);
        crate::start_confirmation::bind_grant(
            &mut coordinator.state.ledger,
            job,
            Some(runner.instance()),
        );
        eprintln!("phase job={} name=admitted ms={}", job.id, now());
    }
    for (admission, _) in &admissions {
        crate::lend_reclaim::record_lent_start(coordinator, admission);
    }
    coordinator.unsaved |= coordinator.state.ledger.brake_totals() != brake_before;
    coordinator.note_waits(now());
    // An admission is saved before its job starts; with none, only what changed is.
    coordinator.save_when_due(
        thawed || freeze_changed || reclaim_changed || !admissions.is_empty(),
        now(),
    )?;
    for (admission, unstarted) in admissions {
        let id = admission.id.to_string();
        let job = coordinator
            .state
            .jobs
            .get(&id)
            .context("admission without job")?
            .clone();
        let runner = Arc::clone(runner);
        let size = job
            .size
            .map(|size| coordinator.state.ledger.config().size(size).clone());
        let lock = Arc::clone(&coordinator.admission_lock);
        let images = coordinator.image_checks.take(&id);
        let dispatched = Arc::clone(&coordinator.dispatched_starts);
        let forge = coordinator.forge;
        let deadline = coordinator
            .state
            .ledger
            .start_confirmation_deadline(&wrq_core::JobId::new(&id))
            .map(wrq_core::UnixMillis::from_millis);
        tasks.insert(
            id,
            wrq_runner::spawn_named("job-start", move || {
                let _dispatched = dispatched;
                let mut job = job;
                crate::forge::bootstrap::prepare(&mut job)?;
                let result = start_local_job(
                    forge,
                    &runner,
                    &job,
                    &admission,
                    size.as_ref(),
                    images,
                    &lock,
                    deadline,
                );
                if result.is_err()
                    && (job.github_ci.is_some() || job.gitea_ci.is_some())
                    && matches!(runner.has_attempt(&job.attempt_id()), Ok(false))
                    && matches!(runner.lent_create_pending(&job.attempt_id()), Ok(false))
                    && runner
                        .resources(&job.attempt_id())
                        .is_ok_and(|ids| ids.is_empty())
                {
                    crate::forge::bootstrap::failed_start(&job);
                }
                result.map_err(|error| match unstarted {
                    Some(entry)
                        if matches!(
                            error.downcast_ref(),
                            Some(wrq_runner::Error::StalePreparedClaim)
                        ) =>
                    {
                        RetryPreparedStart(entry).into()
                    }
                    _ => error,
                })
            }),
        );
    }
    // After the admitted jobs were spawned, so a failed save cannot leave one never started.
    crate::lend_reclaim::grow(coordinator, now(), &mut move_job)?;
    poll_attempts(
        coordinator,
        runner,
        tasks,
        polled,
        launch.then_some(poll_interval),
    )
}

pub(super) fn request_local_start_proofs<S: Store>(
    coordinator: &mut Manager<S>,
    runner: &Arc<Runner>,
    tasks: &BTreeMap<String, JoinHandle<Result<Attempt>>>,
    at: u64,
) {
    if coordinator.recovering.is_some() {
        return;
    }
    let root = coordinator.root.clone();
    let lock = Arc::clone(&coordinator.admission_lock);
    coordinator.request_start_proofs(at, |id, request| {
        // The combined service has no remote starts. Never inspect absence while its local
        // start or a control still has a task, and do not run a poll alongside this call.
        if tasks.contains_key(id)
            || request.start_confirmation_instance.as_deref() != Some(runner.instance())
        {
            return None;
        }
        let (root, lock, runner, request) = (
            root.clone(),
            Arc::clone(&lock),
            Arc::clone(runner),
            request.clone(),
        );
        Some(wrq_runner::spawn_named("local-close-start", move || {
            let _guard = admission_guard(&lock)?;
            let mut reply =
                crate::runner_service::close_start(&root, &runner, &request).or_else(|error| {
                    // A saved running snapshot can have already exited. Let normal poll clean it.
                    if !crate::runner_service::settle_lent_create(&runner, &request.id)?
                        && runner.poll(&request.id).is_err()
                    {
                        return Err(error);
                    }
                    crate::runner_service::close_start(&root, &runner, &request)
                })?;
            reply.host = Some(runner.config().host.clone());
            reply.instance = Some(runner.instance().into());
            Ok(reply)
        }))
    });
}

fn poll_attempts<S: Store>(
    coordinator: &mut Manager<S>,
    runner: &Arc<Runner>,
    tasks: &mut BTreeMap<String, JoinHandle<Result<Attempt>>>,
    polled: &mut Option<Instant>,
    poll_interval: Option<Duration>,
) -> Result<()> {
    let at = std_instant();
    let round_due = poll_interval.is_some_and(|interval| {
        polled.is_none_or(|last| at.saturating_duration_since(last) >= interval)
    });
    // The Docker reads of this tick's polls, taken once for all of them when the first needs them.
    let round = Arc::new(runner.round());
    let mut polling = false;
    let mut drain_controls = Vec::new();
    for job in coordinator.pollable_jobs() {
        if !tasks.contains_key(&job.id)
            && !coordinator.start_proofs.contains_key(&job.id)
            && !coordinator.upkeep_controls.contains(&job.id)
        {
            let step = crate::overload_freeze::step(&coordinator.state.ledger, job);
            if matches!(step, Step::Poll) {
                if poll_interval.is_none() {
                    continue;
                }
                let note = runner.note_for_poll(&job.attempt_id());
                let decision = if note.is_some() {
                    wrq_runner::FastSettle::FromNote
                } else {
                    wrq_runner::FastSettle::UseRound(wrq_runner::Reason::NoNote)
                };
                if !poll_due(round_due, decision) {
                    continue;
                }
                if !round_due {
                    if let Some(note) = note {
                        let at = now();
                        eprintln!(
                            "phase job={} name=poll_due_by_note ms={} since_exit_noted_ms={}",
                            job.id,
                            at,
                            at.saturating_sub(note.exit_ms)
                        );
                    }
                }
                polling |= round_due;
            }
            let round = Arc::clone(&round);
            let runner = Arc::clone(runner);
            let id = job.id.clone();
            let attempt_id = job.attempt_id();
            let acknowledged = coordinator.store.acknowledged(&attempt_id)?;
            // A failed control can leave the same job eligible on the next pass.
            // Give each job one control call before maintenance, then retry afterward.
            if poll_interval.is_none() {
                drain_controls.push(id.clone());
            }
            tasks.insert(
                id.clone(),
                wrq_runner::spawn_named("job-control", move || {
                    let mut attempt = match step {
                        Step::Cancel => runner.cancel(&attempt_id)?,
                        Step::Freeze(frozen) => runner.set_frozen(&attempt_id, frozen)?,
                        Step::Pause => runner.request_pause(&attempt_id)?,
                        Step::Poll => runner.poll_in(&attempt_id, &round)?,
                    };
                    attempt.usage.samples = runner.take_samples(&attempt_id);
                    attempt.retain_facts_after(acknowledged);
                    Ok(attempt)
                }),
            );
        }
    }
    coordinator.upkeep_controls.extend(drain_controls);
    if polling {
        *polled = Some(at);
    }
    Ok(())
}

fn collect_attempt_calls<S: Store>(
    coordinator: &mut Manager<S>,
    runner: &Runner,
    tasks: &mut BTreeMap<String, JoinHandle<Result<Attempt>>>,
) -> Result<()> {
    tasks
        .extract_if(.., |_, task| task.is_finished())
        .try_for_each(|(id, task)| observe_running(coordinator, runner, &id, join(task)))
}

#[derive(Debug, thiserror::Error)]
#[error("prepared image claim is stale before start")]
pub(super) struct RetryPreparedStart(pub(super) wrq_core::UnstartedAdmission);

pub(super) fn requeue_prepared_start<S: Store>(
    coordinator: &mut Manager<S>,
    id: &str,
    entry: wrq_core::UnstartedAdmission,
) -> Result<()> {
    use crate::image_admission::MAX_PREPARED_START_RETRIES;

    let now = now();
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
    job.phase = Phase::Queued;
    job.admitted = None;
    job.admitted_ms = None;
    job.cpu_ids.clear();
    job.direct_lent_launch_cpus = None;
    entry.requeue(&mut coordinator.state.ledger, now);
    if stopping {
        coordinator.cancel(id, now)?;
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
    coordinator.unsaved = true; // A clean drain only saves pending observations.
    coordinator.urgent_unsaved = true;
    Ok(())
}

fn admit_ready<S: Store>(
    coordinator: &mut Manager<S>,
    runner: &Arc<Runner>,
    read_load: impl FnOnce() -> wrq_core::CpuLoads,
) -> Option<(wrq_core::Admission, wrq_core::UnstartedAdmission)> {
    let jobs = &coordinator.state.jobs;
    let checks = &mut coordinator.image_checks;
    let root = &coordinator.root;
    let waits = &mut coordinator.state.service_waits;
    coordinator.urgent_unsaved |= coordinator.state.ledger.refresh_reservation_ages(
        now(),
        |id| checks.cpu_queue_age_start(jobs.get(&id.to_string())?),
        |id| checks.ready_queue_age_start(jobs.get(&id.to_string())?),
    );
    coordinator.state.ledger.admit_for_start(
        |_| true,
        |id| {
            jobs.get(&id.to_string()).is_some_and(|job| {
                if checks.allow(job, runner, root, true) {
                    true
                } else {
                    waits.insert(id.clone(), crate::image_admission::admission_wait(job));
                    false
                }
            })
        },
        || (Some(read_load()), now()),
    )
}

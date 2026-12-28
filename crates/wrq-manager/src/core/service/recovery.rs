//! Reconciles saved attempts before admitting new jobs.
//! Collects runner results, records settlement and advances startup readiness.

use super::{
    mpsc, note_local_cleanup, now, observe, Arc, AtomicBool, AtomicUsize, Attempt, BTreeMap,
    Context, Instant, JoinHandle, Manager, Ordering, PassTiming, Path, Phase, Result, Runner,
    Store,
};

/// Each result can be committed while the rest of startup maintenance is still in progress.
pub(crate) struct Recovery {
    pub(crate) checked: Arc<AtomicUsize>,
    pub(crate) docker_calls: Arc<AtomicUsize>,
    pub(crate) reported_calls: usize,
    pub(crate) results: Option<mpsc::Receiver<(String, Result<Attempt>)>>,
    pub(crate) task: Option<JoinHandle<Result<()>>>,
    pub(crate) docker_error: Option<anyhow::Error>,
    pub(crate) stop: Arc<AtomicBool>,
}

impl Drop for Recovery {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Unblock a sender before joining. A failed ledger write must not release the
        // service lock with a runner writer alive.
        drop(self.results.take());
        let _finished = self.task.take().map(JoinHandle::join);
    }
}

/// Start reconciling on a thread of its own: the runner's recovery (`maintain`: every saved attempt
/// is polled against its labelled containers, orphans are swept), then the attempt of each job the
/// ledger shows as running. An admission without an attempt must never execute again; recover only
/// the identity committed for its current attempt. This is 's reconcile, called once at start.
pub(super) fn recover<S: Store>(
    coordinator: &mut Manager<S>,
    runner: &Arc<Runner>,
    docker_calls: Arc<AtomicUsize>,
    reported_calls: usize,
) -> Result<Recovery> {
    let ledger = &coordinator.state.ledger;
    let mut running = BTreeMap::new();
    let mut withdraw_freezes = std::collections::BTreeSet::new();
    for admission in ledger.running().iter().chain(ledger.frozen()) {
        let id = admission.id.to_string();
        let job = coordinator
            .state
            .jobs
            .get(&id)
            .context("running admission without job")?;
        if crate::overload_freeze::withdraw_on_startup(ledger, &admission.id) {
            withdraw_freezes.insert(job.attempt_id());
        }
        running.insert(job.attempt_id(), id);
    }
    coordinator.recovering = Some(running.len());
    coordinator.recovery_checked = Some(0);
    let parallelism = ledger.config().recovery_parallelism;
    let tracked = running.keys().cloned().collect();
    let checked = Arc::new(AtomicUsize::new(0));
    let progress = Arc::clone(&checked);
    let runner = Arc::clone(runner);
    // A result may contain a full retained log. Keep at most one queued.
    let (send, results) = mpsc::sync_channel(1);
    let calls = Arc::clone(&docker_calls);
    let stop = Arc::new(AtomicBool::new(false));
    let task_stop = Arc::clone(&stop);
    let task = wrq_runner::spawn_named("runner-recover", move || {
        wrq_runner::sweep_reads(&task_stop, || {
            wrq_runner::track_docker_progress(Some(calls), || {
                runner.maintain_recovering(
                    &tracked,
                    &withdraw_freezes,
                    parallelism,
                    || {
                        progress.fetch_add(1, Ordering::Relaxed);
                    },
                    |attempt| {
                        if let Some(id) = running.remove(&attempt.id) {
                            let _sent = send.send((id, Ok(attempt.clone())));
                        }
                    },
                )
            })
        })?;
        for (attempt, id) in running {
            let result = runner.recover_attempt(&attempt).map_err(Into::into);
            let _sent = send.send((id, result));
        }
        Ok(())
    });
    Ok(Recovery {
        checked,
        docker_calls,
        reported_calls,
        results: Some(results),
        task: Some(task),
        docker_error: None,
        stop,
    })
}

#[derive(Debug, thiserror::Error)]
#[error("settle recovery {}: {source:#}", path.display())]
struct RecoverySettlementError {
    path: std::path::PathBuf,
    source: anyhow::Error,
}

/// Publish results as they arrive, but admit nothing until the reconcile thread has finished.
pub(crate) fn settle_recovery<S: Store>(
    recovery: &mut Recovery,
    coordinator: &mut Manager<S>,
    runner: &Runner,
) -> Result<()> {
    // Join before draining if finished, so the final drain includes every result.
    let finished = recovery
        .task
        .take_if(|task| task.is_finished())
        .map(JoinHandle::join);
    for (id, result) in recovery.results.iter().flat_map(mpsc::Receiver::try_iter) {
        let attempt = coordinator
            .state
            .jobs
            .get(&id)
            .context("recovery without job")?
            .attempt_id();
        // A committed tests-pool allocation no longer participates in lent moves. A saved lent
        // reservation, in contrast, cannot prove where containers were left by an interrupted move.
        if result
            .as_ref()
            .is_ok_and(|observed| observed.id == attempt && observed.phase == Phase::Running)
        {
            let ledger = &coordinator.state.ledger;
            let job_id = wrq_core::JobId::new(&id);
            if ledger
                .running()
                .iter()
                .chain(ledger.frozen())
                .any(|member| {
                    member.id == job_id
                        && member.tests_pool.as_ref().is_some_and(|share| !share.lent)
                })
            {
                runner.restore_tests_pool(&attempt, false);
            }
        }
        if let Err(source) = observe(coordinator, runner, &id, result) {
            if crate::docker_retry::is_docker(&source) {
                recovery.docker_error = Some(source);
            } else {
                return Err(RecoverySettlementError {
                    path: runner.directory(&attempt),
                    source,
                }
                .into());
            }
        }
    }
    coordinator.recovery_checked = coordinator
        .recovering
        .map(|_| recovery.checked.load(Ordering::Relaxed));
    if let Some(result) = finished {
        result.map_err(|_panic| anyhow::anyhow!("recovery panicked"))??;
        if let Some(error) = recovery.docker_error.take() {
            return Err(error);
        }
        coordinator.invalidate_expired_logs()?;
        coordinator.recovering = None;
        coordinator.recovery_checked = None;
        coordinator.retain_archives()?;
    }
    Ok(())
}

pub(crate) fn advance_startup<S: Store>(
    recovery: &mut Recovery,
    retry: &mut crate::docker_retry::DockerRetry,
    coordinator: &mut Manager<S>,
    runner: &Arc<Runner>,
    timing: &mut PassTiming,
) -> Result<()> {
    if coordinator.recovering.is_some() {
        coordinator.expire_deploy_hold(now())?;
    }
    if coordinator.recovering.is_some() && recovery.task.is_none() && retry.due(Instant::now()) {
        *recovery = recover(
            coordinator,
            runner,
            Arc::clone(&recovery.docker_calls),
            recovery.reported_calls,
        )?;
    }
    if recovery.task.is_some() {
        let ledger = &coordinator.state.ledger;
        note_local_cleanup(
            &mut coordinator.state.jobs,
            runner,
            ledger
                .running()
                .iter()
                .chain(ledger.frozen())
                .map(|admission| admission.id.to_string()),
        );
    }
    let checked = coordinator.recovery_checked;
    if let Err(error) = settle_recovery(recovery, coordinator, runner) {
        retry.finish("startup recovery", Err(error), Instant::now())?;
        // A completed pass is progress even if there were no attempts to count.
        // No progress is published merely for waiting or starting another pass.
        crate::Startup::report(
            &coordinator.root,
            "reconcile Docker retry",
            retry.failures(),
        );
    } else {
        let calls = recovery.docker_calls.load(Ordering::Relaxed);
        if calls > recovery.reported_calls && coordinator.recovering.is_some() {
            recovery.reported_calls = calls;
            crate::Startup::report(&coordinator.root, "reconcile Docker calls", Some(calls));
        } else {
            report_reconcile(
                &coordinator.root,
                checked,
                coordinator.recovery_checked,
                coordinator.recovering,
            );
        }
    }
    timing.mark("recovery");
    Ok(())
}

pub(crate) fn report_reconcile(
    root: &Path,
    previous: Option<usize>,
    checked: Option<usize>,
    total: Option<usize>,
) {
    if let Some((checked, total)) = checked.filter(|&n| Some(n) != previous).zip(total) {
        crate::Startup::report(root, "reconcile", Some(checked.min(total)));
    }
}

pub(crate) fn join(task: JoinHandle<Result<Attempt>>) -> Result<Attempt> {
    task.join()
        .map_err(|_panic| anyhow::anyhow!("attempt operation panicked"))?
}

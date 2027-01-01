//! Runs independent upkeep and schedules manager maintenance passes.
//! Separates sampling and blocking upkeep from socket handling and poll deadlines.

use super::{
    fs, maintenance_guard, mpsc, now, respond_parsed, std_instant, switch_guard, Arc, AtomicBool,
    Duration, ForgePolling, Instant, JoinHandle, Manager, Ordering, PassTiming, Path, PathBuf,
    Result, Runner, SocketAcceptor, SqliteStore, Store, Switch, UnixListener, UpkeepTiming,
};

#[cfg(test)]
pub(crate) fn start_upkeep(
    coordinator: &Manager<SqliteStore>,
    runner: &Arc<Runner>,
    upkeep: &mut Option<JoinHandle<Result<()>>>,
    due: bool,
    idle: bool,
    retention_ready: bool,
) {
    start_upkeep_with_stop(
        coordinator,
        runner,
        upkeep,
        due,
        idle,
        retention_ready,
        None,
    );
}

pub(super) fn start_upkeep_with_stop(
    coordinator: &Manager<SqliteStore>,
    runner: &Arc<Runner>,
    upkeep: &mut Option<JoinHandle<Result<()>>>,
    due: bool,
    idle: bool,
    retention_ready: bool,
    stop: Option<&Arc<AtomicBool>>,
) {
    // Drain per-attempt calls before maintenance, which also polls. Never race two
    // writers of one attempt's files, and never sweep a compose project being built.
    if !due || !idle || upkeep.is_some() || coordinator.job_image_apply.strong_count() != 0 {
        return;
    }
    let timing = UpkeepTiming::start("build log expiry");
    crate::build_log::expire(coordinator, now());
    timing.finish(0);
    let runner = Arc::clone(runner);
    let root = coordinator.root.clone();
    let protected = coordinator.image_checks.protected();
    let projects = coordinator.image_checks.projects(&coordinator.state.jobs);
    let lock = Arc::clone(&coordinator.admission_lock);
    let stop = stop.cloned();
    *upkeep = Some(wrq_runner::spawn_named("runner-upkeep", move || {
        let timing = UpkeepTiming::start("runner upkeep");
        let run = || match maintenance_guard(&lock) {
            Ok(guard) => {
                let acquired = Instant::now();
                let mut steps = UpkeepTiming::steps("runner upkeep");
                let result = runner
                    .maintain_with_builds_observed(protected.as_ref(), &projects, |name| {
                        steps.step(name);
                    })
                    .and_then(|()| {
                        let configured = runner.configured_images()?;
                        let mut retention = runner.config().clone();
                        retention.image_names.clone_from(&configured);
                        crate::image_retention::run_when_safe(
                            &root,
                            &crate::switch::running_version(),
                            &retention,
                            now(),
                            retention_ready,
                        );
                        steps.step("configured image retention check");
                        Ok(())
                    });
                drop(guard);
                (
                    result.map_err(anyhow::Error::from),
                    acquired.elapsed().as_millis(),
                )
            }
            Err(error) => (Err(error), 0),
        };
        let (result, lock_ms) = if let Some(stop) = &stop {
            wrq_runner::sweep_reads(stop, run)
        } else {
            run()
        };
        timing.finish(lock_ms);
        result
    }));
}

pub(crate) fn poll_version_builds(
    coordinator: &mut Manager<SqliteStore>,
    quota: &wrq_core::BuildQuota,
    task: &mut Option<crate::version_build_service::Builds>,
    next_poll: &mut Instant,
    database: &crate::version_build_service::BuildStore,
) {
    use crate::version_build_service::{prepare, Builds};
    if let Some(builds) = task {
        builds.process(coordinator, quota);
        if builds.finished() {
            if let Some(Err(error)) = task.take().map(Builds::finish) {
                eprintln!("wrq: runner version build: {error}");
            }
        }
    } else if std_instant() >= *next_poll {
        *next_poll = std_instant() + Duration::from_secs(1);
        *task = Some(Builds::start(
            &coordinator.root,
            Arc::clone(database),
            |id, build, tree, stop, update| {
                prepare(id, build, tree, stop, Path::new("git"), update)
            },
        ));
    }
}

pub(crate) fn open_store_with_image_schedule(
    root: &Path,
    ledger: &Path,
    running: &str,
    names: &[String],
) -> Result<SqliteStore> {
    switch_guard::startup_step(root, "image retention schedule");
    crate::image_retention::observe_configured(root, running, names)?;
    switch_guard::startup_step(root, "ledger open");
    let store = SqliteStore::open_with_steps(ledger, |step, count| {
        switch_guard::startup_progress(root, step, count);
    })?;
    switch_guard::startup_step(root, "version-history import");
    store.import_versions(root, running)?;
    Ok(store)
}

pub(crate) fn sqlite_maintenance_tick(
    root: &Path,
    task: &mut Option<JoinHandle<()>>,
    at: &mut Instant,
    interval: Duration,
) {
    if std_instant().saturating_duration_since(*at) < interval
        || task.as_ref().is_some_and(|t| !t.is_finished())
    {
        return;
    }
    if let Some(previous) = task.take() {
        let _finished = previous.join();
    }
    let database = root.join("state.sqlite");
    *task = Some(wrq_runner::spawn_named("state-upkeep", move || {
        let timing = UpkeepTiming::start("SQLite upkeep");
        if let Err(error) = crate::store::maintain_sqlite(&database) {
            eprintln!("wrq: state.sqlite maintenance failed: {error:#}");
        }
        timing.finish(0);
    }));
    *at = std_instant();
}

pub(super) fn poll_combined_http<S: Store>(
    http: &mut Option<crate::http::HttpServer>,
    coordinator: &mut Manager<S>,
    runner: &wrq_runner::Runner,
    shutdown: &AtomicBool,
    timing: &mut PassTiming,
) -> Result<bool> {
    if let Some(http) = http {
        http.poll_bounded(coordinator)?;
        http.poll_update(coordinator, runner);
        http.poll_fleet_restart(coordinator, None, shutdown);
        timing.add_requests(http.take_request_costs());
    }
    Ok(shutdown.load(Ordering::Relaxed))
}

#[expect(
    clippy::too_many_arguments,
    reason = "the idle wait services both existing request channels"
)]
pub(crate) fn wait_for_tick<S: Store>(
    http: &mut Option<crate::http::HttpServer>,
    coordinator: &mut Manager<S>,
    duration: Duration,
    wake: &mpsc::Receiver<()>,
    wake_send: &mpsc::Sender<()>,
    acceptor: &SocketAcceptor,
    runner: &Runner,
    snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
) -> Result<()> {
    wait_for_tick_with_clock(
        http,
        coordinator,
        duration,
        wake,
        wake_send,
        acceptor,
        runner,
        snapshots,
        std_instant,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "the idle wait services both channels and accepts a clock for tests"
)]
pub(crate) fn wait_for_tick_with_clock<S: Store>(
    http: &mut Option<crate::http::HttpServer>,
    coordinator: &mut Manager<S>,
    duration: Duration,
    wake: &mpsc::Receiver<()>,
    wake_send: &mpsc::Sender<()>,
    acceptor: &SocketAcceptor,
    runner: &Runner,
    snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
    now: impl Fn() -> Instant,
) -> Result<()> {
    let deadline = now() + duration;
    while let Some(remaining) = deadline.checked_duration_since(now()) {
        if runner.exit_wake_pending().swap(false, Ordering::AcqRel) {
            break;
        }
        if wake.recv_timeout(remaining).is_err() {
            break;
        }
        if runner.exit_wake_pending().swap(false, Ordering::AcqRel) {
            break;
        }
        if coalesce_wakes_with_clock(wake, wake_send, deadline, &now) {
            if let Some(http) = http {
                http.poll_bounded(coordinator)?;
            }
            let mut count = 0;
            while count < 64 {
                match acceptor.receive.try_recv() {
                    Ok((socket, request)) => {
                        respond_parsed(
                            coordinator,
                            &|job, after| Ok(runner.log_page(&job.attempt_id(), after)?),
                            socket,
                            &request,
                            &|coordinator| {
                                crate::http::publish_list_snapshot(snapshots, coordinator)
                            },
                        );
                        count += 1;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        anyhow::bail!("socket acceptor stopped")
                    }
                }
            }
            if count == 64 {
                let _sent = wake_send.send(());
            }
        }
    }
    Ok(())
}

pub(crate) fn coalesce_wakes(
    wake: &mpsc::Receiver<()>,
    wake_send: &mpsc::Sender<()>,
    deadline: Instant,
) -> bool {
    coalesce_wakes_with_clock(wake, wake_send, deadline, Instant::now)
}

fn coalesce_wakes_with_clock(
    wake: &mpsc::Receiver<()>,
    wake_send: &mpsc::Sender<()>,
    deadline: Instant,
    now: impl Fn() -> Instant,
) -> bool {
    for _ in 0..64 {
        if wake.try_recv().is_err() || now() >= deadline {
            break;
        }
    }
    if now() >= deadline {
        let _sent = wake_send.send(());
        false
    } else {
        true
    }
}

pub(crate) fn maintenance_due<S: Store>(
    upkeep: &mut Option<JoinHandle<Result<()>>>,
    maintenance: &mut Instant,
    interval: Duration,
    retry: &mut crate::docker_retry::DockerRetry,
    coordinator: &mut Manager<S>,
) -> Result<bool> {
    let at = std_instant();
    if let Some(task) = upkeep.take_if(|task| task.is_finished()) {
        let result = task
            .join()
            .map_err(|_panic| anyhow::anyhow!("maintenance panicked"))?;
        if retry.finish("maintenance", result, at)? {
            coordinator.retain_archives()?;
            *maintenance = std_instant();
        }
    }
    Ok(upkeep.is_some()
        || (retry.due(at) && std_instant().saturating_duration_since(*maintenance) >= interval))
}

/// The end of a drained service. A stop wins over a switch; a switch keeps the socket file and the
/// listener for the new version, and a stop removes the socket.
pub(super) fn finish<S: Store>(
    coordinator: &mut Manager<S>,
    root: &Path,
    socket: &Path,
    listener: UnixListener,
    shutdown: &AtomicBool,
) -> Result<Option<Switch>> {
    if let Some(version) = coordinator.take_switch(shutdown) {
        return Ok(Some(Switch::new(root, version, listener)));
    }
    fs::remove_file(socket)?;
    Ok(None)
}

/// Sample the containers' usage on a thread of its own, once a second, for as long as the service
/// holds the runner: a slow listing or cgroup read delays no exit and no admission, because
/// the polls only read what the last sample kept. The sampler bounds how long it waits for its
/// inventory and each pass's job reads; the underlying calls may finish later.
pub(crate) fn sample_apart(
    runner: &Arc<Runner>,
    load: Option<crate::runner_quic::load::Publisher>,
) {
    sample_apart_with(runner, PathBuf::from("/proc"), Runner::sample_stats, load);
    run_periodically("quota-reaper", runner, Runner::reap_cpu_quotas);
}

pub(crate) fn sample_apart_with(
    runner: &Arc<Runner>,
    proc: PathBuf,
    containers: impl Fn(&Runner) + Send + 'static,
    load: Option<crate::runner_quic::load::Publisher>,
) {
    run_periodically("host-load", runner, move |runner| {
        let online_cpus = runner.sample_cpu_load(&proc);
        if let Some(load) = &load {
            load.send_replace(Arc::new(runner.cpu_load_sample()));
        }
        runner.sample_cpu_pressure(&proc, online_cpus);
    });
    run_periodically("sampler", runner, containers);
}

fn run_periodically(name: &str, runner: &Arc<Runner>, run: impl Fn(&Runner) + Send + 'static) {
    let runner = Arc::downgrade(runner);
    wrq_runner::spawn_named(name, move || {
        while let Some(runner) = runner.upgrade() {
            run(&runner);
            drop(runner);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(wrq_runner::POLL_EVERY_MS));
        }
    });
}

/// The disk measurement and CI poll of one pass: neither runs while startup reconciles.
pub(super) fn watch(
    coordinator: &mut Manager<SqliteStore>,
    runner: &Arc<Runner>,
    disk: &mut DiskWatch,
    forge: &mut dyn ForgePolling,
    reconciling: bool,
) {
    if !reconciling {
        coordinator.state.ledger.cpu_pressure = runner.cpu_pressure();
        let (loads, end) = runner.cpu_load_sample();
        coordinator.state.ledger.note_load_sample_end(end);
        observe_cpu_loads(coordinator, loads, now());
        measure_disk(coordinator, runner, disk);
        forge.step(coordinator, now());
    }
}

pub(crate) fn observe_cpu_loads<S: Store>(
    coordinator: &mut Manager<S>,
    loads: wrq_core::CpuLoads,
    now_ms: u64,
) {
    let ledger = &mut coordinator.state.ledger;
    let before = (ledger.brake_totals(), ledger.overbooking_totals());
    ledger.observe_cpu_loads(loads, now_ms);
    ledger.record_overbooking(now_ms);
    coordinator.unsaved |= (ledger.brake_totals(), ledger.overbooking_totals()) != before;
}

/// The last disk measurement and the thread taking the next one.
#[derive(Default)]
pub(crate) struct DiskWatch {
    at: Option<Instant>,
    task: Option<JoinHandle<(Vec<wrq_core::DiskSpace>, Option<wrq_core::DiskWriteReading>)>>,
}

/// Hand the ledger what the last measurement found and start the next one every five seconds. It
/// runs on a thread: `df` and `docker info` on a loaded host must not stall the socket.
fn measure_disk<S: Store>(
    coordinator: &mut Manager<S>,
    runner: &Arc<Runner>,
    watch: &mut DiskWatch,
) {
    if let Some(task) = watch.task.take_if(|task| task.is_finished()) {
        if let Ok((disk, writes)) = task.join() {
            coordinator.state.ledger.observe_disk(disk);
            coordinator.state.ledger.observe_disk_writes(writes, now());
        } else {
            coordinator.state.ledger.observe_disk_writes(None, now());
        }
    }
    let at = std_instant();
    if watch.task.is_none()
        && watch
            .at
            .is_none_or(|last| at.saturating_duration_since(last) >= Duration::from_secs(5))
    {
        let runner = Arc::clone(runner);
        watch.task = Some(wrq_runner::spawn_named("disk-watch", move || {
            (runner.disk_space(), runner.disk_write_reading())
        }));
        watch.at = Some(at);
    }
}

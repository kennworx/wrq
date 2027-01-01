//! One serialized queue and independent per-attempt Docker calls. A local socket is used only by
//! vm inside the runner container; clients keep the existing Docker-context authentication.
use crate::forge_adapter::{ForgeLifecycle, ForgePolling, ForgeStartup, Forgejo, StartFence};
use crate::sample_store::SqliteSampleStore;
use crate::switch_guard::{self, Armed};
use crate::upkeep_journal::Timing as UpkeepTiming;
use crate::{
    controls::Step, ArchiveLimits, Manager, Reload, Request, Response, SqliteStore, Store, Switch,
};
use anyhow::{Context, Result};
use fs2::FileExt;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use wrq_core::{HostConfig, JobFile};
use wrq_runner::{clock::std_instant, Attempt, Phase, RunRequest, Runner, RunnerConfig};

mod shutdown;
pub use shutdown::ServiceShutdown;
mod background;
pub(crate) use background::Background;
mod socket;
pub use socket::proxy;
pub(crate) use socket::{
    error_response, read_line, respond_parsed, write_response, SocketAcceptor,
};
#[cfg(test)]
pub(crate) use socket::{slow_verb, timed_verb};
mod maintenance;
#[cfg(test)]
pub(crate) use maintenance::start_upkeep;
pub(crate) use maintenance::{
    coalesce_wakes, maintenance_due, open_store_with_image_schedule, poll_version_builds,
    sample_apart, sqlite_maintenance_tick, wait_for_tick, DiskWatch,
};
use maintenance::{finish, poll_combined_http, start_upkeep_with_stop, watch};
#[cfg(test)]
pub(crate) use maintenance::{observe_cpu_loads, sample_apart_with, wait_for_tick_with_clock};
mod recovery;
use recovery::recover;
pub(crate) use recovery::{advance_startup, join, Recovery};
#[cfg(test)]
pub(crate) use recovery::{report_reconcile, settle_recovery};
mod admission;
#[cfg(test)]
pub(crate) use admission::tick_with_load;
#[cfg(test)]
use admission::{admission_blocker, request_local_start_proofs};
pub(crate) use admission::{admission_guard, maintenance_guard, tick, AdmissionWait};
use admission::{note_local_cleanup, requeue_prepared_start, RetryPreparedStart};
mod start;
#[cfg(test)]
pub(crate) use start::model_expansion;
pub(crate) use start::{
    admitted_container_job, observe_running, observe_start_images, poll_due, start_job,
};
use start::{observe, start_local_job};

#[cfg(test)]
#[path = "tests/service_start_tests.rs"]
mod start_tests;

#[cfg(test)]
#[path = "tests/service_image_use_tests.rs"]
mod image_use_tests;

pub(crate) struct PassTiming {
    started: Instant,
    previous: Instant,
    stages: Vec<(&'static str, Duration)>,
    requests: Vec<String>,
}

impl PassTiming {
    pub(crate) fn new() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            previous: now,
            stages: Vec::new(),
            requests: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_started(started: Instant) -> Self {
        Self {
            started,
            previous: started,
            stages: Vec::new(),
            requests: Vec::new(),
        }
    }

    pub(crate) fn mark(&mut self, stage: &'static str) {
        let now = Instant::now();
        self.stages.push((stage, now.duration_since(self.previous)));
        self.previous = now;
    }

    pub(crate) fn mark_request(&mut self, request: Option<String>) {
        self.mark("request");
        if let Some(detail) = request {
            let elapsed = self
                .stages
                .last()
                .map_or(0, |(_, duration)| duration.as_millis());
            self.requests
                .push(format!("socket {detail} elapsed_ms={elapsed}"));
        }
    }

    pub(crate) fn add_requests(&mut self, requests: Vec<String>) {
        self.requests.extend(requests);
    }

    pub(crate) fn line(&self, elapsed: Duration) -> Option<String> {
        let requests =
            (!self.requests.is_empty()).then(|| format!("requests=[{}]", self.requests.join("; ")));
        slow_pass(elapsed, &self.stages, requests.as_deref())
    }
}

pub(crate) fn slow_pass(
    elapsed: Duration,
    stages: &[(&str, Duration)],
    request: Option<&str>,
) -> Option<String> {
    (elapsed > Duration::from_secs(5)).then(|| {
        let stages: Vec<_> = stages
            .iter()
            .map(|(name, duration)| format!("{name}={}ms", duration.as_millis()))
            .collect();
        format!(
            "wrq: slow observe loop elapsed_ms={} waited_on={}{}",
            elapsed.as_millis(),
            stages.join(","),
            request.map_or_else(String::new, |detail| format!(" {detail}"))
        )
    })
}

impl Drop for PassTiming {
    fn drop(&mut self) {
        if let Some(message) = self.line(self.started.elapsed()) {
            eprintln!("{message}");
        }
    }
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static TEST_NOW: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn now() -> u64 {
    now_unix().as_millis()
}

pub(crate) fn now_unix() -> wrq_core::UnixMillis {
    #[cfg(test)]
    if let Some(now) = TEST_NOW.get() {
        return wrq_core::UnixMillis::from_millis(now);
    }
    wrq_runner::clock::now_unix()
}

/// Maximum time between service passes when no request or exit wakes the loop.
const TICK_WAIT: Duration = Duration::from_millis(100);

/// How long a stop waits for in-flight calls. The runner's unit gives the container a `StopTimeout`
/// of 300 s, which leaves this a wide margin to mark the jobs, save the ledger and exit.
const DRAIN: Duration = Duration::from_secs(100);

/// Name the service's calling thread, which the OS started rather than Rust's thread builder.
pub(crate) fn name_tick() {
    #[cfg(target_os = "linux")]
    let _named = fs::write("/proc/thread-self/comm", "tick");
}

/// Serve until shutdown. The process lock excludes another coordinator using this storage.
/// Only the coordinator process owns job mutations; stopping it leaves sibling containers alive.
/// Returns the switch to make when a `reload` found a newer version in the volume: the service has
/// stopped as for a shutdown and the caller `exec`s the new binary.
pub fn serve(
    root: &Path,
    config: HostConfig,
    runner_config: RunnerConfig,
    grace_ms: u64,
    limits: ArchiveLimits,
    shutdown: &Arc<AtomicBool>,
    reload: Option<&Reload<'_>>,
) -> Result<Option<Switch>> {
    fs::create_dir_all(root)?;
    switch_guard::queue_startup_diagnostic(root, "claim");
    let claimed = claim(root)?;
    let _ownership = claimed.0.try_clone()?;
    let working = crate::update_startup::working_path(root)?;
    check_coordinator_storage(root, working.as_deref())?;
    crate::usage::begin();
    name_tick();
    // A version a switch started goes back to the one before it if it is not ready in time or cannot
    // start the service.
    let running = crate::switch::running_version();
    let update = crate::update_apply::OpenApply::for_target(root, &running)?;
    // For an isolated start the launcher settles failure against the right side of the rename.
    let armed = if working.is_some() {
        None
    } else {
        update
            .as_ref()
            .map(|open| open.armed(root))
            .or_else(Armed::from_env)
    };
    // Keep the separate apply health watchdog. The updated Linux launcher owns the
    // ordinary reload timeout; direct starts and older launchers retain the fixed timer.
    let supervised = crate::handover::supervised();
    let configured = update
        .as_ref()
        .and(config.update.as_ref())
        .and_then(|config| config.health_secs);
    let interval = configured.map_or_else(switch_guard::ready_interval, |secs| {
        Duration::from_secs(secs.get())
    });
    if working.is_some() && update.is_some() {
        switch_guard::watch_isolated_apply(root, interval);
    } else if let Some(armed) = armed.as_ref().filter(|_| update.is_some() || !supervised) {
        let _watch = armed.clone().watch_with(root, interval, update.is_some());
    }
    let ended = (|| {
        switch_guard::queue_startup_diagnostic(root, "initialize service");
        switch_guard::queue_startup_diagnostic(root, "HTTP bind");
        let listener = std::net::TcpListener::bind(
            std::env::var("WRQ_HTTP_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into()),
        )?;
        let replay = crate::replay_listener::configured()?;
        let http = match working {
            Some(path) => HttpStartup::Passive(listener, replay, path),
            None => HttpStartup::Active(Some(start_http(root, &runner_config, listener, replay)?)),
        };
        serve_inner_with_poll(
            root,
            config,
            runner_config,
            grace_ms,
            limits,
            Duration::from_secs(180),
            shutdown,
            reload,
            http,
            wrq_runner::POLL_EVERY_MS,
            Some(claimed),
            #[cfg(test)]
            None,
            #[cfg(test)]
            None,
        )
    })();
    Armed::settle_service(armed.as_ref(), root, ended)
}

pub(crate) enum HttpStartup {
    Active(Option<crate::http::HttpServer>),
    Passive(
        std::net::TcpListener,
        Option<std::net::TcpListener>,
        std::path::PathBuf,
    ),
}

#[cfg(test)]
impl From<Option<crate::http::HttpServer>> for HttpStartup {
    fn from(http: Option<crate::http::HttpServer>) -> Self {
        Self::Active(http)
    }
}

fn open_local_runner(
    root: &Path,
    config: RunnerConfig,
    coordinator: &mut Manager<SqliteStore>,
) -> Result<Arc<Runner>> {
    switch_guard::startup_step(root, "runner open");
    let runner = Arc::new(Runner::open_combined(root, config)?);
    coordinator.local_runner = Some(Arc::clone(&runner));
    coordinator
        .retention_policies
        .insert(runner.config().host.clone(), runner.config().into());
    sample_apart(&runner, None);
    Ok(runner)
}

fn attach_http(
    server: Option<&crate::http::HttpServer>,
    runner: &Arc<Runner>,
    coordinator: &Manager<SqliteStore>,
) -> Result<Arc<std::sync::Mutex<crate::http::ListSnapshots>>> {
    if let Some(server) = server {
        server.attach_live_runner(runner);
        server.set_auth(coordinator.state.ledger.config().auth.clone())?;
    }
    Ok(crate::http::list_snapshots(server, &runner.config().host))
}

fn start_http(
    root: &Path,
    runner: &RunnerConfig,
    listener: std::net::TcpListener,
    replay: Option<std::net::TcpListener>,
) -> Result<crate::http::HttpServer> {
    crate::http::HttpServer::from_listener(
        listener,
        root,
        &runner.host,
        crate::http::ListSnapshots::shared(&runner.host),
        Arc::new(crate::http_attempt_log::LocalHistory::new(
            root.to_path_buf(),
            runner.host.clone(),
            runner.into(),
        )),
    )?
    .with_replay(replay)
}

// HTTP startup, apply recovery and manager startup can all write SQLite. Check every
// store before any of them run, while holding the coordinator's directory lock.
pub(crate) fn check_coordinator_storage(root: &Path, working: Option<&Path>) -> Result<()> {
    let ledger = root.join("state.sqlite");
    SqliteStore::check_existing_schema(working.unwrap_or(&ledger))?;
    SqliteSampleStore::check_existing_schema(&root.join(crate::sample_store::FILE))?;
    // The pool manager also caches remote attempts under attempts/.
    Runner::check_combined_storage(root)?;
    Ok(())
}

/// Take the state directory lock without touching the socket.
pub(crate) fn lock_state(root: &Path) -> Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("coordinator.lock"))?;
    lock.try_lock_exclusive()
        .context("another coordinator owns this state directory")?;
    Ok(lock)
}

/// Take the state directory lock and the socket. The kernel frees a dead process's lock, and a
/// socket file it left behind is replaced. A version switch takes its predecessor's socket instead.
pub(crate) fn claim(root: &Path) -> Result<(fs::File, UnixListener, std::path::PathBuf)> {
    let lock = lock_state(root)?;
    let path = root.join("coordinator.sock");
    // A version switch hands its socket over, with the requests waiting on it.
    let listener = if let Some(listener) = crate::switch::handed_over() {
        listener
    } else {
        if path.exists() {
            fs::remove_file(&path)?;
        }
        UnixListener::bind(&path)?
    };
    listener.set_nonblocking(true)?;
    Ok((lock, listener, path))
}

#[expect(
    clippy::too_many_arguments,
    reason = "service dependencies and test maintenance interval are explicit"
)]
#[cfg(test)]
pub(crate) fn serve_inner(
    root: &Path,
    config: HostConfig,
    runner_config: RunnerConfig,
    grace_ms: u64,
    limits: ArchiveLimits,
    maintenance_interval: Duration,
    shutdown: &Arc<AtomicBool>,
    reload: Option<&Reload<'_>>,
    http: Option<crate::http::HttpServer>,
) -> Result<Option<Switch>> {
    serve_inner_with_poll(
        root,
        config,
        runner_config,
        grace_ms,
        limits,
        maintenance_interval,
        shutdown,
        reload,
        http,
        wrq_runner::POLL_EVERY_MS,
        None,
        #[cfg(test)]
        None,
        #[cfg(test)]
        None,
    )
}

#[cfg(test)]
pub(crate) type LoopFixture = Box<dyn FnOnce(&mut Manager<SqliteStore>)>;

#[cfg(test)]
pub(crate) struct LoopPause {
    pub(crate) fixture: Option<LoopFixture>,
    pub(crate) after_end: Option<&'static str>,
    pub(crate) entered: mpsc::Sender<()>,
    pub(crate) release: mpsc::Receiver<()>,
}

#[cfg(test)]
impl LoopPause {
    fn prepare(pause: &mut Option<Self>, coordinator: &mut Manager<SqliteStore>) {
        if let Some(fixture) = pause.as_mut().and_then(|pause| pause.fixture.take()) {
            fixture(coordinator);
        }
    }

    fn park_at(pause: &mut Option<Self>, after_tick: Option<&crate::State>) {
        let reached = pause
            .as_ref()
            .is_some_and(|pause| match (pause.after_end, after_tick) {
                (None, None) => true,
                (Some(id), Some(state)) => state
                    .jobs
                    .get(id)
                    .is_some_and(|job| job.phase == Phase::Ended),
                _ => false,
            });
        if reached {
            let pause = pause.take().expect("scheduled loop pause");
            let _sent = pause.entered.send(());
            if after_tick.is_some() {
                let _released = pause.release.recv();
            } else {
                let _released = pause.release.recv_timeout(Duration::from_secs(3));
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "the poll interval and lifecycle stages are explicit for service tests"
)]
pub(crate) fn serve_inner_with_poll(
    root: &Path,
    config: impl Into<ForgeStartup<HostConfig>>,
    runner_config: RunnerConfig,
    grace_ms: u64,
    limits: ArchiveLimits,
    maintenance_interval: Duration,
    shutdown: &Arc<AtomicBool>,
    reload: Option<&Reload<'_>>,
    http: impl Into<HttpStartup>,
    poll_every_ms: u64,
    preflighted_claim: Option<crate::update_startup::Claim>,
    #[cfg(test)] injected_snapshots: Option<Arc<std::sync::Mutex<crate::http::ListSnapshots>>>,
    #[cfg(test)] mut loop_hook: Option<LoopPause>,
) -> Result<Option<Switch>> {
    let poll_interval = Duration::from_millis(poll_every_ms);
    let started = std_instant();
    let running = crate::switch::running_version();
    let interval = switch_guard::ready_interval();
    let (mut http, isolated) = match http.into() {
        HttpStartup::Active(http) => (http, None),
        HttpStartup::Passive(listener, replay, path) => (None, Some((listener, replay, path))),
    };
    let working = isolated.as_ref().map(|(_, _, path)| path.as_path());
    let crate::update_startup::Startup {
        lock: _lock,
        listener,
        path,
        apply,
        mut coordinator,
    } = crate::update_startup::open_at(
        root,
        &running,
        &runner_config,
        config.into(),
        grace_ms,
        preflighted_claim,
        working,
    )?;
    let sampling = crate::thread_cpu::start(crate::thread_cpu::INTERVAL);
    coordinator.job_image_task.use_shutdown(shutdown);
    coordinator.local_host = Some(runner_config.host.clone());
    let topology_changed = coordinator.state.ledger.topology() != runner_config.topology.as_ref();
    coordinator.unsaved |= topology_changed;
    coordinator.urgent_unsaved |= topology_changed;
    coordinator
        .state
        .ledger
        .observe_topology(runner_config.topology.clone());
    coordinator.limits = limits;
    coordinator.config_path = reload.map(|reload| reload.path.clone());
    let runner = open_local_runner(root, runner_config, &mut coordinator)?;
    // Ordinary startups answer during Docker recovery. Isolated starts keep both listeners
    // passive until recovery is complete and the service owns a store at the final path.
    let cap = coordinator.limits.compressed.saturating_mul(4).div_ceil(3) + 1024 * 1024;
    switch_guard::startup_progress(root, "reconcile", Some(0));
    let mut recovery = recover(&mut coordinator, &runner, Arc::default(), 0)?;
    let mut recovery_retry = crate::docker_retry::DockerRetry::default();
    let mut announced = false;
    if let Some((tcp, replay, working)) = isolated {
        let Some(published) = publish_after_recovery(
            coordinator,
            &runner,
            &mut recovery,
            apply.as_ref(),
            &working,
            shutdown,
        )?
        else {
            return Ok(None);
        };
        coordinator = published;
        crate::update_startup::announce(root, &mut announced, apply.as_ref(), &mut coordinator)?;
        http = Some(start_http(root, runner.config(), tcp, replay)?);
    }
    let snapshots = attach_http(http.as_ref(), &runner, &coordinator)?;
    #[cfg(test)]
    let snapshots = injected_snapshots.unwrap_or(snapshots);
    #[cfg(test)]
    LoopPause::prepare(&mut loop_hook, &mut coordinator);
    coordinator.list_snapshots = Some(Arc::clone(&snapshots));
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    if let Some(sampling) = &sampling {
        sampling.record_usage(crate::runner_usage::Recorder::new(
            root,
            &snapshots.lock().unwrap(),
        ));
    }
    let _allocation_recorder = crate::allocation_recorder::start(
        root.join(crate::sample_store::FILE),
        runner.config().host.clone(),
        &snapshots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let (wake_send, wake_receive) = if let Some(http) = &mut http {
        (http.wake_sender(), http.take_wake())
    } else {
        mpsc::channel()
    };
    runner.set_exit_wake(wake_send.clone());
    let acceptor = SocketAcceptor::with_wake(
        listener,
        cap,
        Duration::from_secs(5),
        &snapshots,
        wake_send.clone(),
    );
    #[cfg(test)]
    LoopPause::park_at(&mut loop_hook, None);
    let mut tasks = BTreeMap::<String, JoinHandle<Result<Attempt>>>::new();
    // The first round is due immediately; later rounds are spaced by the poll interval.
    let mut polled = None;
    // Maintenance polls every attempt and talks to Docker, so it runs on its own thread: a slow
    // Docker never keeps this loop from answering a request.
    let mut upkeep = None::<JoinHandle<Result<()>>>;
    let mut maintenance = std_instant();
    let mut maintenance_retry = crate::docker_retry::DockerRetry::default();
    let mut sqlite_maintenance = None::<JoinHandle<()>>;
    let mut sqlite_maintenance_at = std_instant();
    let mut metric_maintenance_at = wrq_core::UnixMillis::default();
    let mut metric_maintenance = None;
    let mut disk = DiskWatch::default();
    let mut forge = coordinator.forge.poller();
    let mut image_recording = crate::update_startup::ImageRecording::default();
    let mut image_sweep = crate::image_sweep::ImageSweep::default();
    let mut version_builds: Option<crate::version_build_service::Builds> = None;
    let mut updates = crate::update::Updates::default();
    let mut automatic = crate::autoupdate::ApplyLoop::default();
    if let Some(server) = &http {
        updates.checks = server.update_checks();
    }
    let mut version_poll = std_instant();
    let version_store = crate::version_build_service::BuildStore::default();
    while !coordinator.stopping(
        shutdown,
        image_recording.blocks_switch()
            || http
                .as_ref()
                .is_some_and(crate::http::HttpServer::update_reply_pending),
    ) {
        let mut timing = PassTiming::new();
        advance_startup(
            &mut recovery,
            &mut recovery_retry,
            &mut coordinator,
            &runner,
            &mut timing,
        )?;
        let reconciling = crate::update_startup::announce(
            root,
            &mut announced,
            apply.as_ref(),
            &mut coordinator,
        )?;
        image_recording.tick(
            root,
            runner.config(),
            announced,
            coordinator.switching_to.is_some(),
            Instant::now(),
        );
        watch(
            &mut coordinator,
            &runner,
            &mut disk,
            forge.as_mut(),
            reconciling,
        );
        timing.mark("watch");
        outside_job_image_apply(&mut coordinator, |coordinator| {
            if reload.is_some_and(Reload::take) {
                coordinator.reload_on_signal();
            }
        });
        if poll_combined_http(&mut http, &mut coordinator, &runner, shutdown, &mut timing)? {
            break;
        }
        timing.mark("reload_and_http");
        timing.mark_request(poll_socket(
            &acceptor.receive,
            &mut coordinator,
            &runner,
            &snapshots,
        )?);
        if reconciling {
            crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
            timing.mark("publish_list");
            wait_for_tick(
                &mut http,
                &mut coordinator,
                TICK_WAIT,
                &wake_receive,
                &wake_send,
                &acceptor,
                &runner,
                &snapshots,
            )?;
            continue;
        }
        outside_job_image_apply(&mut coordinator, |coordinator| {
            image_sweep.tick_when_ready(
                &runner,
                root,
                std_instant().saturating_duration_since(started),
                interval,
                Some(coordinator.state.ledger.config()),
                Some(&coordinator.image_checks),
            );
        });
        coordinator.state.ledger.image_report = runner.image_report();
        runner.poll_state_volume(root);
        coordinator.state.ledger.state_volume = runner.state_volume_size();
        let due = maintenance_due(
            &mut upkeep,
            &mut maintenance,
            maintenance_interval,
            &mut maintenance_retry,
            &mut coordinator,
        )?;
        timing.mark("maintenance");
        crate::sample_store::maintain(
            &coordinator,
            now_unix(),
            &mut metric_maintenance_at,
            &mut metric_maintenance,
        );
        sqlite_maintenance_tick(
            root,
            &mut sqlite_maintenance,
            &mut sqlite_maintenance_at,
            Duration::from_secs(300),
        );
        tick(
            &mut coordinator,
            &runner,
            &mut tasks,
            &mut polled,
            !due,
            poll_interval,
        )?;
        timing.mark("observe_and_admit");
        #[cfg(test)]
        LoopPause::park_at(&mut loop_hook, Some(&coordinator.state));
        updates.poll(&mut automatic, &mut coordinator, &runner, &running);
        poll_version_builds(
            &mut coordinator,
            &runner.config().build,
            &mut version_builds,
            &mut version_poll,
            &version_store,
        );
        start_upkeep_with_stop(
            &coordinator,
            &runner,
            &mut upkeep,
            due,
            tasks.is_empty(),
            image_recording
                .retention_ready(std_instant().saturating_duration_since(started) >= interval),
            Some(shutdown),
        );
        crate::http::publish_list_snapshot_if_due(&snapshots, &mut coordinator);
        timing.mark("publish_list");
        wait_for_tick(
            &mut http,
            &mut coordinator,
            poll_interval.min(TICK_WAIT),
            &wake_receive,
            &wake_send,
            &acceptor,
            &runner,
            &snapshots,
        )?;
        timing.mark("sleep");
    }
    coordinator.job_image_task.stop_and_join();
    drop(image_sweep);
    let listener = acceptor.stop(|socket, request| {
        respond_parsed(
            &mut coordinator,
            &|job, after| Ok(runner.log_page(&job.attempt_id(), after)?),
            socket,
            &request,
            &|coordinator| crate::http::publish_list_snapshot(&snapshots, coordinator),
        );
    })?;
    switch_guard::stopped();
    forge.finish();
    let _stopped = version_builds.map(crate::version_build_service::Builds::finish);
    if let Some(task) = upkeep {
        let _finished = task.join();
    }
    let _finished = sqlite_maintenance.map(JoinHandle::join);
    drop(recovery);
    drain_and_finish(
        &mut coordinator,
        &runner,
        tasks,
        root,
        &path,
        listener,
        shutdown,
    )
}

fn drain_and_finish(
    coordinator: &mut Manager<SqliteStore>,
    runner: &Arc<Runner>,
    tasks: BTreeMap<String, JoinHandle<Result<Attempt>>>,
    root: &Path,
    path: &Path,
    listener: std::os::unix::net::UnixListener,
    shutdown: &Arc<AtomicBool>,
) -> Result<Option<Switch>> {
    // Nothing new is placed. In-flight calls finish before the process lock is released (a new
    // process must never race them), each running job is marked as having seen the runner stop, and
    // the ledger is saved, all inside the stop timeout. The jobs' containers keep running.
    crate::drain::drain(
        coordinator,
        tasks,
        DRAIN,
        |attempt| Ok(runner.note_runner_stop(attempt)?),
        |coordinator, id, result| observe_running(coordinator, runner, id, result),
    )?;
    runner.stop_exit_waiters();
    finish(coordinator, root, path, listener, shutdown)
}

pub(crate) fn outside_job_image_apply<S: Store>(
    coordinator: &mut Manager<S>,
    action: impl FnOnce(&mut Manager<S>),
) {
    if coordinator.job_image_apply.strong_count() == 0 {
        action(coordinator);
    }
}

fn publish_after_recovery(
    mut coordinator: Manager<SqliteStore>,
    runner: &Arc<Runner>,
    recovery: &mut Recovery,
    apply: Option<&crate::update_apply::OpenApply>,
    working: &Path,
    shutdown: &AtomicBool,
) -> Result<Option<Manager<SqliteStore>>> {
    coordinator.defer_artifact_pruning = true;
    let mut retry = crate::docker_retry::DockerRetry::default();
    while coordinator.recovering.is_some() && !shutdown.load(Ordering::Relaxed) {
        advance_startup(
            recovery,
            &mut retry,
            &mut coordinator,
            runner,
            &mut PassTiming::new(),
        )?;
        if coordinator.recovering.is_some() {
            wrq_runner::clock::sleep_blocking(TICK_WAIT);
        }
    }
    if shutdown.load(Ordering::Relaxed) {
        return Ok(None);
    }
    if let Some(apply) = apply {
        apply.check_recovery(&coordinator)?;
    }
    coordinator.save_when_due(true, now())?;
    drop(coordinator.store);
    let Some(store) =
        crate::update_startup::await_publication(&coordinator.root, working, shutdown)?
    else {
        return Ok(None);
    };
    coordinator.store = crate::store_metrics::SaveMetrics::new(store);
    coordinator.defer_artifact_pruning = false;
    coordinator.retain_archives()?;
    Ok(Some(coordinator))
}

pub(crate) fn poll_socket(
    receive: &mpsc::Receiver<(UnixStream, Request)>,
    coordinator: &mut Manager<SqliteStore>,
    runner: &Runner,
    snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
) -> Result<Option<String>> {
    match receive.try_recv() {
        Ok((socket, request)) => Ok(Some(respond_parsed(
            coordinator,
            &|job, after| Ok(runner.log_page(&job.attempt_id(), after)?),
            socket,
            &request,
            &|coordinator| crate::http::publish_list_snapshot(snapshots, coordinator),
        ))),
        Err(mpsc::TryRecvError::Empty) => Ok(None),
        Err(mpsc::TryRecvError::Disconnected) => anyhow::bail!("socket acceptor stopped"),
    }
}

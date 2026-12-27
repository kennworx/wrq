//! One serialized queue and independent per-attempt Docker calls. A local socket is used only by
//! vm inside the runner container; clients keep the existing Docker-context authentication.
use crate::forge_adapter::{ForgeLifecycle, ForgePolling, ForgeStartup, Forgejo, StartFence};
use crate::switch_guard::{self, Armed};
use crate::upkeep_journal::Timing as UpkeepTiming;
use crate::{
    controls::Step, ArchiveLimits, Coordinator, Reload, Request, Response, SqliteStore, Store,
    Switch,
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
use wrq_runner::{Attempt, Phase, RunRequest, Runner, RunnerConfig};

#[cfg(test)]
#[path = "tests/service_start_tests.rs"]
mod start_tests;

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
    #[cfg(test)]
    if let Some(now) = TEST_NOW.get() {
        return now;
    }
    wrq_runner::clock::now_ms()
}

/// Proxy one JSON line to the local coordinator. The verb argument must match the JSON verb.
pub fn proxy(
    root: &Path,
    verb: &str,
    mut input: impl BufRead,
    mut output: impl Write,
) -> Result<()> {
    let mut socket = UnixStream::connect(root.join(if verb.starts_with("runner-") {
        "runner.sock"
    } else {
        "coordinator.sock"
    }))?;
    let reply_secs = wrq_core::INTAKE_REPLY_SECS + if verb == "submit" { 15 } else { 0 };
    socket.set_read_timeout(Some(Duration::from_secs(reply_secs)))?;
    socket.write_all(verb.as_bytes())?;
    socket.write_all(b"\n")?;
    // The service enforces its configured cap while reading. Forward an early refusal even if
    // it closes the upload side before the client's oversized JSON has finished writing.
    let _uploaded = std::io::copy(&mut input, &mut socket);
    let _closed = socket.shutdown(Shutdown::Write);
    std::io::copy(&mut socket, &mut output)?;
    Ok(())
}

pub(crate) fn read_line(mut input: impl BufRead, cap: u64) -> Result<String> {
    let mut text = String::new();
    std::io::Read::take(&mut input, cap + 1).read_line(&mut text)?;
    anyhow::ensure!(
        text.len() as u64 <= cap && !text.is_empty(),
        "JSON request missing or exceeds size cap"
    );
    Ok(text)
}

struct DeadlineReader<'a> {
    socket: &'a UnixStream,
    deadline: Instant,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::TimedOut, "request timed out")
            })?;
        self.socket.set_read_timeout(Some(remaining))?;
        self.socket.read(buffer)
    }
}

pub(crate) struct SocketAcceptor {
    pub(crate) receive: mpsc::Receiver<(UnixStream, Request)>,
    #[cfg(test)]
    pub(crate) parsed_count: Arc<std::sync::atomic::AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<UnixListener>>,
}

impl SocketAcceptor {
    #[cfg(test)]
    pub(crate) fn new(listener: UnixListener, cap: u64, timeout: Duration) -> Self {
        Self::with_snapshots(
            listener,
            cap,
            timeout,
            &crate::http::ListSnapshots::shared("fixture"),
        )
    }

    pub(crate) fn with_snapshots(
        listener: UnixListener,
        cap: u64,
        timeout: Duration,
        snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
    ) -> Self {
        let (wake, _) = mpsc::channel();
        Self::with_wake(listener, cap, timeout, snapshots, wake)
    }

    pub(crate) fn with_wake(
        listener: UnixListener,
        cap: u64,
        timeout: Duration,
        snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
        wake: mpsc::Sender<()>,
    ) -> Self {
        let snapshot = Arc::clone(
            &snapshots
                .lock()
                .expect("list snapshot lock poisoned")
                .snapshot,
        );
        let (send, receive) = mpsc::sync_channel(32);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        #[cfg(test)]
        let parsed_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[cfg(test)]
        let parsed = Arc::clone(&parsed_count);
        let thread = wrq_runner::spawn_named("client-socket", move || {
            while !stopped.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        let mut peer_version = wrq_core::PROTOCOL_VERSION;
                        let result = (|| -> Result<Request> {
                            socket.set_read_timeout(Some(timeout))?;
                            socket.set_write_timeout(Some(timeout))?;
                            let mut input = BufReader::new(DeadlineReader {
                                socket: &socket,
                                deadline: Instant::now() + timeout,
                            });
                            let verb = read_line(&mut input, 128)?;
                            let request: Request = serde_json::from_str(&read_line(input, cap)?)?;
                            if wrq_core::accepts(request.version) {
                                peer_version = request.version;
                            }
                            anyhow::ensure!(
                                request.verb == verb.trim_end(),
                                "vm verb does not match request"
                            );
                            Ok(request)
                        })();
                        match result {
                            Ok(request) => {
                                #[cfg(test)]
                                parsed.fetch_add(1, Ordering::Release);
                                if matches!(
                                    request.verb.as_str(),
                                    "queue-status" | "ls" | "ls-active"
                                ) {
                                    let result =
                                        crate::coordinator::check_protocol(request.version)
                                            .and_then(|()| {
                                                let snapshot = snapshot
                                                    .load_full()
                                                    .context("job snapshot not yet available")?;
                                                let mut response = if request.verb != "queue-status"
                                                {
                                                    crate::coordinator::snapshot_ls(
                                                        &snapshot, &request,
                                                    )?
                                                } else {
                                                    crate::drain_view::queue_status_from_snapshot(
                                                        &snapshot,
                                                        &request,
                                                        now(),
                                                    )?
                                                };
                                                response.recovering = snapshot.recovering;
                                                response.recovery_checked =
                                                    snapshot.recovery_checked;
                                                Ok(response)
                                            });
                                    let response = result.unwrap_or_else(|error| {
                                        error_response(&error, peer_version)
                                    });
                                    let _reply = serde_json::to_writer(&socket, &response);
                                    let _newline = socket.write_all(b"\n");
                                    let _closed = socket.shutdown(Shutdown::Both);
                                } else {
                                    if send.send((socket, request)).is_err() {
                                        break;
                                    }
                                    let _sent = wake.send(());
                                }
                            }
                            Err(error) => {
                                let response = error_response(&error, peer_version);
                                let _reply = serde_json::to_writer(&socket, &response);
                                let _newline = socket.write_all(b"\n");
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            listener
        });
        Self {
            receive,
            #[cfg(test)]
            parsed_count,
            stop,
            thread: Some(thread),
        }
    }

    pub(crate) fn stop(
        mut self,
        mut pending: impl FnMut(UnixStream, Request),
    ) -> Result<UnixListener> {
        self.stop.store(true, Ordering::Release);
        while let Ok((socket, request)) = self.receive.recv() {
            pending(socket, request);
        }
        self.thread
            .take()
            .context("socket acceptor already stopped")?
            .join()
            .map_err(|_panic| anyhow::anyhow!("socket acceptor panicked"))
    }
}

impl Drop for SocketAcceptor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let (_, empty) = mpsc::channel();
            drop(std::mem::replace(&mut self.receive, empty));
            let _finished = thread.join();
        }
    }
}

/// The least time between two rounds of polls. A round polls every running job that is not busy,
/// sharing the Docker calls among them; the loop used to poll a job as soon as its last poll ended
///.
const POLL_EVERY_MS: u64 = wrq_runner::POLL_EVERY_MS;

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
    crate::usage::begin();
    name_tick();
    // A version a switch started goes back to the one before it if it is not ready in time or cannot
    // start the service.
    let running = crate::switch::running_version();
    let working = crate::update_startup::working_path(root)?;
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
            POLL_EVERY_MS,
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
        POLL_EVERY_MS,
        None,
        #[cfg(test)]
        None,
        #[cfg(test)]
        None,
    )
}

#[cfg(test)]
pub(crate) type LoopFixture = Box<dyn FnOnce(&mut Coordinator<SqliteStore>)>;

#[cfg(test)]
pub(crate) struct LoopPause {
    pub(crate) fixture: Option<LoopFixture>,
    pub(crate) after_end: Option<&'static str>,
    pub(crate) entered: mpsc::Sender<()>,
    pub(crate) release: mpsc::Receiver<()>,
}

#[cfg(test)]
impl LoopPause {
    fn prepare(pause: &mut Option<Self>, coordinator: &mut Coordinator<SqliteStore>) {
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
    claimed: Option<crate::update_startup::Claim>,
    #[cfg(test)] injected_snapshots: Option<Arc<std::sync::Mutex<crate::http::ListSnapshots>>>,
    #[cfg(test)] mut loop_hook: Option<LoopPause>,
) -> Result<Option<Switch>> {
    let started = Instant::now();
    let running = crate::switch::running_version();
    let interval = switch_guard::ready_interval();
    let (mut http, isolated) = match http.into() {
        HttpStartup::Active(http) => (http, None),
        HttpStartup::Passive(listener, replay, path) => (None, Some((listener, replay, path))),
    };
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
        claimed,
        isolated.as_ref().map(|(_, _, path)| path.as_path()),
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
    switch_guard::startup_step(root, "runner open");
    let runner = Arc::new(Runner::open_combined(root, runner_config)?);
    coordinator.local_runner = Some(Arc::clone(&runner));
    coordinator
        .retention_policies
        .insert(runner.config().host.clone(), runner.config().into());
    sample_apart(&runner);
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
    if let Some(server) = &http {
        server.attach_live_runner(&runner);
        server.set_auth(coordinator.state.ledger.config().auth.clone())?;
    }
    let snapshots = crate::http::list_snapshots(http.as_ref(), &runner.config().host);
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
        Arc::clone(&snapshots.lock().unwrap().snapshot),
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
    // When the last round of polls began: one starts at most once a second.
    let mut polled = 0_u64;
    // Maintenance polls every attempt and talks to Docker, so it runs on its own thread: a slow
    // Docker never keeps this loop from answering a request.
    let mut upkeep = None::<JoinHandle<Result<()>>>;
    let mut maintenance = now();
    let mut maintenance_retry = crate::docker_retry::DockerRetry::default();
    let mut sqlite_maintenance = None::<JoinHandle<()>>;
    let mut sqlite_maintenance_at = Instant::now();
    let mut metric_maintenance_at = 0;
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
    let mut version_poll = Instant::now();
    let version_store = crate::version_build_service::BuildStore::default();
    let backfill = crate::ended_jobs::Backfill::start(root);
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
                Duration::from_millis(100),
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
                started.elapsed(),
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
            now(),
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
            poll_every_ms,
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
            image_recording.retention_ready(started.elapsed() >= interval),
            Some(shutdown),
        );
        crate::http::publish_list_snapshot_if_due(&snapshots, &mut coordinator);
        timing.mark("publish_list");
        wait_for_tick(
            &mut http,
            &mut coordinator,
            Duration::from_millis(poll_every_ms.min(100)),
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
    drop(backfill);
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
    coordinator: &mut Coordinator<SqliteStore>,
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
    coordinator: &mut Coordinator<S>,
    action: impl FnOnce(&mut Coordinator<S>),
) {
    if coordinator.job_image_apply.strong_count() == 0 {
        action(coordinator);
    }
}

fn publish_after_recovery(
    mut coordinator: Coordinator<SqliteStore>,
    runner: &Arc<Runner>,
    recovery: &mut Recovery,
    apply: Option<&crate::update_apply::OpenApply>,
    working: &Path,
    shutdown: &AtomicBool,
) -> Result<Option<Coordinator<SqliteStore>>> {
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
            thread::sleep(Duration::from_millis(100));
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
    coordinator: &mut Coordinator<SqliteStore>,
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

#[cfg(test)]
pub(crate) fn start_upkeep(
    coordinator: &Coordinator<SqliteStore>,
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

fn start_upkeep_with_stop(
    coordinator: &Coordinator<SqliteStore>,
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
    coordinator: &mut Coordinator<SqliteStore>,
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
    } else if Instant::now() >= *next_poll {
        *next_poll = Instant::now() + Duration::from_secs(1);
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
    if at.elapsed() < interval || task.as_ref().is_some_and(|t| !t.is_finished()) {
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
    *at = Instant::now();
}

fn poll_combined_http<S: Store>(
    http: &mut Option<crate::http::HttpServer>,
    coordinator: &mut Coordinator<S>,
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
    coordinator: &mut Coordinator<S>,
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
        Instant::now,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "the idle wait services both channels and accepts a clock for tests"
)]
pub(crate) fn wait_for_tick_with_clock<S: Store>(
    http: &mut Option<crate::http::HttpServer>,
    coordinator: &mut Coordinator<S>,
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
        if coalesce_wakes(wake, wake_send, deadline) {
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
    for _ in 0..64 {
        if wake.try_recv().is_err() || Instant::now() >= deadline {
            break;
        }
    }
    if Instant::now() >= deadline {
        let _sent = wake_send.send(());
        false
    } else {
        true
    }
}

pub(crate) fn maintenance_due<S: Store>(
    upkeep: &mut Option<JoinHandle<Result<()>>>,
    maintenance: &mut u64,
    interval: Duration,
    retry: &mut crate::docker_retry::DockerRetry,
    coordinator: &mut Coordinator<S>,
) -> Result<bool> {
    let at = Instant::now();
    if let Some(task) = upkeep.take_if(|task| task.is_finished()) {
        let result = task
            .join()
            .map_err(|_panic| anyhow::anyhow!("maintenance panicked"))?;
        if retry.finish("maintenance", result, at)? {
            coordinator.retain_archives()?;
            *maintenance = now();
        }
    }
    Ok(upkeep.is_some()
        || (retry.due(at) && Duration::from_millis(now().saturating_sub(*maintenance)) >= interval))
}

/// The end of a drained service. A stop wins over a switch; a switch keeps the socket file and the
/// listener for the new version, and a stop removes the socket.
fn finish<S: Store>(
    coordinator: &mut Coordinator<S>,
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
pub(crate) fn sample_apart(runner: &Arc<Runner>) {
    sample_apart_with(runner, PathBuf::from("/proc"), Runner::sample_stats);
    run_periodically("quota-reaper", runner, Runner::reap_cpu_quotas);
}

pub(crate) fn sample_apart_with(
    runner: &Arc<Runner>,
    proc: PathBuf,
    containers: impl Fn(&Runner) + Send + 'static,
) {
    run_periodically("host-load", runner, move |runner| {
        runner.sample_cpu_load(&proc);
        runner.sample_cpu_pressure(&proc);
    });
    run_periodically("sampler", runner, containers);
}

fn run_periodically(name: &str, runner: &Arc<Runner>, run: impl Fn(&Runner) + Send + 'static) {
    let runner = Arc::downgrade(runner);
    wrq_runner::spawn_named(name, move || {
        while let Some(runner) = runner.upgrade() {
            run(&runner);
            drop(runner);
            thread::sleep(Duration::from_millis(POLL_EVERY_MS));
        }
    });
}

/// The disk measurement and CI poll of one pass: neither runs while startup reconciles.
fn watch(
    coordinator: &mut Coordinator<SqliteStore>,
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
    coordinator: &mut Coordinator<S>,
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
    at: u64,
    task: Option<JoinHandle<(Vec<wrq_core::DiskSpace>, Option<wrq_core::DiskWriteReading>)>>,
}

/// Hand the ledger what the last measurement found and start the next one every five seconds. It
/// runs on a thread: `df` and `docker info` on a loaded host must not stall the socket.
fn measure_disk<S: Store>(
    coordinator: &mut Coordinator<S>,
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
    if watch.task.is_none() && now().saturating_sub(watch.at) >= 5000 {
        let runner = Arc::clone(runner);
        watch.task = Some(wrq_runner::spawn_named("disk-watch", move || {
            (runner.disk_space(), runner.disk_write_reading())
        }));
        watch.at = now();
    }
}

pub(crate) fn slow_verb(verb: &str, id: Option<&str>, elapsed: Duration) -> Option<String> {
    (elapsed > Duration::from_secs(2)).then(|| {
        format!(
            "wrq: slow vm verb={verb} job={} elapsed_ms={}",
            id.unwrap_or("-"),
            elapsed.as_millis()
        )
    })
}

pub(crate) fn timed_verb<T>(
    verb: &str,
    id: Option<&str>,
    mut log: impl Write,
    f: impl FnOnce() -> T,
) -> T {
    let started = Instant::now();
    let result = f();
    if let Some(message) = slow_verb(verb, id, started.elapsed()) {
        let _logged = writeln!(log, "{message}");
    }
    result
}

fn handle_parsed<S: Store>(
    coordinator: &mut Coordinator<S>,
    log_page: &dyn Fn(&crate::Job, u64) -> Result<wrq_runner::LogPage>,
    request: &Request,
) -> Result<Response> {
    timed_verb(
        &request.verb,
        request.id.as_deref(),
        std::io::stderr(),
        || {
            let mut response = coordinator.handle(request, now())?;
            response.recovering = coordinator.recovering;
            response.recovery_checked = coordinator.recovery_checked;
            if request.verb == "wait" {
                // A recovered job may not yet have an observed attempt. Do not reset the
                // client's acknowledged cursor while there is no log page to read.
                response.cursor = request.after;
                if let Some(job) = response.jobs.first() {
                    if request.verdict_only
                        && job.phase == wrq_runner::Phase::Ended
                        && job.outcome.is_some()
                    {
                        if job.attempt.is_some() {
                            response.logs = log_page(job, wrq_runner::CHECK_LOG_RETENTION)?.lines;
                        }
                    } else if request.build_feed {
                        let page = crate::build_log::wait_page(
                            &coordinator.root,
                            job,
                            request.after,
                            log_page,
                        )?;
                        response.logs = page.lines;
                        response.cursor = page.cursor;
                    } else if job.attempt.is_some() {
                        let page = log_page(job, request.after)?;
                        response.logs = page.lines;
                        response.cursor = page.cursor;
                    } else if crate::image_admission::failed(job) {
                        let page = crate::image_admission::failure_page(
                            &coordinator.root,
                            job,
                            request.after,
                        )?;
                        response.logs = page.lines;
                        response.cursor = page.cursor;
                    }
                }
            }
            Ok(response)
        },
    )
}

pub(crate) fn respond_parsed<S: Store>(
    coordinator: &mut Coordinator<S>,
    log_page: &dyn Fn(&crate::Job, u64) -> Result<wrq_runner::LogPage>,
    socket: UnixStream,
    request: &Request,
    publish: &dyn Fn(&mut Coordinator<S>),
) -> String {
    if matches!(
        request.verb.as_str(),
        "images-base-plan"
            | "images-base-prune"
            | "images-base-clear"
            | crate::base_prune::CLEAR_INTAKE_REQUEST
    ) {
        crate::base_prune::dispatch(coordinator, request, socket);
        return format!("verb={}", request.verb);
    }
    let version = if wrq_core::accepts(request.version) {
        request.version
    } else {
        wrq_core::PROTOCOL_VERSION
    };
    if matches!(
        request.verb.as_str(),
        "images-clean-job" | "images-apply-job-clean"
    ) {
        crate::image_sweep::dispatch(coordinator, request, socket);
        return format!("verb={}", request.verb);
    }
    if matches!(
        request.verb.as_str(),
        crate::image_build_stop::STATUS | crate::image_build_stop::STOP
    ) {
        crate::image_build_stop::dispatch(coordinator, request, socket, version);
        return format!("verb={}", request.verb);
    }
    let result = handle_parsed(coordinator, log_page, request);
    // Publish before acknowledging so a subsequent read sees the write.
    publish(coordinator);
    write_response(socket, result, version);
    format!(
        "verb={}{}",
        request.verb,
        request
            .id
            .as_deref()
            .map_or_else(String::new, |id| format!(" job={id}"))
    )
}

pub(crate) fn write_response(mut socket: UnixStream, result: Result<Response>, version: u32) {
    let response = result.unwrap_or_else(|error| error_response(&error, version));
    if let Ok(mut bytes) = serde_json::to_vec(&response) {
        bytes.push(b'\n');
        let _reply = socket.write_all(&bytes);
    }
    let _closed = socket.shutdown(Shutdown::Both);
}

/// The exec and HTTP interfaces classify coordinator errors identically.
pub(crate) fn error_response(error: &anyhow::Error, version: u32) -> Response {
    let code = if error.is::<crate::pool_image_fence::RetryIntake>() {
        75
    } else if error.downcast_ref::<std::io::Error>().is_some()
        || error.downcast_ref::<rusqlite::Error>().is_some()
        || error.downcast_ref::<wrq_runner::Error>().is_some()
        || error
            .downcast_ref::<crate::runner_transport::RunnerFault>()
            .is_some()
    {
        70
    } else {
        64
    };
    Response {
        version,
        error: Some(error.to_string()),
        code,
        ..Response::default()
    }
}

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
fn recover<S: Store>(
    coordinator: &mut Coordinator<S>,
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
    coordinator: &mut Coordinator<S>,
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
    coordinator: &mut Coordinator<S>,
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
    since: Instant,
}

impl AdmissionWait {
    const UPKEEP: &'static str = "waiting for maintenance";
    pub(crate) const PREFIX: &'static str = "Not building: ";

    fn line(&self, at: Instant) -> String {
        let age = crate::image_admission::elapsed(at.duration_since(self.since));
        format!("{}{} ({}, {age})", Self::PREFIX, self.reason, self.pass)
    }
}

fn admission_blocker<S: Store>(
    coordinator: &mut Coordinator<S>,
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
    let at = Instant::now();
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
    coordinator: &mut Coordinator<S>,
    runner: &Arc<Runner>,
    tasks: &mut BTreeMap<String, JoinHandle<Result<Attempt>>>,
    polled: &mut u64,
    launch: bool,
    poll_every_ms: u64,
) -> Result<()> {
    tick_with_load(
        coordinator,
        runner,
        tasks,
        polled,
        launch,
        poll_every_ms,
        || runner.cpu_loads(),
    )
}

/// Report the saved end while the poll or recovery call still owns cleanup and the grant.
fn note_local_cleanup(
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
    coordinator: &mut Coordinator<S>,
    runner: &Arc<Runner>,
    tasks: &mut BTreeMap<String, JoinHandle<Result<Attempt>>>,
    polled: &mut u64,
    launch: bool,
    poll_every_ms: u64,
    read_load: impl Fn() -> wrq_core::CpuLoads,
) -> Result<()> {
    let at = now();
    coordinator.collect_start_proofs(at)?;
    note_local_cleanup(&mut coordinator.state.jobs, runner, tasks.keys());
    collect_attempt_calls(coordinator, runner, tasks)?;
    request_local_start_proofs(coordinator, runner, tasks, at);
    coordinator.collect_forgejo_ends()?;
    coordinator.cancel_expired(now())?;
    let refresh_now = now();
    let sample_refresh_due = coordinator
        .last_sample_refresh_ms
        .is_none_or(|last| refresh_now.saturating_sub(last) >= 1_000);
    if sample_refresh_due {
        coordinator.last_sample_refresh_ms = Some(refresh_now);
        crate::admission_cpu::refresh_running(coordinator, refresh_now);
        crate::admission_memory::refresh_memory(coordinator, refresh_now);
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
            .start_confirmation_deadline(&wrq_core::JobId::new(&id));
        tasks.insert(
            id,
            wrq_runner::spawn_named("job-start", move || {
                let _dispatched = dispatched;
                start_local_job(
                    forge,
                    &runner,
                    &job,
                    &admission,
                    size.as_ref(),
                    images,
                    &lock,
                    deadline,
                )
                .map_err(|error| match unstarted {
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
        launch.then_some(poll_every_ms),
    )
}

fn request_local_start_proofs<S: Store>(
    coordinator: &mut Coordinator<S>,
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
    coordinator: &mut Coordinator<S>,
    runner: &Arc<Runner>,
    tasks: &mut BTreeMap<String, JoinHandle<Result<Attempt>>>,
    polled: &mut u64,
    poll_every_ms: Option<u64>,
) -> Result<()> {
    let at = now();
    let round_due = poll_every_ms.is_some_and(|ms| at.saturating_sub(*polled) >= ms);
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
                let Some(poll_every_ms) = poll_every_ms else {
                    continue;
                };
                let note = runner.note_for_poll(&job.attempt_id());
                let decision = if note.is_some() {
                    wrq_runner::FastSettle::FromNote
                } else {
                    wrq_runner::FastSettle::UseRound(wrq_runner::Reason::NoNote)
                };
                if !poll_due(at, *polled, poll_every_ms, decision) {
                    continue;
                }
                if !round_due {
                    if let Some(note) = note {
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
            if poll_every_ms.is_none() {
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
        *polled = at;
    }
    Ok(())
}

fn collect_attempt_calls<S: Store>(
    coordinator: &mut Coordinator<S>,
    runner: &Runner,
    tasks: &mut BTreeMap<String, JoinHandle<Result<Attempt>>>,
) -> Result<()> {
    tasks
        .extract_if(.., |_, task| task.is_finished())
        .try_for_each(|(id, task)| observe_running(coordinator, runner, &id, join(task)))
}

#[derive(Debug, thiserror::Error)]
#[error("prepared image claim is stale before start")]
struct RetryPreparedStart(wrq_core::UnstartedAdmission);

fn requeue_prepared_start<S: Store>(
    coordinator: &mut Coordinator<S>,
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
    coordinator: &mut Coordinator<S>,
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

pub(crate) fn poll_due(
    at: u64,
    last: u64,
    interval: u64,
    decision: wrq_runner::FastSettle,
) -> bool {
    if decision == wrq_runner::FastSettle::UseRound(wrq_runner::Reason::PollInFlight) {
        return false;
    }
    decision == wrq_runner::FastSettle::FromNote || at.saturating_sub(last) >= interval
}

pub(crate) fn admitted_container_job(
    declared: &wrq_core::ContainerJob,
    admission: &wrq_core::Admission,
) -> wrq_core::ContainerJob {
    let memory = wrq_core::Memory::from_bytes(admission.memory_mib.saturating_mul(1 << 20));
    let mut capped = declared
        .capped_to(memory)
        .unwrap_or_else(|| declared.clone());
    if admission.tmpfs_mib != 0 {
        capped.resources.memory = memory;
    }
    capped.tools_max_bytes = admission.tools_max_bytes;
    capped
}

#[cfg(test)]
#[path = "tests/service_image_use_tests.rs"]
mod image_use_tests;

pub(crate) fn observe_start_images(
    runner: &Runner,
    job: &crate::Job,
    admission: &wrq_core::Admission,
    size: Option<&wrq_core::SizeSpec>,
    images: Option<&wrq_runner::PreparedImages>,
) {
    use wrq_runner::ImageUseSource;
    let Ok(file) = JobFile::parse_saved(&job.job_file) else {
        return;
    };
    if let Some(input) = &job.tla {
        if let Some(expansion) =
            size.and_then(|size| model_expansion(job, &file, input, admission, size).ok())
        {
            runner.observe_attempt_images(
                &job.id,
                &job.attempt_id(),
                &job.source.project,
                &job.tree,
                ImageUseSource::Model(&expansion.compose),
            );
        }
    } else if let Ok(declared) = file.job(&job.name) {
        runner.observe_attempt_images(
            &job.id,
            &job.launch_id(),
            &job.source.project,
            &job.tree,
            ImageUseSource::Compose(declared, images, images.is_none() && !job.is_ci()),
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "sample images before locking, then stage the launch budget under the lock"
)]
fn start_local_job(
    forge: &dyn ForgeLifecycle,
    runner: &Runner,
    job: &crate::Job,
    admission: &wrq_core::Admission,
    size: Option<&wrq_core::SizeSpec>,
    mut images: Option<wrq_runner::PreparedImages>,
    lock: &std::sync::RwLock<()>,
    deadline: Option<u64>,
) -> Result<Attempt> {
    observe_start_images(runner, job, admission, size, images.as_ref());
    let _guard = admission_guard(lock)?;
    if let Some(deadline) = deadline {
        let budget = deadline.saturating_sub(now()) / 1_000;
        anyhow::ensure!(budget > 0, "start confirmation budget exhausted");
        runner.stage_start_confirmation(&job.attempt_id(), Instant::now(), budget)?;
    }
    // Resolve a tokenless local preparation before the runner saves any attempt state.
    // The runner checks the exact claim again at the point it persists that state.
    let launch_id = job.launch_id();
    if let Some(images) = images.as_mut().filter(|images| images.claim.is_none()) {
        runner.claim_prepared_images(&launch_id, images)?;
    }
    let result = start_job(forge, runner, job, admission, size, images.as_ref(), None);
    let Some(token) = images
        .and_then(|images| images.claim)
        .filter(|_| result.is_err())
    else {
        return result;
    };
    // A claim already handed to an attempt (Starting) still needs create settlement.
    if let Err(error) =
        runner
            .image_claims()
            .release(&launch_id, &token, wrq_runner::ClaimPhase::Ready)
    {
        eprintln!(
            "wrq: job {}: could not release Ready image claim: {error}",
            job.id
        );
    }
    result
}

pub(crate) fn start_job(
    forge: &dyn ForgeLifecycle,
    runner: &Runner,
    job: &crate::Job,
    admission: &wrq_core::Admission,
    size: Option<&wrq_core::SizeSpec>,
    images: Option<&wrq_runner::PreparedImages>,
    mark: Option<&mut dyn FnMut() -> std::io::Result<()>>,
) -> Result<Attempt> {
    let file = JobFile::parse_saved(&job.job_file)?;
    if let Some(input) = &job.tla {
        let attempt_id = job.attempt_id();
        let size = size.context("model-checking admission missing size")?;
        let mut expansion = model_expansion(job, &file, input, admission, size)?;
        if let Some(timeout) = job.resume.as_ref().and_then(|resume| resume.timeout_secs) {
            expansion.exec.cap_secs = timeout;
            expansion.job.timeout = Duration::from_secs(timeout);
        }
        expansion.exec.prior_running_ms = job.prior_running_ms;
        expansion
            .exec
            .prior_levels
            .clone_from(&job.prior_level_series);
        return Ok(runner.start_tla_from_marked(
            RunRequest {
                id: &attempt_id,
                tree: &job.tree,
                job: &expansion.job,
                cpu_ids: &job.cpu_ids,
                tests_pool: admission.tests_pool.as_ref(),
                args: &[],
                project: &job.source.project,
                worktree: &job.source.worktree,
                owner: job.source.owner.as_deref(),
            },
            &expansion.compose,
            &expansion.exec,
            job.expectation
                .as_ref()
                .context("TLA admission missing expectation")?,
            job.checkpoint.as_ref(),
            || mark.map_or(Ok(()), |mark| mark()),
        )?);
    }
    // The ledger held the job at the host's container cap when it was above it: run it within that.
    let declared = file.job(&job.name)?;
    let capped = admitted_container_job(declared, admission);
    let launch_id = job.launch_id();
    let request = RunRequest {
        id: &launch_id,
        tree: &job.tree,
        job: &capped,
        cpu_ids: &job.cpu_ids,
        tests_pool: admission.tests_pool.as_ref(),
        args: &job.args,
        project: &job.source.project,
        worktree: &job.source.worktree,
        owner: job.source.owner.as_deref(),
    };
    if job.is_ci() {
        return forge.start(runner, job, request, admission, images.zip(mark));
    }
    start_container_job(runner, job, request, admission, images, mark)
}

impl ForgeLifecycle for Forgejo {
    fn poller(&self) -> Box<dyn ForgePolling> {
        Box::new(crate::forgejo_ci::NamedPollers::default())
    }

    fn start(
        &self,
        runner: &Runner,
        job: &crate::Job,
        request: RunRequest<'_>,
        admission: &wrq_core::Admission,
        fence: StartFence<'_, '_>,
    ) -> Result<Attempt> {
        struct TempFileGuard(Option<std::path::PathBuf>);
        impl Drop for TempFileGuard {
            fn drop(&mut self) {
                if let Some(path) = self.0.take() {
                    let _gone = std::fs::remove_file(path);
                }
            }
        }
        if job.github_ci.is_some() {
            return crate::github_launch::start(runner, job, request, admission, fence);
        }
        if job.gitlab_ci.is_some() {
            return crate::gitlab_launch::start(runner, job, request, admission, fence);
        }
        if job.gitea_ci.is_some() {
            return crate::gitea::launch::start(runner, job, request, admission, fence);
        }
        let mut ci = job.ci.clone().context("missing CI launch request")?;
        let registration = crate::forgejo_ci::resolve_registration(&mut ci)?;
        let _inline_runner_cleanup = TempFileGuard(
            (ci.registration_bytes.is_some()
                && registration.format != crate::forgejo_registration::Format::Connections)
                .then(|| ci.registration_file.clone()),
        );
        let started = (|| -> Result<Attempt> {
            if let Some(pem) = &ci.ca_cert_pem {
                let host_ca = runner.write_ci_ca_cert(&job.id, pem)?;
                ci.set_ca_file_path(&host_ca);
            }
            let network = runner.default_network(&job.id)?;
            // The workflow's containers stay inside the CPUs the one-job's own container runs on.
            let cpuset = match &admission.tests_pool {
                Some(share) => &share.ids,
                None => &job.cpu_ids,
            };
            ci.set_admitted_memory(admission.memory_mib);
            ci.reach.tools_max_bytes = Some(admission.tools_max_bytes);
            let prepared = crate::forgejo_ci::prepare_with_source(
                &ci,
                &registration,
                &[],
                &network,
                (&job.id, runner.instance(), &runner.config().host),
                job.forgejo
                    .as_ref()
                    .map(|source| (source, job.name.as_str())),
                admission.tests_pool.as_ref().map(|share| share.cpus),
            )?;
            let _config_cleanup =
                TempFileGuard(prepared.config_has_token.then(|| ci.config_file.clone()));
            let filter = runner.start_container_api_proxy(&job.id, ci.docker_socket()?, cpuset)?;
            std::fs::write(
                job.tree.join(&request.job.compose),
                ci.compose_with_filter(Some(&filter), Some(&registration)),
            )
            .context("cannot write the filtering socket mount for Forgejo one-job")?;
            Ok(if let Some((images, mark)) = fence {
                runner.start_fenced(request, Some(&prepared.files), images, mark)?
            } else {
                runner.start_forgejo_with_files(request, &prepared.files)?
            })
        })();
        if started.is_err() {
            runner.stop_container_api_proxy(&job.id);
        }
        started
    }

    fn read_outcome(
        &self,
        state: &crate::State,
        job: &crate::Job,
        attempt: Attempt,
    ) -> thread::JoinHandle<Result<Attempt>> {
        if job.github_ci.is_some() {
            return crate::github_launch::read_outcome(job, attempt);
        }
        if job.gitlab_ci.is_some() {
            return crate::gitlab_launch::read_outcome(job, attempt);
        }
        if job.gitea_ci.is_some() {
            return crate::gitea::launch::read_outcome(job, attempt);
        }
        let settings = Self::job_config(state, job).cloned();
        crate::forgejo_conclusion::read_outcome(settings, job, attempt)
    }

    fn cancel_queued(&self, state: &mut crate::State, id: &wrq_core::JobId) {
        // Before one-job claims the handle, only the local reservation can be cancelled.
        state.withdraw(id);
    }

    fn cancel_running(&self, job: &mut crate::Job, now: u64) {
        // Both services deliver a stopping job to the runner's existing cancel path.
        job.phase = wrq_runner::Phase::Stopping;
        job.stopping_ms.get_or_insert(now);
    }
}

fn start_container_job(
    runner: &Runner,
    job: &crate::Job,
    request: RunRequest<'_>,
    admission: &wrq_core::Admission,
    images: Option<&wrq_runner::PreparedImages>,
    mark: Option<&mut dyn FnMut() -> std::io::Result<()>>,
) -> Result<Attempt> {
    if job.id.starts_with(crate::version_build::PREFIX)
        && job
            .tree
            .file_name()
            .is_some_and(|name| name == job.id.as_str())
    {
        let mut build_job = request.job.clone();
        build_job.resources.cpus = build_job
            .resources
            .cpus
            .min(u32::try_from(admission.cpu_count())?);
        return Ok(runner.start_version_build(
            RunRequest {
                job: &build_job,
                ..request
            },
            job.tree.join(crate::version_build_service::SOURCE),
            images,
            || mark.map_or(Ok(()), |mark| mark()),
        )?);
    }
    if let Some((images, mark)) = images.zip(mark) {
        return Ok(runner.start_fenced(request, None, images, mark)?);
    }
    Ok(match images {
        Some(images) => runner.start_prepared(request, images)?,
        None => runner.start(request)?,
    })
}

pub(crate) fn model_expansion(
    job: &crate::Job,
    file: &JobFile,
    input: &wrq_core::TlaInput,
    admission: &wrq_core::Admission,
    size: &wrq_core::SizeSpec,
) -> Result<wrq_runner::TlaExpansion> {
    if let Some(declaration) = file.quint(&job.name)? {
        Ok(wrq_runner::expand_quint(
            &job.name,
            declaration,
            input,
            admission,
            size,
        )?)
    } else {
        Ok(wrq_runner::expand_tla(
            &job.name,
            file.tla(&job.name)?.context("missing TLA declaration")?,
            input,
            admission,
            size,
        )?)
    }
}

pub(crate) fn observe_running<S: Store>(
    coordinator: &mut Coordinator<S>,
    runner: &Runner,
    id: &str,
    result: Result<Attempt>,
) -> Result<()> {
    if result
        .as_ref()
        .is_ok_and(|attempt| coordinator.rejects_start_observation(id, attempt))
    {
        return Ok(());
    }
    if coordinator
        .state
        .jobs
        .get(id)
        .is_some_and(|job| coordinator.start_proof_due(job, now()))
    {
        return Ok(());
    }
    let result = match result {
        Err(error) => match error.downcast::<RetryPreparedStart>() {
            Ok(retry) => return requeue_prepared_start(coordinator, id, retry.0),
            Err(error) => Err(error),
        },
        result => result,
    };
    let started = Instant::now();
    wrq_runner::log_sample_copy(format_args!("stage=observe job={id} start ms={}", now()));
    let result = match observe(coordinator, runner, id, result) {
        Err(error) if crate::docker_retry::is_docker(&error) => {
            // The absence check failed; keep the reservation and check on the next poll.
            coordinator.observed(id, Err(error), false)
        }
        result => result,
    };
    wrq_runner::log_sample_copy(format_args!(
        "stage=observe job={id} end elapsed_ms={}",
        started.elapsed().as_millis()
    ));
    result
}

fn observe<S: Store>(
    coordinator: &mut Coordinator<S>,
    runner: &Runner,
    id: &str,
    mut result: Result<Attempt>,
) -> Result<()> {
    // A missing state file alone does not prove that the labelled containers are gone. Keep
    // the reservation until orphan maintenance removes them or an attempt can be settled.
    let job = coordinator
        .state
        .jobs
        .get(id)
        .context("observation without job")?;
    let attempt_id = job.attempt_id();
    if runner.lent_create_pending(&attempt_id)? {
        if result.is_err() {
            result = runner.recover_attempt(&attempt_id).or(result);
        }
        if runner.settle_lent_create(&attempt_id, result.as_mut().ok())? {
            return coordinator.receive_observation(id, result, true);
        }
        return coordinator.observed(
            id,
            Err(anyhow::anyhow!(
                "CPU reservation held: fenced launch settlement unknown"
            )),
            false,
        );
    }
    let missing_state = result.is_err()
        && !runner
            .directory(&attempt_id)
            .join("state.json")
            .try_exists()?;
    // Periodic maintenance can settle and expire an attempt between poll rounds. It publishes
    // the final facts before removing state.json, just as during startup recovery.
    let result = if missing_state {
        runner.recover_attempt(&attempt_id).or(result)
    } else {
        result
    };
    let safe_to_release =
        missing_state && result.is_err() && runner.resources(&attempt_id)?.is_empty();
    let result = if safe_to_release {
        result.map_err(|error| {
            crate::runner_service::quarantine_reason(runner, &attempt_id)
                .map_or(error, |reason| anyhow::anyhow!(reason))
        })
    } else {
        result
    };
    coordinator.receive_observation(id, result, safe_to_release)
}

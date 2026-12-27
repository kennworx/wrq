//! A host-local runner. Per-attempt locks serialize observation and commands, while maintenance
//! waits for all operations to finish. Docker builds never hold another attempt's lock.
use crate::{
    image_build_stop::{RUNNER_STATUS, RUNNER_STOP},
    runner_transport::{RunnerReply, RunnerRequest, CLOSE_START},
    ArchiveLimits,
};
use anyhow::{ensure, Context, Result};
use fs2::FileExt;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufReader, Write},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, RwLock, Weak,
    },
    thread,
    time::{Duration, Instant},
};
use wrq_runner::{Outcome, Phase, Runner, RunnerConfig};

#[derive(Default)]
pub(crate) struct AttemptLocks {
    attempts: Mutex<BTreeMap<String, Arc<Mutex<()>>>>,
    image_inputs: Mutex<Vec<Weak<PathBuf>>>,
    pub(crate) fence_builds: Mutex<BTreeMap<String, Vec<wrq_runner::Build>>>,
}
type Polls = BTreeMap<String, thread::JoinHandle<()>>;

#[derive(Default)]
pub(crate) struct PollFaults(BTreeMap<std::path::PathBuf, Instant>);

impl PollFaults {
    pub(crate) fn observe(&mut self, path: &Path, fault: bool, now: Instant) -> bool {
        if !fault {
            self.0.remove(path);
            return false;
        }
        if self
            .0
            .get(path)
            .is_some_and(|last| now.saturating_duration_since(*last) < Duration::from_secs(60))
        {
            return false;
        }
        self.0.insert(path.to_path_buf(), now);
        true
    }
}

/// Optional outbound iroh connection settings for running under a remote coordinator.
#[derive(Clone)]
pub struct IrohRunnerOptions {
    /// Coordinator's iroh endpoint address or endpoint identity.
    pub manager_addr: iroh::EndpointAddr,
    /// Runner's persistent private iroh key.
    pub secret_key: iroh_base::SecretKey,
    /// Relay configuration (`default`, self-hosted URL, or `disabled` in tests).
    pub relay: crate::pool_config::IrohRelayConfig,
    /// Optional cloud enrollment credential (e.g. GCE instance identity JWT).
    pub enrollment_credential: Option<String>,
}

/// Optional outbound QUIC/iroh connection settings for running in managed mode under a pool manager.
#[derive(Clone)]
pub struct QuicRunnerOptions {
    /// Manager `noq` QUIC hub UDP address (mutually exclusive with `iroh`).
    pub manager_addr: Option<std::net::SocketAddr>,
    /// Manager iroh endpoint settings (mutually exclusive with `manager_addr`).
    pub iroh: Option<IrohRunnerOptions>,
    /// Shared secret token presented in `Hello`.
    pub auth_token: String,
    /// Optional SHA-256 fingerprint of the manager's TLS 1.3 certificate (`noq` only).
    pub expected_cert_sha256: Option<[u8; 32]>,
    /// Host configuration advertised to the manager for dynamic self-registration.
    pub host_config: Option<wrq_core::HostConfig>,
    /// Container platform advertised by this runner (e.g. `"linux/amd64"`).
    pub platform: String,
    /// Job kinds accepted by this runner.
    pub kinds: Vec<wrq_core::JobKind>,
}

/// Run one host's execution service without a coordinator or HTTP port. Attempts keep running
/// and being observed when the coordinator disconnects. `vm runner-*` uses the local socket.
pub fn serve_runner(
    root: &Path,
    config: RunnerConfig,
    limits: ArchiveLimits,
    shutdown: &AtomicBool,
) -> Result<()> {
    serve_runner_with_quic(root, config, limits, None, shutdown)
}

/// Run one host's execution service, optionally maintaining an outbound `noq` QUIC link to a pool
/// manager that forwards manager commands to the local runner socket with automatic reconnect.
pub fn serve_runner_with_quic(
    root: &Path,
    config: RunnerConfig,
    limits: ArchiveLimits,
    quic: Option<QuicRunnerOptions>,
    shutdown: &AtomicBool,
) -> Result<()> {
    crate::usage::begin();
    crate::service::name_tick();
    let quic_stop = Arc::new(AtomicBool::new(false));
    let quic_thread = quic.map(|opts| {
        let sock_path = root.join("runner.sock");
        let host = config.host.clone();
        let stop = Arc::clone(&quic_stop);
        wrq_runner::spawn_named("wrq-quic-runner", move || {
            run_quic_bridge(&sock_path, &host, &opts, &stop);
        })
    });
    let result = serve_inner(root, config, limits, shutdown, Duration::from_secs(180));
    quic_stop.store(true, Ordering::Relaxed);
    if let Some(handle) = quic_thread {
        let _ = handle.join();
    }
    result
}

pub(crate) fn run_quic_bridge(
    sock_path: &Path,
    host: &str,
    opts: &QuicRunnerOptions,
    stop: &Arc<AtomicBool>,
) {
    let runtime = wrq_runner::io_runtime();
    let mut backoff = Duration::from_millis(500);
    while !stop.load(Ordering::Relaxed) {
        if !sock_path.exists() {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        let host_config_json = opts
            .host_config
            .as_ref()
            .and_then(|cfg| serde_json::to_vec(cfg).ok());
        let hello = crate::runner_quic::Hello {
            protocol_version: crate::runner_quic::PROTOCOL_VERSION,
            capabilities: crate::runner_quic::CAP_EXEC_V1 | crate::runner_quic::CAP_TELEMETRY_V1,
            host: host.to_owned(),
            instance: host.to_owned(),
            runner_version: crate::switch::running_version(),
            auth_token: opts.auth_token.clone(),
            host_config_json,
            platform: opts.platform.clone(),
            kinds: opts.kinds.clone(),
            enrollment_credential: opts
                .iroh
                .as_ref()
                .and_then(|iroh| iroh.enrollment_credential.clone()),
        };
        let connected = connect_bridge_client(runtime, opts, hello);
        match connected {
            Ok((client, welcome, target_desc)) => {
                backoff = Duration::from_millis(500);
                eprintln!(
                    "wrq: connected to manager `{}` at {target_desc}",
                    welcome.manager_id
                );
                replay_runner_heartbeat(runtime, sock_path, &client, welcome.ack_event_seq);
                let sock = sock_path.to_path_buf();
                let handler = Arc::new(move |bytes: Vec<u8>| forward_to_runner_sock(&sock, &bytes));
                let _ = runtime.block_on(client.serve_loop(handler, Arc::clone(stop)));
                client.close();
            }
            Err((error, target_desc)) => {
                eprintln!(
                    "wrq: manager connect to {target_desc} failed: {error:#}; retrying in {}ms",
                    backoff.as_millis()
                );
                thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(5));
            }
        }
    }
}

enum BridgeClient {
    Noq(crate::runner_quic::QuicRunnerClient),
    Iroh(crate::runner_iroh::IrohRunnerClient),
}

impl BridgeClient {
    async fn replay_and_ack(
        &self,
        log: &mut crate::runner_events::RunnerEventLog,
        after_seq: u64,
    ) -> Result<u64> {
        match self {
            Self::Noq(client) => client.replay_and_ack(log, after_seq).await,
            Self::Iroh(client) => client.replay_and_ack(log, after_seq).await,
        }
    }

    async fn serve_loop<F>(&self, handler: Arc<F>, stop: Arc<AtomicBool>) -> Result<()>
    where
        F: Fn(Vec<u8>) -> Result<Vec<u8>> + Send + Sync + 'static,
    {
        match self {
            Self::Noq(client) => client.serve_loop(handler, stop).await,
            Self::Iroh(client) => client.serve_loop(handler, stop).await,
        }
    }

    fn close(&self) {
        match self {
            Self::Noq(client) => client.close(),
            Self::Iroh(client) => client.close(),
        }
    }
}

fn connect_bridge_client(
    runtime: &tokio::runtime::Handle,
    opts: &QuicRunnerOptions,
    hello: crate::runner_quic::Hello,
) -> std::result::Result<(BridgeClient, crate::runner_quic::Welcome, String), (anyhow::Error, String)>
{
    if let Some(iroh) = &opts.iroh {
        let target = format!("iroh {}", iroh.manager_addr.id);
        match runtime.block_on(crate::runner_iroh::IrohRunnerClient::connect(
            iroh.secret_key.clone(),
            iroh.relay.clone(),
            iroh.manager_addr.clone(),
            hello,
        )) {
            Ok((client, welcome)) => Ok((BridgeClient::Iroh(client), welcome, target)),
            Err(error) => Err((error, target)),
        }
    } else if let Some(addr) = opts.manager_addr {
        let target = format!("{addr} over QUIC");
        match runtime.block_on(crate::runner_quic::QuicRunnerClient::connect(
            addr,
            hello,
            opts.expected_cert_sha256,
        )) {
            Ok((client, welcome)) => Ok((BridgeClient::Noq(client), welcome, target)),
            Err(error) => Err((error, target)),
        }
    } else {
        Err((
            anyhow::anyhow!("runner options missing both manager_addr and iroh"),
            "<unconfigured>".to_owned(),
        ))
    }
}

fn replay_runner_heartbeat(
    runtime: &tokio::runtime::Handle,
    sock_path: &Path,
    client: &BridgeClient,
    ack_event_seq: u64,
) {
    if let Some(root) = sock_path.parent() {
        if let Ok(mut event_log) =
            crate::runner_events::RunnerEventLog::open(&root.join("runner-events.sqlite"))
        {
            let ts_ms = u64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis()),
            )
            .unwrap_or(u64::MAX);
            let _ = event_log.append(
                ts_ms,
                &crate::runner_events::TelemetryPayloadV1::Heartbeat {
                    active_attempts: 0,
                    load_general_tenths: 0,
                    load_lent_tenths: 0,
                },
            );
            let _ = runtime.block_on(client.replay_and_ack(&mut event_log, ack_event_seq));
        }
    }
}

pub(crate) fn forward_to_runner_sock(sock_path: &Path, request_bytes: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read as _;
    #[derive(serde::Deserialize)]
    struct VerbHeader {
        verb: String,
    }
    ensure!(
        !request_bytes.contains(&b'\n') && !request_bytes.contains(&b'\r'),
        "runner request body must be a single line"
    );
    let header: VerbHeader = serde_json::from_slice(request_bytes)
        .context("decode runner verb for local socket forward")?;
    ensure!(
        !header.verb.is_empty()
            && header.verb.len() < 128
            && !header.verb.bytes().any(|b| b.is_ascii_control()),
        "invalid runner verb header"
    );
    let mut stream = UnixStream::connect(sock_path)
        .with_context(|| format!("connect local runner socket {}", sock_path.display()))?;
    stream.write_all(header.verb.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.write_all(request_bytes)?;
    stream.write_all(b"\n")?;
    stream.shutdown(Shutdown::Write)?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply)?;
    Ok(reply)
}

pub(crate) fn serve_inner(
    root: &Path,
    config: RunnerConfig,
    limits: ArchiveLimits,
    shutdown: &AtomicBool,
    maintenance_interval: Duration,
) -> Result<()> {
    let started = Instant::now();
    let launcher_interval = crate::switch_guard::ready_interval();
    fs::create_dir_all(root)?;
    let absolute = fs::canonicalize(root)?;
    let root = absolute.as_path();
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("coordinator.lock"))?;
    lock.try_lock_exclusive()
        .context("another service owns this state directory")?;
    crate::image_retention::observe_configured(
        root,
        &crate::switch::running_version(),
        &config.image_names,
    )?;
    let path = root.join("runner.sock");
    if path.exists() {
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let runner = Arc::new(Runner::open(root.join("attempts"), config)?);
    let mut retry = crate::docker_retry::DockerRetry::default();
    maintain_until_ready(&runner, &mut retry, shutdown)?;
    // As in the combined service: readings every second for the polls and the samples.
    crate::service::sample_apart(&runner);
    let (wake_send, wake_receive) = mpsc::channel();
    runner.set_exit_wake(wake_send);
    let locks = Arc::new(AttemptLocks::default());
    let maintenance = Arc::new(RwLock::new(()));
    let restart = Arc::new(AtomicBool::new(false));
    let accept_loop = spawn_accept_loop(
        listener,
        AcceptContext {
            runner: Arc::clone(&runner),
            locks: Arc::clone(&locks),
            maintenance: Arc::clone(&maintenance),
            root: root.to_path_buf(),
            limits,
            restart: Arc::clone(&restart),
        },
    )?;
    let mut polls = Polls::new();
    let faults = Arc::new(Mutex::new(PollFaults::default()));
    let mut upkeep = None::<thread::JoinHandle<Result<bool>>>;
    let mut maintained = Instant::now();
    let mut next_probe = maintained;
    let mut image_sweep = crate::image_sweep::ImageSweep::default();
    let mut image_recording = crate::update_startup::ImageRecording::default();
    crate::Startup::report(root, "service up", None);
    while !shutdown.load(Ordering::Relaxed) && !restart.load(Ordering::Relaxed) {
        runner.poll_state_volume(root);
        image_recording.tick(root, runner.config(), true, false, Instant::now());
        // Expire stale coordinator build keys on every tick, even mid-sweep, so an
        // in-flight image sweep fails closed if the coordinator stops polling.
        let remote_sweep_keys = runner.remote_sweep_keys(Duration::from_secs(60));
        image_sweep.tick_when_ready_with_keys(
            &runner,
            root,
            started.elapsed(),
            launcher_interval,
            None,
            || Some(remote_sweep_keys),
        );
        if let Some(task) = upkeep.take_if(|task| task.is_finished()) {
            if finish_maintenance(&mut retry, task)? {
                maintained = Instant::now();
            }
        }
        poll_attempts(root, &runner, &locks, &maintenance, &mut polls, &faults)?;
        let at = Instant::now();
        if upkeep.is_none()
            && at >= next_probe
            && at.duration_since(maintained) >= maintenance_interval
            && retry.due(at)
        {
            // Pace lock probes regardless of the result, without changing the Docker retry clock.
            next_probe = at + Duration::from_secs(1);
            upkeep = Some(maintain(
                root.to_path_buf(),
                Arc::clone(&runner),
                Arc::clone(&maintenance),
                image_recording.retention_ready(started.elapsed() >= launcher_interval),
            ));
        }
        wait_for_exit_wake(&wake_receive);
    }
    drop(image_sweep);
    accept_loop.stop_and_join();
    join_service(polls, upkeep)?;
    runner.stop_exit_waiters();
    fs::remove_file(path)?;
    Ok(())
}

/// Retry the runner's first maintenance until it succeeds or the service is told to stop.
pub(crate) fn maintain_until_ready(
    runner: &Runner,
    retry: &mut crate::docker_retry::DockerRetry,
    shutdown: &AtomicBool,
) -> Result<()> {
    while !shutdown.load(Ordering::Relaxed) {
        if retry.due(Instant::now())
            && retry.finish(
                "runner startup",
                runner.maintain().map_err(Into::into),
                Instant::now(),
            )?
        {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Join a finished maintenance task and let the Docker retry judge its result.
pub(crate) fn finish_maintenance(
    retry: &mut crate::docker_retry::DockerRetry,
    task: thread::JoinHandle<Result<bool>>,
) -> Result<bool> {
    match task
        .join()
        .map_err(|_panic| anyhow::anyhow!("runner maintenance panicked"))?
    {
        Ok(false) => Ok(false), // The lock was busy; keep the pending retry and its history.
        result => retry.finish("runner maintenance", result.map(|_| ()), Instant::now()),
    }
}

const MAX_CONCURRENT_REQUESTS: usize = 64;

#[derive(Clone)]
struct AcceptContext {
    runner: Arc<Runner>,
    locks: Arc<AttemptLocks>,
    maintenance: Arc<RwLock<()>>,
    root: PathBuf,
    limits: ArchiveLimits,
    restart: Arc<AtomicBool>,
}

struct AcceptLoop {
    stop: tokio::sync::watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl AcceptLoop {
    fn stop_and_join(mut self) {
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            let _ = wrq_runner::block_on_io(task);
        }
    }
}

impl Drop for AcceptLoop {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

struct FinishGuard(tokio::sync::mpsc::UnboundedSender<()>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// Accept connections on `runner.sock` asynchronously on `io_runtime()`, driving the
/// sans-IO [`wrq_core::RunnerAcceptState`] without blocking the tick loop or async runtime threads.
fn spawn_accept_loop(listener: UnixListener, ctx: AcceptContext) -> Result<AcceptLoop> {
    let runtime = wrq_runner::io_runtime();
    let listener = {
        let _guard = runtime.enter();
        tokio::net::UnixListener::from_std(listener)?
    };
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let task = runtime.spawn(accept_until_stopped(listener, stop_rx, ctx));
    Ok(AcceptLoop {
        stop,
        task: Some(task),
    })
}

async fn accept_until_stopped(
    listener: tokio::net::UnixListener,
    mut stop: tokio::sync::watch::Receiver<bool>,
    ctx: AcceptContext,
) {
    let mut state = wrq_core::RunnerAcceptState::new(MAX_CONCURRENT_REQUESTS);
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut listener = Some(listener);
    while !state.is_drained() {
        tokio::select! {
            biased;
            _ = stop.changed(), if !state.stopping() => {
                if matches!(
                    state.step(wrq_core::AcceptEvent::StopRequested),
                    wrq_core::AcceptAction::CloseListener | wrq_core::AcceptAction::Drained
                ) {
                    listener = None;
                }
            }
            Some(()) = done_rx.recv(), if state.in_flight() > 0 => {
                let _ = state.step(wrq_core::AcceptEvent::RequestFinished);
            }
            accepted = accept_blocking_socket(listener.as_ref()), if state.can_accept() => {
                match accepted {
                    Ok(socket) => {
                        if state.step(wrq_core::AcceptEvent::ConnectionArrived)
                            == wrq_core::AcceptAction::Dispatch
                        {
                            dispatch_connection(&ctx, &done_tx, socket);
                        }
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        }
    }
}

async fn accept_blocking_socket(
    listener: Option<&tokio::net::UnixListener>,
) -> std::io::Result<UnixStream> {
    let (stream, _) = listener
        .ok_or_else(|| std::io::Error::other("listener closed"))?
        .accept()
        .await?;
    let socket = stream.into_std()?;
    socket.set_nonblocking(false)?;
    Ok(socket)
}

fn dispatch_connection(
    ctx: &AcceptContext,
    done_tx: &tokio::sync::mpsc::UnboundedSender<()>,
    socket: UnixStream,
) {
    let ctx = ctx.clone();
    let guard = FinishGuard(done_tx.clone());
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        respond_with_restart(
            &ctx.root,
            &ctx.runner,
            &ctx.locks,
            &ctx.maintenance,
            socket,
            ctx.limits,
            Some(&ctx.restart),
        );
    });
}

/// Wait for the service's threads at stop; a Docker fault of the last maintenance is only logged.
pub(crate) fn join_service(
    polls: Polls,
    upkeep: Option<thread::JoinHandle<Result<bool>>>,
) -> Result<()> {
    for (_, task) in polls {
        let _finished = task.join();
    }
    if let Some(task) = upkeep {
        let result = task
            .join()
            .map_err(|_panic| anyhow::anyhow!("runner maintenance panicked"))?;
        if let Err(error) = result {
            if !crate::docker_retry::is_docker(&error) {
                return Err(error);
            }
            eprintln!("wrq: runner maintenance during stop: {error:#}");
        }
    }
    Ok(())
}

pub(crate) fn wait_for_exit_wake(wake: &mpsc::Receiver<()>) {
    if wake.recv_timeout(Duration::from_millis(100)).is_ok() {
        for _ in 0..31 {
            if wake.try_recv().is_err() {
                break;
            }
        }
    }
}

pub(crate) fn poll_attempts(
    root: &Path,
    runner: &Arc<Runner>,
    locks: &Arc<AttemptLocks>,
    maintenance: &Arc<RwLock<()>>,
    polls: &mut Polls,
    faults: &Arc<Mutex<PollFaults>>,
) -> Result<()> {
    polls.retain(|_, task| !task.is_finished());
    // Docker observation runs independently of socket acceptance and snapshot readers.
    for entry in fs::read_dir(root.join("attempts"))? {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if !runner.has_attempt(&id).unwrap_or(false) {
            continue;
        }
        if polls.contains_key(&id) {
            continue;
        }
        if runner.is_ended_and_cleaned(&id) {
            continue;
        }
        if let Ok(attempt) = runner.attempt(&id) {
            if let Ok(mut faults) = faults.lock() {
                faults.observe(&entry.path().join("state.json"), false, Instant::now());
            }
            if attempt.phase == Phase::Ended && attempt.cleaned {
                continue;
            }
        }
        let lock = attempt_lock(locks, &id)?;
        let runner = Arc::clone(runner);
        let maintenance = Arc::clone(maintenance);
        let poll_id = id.clone();
        let faults = Arc::clone(faults);
        polls.insert(
            id,
            wrq_runner::spawn_named("job-poll", move || {
                if let (Ok(_operation), Ok(_maintenance)) =
                    (lock.try_lock(), maintenance.try_read())
                {
                    let result = runner.poll(&poll_id);
                    let path = runner.directory(&poll_id).join("state.json");
                    let unreadable = result.is_err() && runner.attempt(&poll_id).is_err();
                    let log = faults.lock().map_or(true, |mut faults| {
                        faults.observe(&path, unreadable, Instant::now())
                    });
                    if let Err(error) = result {
                        if !unreadable || log {
                            eprintln!("wrq: runner {poll_id}: {error}");
                        }
                    }
                };
            }),
        );
    }
    Ok(())
}

pub(crate) fn maintain(
    root: std::path::PathBuf,
    runner: Arc<Runner>,
    maintenance: Arc<RwLock<()>>,
    retention_ready: bool,
) -> thread::JoinHandle<Result<bool>> {
    wrq_runner::spawn_named("runner-upkeep", move || {
        // A pending maintenance writer must not stall polling during a long build.
        let Ok(_maintenance) = maintenance.try_write() else {
            return Ok(false);
        };
        runner.maintain()?;
        let configured = runner.configured_images()?;
        let mut retention = runner.config().clone();
        retention.image_names.clone_from(&configured);
        crate::image_retention::run_when_safe(
            &root,
            &crate::switch::running_version(),
            &retention,
            crate::service::now(),
            retention_ready,
        );
        retain_archives(&root, &runner)?;
        Ok(true)
    })
}

pub(crate) fn save_checkpoint_references(
    root: &Path,
    references: &std::collections::BTreeSet<String>,
) -> Result<()> {
    fs::create_dir_all(root.join("attempts"))?;
    let path = root.join("attempts/checkpoint-references.json");
    let staging = root.join("attempts/checkpoint-references.new");
    fs::write(&staging, serde_json::to_vec(references)?)?;
    fs::rename(staging, path)?;
    Ok(())
}

pub(crate) fn protect_attempt(root: &Path, id: &str) -> Result<()> {
    let path = root.join("attempts/accepted-attempts.json");
    let mut accepted: std::collections::BTreeSet<String> = if path.is_file() {
        serde_json::from_slice(&fs::read(&path)?)?
    } else {
        std::collections::BTreeSet::new()
    };
    accepted.insert(id.into());
    save_reference_set(root, "accepted-attempts", &accepted)?;
    wrq_runner::number_start(&root.join("attempts"), id)?;
    Ok(())
}

pub(crate) fn retire_attempts(
    root: &Path,
    retired: &std::collections::BTreeSet<String>,
) -> Result<()> {
    let path = root.join("attempts/accepted-attempts.json");
    if path.is_file() {
        let mut accepted: std::collections::BTreeSet<String> =
            serde_json::from_slice(&fs::read(path)?)?;
        accepted.retain(|id| !retired.contains(id));
        save_reference_set(root, "accepted-attempts", &accepted)?;
    }
    Ok(())
}

fn save_reference_set(
    root: &Path,
    name: &str,
    references: &std::collections::BTreeSet<String>,
) -> Result<()> {
    let path = root.join(format!("attempts/{name}.json"));
    let staging = root.join(format!("attempts/{name}.new"));
    fs::write(&staging, serde_json::to_vec(references)?)?;
    fs::rename(staging, path)?;
    Ok(())
}

pub(crate) fn retain_archives(root: &Path, runner: &Runner) -> Result<()> {
    let removed = retain_with_inputs(root, runner, std::collections::BTreeSet::new())?;
    if let Some(line) = crate::archive::report_sweep(None, removed) {
        eprintln!("{line}");
    }
    Ok(())
}

fn retain_with_inputs(
    root: &Path,
    runner: &Runner,
    mut needed: std::collections::BTreeSet<PathBuf>,
) -> Result<crate::archive::Removed> {
    let mut checkpoints = std::collections::BTreeSet::new();
    let reference_path = root.join("attempts/checkpoint-references.json");
    let references: Option<std::collections::BTreeSet<String>> = if reference_path.is_file() {
        Some(serde_json::from_slice(&fs::read(reference_path)?)?)
    } else {
        None
    };
    let accepted_path = root.join("attempts/accepted-attempts.json");
    let mut accepted: std::collections::BTreeSet<String> = if accepted_path.is_file() {
        serde_json::from_slice(&fs::read(&accepted_path)?)?
    } else {
        std::collections::BTreeSet::new()
    };
    accepted.retain(|id| !finished_without_checkpoint(runner, id));
    save_reference_set(root, "accepted-attempts", &accepted)?;
    for entry in fs::read_dir(root.join("attempts"))? {
        let entry = entry?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if runner.has_attempt(&id).unwrap_or(false) {
            let attempt = runner.attempt(&id)?;
            if !matches!(attempt.phase, Phase::Ended | Phase::Paused) {
                checkpoints.insert(attempt.id.clone());
            }
            // Once the coordinator names references, an ended attempt's checkpoint stays only
            // when it names it or the attempt is accepted and not yet retired: the job ended
            // otherwise, and nobody can resume it.
            let kept = attempt.checkpoint.filter(|checkpoint| {
                attempt.phase != Phase::Ended
                    || accepted.contains(&attempt.id)
                    || references
                        .as_ref()
                        .is_none_or(|references| references.contains(&checkpoint.attempt))
            });
            // Like the coordinator, a runner keeps an input only while its attempt has not ended;
            // a paused one, whose checkpoint is kept, resumes from it.
            if attempt.phase != Phase::Ended
                || (matches!(attempt.outcome, Some(Outcome::Paused(_))) && kept.is_some())
            {
                needed.insert(attempt.tree.with_extension("tar.gz"));
                needed.insert(attempt.tree.clone());
            }
            if let Some(checkpoint) = kept {
                checkpoints.insert(checkpoint.attempt);
            }
        }
    }
    let expired = root.join("attempts/expired");
    if expired.is_dir() {
        for entry in fs::read_dir(expired)? {
            let entry = entry?;
            if entry.path().extension() == Some(std::ffi::OsStr::new("new")) {
                continue;
            }
            let attempt = runner.recover_attempt(&entry.file_name().to_string_lossy())?;
            if keeps_expired_input(&attempt, references.as_ref(), &accepted) {
                needed.insert(attempt.tree.with_extension("tar.gz"));
                needed.insert(attempt.tree);
                checkpoints.insert(attempt.id.clone());
                if let Some(checkpoint) = attempt.checkpoint {
                    checkpoints.insert(checkpoint.attempt);
                }
            }
        }
    }
    // A snapshot the coordinator still names is kept even when no record here says so: a sweep
    // between a checkpoint's creation and its record must not remove what a job will resume from.
    checkpoints.extend(references.into_iter().flatten());
    let removed = crate::archive::prune_archives(
        root,
        &needed,
        std::time::SystemTime::now(),
        runner.config().archive_retention_age,
    )?;
    crate::archive::prune_checkpoints(root, |name| {
        checkpoints.contains(&name.to_string_lossy().into_owned())
    })?;
    Ok(removed)
}

fn keeps_expired_input(
    attempt: &wrq_runner::Attempt,
    references: Option<&std::collections::BTreeSet<String>>,
    accepted: &std::collections::BTreeSet<String>,
) -> bool {
    accepted.contains(&attempt.id)
        || references.map_or_else(
            || attempt.checkpoint.is_some(),
            |references| references.contains(&attempt.id),
        )
}

fn finished_without_checkpoint(runner: &Runner, id: &str) -> bool {
    runner
        .recover_attempt(id)
        .is_ok_and(|attempt| attempt.phase == Phase::Ended && attempt.checkpoint.is_none())
}

pub(crate) fn attempt_lock(locks: &AttemptLocks, id: &str) -> Result<Arc<Mutex<()>>> {
    Ok(Arc::clone(
        locks
            .attempts
            .lock()
            .map_err(|_poison| anyhow::anyhow!("attempt locks poisoned"))?
            .entry(id.into())
            .or_default(),
    ))
}

#[cfg(test)]
pub(crate) fn respond(
    root: &Path,
    runner: &Runner,
    locks: &AttemptLocks,
    maintenance: &RwLock<()>,
    socket: UnixStream,
    limits: ArchiveLimits,
) {
    respond_with_restart(root, runner, locks, maintenance, socket, limits, None);
}

pub(crate) fn respond_with_restart(
    root: &Path,
    runner: &Runner,
    locks: &AttemptLocks,
    maintenance: &RwLock<()>,
    mut socket: UnixStream,
    limits: ArchiveLimits,
    restart: Option<&AtomicBool>,
) {
    let received = Instant::now();
    let mut peer_version = wrq_core::PROTOCOL_VERSION;
    let mut report_id = None;
    let mut restart_after_reply = false;
    let mut fail_if_engine_stalled = false;
    let result = (|| -> Result<RunnerReply> {
        socket.set_read_timeout(Some(Duration::from_secs(10)))?;
        socket.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut input = BufReader::new(&socket);
        let verb = crate::service::read_line(&mut input, 128)?;
        let line_limit = if verb.trim_end() == crate::runner_transport::STAGE_UPDATE {
            socket.set_read_timeout(Some(Duration::from_secs(60)))?;
            96 * 1024 * 1024
        } else {
            limits.compressed.saturating_mul(4).div_ceil(3) + 1024 * 1024
        };
        let request: RunnerRequest =
            serde_json::from_str(&crate::service::read_line(input, line_limit)?)?;
        ensure!(
            request.verb == verb.trim_end(),
            "vm verb does not match request"
        );
        ensure!(
            wrq_core::accepts(request.version),
            "protocol mismatch: coordinator {}, runner {}; update the {} to protocol {}",
            request.version,
            wrq_core::PROTOCOL_VERSION,
            if request.version > wrq_core::PROTOCOL_VERSION {
                "runner"
            } else {
                "coordinator"
            },
            request.version.max(wrq_core::PROTOCOL_VERSION)
        );
        peer_version = request.version;
        fail_if_engine_stalled = matches!(
            request.verb.as_str(),
            "runner-info" | "runner-image-check" | crate::runner_transport::FENCED_CHECK
        );
        if matches!(
            request.verb.as_str(),
            "runner-adopt-unlabelled" | "runner-adopt-unlabelled-host"
        ) {
            ensure!(
                request.id == crate::runner_transport::ADOPT_IMAGE_ID,
                "adoption requires image sentinel id"
            );
        }
        use crate::runner_transport::{
            CLAIMED_START, FENCED_CHECK, FENCED_CLAIMED_START, FENCED_START, LEASED_START,
            MODEL_START, MOVE_CPUSET, PLACEMENT_LAUNCH, PLACEMENT_PREPARE, PLACEMENT_RENEW,
        };
        let preparing = request.verb == PLACEMENT_PREPARE;
        ensure!(
            request.verb != LEASED_START,
            "leased start requires placement preparation and launch authorization"
        );
        let lease_operation = matches!(request.verb.as_str(), PLACEMENT_LAUNCH | PLACEMENT_RENEW);
        ensure!(
            !preparing || request.placement_prepare_instance.as_deref() == Some(runner.instance()),
            "placement preparation runner instance mismatch"
        );
        ensure!(
            lease_operation == request.placement_grant.is_some(),
            "placement grant requires a lease verb and vice versa"
        );
        if let Some(grant) = request
            .placement_grant
            .as_ref()
            .or(request.placement_cleanup.as_ref())
        {
            ensure!(
                grant.instance == runner.instance(),
                "placement grant runner instance mismatch"
            );
        }
        let fenced_start = matches!(request.verb.as_str(), FENCED_START | FENCED_CLAIMED_START);
        let fenced = fenced_start || request.verb == FENCED_CHECK;
        let fence_control = crate::runner_image_fence::control(&request.verb);
        let base_prune = crate::base_prune::runner_verb(&request.verb);
        let moving = request.verb == MOVE_CPUSET;
        let model_fence = request.verb == MODEL_START || request.model_dispatch_instance.is_some();
        let closing_start = request.verb == CLOSE_START;
        use crate::runner_transport::{LOAD_FREEZE, LOAD_THAW};
        let load_control = matches!(request.verb.as_str(), LOAD_FREEZE | LOAD_THAW);
        let build_control = matches!(request.verb.as_str(), RUNNER_STATUS | RUNNER_STOP);
        if request.check_lent_create
            || request.placement_cleanup.is_some()
            || request.prepared_start_owner().is_some()
            || build_control
            || model_fence
            || closing_start
            || request.start_confirm_budget_secs.is_some()
            || request.start_confirmation_instance.is_some()
            || load_control
            || fence_control
            || fenced
            || base_prune
            || moving
            || preparing
            || lease_operation
            || matches!(
                request.verb.as_str(),
                "runner-adopt-unlabelled-host"
                    | "runner-image-check"
                    | "runner-discard-image-claim"
            )
        {
            ensure!(
                request.expected_host.as_deref() == Some(runner.config().host.as_str()),
                "runner host mismatch: expected {:?}, actual {}",
                request.expected_host,
                runner.config().host
            );
        }
        if build_control {
            let key = (request.verb == RUNNER_STOP).then_some(request.id.as_str());
            return Ok(RunnerReply {
                build_report: Some(crate::image_build_stop::report(runner, key)?),
                ..Default::default()
            });
        }
        if !matches!(
            request.verb.as_str(),
            "runner-info"
                | "runner-retain"
                | "runner-images-plan"
                | crate::runner_transport::CPU_LOAD
                | crate::runner_transport::STAGE_UPDATE
                | crate::runner_transport::RUNNER_RESTART
        ) {
            crate::coordinator::valid_id(&request.id)?;
        }
        if request.verb == crate::runner_transport::RUNNER_RESTART {
            restart_after_reply = true;
        }
        if request.settled_history {
            return settled_history(root, runner, &request);
        }
        let observation = matches!(
            request.verb.as_str(),
            "runner-poll" | "runner-recover" | "runner-logs"
        );
        if observation
            && request.placement_cleanup.is_none()
            && runner.placement_settlement(&request.id)?.is_none()
        {
            runner.placement_deadline(&request.id)?;
        }
        report_id = Some((
            request.id.clone(),
            observation && request.placement_cleanup.is_none(),
            request.verb == "runner-logs",
        ));
        let mutating = lease_operation
            || preparing
            || request.placement_cleanup.is_some()
            || request.check_lent_create
            || model_fence
            || closing_start
            || load_control
            || fenced
            || fence_control
            || moving
            || matches!(
                request.verb.as_str(),
                "runner-start"
                    | CLAIMED_START
                    | "runner-image-check"
                    | "runner-discard-image-claim"
                    | "runner-cancel"
                    | "runner-retain"
                    | "runner-freeze"
                    | "runner-unfreeze"
                    | "runner-pause"
            );
        let _maintenance = if mutating {
            Some(
                if fence_control {
                    maintenance.try_read()
                } else {
                    maintenance.read().map_err(Into::into)
                }
                .map_err(|error| {
                    anyhow::anyhow!("runner maintenance lock busy or poisoned: {error}; retry")
                })?,
            )
        } else {
            None
        };
        let lock = attempt_lock(locks, &request.id)?;
        // Saved snapshots are atomic. Readers must not wait behind a build or stop grace period.
        let _operation = if mutating {
            Some(
                if fence_control || moving || closing_start || request.check_lent_create {
                    lock.try_lock()
                } else {
                    lock.lock().map_err(Into::into)
                }
                .map_err(|error| {
                    anyhow::anyhow!("runner attempt lock busy or poisoned: {error}; retry")
                })?,
            )
        } else {
            None
        };
        if let Some(grant) = &request.placement_cleanup {
            ensure!(
                request.verb == "runner-recover",
                "placement cleanup requires runner-recover"
            );
            runner.check_placement_cleanup(&request.id, grant.deadline_ms)?;
            // No pending start can pass its local deadline after this check under the attempt lock.
            settle_lent_create(runner, &request.id)?;
            return Ok(RunnerReply {
                placement_cleaned: runner.discard_unlaunched_placement(&request.id)?
                    && runner.resources(&request.id)?.is_empty(),
                ..Default::default()
            });
        }
        if moving {
            return move_cpuset(runner, &request);
        }
        check_start_confirmation_request(runner, &request)?;
        if closing_start {
            return close_start(root, runner, &request);
        }
        if fenced_start
            || matches!(
                request.verb.as_str(),
                "runner-start" | CLAIMED_START | MODEL_START | PLACEMENT_PREPARE | PLACEMENT_LAUNCH
            )
        {
            ensure!(
                !closed_start_path(root, &request.id).try_exists()?,
                "attempt fenced against start"
            );
        }
        if preparing || request.verb == PLACEMENT_LAUNCH {
            ensure!(
                runner.placement_lease_ready(),
                "placement expiry enforcer is not ready"
            );
            ensure!(
                !crate::runner_image_fence::enabled(),
                "leased starts do not support image reservations"
            );
        }
        if request.verb == PLACEMENT_RENEW {
            let grant = request
                .placement_grant
                .as_ref()
                .context("missing placement grant")?;
            let attempt = runner.attempt(&request.id)?;
            let cap = attempt.started_ms.saturating_add(attempt.timeout_ms);
            ensure!(
                attempt.phase == wrq_runner::Phase::Running
                    && crate::service::now() < cap
                    && grant.deadline_ms <= crate::pool_placement_lease::timeout_stop_deadline(cap),
                "only a running placement may renew within its timeout"
            );
            let deadline = runner.install_placement_grant(
                &request.id,
                &grant.instance,
                grant.deadline_ms,
                true,
            )?;
            return Ok(RunnerReply {
                placement_deadline_ms: Some(deadline),
                ..Default::default()
            });
        }
        if model_fence {
            if request.verb == MODEL_START
                && request
                    .model_dispatch_instance
                    .as_deref()
                    .is_some_and(|owner| owner != runner.instance())
            {
                return Ok(RunnerReply {
                    not_accepted: true,
                    ..Default::default()
                });
            }
            ensure!(
                request.model_dispatch_instance.as_deref() == Some(runner.instance()),
                "model dispatch runner instance mismatch"
            );
        }
        let observing_start = matches!(request.verb.as_str(), "runner-recover" | "runner-poll");
        if observing_start {
            if let Some(reply) = saved_preparation_refusal(root, &request.id)? {
                return Ok(reply);
            }
            if model_fence
                && request.verb == "runner-recover"
                && close_model_start(root, runner, &request)?
            {
                return Ok(RunnerReply {
                    model_never_started: Some(request.id.clone()),
                    ..Default::default()
                });
            }
        }
        anyhow::ensure!(
            fenced
                || !crate::runner_image_fence::enabled()
                || (request.verb != CLAIMED_START
                    && !crate::runner_image_fence::opaque_work(&request)),
            "missing image reservation"
        );
        if let Some(seconds) = request.start_confirm_budget_secs {
            ensure!(
                received.elapsed() < Duration::from_secs(seconds),
                "start confirmation budget exhausted"
            );
            runner.stage_start_confirmation(&request.id, received, seconds)?;
        }
        if fence_control || fenced {
            return crate::runner_image_fence::with_reservation(
                runner,
                locks,
                &request,
                |builds, mark_start| {
                    if fenced_start {
                        return start_reply(root, runner, &request, || {
                            start(root, runner, &request, limits, locks, Some(mark_start))
                        });
                    }
                    operation(root, runner, &request, limits, locks, maintenance, builds)
                },
            );
        }
        if request.check_lent_create && settle_lent_create(runner, &request.id)? {
            return Ok(RunnerReply {
                lent_create_settled: true,
                ..Default::default()
            });
        }
        let result = operation(root, runner, &request, limits, locks, maintenance, &mut Vec::new()).or_else(|error| {
            // Expiration publishes final facts before removing the live snapshot. A reader that
            // crossed that publication can safely retry the read against the final facts.
            if !mutating && error.downcast_ref::<wrq_runner::Error>().is_some_and(|error| matches!(error, wrq_runner::Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound)) {
                operation(root, runner, &request, limits, locks, maintenance, &mut Vec::new())
            } else { Err(error) }
        });
        match result {
            Ok(mut reply) => {
                reply.lent_create_settled |= request.check_lent_create && reply.attempt.is_some();
                Ok(reply)
            }
            Err(error) => {
                // A missed exec reply doesn't stop the original start. Only prove absence
                // after taking its lock, without blocking ordinary snapshot readers.
                let _proof =
                    if observing_start && !mutating {
                        Some(lock.try_lock().map_err(|_| {
                            anyhow::anyhow!("runner attempt operation still in flight")
                        })?)
                    } else {
                        None
                    };
                if observing_start {
                    if let Some(reply) = saved_preparation_refusal(root, &request.id)? {
                        return Ok(reply);
                    }
                }
                let safe_to_release = attempt_error_safe_to_release(root, runner, &request, &error);
                let reason = if safe_to_release
                    && matches!(request.verb.as_str(), "runner-recover" | "runner-poll")
                {
                    quarantine_reason(runner, &request.id).unwrap_or_else(|| error.to_string())
                } else {
                    format!("{error:#}")
                };
                Ok(RunnerReply {
                    error: Some(reason),
                    safe_to_release,
                    ..RunnerReply::default()
                })
            }
        }
    })();
    let mut reply = result.unwrap_or_else(|error| RunnerReply {
        error: Some(error.to_string()),
        ..RunnerReply::default()
    });
    if let Some((id, _, logs_only)) =
        report_id.filter(|(_, observation, _)| *observation || reply.attempt.is_some())
    {
        if let Err(error) = placement_report(runner, &id, &mut reply, logs_only) {
            reply = RunnerReply {
                error: Some(error.to_string()),
                ..Default::default()
            };
        }
    }
    reply.version = peer_version;
    // Every reply, an error reply too, names the runner that wrote it.
    reply.host = Some(runner.config().host.clone());
    reply.instance = Some(runner.instance().to_owned());
    note_engine_stall(runner, fail_if_engine_stalled, &mut reply);
    let _sent = serde_json::to_writer(&socket, &reply);
    let _newline = socket.write_all(b"\n");
    let _closed = socket.shutdown(Shutdown::Both);
    if let Some(flag) = restart.filter(|_| restart_after_reply && reply.error.is_none()) {
        flag.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn note_engine_stall(runner: &Runner, fail_if_stalled: bool, reply: &mut RunnerReply) {
    if let Some(stalled) = runner.engine_poll_stalled(runner.config().engine_stall_after) {
        let secs = stalled.as_secs();
        reply.engine_stalled_secs = Some(secs);
        if fail_if_stalled && reply.error.is_none() {
            reply.error = Some(format!("container engine polling stalled for {secs} s"));
        }
    }
}

fn placement_report(
    runner: &Runner,
    id: &str,
    reply: &mut RunnerReply,
    logs_only: bool,
) -> Result<()> {
    if let Some((held, stop)) = runner.placement_settlement(id)? {
        if logs_only {
            return Ok(());
        }
        let attempt = reply
            .attempt
            .as_ref()
            .filter(|a| a.phase == wrq_runner::Phase::Ended)
            .context("placement settlement is not cleaned")?;
        if !attempt.cleaned {
            ensure!(
                attempt.id == id && attempt.host == runner.config().host,
                "placement cleanup attempt identity mismatch"
            );
            // Send stop evidence for the display, not an unclean terminal attempt.
            reply.placement_cleaning_up = Some(id.into());
            reply.attempt = None;
        }
        reply.placement_deadline_ms = Some(held);
        reply.placement_stop_ms = Some(stop);
    } else {
        reply.placement_deadline_ms = runner.placement_deadline(id)?;
    }
    Ok(())
}

#[derive(serde::Deserialize)]
struct QuarantineEvidence {
    path: std::path::PathBuf,
    error: String,
    #[serde(rename = "observed_at")]
    _observed_at: u64,
}

fn settled_history(root: &Path, runner: &Runner, request: &RunnerRequest) -> Result<RunnerReply> {
    let attempt = runner.recover_attempt(&request.id)?;
    ensure!(
        attempt.cleaned
            && matches!(
                attempt.phase,
                wrq_runner::Phase::Ended | wrq_runner::Phase::Paused
            ),
        "placement history is not settled"
    );
    let mut reply = RunnerReply {
        expired: root.join("attempts/expired").join(&request.id).is_file(),
        ..Default::default()
    };
    match request.verb.as_str() {
        "runner-recover" => reply.attempt = Some(attempt),
        "runner-logs" => {
            let page = runner.log_page(&request.id, request.after)?;
            reply.logs = page.lines;
            reply.cursor = page.cursor;
        }
        _ => anyhow::bail!("settled history requires runner-recover or runner-logs"),
    }
    Ok(reply)
}

fn move_cpuset(runner: &Runner, request: &RunnerRequest) -> Result<RunnerReply> {
    let placement = request
        .placement_move
        .as_ref()
        .context("missing placement move")?;
    ensure!(
        placement.instance == runner.instance(),
        "runner instance mismatch"
    );
    // respond holds the same attempt lock as all runner start verbs, through Compose create.
    let id = &request.id;
    runner.move_placement(id, placement.generation, &placement.cpus, placement.lent)?;
    Ok(RunnerReply::default())
}

pub(crate) fn quarantine_reason(runner: &Runner, id: &str) -> Option<String> {
    let directory = runner.directory(id);
    // A live directory can belong to a later use of the id, not this evidence.
    if directory.exists() {
        return None;
    }
    let parent = directory.parent()?;
    let prefix = format!("{id}.unreadable");
    let expected = directory.join("state.json");
    let entry = fs::read_dir(parent)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let suffix = name.to_str()?.strip_prefix(&prefix)?;
            let number = if suffix.is_empty() {
                0
            } else {
                suffix.strip_prefix('.')?.parse::<u64>().ok()?
            };
            Some((number, entry))
        })
        .max_by_key(|(number, _)| *number)?
        .1;
    if !entry.file_type().ok()?.is_dir() {
        return None;
    }
    let evidence: QuarantineEvidence =
        serde_json::from_slice(&fs::read(entry.path().join("unreadable-error.json")).ok()?).ok()?;
    (evidence.path == expected).then(|| {
        format!(
            "unreadable attempt at {}: {}",
            evidence.path.display(),
            evidence.error
        )
    })
}

pub(crate) fn protected_image_names(mut names: Vec<String>) -> Vec<String> {
    names.push("wrq-job:current".into());
    names.push(format!(
        "ghcr.io/martynovs/wrq-model-check:{}",
        include_str!("../../../../docker.compose/model-check-image-tag").trim()
    ));
    names
}

pub(crate) fn answer_runner_info(
    runner: &Runner,
    request: &RunnerRequest,
    reply: &mut RunnerReply,
) -> Result<()> {
    if request.verb == "runner-info" {
        runner.note_remote_sweep_keys(request.sweep_build_keys.clone());
        match inventory(&runner.config().host) {
            Ok(volumes) => reply.volumes = volumes,
            Err(error) => {
                eprintln!(
                    "wrq: runner {}: volume inventory failed: {error}",
                    runner.config().host
                );
                reply.volumes_error = Some(error.to_string());
            }
        }
        reply.disk = runner.disk_space();
        reply.state_volume = runner.state_volume_size();
        reply.image_report = runner.image_report();
        reply.disk_writes = runner.disk_write_reading();
        reply.cpu_pressure = runner.cpu_pressure();
        reply.topology = runner.config().topology.clone();
        reply.retention_policy = Some(runner.config().into());
        reply.model_dispatch_fence = true;
        reply.start_confirmation_fence = true;
        reply.placement_settlement =
            !crate::runner_image_fence::enabled() && runner.placement_lease_ready();
        reply.placement_lease = reply.placement_settlement;
        reply.placement_prepare_launch = reply.placement_settlement;
        reply.placement_successors = reply.placement_prepare_launch;
        reply.host = Some(runner.config().host.clone());
        reply.runner_version = Some(crate::switch::running_version());
    } else {
        let protected = protected_image_names(request.protected_images.clone());
        reply.image_plan = Some(wrq_runner::preview_images(
            &crate::switch::running_version(),
            &protected,
        )?);
    }
    Ok(())
}

pub(crate) fn check_log(root: &Path, id: &str) -> Result<crate::historical_cache::Remote> {
    check_log_with(root, id, Path::try_exists)
}

pub(crate) fn check_log_with(
    root: &Path,
    id: &str,
    mut exists: impl FnMut(&Path) -> std::io::Result<bool>,
) -> Result<crate::historical_cache::Remote> {
    crate::coordinator::valid_id(id)?;
    let attempts = root.join("attempts");
    if exists(&attempts.join("expired").join(id))? {
        return Ok(crate::historical_cache::Remote::Expired);
    }
    if wrq_runner::attempt_version_readonly(&attempts, id).is_some()
        || exists(&attempts.join(id).join("state.json"))?
    {
        Ok(crate::historical_cache::Remote::Kept)
    } else if exists(&attempts.join("expired").join(id))? {
        Ok(crate::historical_cache::Remote::Expired)
    } else {
        Ok(crate::historical_cache::Remote::Missing)
    }
}

fn operation(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    limits: ArchiveLimits,
    locks: &AttemptLocks,
    maintenance: &RwLock<()>,
    builds: &mut Vec<wrq_runner::Build>,
) -> Result<RunnerReply> {
    if matches!(
        request.verb.as_str(),
        "runner-adopt-unlabelled" | "runner-adopt-unlabelled-host"
    ) {
        return adopt_images(runner, request, maintenance);
    }
    if request.verb == crate::base_prune::CLEAR_INTAKE {
        let _guard = maintenance
            .try_write()
            .map_err(|_| anyhow::anyhow!("runner work is in flight; retry"))?;
        ensure!(!runner.builds.in_flight(), "image build is in flight");
        let report = crate::image_fence::Fence::lock()?
            .clear_intake(&request.id, Some(runner.instance()))?;
        return Ok(RunnerReply {
            host: Some(runner.config().host.clone()),
            image_plan: Some(report),
            ..RunnerReply::default()
        });
    }
    if crate::base_prune::runner_verb(&request.verb) {
        let mut reply = crate::base_prune::runner_operation(
            request,
            runner.config().image_keep_base_versions,
            &protected_image_names(runner.configured_images()?.clone()),
        )?;
        reply.host = Some(runner.config().host.clone());
        return Ok(reply);
    }
    if request.verb == "runner-images-inventory" {
        return Ok(RunnerReply {
            image_inventory: Some(wrq_runner::image_inventory()?),
            ..RunnerReply::default()
        });
    }
    if request.verb == "runner-log-check" {
        return Ok(RunnerReply {
            host: Some(runner.config().host.clone()),
            log_state: Some(check_log(root, &request.id)?),
            ..RunnerReply::default()
        });
    }
    if matches!(
        request.verb.as_str(),
        "runner-image-check" | crate::runner_transport::FENCED_CHECK
    ) {
        let (checked, build_records, _) =
            check_images(root, runner, request, limits, locks, builds)?;
        return Ok(RunnerReply {
            image_check: Some(checked),
            build_records,
            build_retention_age_secs: Some(runner.config().build_retention_age.as_secs()),
            ..RunnerReply::default()
        });
    }
    if request.verb == crate::runner_transport::CPU_LOAD {
        let (cpu_loads, end) = runner.cpu_load_sample();
        return Ok(RunnerReply {
            host: Some(runner.config().host.clone()),
            cpu_loads,
            cpu_load_age: end.map(|end| end.elapsed()),
            ..RunnerReply::default()
        });
    }
    operation_other(root, runner, request, limits, locks)
}

fn adopt_images(
    runner: &Runner,
    request: &RunnerRequest,
    maintenance: &RwLock<()>,
) -> Result<RunnerReply> {
    let min_age = request
        .min_age_s
        .checked_mul(1000)
        .context("minimum age is too large")?;
    Ok(RunnerReply {
        adopt_report: Some(wrq_runner::adopt_unlabelled(
            &request.image_ids,
            crate::service::now(),
            min_age,
            request.dangling,
            maintenance,
            &protected_image_names(runner.configured_images()?.clone()),
        )?),
        ..RunnerReply::default()
    })
}

fn stage_update_reply(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
) -> Result<RunnerReply> {
    let version = request
        .update_version
        .as_deref()
        .context("runner-stage-update requires update_version")?;
    let encoded = request
        .update_bundle
        .as_deref()
        .context("runner-stage-update requires update_bundle")?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded)
        .context("invalid base64 in runner-stage-update")?;
    crate::github_release::install_verified_bundle(root, version, &bytes)?;
    Ok(RunnerReply {
        host: Some(runner.config().host.clone()),
        ..RunnerReply::default()
    })
}

pub(crate) fn operation_other(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    limits: ArchiveLimits,
    locks: &AttemptLocks,
) -> Result<RunnerReply> {
    let mut reply = RunnerReply::default();
    match request.verb.as_str() {
        "runner-retain" => return retain_reply(root, runner, request, locks),
        "runner-discard-image-claim" => {
            let token = request
                .images
                .as_ref()
                .and_then(|images| images.claim.as_ref())
                .context("discard requires a prepared image claim token")?;
            runner
                .image_claims()
                .release(&request.id, token, wrq_runner::ClaimPhase::Ready)?;
            reply.host = Some(runner.config().host.clone());
        }
        "runner-checkpoint" => {
            ensure!(
                root.join("attempts/checkpoints").join(&request.id).is_dir(),
                "kept checkpoint is missing on its host"
            );
            reply.host = Some(runner.config().host.clone());
        }
        crate::runner_transport::STAGE_UPDATE => return stage_update_reply(root, runner, request),
        crate::runner_transport::RUNNER_RESTART => {
            reply.host = Some(runner.config().host.clone());
        }
        "runner-info" | "runner-images-plan" => answer_runner_info(runner, request, &mut reply)?,
        "runner-start"
        | crate::runner_transport::MODEL_START
        | crate::runner_transport::PLACEMENT_PREPARE
        | crate::runner_transport::CLAIMED_START => {
            reply = start_reply(root, runner, request, || {
                start(root, runner, request, limits, locks, None)
            })?;
        }
        crate::runner_transport::PLACEMENT_LAUNCH => {
            let grant = request
                .placement_grant
                .as_ref()
                .context("missing placement grant")?;
            reply.attempt =
                Some(runner.launch_placement(&request.id, &grant.instance, grant.deadline_ms)?);
        }
        "runner-recover" => reply.attempt = Some(runner.recover_attempt(&request.id)?),
        "runner-poll" => reply.attempt = Some(runner.poll_snapshot(&request.id)?),
        "runner-cancel" => reply.attempt = Some(runner.cancel(&request.id)?),
        "runner-freeze" | "runner-unfreeze" | "runner-pause" => {
            reply.attempt = Some(control(runner, request)?);
        }
        crate::runner_transport::LOAD_FREEZE | crate::runner_transport::LOAD_THAW => {
            let revision = request
                .freeze_revision
                .context("missing load control revision")?;
            let attempt = runner.set_load_frozen(
                &request.id,
                request.verb == crate::runner_transport::LOAD_FREEZE,
                revision,
            )?;
            reply.unfreeze_ack = attempt.unfreeze_ack;
            reply.attempt = Some(attempt);
        }
        "runner-logs" => {
            let page = runner.log_page(&request.id, request.after)?;
            reply.logs = page.lines;
            reply.cursor = page.cursor;
        }
        _ => anyhow::bail!("unknown runner verb {}", request.verb),
    }
    complete_attempt_reply(root, runner, request, reply)
}

fn complete_attempt_reply(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    mut reply: RunnerReply,
) -> Result<RunnerReply> {
    reply.expired = root.join("attempts/expired").join(&request.id).is_file();
    if reply.expired && reply.attempt.is_some() {
        reply.attempt = Some(runner.recover_attempt(&request.id)?);
    }
    if let Some(attempt) = &mut reply.attempt {
        reply.placement_prepared = Runner::placement_prepared(attempt);
        report_frozen_duration(&mut attempt.overload_freeze, crate::service::now());
        attempt.usage.samples = runner.take_samples(&request.id);
        attempt.retain_facts_after(request.acknowledged);
    }
    Ok(reply)
}

pub(crate) fn report_frozen_duration(clock: &mut wrq_runner::FreezeTime, now: u64) {
    if clock.since_ms.is_some() || clock.total_ms != 0 {
        clock.observed_elapsed_ms = Some(clock.elapsed_ms(now));
    }
}

fn retain_reply(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    locks: &AttemptLocks,
) -> Result<RunnerReply> {
    let archives = attempt_lock(locks, "@archives")?;
    let _archive = archives
        .lock()
        .map_err(|_| anyhow::anyhow!("archive lock poisoned"))?;
    save_checkpoint_references(root, &request.checkpoint_refs)?;
    save_reference_set(root, "live-attempts", &request.live_attempts)?;
    save_reference_set(root, "retired-attempts", &request.retired_attempts)?;
    wrq_runner::save_coverage(&root.join("attempts"), request.coverage.as_ref())?;
    retire_attempts(root, &request.retired_attempts)?;
    let removed = retain_with_inputs(root, runner, image_inputs(locks)?)?;
    if let Some(line) = crate::archive::report_sweep(None, removed) {
        eprintln!("{line}");
    }
    let claims = runner.image_claims();
    if let Some(coverage) = &request.claim_coverage {
        claims.reconcile(coverage, &request.retained_claims)?;
    }
    Ok(RunnerReply {
        // Measured under the lock every start takes.
        coverage: Some(wrq_runner::Coverage {
            instance: runner.instance().into(),
            number: wrq_runner::highest_number(&root.join("attempts"))?,
        }),
        claim_coverage: Some(claims.coverage()?),
        host: Some(runner.config().host.clone()),
        ..RunnerReply::default()
    })
}

/// An operator control on one attempt; each call is idempotent.
fn control(runner: &Runner, request: &RunnerRequest) -> Result<wrq_runner::Attempt> {
    Ok(match request.verb.as_str() {
        "runner-freeze" => runner.set_frozen(&request.id, true)?,
        "runner-unfreeze" => runner.set_frozen(&request.id, false)?,
        _ => runner.request_pause(&request.id)?,
    })
}

fn image_inputs(locks: &AttemptLocks) -> Result<std::collections::BTreeSet<PathBuf>> {
    let pins = locks
        .image_inputs
        .lock()
        .map_err(|_| anyhow::anyhow!("image input lock poisoned"))?;
    Ok(pins
        .iter()
        .filter_map(Weak::upgrade)
        .flat_map(|path| [path.with_extension("tar.gz"), (*path).clone()])
        .collect())
}

fn check_images(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    limits: ArchiveLimits,
    locks: &AttemptLocks,
    builds: &mut Vec<wrq_runner::Build>,
) -> Result<crate::image_admission::Probe> {
    use crate::image_admission::{check, claim, probe};
    let (checked, batches, age) = if let Some(images) = &request.images {
        probe(runner, &request.id, images.clone(), &request.build_cursors)?
    } else {
        let archives = attempt_lock(locks, "@archives")?;
        let archive_guard = archives
            .lock()
            .map_err(|_| anyhow::anyhow!("archive lock poisoned"))?;
        let mut job = request.image_probe_job()?;
        job.tree = crate::store_archive(
            root,
            request
                .archive
                .as_deref()
                .context("runner-image-check requires archive")?,
            limits,
        )?;
        // Pin the tree before allowing runner-retain to prune. Periodic maintenance excludes
        // the probe with its maintenance read lock. Builds takes a private copy before returning.
        let pin = Arc::new(job.tree.clone());
        {
            let mut pins = locks
                .image_inputs
                .lock()
                .map_err(|_| anyhow::anyhow!("image input lock poisoned"))?;
            pins.retain(|pin| pin.strong_count() != 0);
            pins.push(Arc::downgrade(&pin));
        }
        drop(archive_guard);
        let checked = check(runner, &job, &request.id, &request.build_cursors, builds);
        drop(pin);
        checked?
    };
    Ok((claim(runner, &request.id, checked)?, batches, age))
}

fn check_start_confirmation_request(runner: &Runner, request: &RunnerRequest) -> Result<()> {
    use crate::runner_transport::{
        CLAIMED_START, FENCED_CLAIMED_START, FENCED_START, MODEL_START, PLACEMENT_LAUNCH,
        PLACEMENT_PREPARE,
    };
    let budget = request.start_confirm_budget_secs.is_some();
    ensure!(
        request.verb != PLACEMENT_LAUNCH
            || (!budget && request.start_confirm_deadline_ms.is_none()),
        "start confirmation budget and deadline belong on placement prepare"
    );
    if budget {
        ensure!(
            matches!(
                request.verb.as_str(),
                "runner-start"
                    | CLAIMED_START
                    | FENCED_START
                    | FENCED_CLAIMED_START
                    | MODEL_START
                    | PLACEMENT_PREPARE
            ),
            "start confirmation budget requires a start or placement prepare"
        );
    }
    if budget || request.verb == CLOSE_START || request.start_confirmation_instance.is_some() {
        ensure!(
            request.start_confirmation_instance.as_deref() == Some(runner.instance()),
            "start confirmation runner instance mismatch"
        );
    }
    Ok(())
}

fn closed_start_path(root: &Path, id: &str) -> PathBuf {
    root.join(format!("closed-start-{id}"))
}

// The attempt lock excludes all start verbs, recovery that mutates state, and polling.
// The fence outlives retained attempt facts; it must be durable before returning proof.
pub(crate) fn close_start(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
) -> Result<RunnerReply> {
    use crate::runner_transport::ClosedStart;

    let id = &request.id;
    crate::image_fence::record(&closed_start_path(root, id), &true)?;
    let (state, attempt) = if recorded_attempt(&root.join("attempts"), id)? {
        let mut attempt = runner.recover_attempt(id)?;
        ensure!(attempt.id == *id, "attempt snapshot identity mismatch");
        if attempt.phase == Phase::Queued {
            settle_lent_create(runner, id)?;
            ensure!(
                runner.discard_unlaunched_placement(id)?,
                "placement cleanup not confirmed"
            );
            attempt = runner.recover_attempt(id)?;
        }
        if matches!(attempt.phase, Phase::Running | Phase::Stopping) {
            ensure!(
                runner.start_is_live(&attempt)?,
                "attempt execution not confirmed"
            );
            (ClosedStart::Running, Some(attempt))
        } else {
            ensure!(
                attempt.cleaned && matches!(attempt.phase, Phase::Ended | Phase::Paused),
                "attempt cleanup not confirmed"
            );
            (ClosedStart::FinishedAndCleanedUp, Some(attempt))
        }
    } else if runner.lent_create_cleaned(id)? {
        (ClosedStart::FinishedAndCleanedUp, None)
    } else {
        // A durable pre-launch refusal resolves a prior acceptance. Missing facts alone
        // do not; the final inventory and unsettled-create checks still apply to both.
        ensure!(
            saved_preparation_refusal(root, id)?.is_some()
                || !replay_recorded_start(root, runner, request, true)?,
            "attempt state changed during close; retry"
        );
        (ClosedStart::NotStarted, None)
    };
    if !matches!(state, ClosedStart::Running) {
        ensure!(
            !runner.lent_create_pending(id)? && runner.resources(id)?.is_empty(),
            "attempt cleanup not confirmed"
        );
    }
    Ok(RunnerReply {
        closed_start: Some(state),
        attempt,
        ..Default::default()
    })
}

fn model_dispatch_path(root: &Path, id: &str) -> PathBuf {
    root.join(format!("model-dispatch-{id}"))
}

// The same attempt lock covers recovery and every start verb.
fn close_model_start(root: &Path, runner: &Runner, request: &RunnerRequest) -> Result<bool> {
    use crate::image_fence::{read, record};
    let path = model_dispatch_path(root, &request.id);
    if read::<bool>(&path)? == Some(true)
        || replay_recorded_start(root, runner, request, true)?
        || !runner.resources(&request.id)?.is_empty()
    {
        return Ok(false);
    }
    record(&path, &false)?;
    Ok(true)
}

fn model_start_already_recorded(
    root: &Path,
    request: &RunnerRequest,
    job: &crate::Job,
) -> Result<bool> {
    use crate::image_fence::{read, record};
    let bound = request.verb == crate::runner_transport::MODEL_START;
    ensure!(
        !bound || job.tla.is_some(),
        "model start requires a model attempt"
    );
    let path = model_dispatch_path(root, &request.id);
    match read::<bool>(&path)? {
        Some(false) => anyhow::bail!("model attempt fenced against start"),
        Some(true) => Ok(bound),
        None => {
            if !bound && job.tla.is_some() {
                record(&path, &true)?;
            }
            Ok(false)
        }
    }
}

fn claimed_start(request: &RunnerRequest) -> bool {
    use crate::runner_transport::{CLAIMED_START, FENCED_CLAIMED_START};
    matches!(request.verb.as_str(), CLAIMED_START | FENCED_CLAIMED_START)
}

/// Under the attempt lock, settle any uncertain create. True means there is a durable
/// cleanup proof in place of an attempt snapshot.
pub(crate) fn settle_lent_create(runner: &Runner, id: &str) -> Result<bool> {
    if runner.lent_create_pending(id)? {
        let mut attempt = runner.recover_attempt(id).ok();
        ensure!(
            runner.settle_lent_create(id, attempt.as_mut())?,
            "lent CPU reservation held: Compose create settlement unknown"
        );
    }
    Ok(runner.lent_create_cleaned(id)?)
}

fn preparation_refusal_path(root: &Path, id: &str) -> std::path::PathBuf {
    root.join("attempts")
        .join(format!("preparation-refusal-{id}.json"))
}

fn preparation_refusal(message: String) -> RunnerReply {
    RunnerReply {
        error: Some(message),
        safe_to_release: true,
        lent_create_settled: true,
        ..Default::default()
    }
}

fn saved_preparation_refusal(root: &Path, id: &str) -> Result<Option<RunnerReply>> {
    Ok(crate::image_fence::read(&preparation_refusal_path(root, id))?.map(preparation_refusal))
}

pub(crate) fn start_reply(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    run: impl FnOnce() -> Result<wrq_runner::Attempt>,
) -> Result<RunnerReply> {
    if let Some(reply) = saved_preparation_refusal(root, &request.id)? {
        if claimed_start(request) {
            ensure!(
                claim_token(request).is_none_or(|token| token.instance() == runner.instance()),
                ForeignClaim
            );
        }
        return Ok(reply);
    }
    let result = run();
    // These timeouts happen before any launch if there is no attempt or unsettled
    // create. Keep the terminal refusal even when the client has already gone away.
    if let Err(error) = &result {
        if matches!(
            error.downcast_ref::<wrq_runner::Error>(),
            Some(wrq_runner::Error::Io(io))
                if io.kind() == std::io::ErrorKind::TimedOut && io.to_string().starts_with("docker ")
        ) && !error.is::<UncertainAttemptRecord>()
            && !recorded_attempt(&root.join("attempts"), &request.id)?
            && !runner.lent_create_pending(&request.id)?
        {
            let message = format!("{error:#}");
            crate::image_fence::record(&preparation_refusal_path(root, &request.id), &message)?;
            return Ok(preparation_refusal(message));
        }
    }
    let mut reply = RunnerReply::default();
    let fenced = request
        .job
        .as_ref()
        .is_some_and(crate::Job::checks_launch_settlement);
    match result {
        Ok(attempt) => {
            runner.confirm_launch_receipt(&attempt)?;
            let check = request
                .admission
                .as_ref()
                .and_then(|admission| admission.tests_pool.as_ref())
                .is_some_and(|share| share.lent);
            reply.lent_create_settled =
                (check || fenced) && !runner.lent_create_pending(&request.id)?;
            reply.attempt = Some(attempt);
        }
        Err(error)
            if (claimed_start(request) || request.prepared_start_owner().is_some())
                && matches!(
                    error.downcast_ref(),
                    Some(wrq_runner::Error::StalePreparedClaim)
                ) =>
        {
            reply.not_accepted = true;
        }
        Err(error) if fenced || request.verb == crate::runner_transport::PLACEMENT_PREPARE => {
            // The start owns the attempt lock. A probe cannot launch before attempt state is
            // saved; account for expired state and an unresolved launch marker as well.
            reply.safe_to_release = !error.is::<ForeignClaim>()
                && !error.is::<UncertainAttemptRecord>()
                && recorded_attempt(&root.join("attempts"), &request.id).is_ok_and(|found| !found)
                && !runner.lent_create_pending(&request.id).unwrap_or(true)
                && runner
                    .resources(&request.id)
                    .is_ok_and(|ids| ids.is_empty());
            reply.lent_create_settled = reply.safe_to_release;
            reply.error = Some(format!("{error:#}"));
        }
        Err(error) => return Err(error),
    }
    Ok(reply)
}

fn start(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    limits: ArchiveLimits,
    locks: &AttemptLocks,
    mark_start: Option<&mut dyn FnMut() -> std::io::Result<()>>,
) -> Result<wrq_runner::Attempt> {
    let archives = attempt_lock(locks, "@archives")?;
    let _archive = archives
        .lock()
        .map_err(|_poison| anyhow::anyhow!("archive lock poisoned"))?;
    crate::coordinator::valid_id(&request.id)?;
    let mut job = request.job.clone().context("runner-start requires job")?;
    ensure!(job.attempt_id() == request.id, "runner attempt id mismatch");
    validate_placement_job(request, &job, runner.config().scratch_dir.is_some())?;
    if model_start_already_recorded(root, request, &job)? {
        return runner
            .recover_attempt(&request.id)
            .context(UncertainAttemptRecord);
    }
    ensure!(
        !runner.lent_create_cleaned(&request.id)?,
        "attempt was already settled by lent create cleanup"
    );
    let preparing = request.verb == crate::runner_transport::PLACEMENT_PREPARE;
    let claimed = claimed_start(request);
    let bound = request.verb == crate::runner_transport::MODEL_START;
    let prepared_owner = request.prepared_start_owner();
    let prepare_claim = prepared_owner.is_some();
    if let Some(attempt) = start_acceptance(root, runner, request, &job, bound, prepared_owner)? {
        return Ok(attempt);
    }
    ensure!(
        runner.resources(&request.id)?.is_empty(),
        "attempt resources exist without state; refusing another start"
    );
    // A missing token proves non-acceptance only after checking for a recorded attempt.
    if claimed && claim_token(request).is_none() {
        return Err(wrq_runner::Error::StalePreparedClaim.into());
    }
    use crate::runner_transport::{FENCED_CLAIMED_START, FENCED_START};
    job.tree = crate::store_archive(
        root,
        request
            .archive
            .as_deref()
            .context("runner-start requires archive")?,
        limits,
    )?;
    let admission = request
        .admission
        .as_ref()
        .context("runner-start requires admission")?;
    ensure!(
        admission.id == wrq_core::JobId::new(&job.id) && admission.cpus == job.cpu_ids,
        "runner admission does not match job"
    );
    ensure!(
        admission
            .tests_pool
            .as_ref()
            .filter(|share| share.lent)
            .is_none_or(|share| {
                request.expected_host.as_deref() == Some(&runner.config().host)
                    && share
                        .ids
                        .iter()
                        .all(|cpu| runner.config().tla_cpus.contains(cpu))
            }),
        "lent launch does not match runner host or TLA CPUs"
    );
    if preparing {
        let file = wrq_core::JobFile::parse_saved(&job.job_file)?;
        let declared = crate::service::admitted_container_job(file.job(&job.name)?, admission);
        let until = request
            .placement_prepare_until_ms
            .context("missing preparation deadline")?;
        runner.observe_attempt_images(
            &job.id,
            &request.id,
            &job.source.project,
            &job.tree,
            wrq_runner::ImageUseSource::Compose(&declared, None, false),
        );
        return Ok(runner.prepare_placement(
            wrq_runner::RunRequest {
                id: &request.id,
                tree: &job.tree,
                job: &declared,
                cpu_ids: &job.cpu_ids,
                tests_pool: admission.tests_pool.as_ref(),
                args: &job.args,
                project: &job.source.project,
                worktree: &job.source.worktree,
                owner: job.source.owner.as_deref(),
            },
            until,
        )?);
    }
    let project_claimed = request
        .images
        .as_ref()
        .map(|images| runner.claim_prepared_project(&request.id, images))
        .transpose()?;
    ensure!(
        project_claimed.unwrap_or(true),
        "prepared Compose project name is no longer available"
    );
    let mut prepared = request.images.as_ref().filter(|_| prepare_claim).cloned();
    if let Some(images) = prepared.as_mut().filter(|images| images.claim.is_none()) {
        // Claim before saving the attempt; a stale prepared image has not been accepted yet.
        runner.claim_prepared_images(&request.id, images)?;
    }
    let no_build = wrq_runner::PreparedImages::default();
    let images = prepared.as_ref().or(request.images.as_ref()).or_else(|| {
        (matches!(request.verb.as_str(), FENCED_START | FENCED_CLAIMED_START)).then_some(&no_build)
    });
    crate::service::observe_start_images(runner, &job, admission, request.size.as_ref(), images);
    // Remote starts still accept only the Forgejo launch payload. The coordinator's
    // in-process binding is not sent over the runner protocol.
    let forge = &crate::forge_adapter::Forgejo;
    if claimed || bound || prepare_claim {
        let mut mark_start = mark_start;
        let mut accept = || {
            if bound {
                crate::image_fence::record(&model_dispatch_path(root, &request.id), &true)
                    .map_err(std::io::Error::other)?;
            }
            protect_attempt(root, &request.id).map_err(std::io::Error::other)?;
            mark_start.as_mut().map_or(Ok(()), |mark| mark())
        };
        return crate::service::start_job(
            forge,
            runner,
            &job,
            admission,
            request.size.as_ref(),
            images,
            Some(&mut accept),
        );
    }
    crate::service::start_job(
        forge,
        runner,
        &job,
        admission,
        request.size.as_ref(),
        images,
        mark_start,
    )
}

/// Recover prior acceptance before checking a claim; keep legacy acceptance ordering otherwise.
fn start_acceptance(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    job: &crate::Job,
    bound: bool,
    prepared_owner: Option<&str>,
) -> Result<Option<wrq_runner::Attempt>> {
    if let Some(owner) = prepared_owner {
        ensure!(owner == runner.instance(), ForeignClaim);
    }
    let claim_checked = claimed_start(request) || prepared_owner.is_some();
    if claim_checked {
        validate_claimed_dispatch(runner, request, job)?;
    } else if !bound {
        protect_attempt(root, &request.id)?;
    }
    if replay_recorded_start(root, runner, request, claim_checked || bound)? {
        return recover_recorded_start(root, runner, &request.id, claim_checked).map(Some);
    }
    Ok(None)
}

fn recover_recorded_start(
    root: &Path,
    runner: &Runner,
    id: &str,
    claimed: bool,
) -> Result<wrq_runner::Attempt> {
    if claimed {
        protect_attempt(root, id)?;
    }
    runner.recover_attempt(id).context(UncertainAttemptRecord)
}

fn validate_placement_job(
    request: &RunnerRequest,
    job: &crate::Job,
    has_scratch: bool,
) -> Result<()> {
    if request.verb != crate::runner_transport::PLACEMENT_PREPARE {
        ensure!(
            !job.placement_successor,
            "fenced successor requires placement preparation"
        );
        return Ok(());
    }
    ensure!(
        request.images.is_none() && request.image_reservation.is_none(),
        "placement preparation does not support image claims"
    );
    ensure!(
        job.tla.is_none() && !job.is_ci() && !job.id.starts_with(crate::version_build::PREFIX),
        "leased start requires an ordinary container job"
    );
    ensure!(
        crate::pool_placement_lease::fenced_attempt_number(job),
        "leased starts require the first attempt or a fenced-loss successor"
    );
    let file = wrq_core::JobFile::parse_saved(&job.job_file)?;
    let declared = file.job(&job.name)?;
    ensure!(
        !declared.freeze,
        "leased start does not support freeze-ready jobs"
    );
    ensure!(
        !(declared.tools && declared.image.is_some()),
        "leased start does not support a foreign-tools probe"
    );
    ensure!(
        declared.outputs.is_empty() && !(has_scratch && declared.scratch),
        "leased start does not support declared outputs or scratch cleanup"
    );
    Ok(())
}

fn replay_recorded_start(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    claimed: bool,
) -> Result<bool> {
    if claimed {
        let attempts = root.join("attempts");
        let found = recorded_attempt(&attempts, &request.id).context(UncertainAttemptRecord)?;
        if !found {
            // The acceptance record outlives the attempt facts and containers. Losing those
            // facts cannot turn a previously accepted start into a proven refusal.
            let path = attempts.join("accepted-attempts.json");
            let accepted = match fs::symlink_metadata(&path) {
                Ok(_) => Some(fs::read(&path).context(UncertainAttemptRecord)?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error).context(UncertainAttemptRecord),
            };
            let accepted = match accepted {
                Some(bytes) => serde_json::from_slice::<std::collections::BTreeSet<String>>(&bytes)
                    .context(UncertainAttemptRecord)?,
                None => Default::default(),
            };
            ensure!(!accepted.contains(&request.id), UncertainAttemptRecord);
        }
        return Ok(found);
    }
    Ok(runner.has_attempt(&request.id).unwrap_or(false)
        || runner.recover_attempt(&request.id).is_ok())
}

fn attempt_error_safe_to_release(
    root: &Path,
    runner: &Runner,
    request: &RunnerRequest,
    error: &anyhow::Error,
) -> bool {
    if error.is::<ForeignClaim>() || error.is::<UncertainAttemptRecord>() {
        return false;
    }
    let is_cancel = request.verb == "runner-cancel";
    let no_record = if claimed_start(request) || is_cancel {
        recorded_attempt(&root.join("attempts"), &request.id).is_ok_and(|found| !found)
    } else {
        !runner.has_attempt(&request.id).unwrap_or(true)
    };
    let is_not_found = error.downcast_ref::<wrq_runner::Error>().is_some_and(
        |err| matches!(err, wrq_runner::Error::Io(io) if io.kind() == std::io::ErrorKind::NotFound),
    );
    let record = if !no_record {
        wrq_core::AttemptRecordPresence::Present
    } else if is_not_found {
        wrq_core::AttemptRecordPresence::Missing
    } else {
        wrq_core::AttemptRecordPresence::Corrupt
    };
    if is_cancel {
        if wrq_core::decide_recordless_cancel(true, record, false)
            != wrq_core::RecordlessCancelAction::TeardownRecordless
        {
            return false;
        }
        let teardown_complete = runner.cleanup_recordless(&request.id).unwrap_or(false);
        let resources_empty = runner
            .resources(&request.id)
            .is_ok_and(|ids| ids.is_empty());
        return wrq_core::recordless_safe_to_release(record, resources_empty, teardown_complete);
    }
    no_record
        && runner
            .resources(&request.id)
            .is_ok_and(|ids| ids.is_empty())
}

pub(crate) fn recorded_attempt(attempts: &Path, id: &str) -> Result<bool> {
    if wrq_runner::attempt_version_readonly(attempts, id).is_some() {
        return Ok(true);
    }
    for path in [
        attempts.join(id).join("state.json"),
        attempts.join("expired").join(id),
    ] {
        // A broken symlink is a record we cannot read, not proof of absence.
        match fs::symlink_metadata(&path) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("check attempt record {}", path.display()))
            }
        }
    }
    Ok(false)
}

fn validate_claimed_dispatch(
    runner: &Runner,
    request: &RunnerRequest,
    job: &crate::Job,
) -> Result<()> {
    ensure!(
        job.tla.is_none() && !job.is_ci(),
        "claimed starts are for ordinary container jobs"
    );
    ensure!(
        claim_token(request).is_none_or(|token| token.instance() == runner.instance()),
        ForeignClaim
    );
    Ok(())
}

fn claim_token(request: &RunnerRequest) -> Option<&wrq_runner::ClaimToken> {
    request.images.as_ref()?.claim.as_ref()
}

#[derive(Debug, thiserror::Error)]
#[error("claimed start belongs to a different runner instance")]
struct ForeignClaim;

#[derive(Debug, thiserror::Error)]
#[error("cannot recover the recorded attempt")]
struct UncertainAttemptRecord;

#[expect(
    clippy::indexing_slicing,
    reason = "serde_json object access returns null for absent labels"
)]
fn volume_id_from_labels(record: &serde_json::Value) -> Option<String> {
    let labels = &record["Labels"];
    let (Some(project), Some(worktree), Some(key)) = (
        labels["wrq.source.project"].as_str(),
        labels["wrq.source.worktree"].as_str(),
        labels["wrq.volume.key"].as_str(),
    ) else {
        return None;
    };
    Some(crate::pool_config::volume_id(
        &crate::Source {
            project: project.into(),
            worktree: worktree.into(),
            agent: None,
            branch: None,
            repository: None,
            owner: None,
        },
        key,
    ))
}

#[expect(
    clippy::indexing_slicing,
    reason = "serde_json object access returns null for absent labels"
)]
fn inventory_via_engine(
    engine: &dyn wrq_runner::ContainerEngine,
    host: &str,
) -> Result<std::collections::BTreeSet<String>> {
    let mut volumes = std::collections::BTreeSet::new();
    for record in engine.list_volumes(std::time::Duration::from_secs(10))? {
        let labels = &record["Labels"];
        if labels["wrq.persistent"].as_str() == Some("true")
            && labels["wrq.host"].as_str() == Some(host)
        {
            if let Some(id) = volume_id_from_labels(&record) {
                volumes.insert(id);
            }
        }
    }
    Ok(volumes)
}

fn inventory(host: &str) -> Result<std::collections::BTreeSet<String>> {
    let engine = wrq_runner::active_engine()
        .ok_or_else(|| anyhow::anyhow!("no container engine socket available"))?;
    inventory_via_engine(engine.as_ref(), host)
}

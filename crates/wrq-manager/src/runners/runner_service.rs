//! A host-local runner. Per-attempt locks serialize observation and commands, while maintenance
//! waits for all operations to finish. Docker builds never hold another attempt's lock.
use crate::{
    image_build_stop::{RUNNER_STATUS, RUNNER_STOP},
    runner_events::RunnerEventLog,
    runner_transport::{RunnerReply, RunnerRequest, CLOSE_START},
    ArchiveLimits, ServiceShutdown,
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

mod bridge;
#[cfg(test)]
pub(crate) use bridge::forward_to_runner_sock;
pub(crate) use bridge::run_quic_bridge;
mod socket;
pub(crate) use socket::join_service;
use socket::{spawn_accept_loop, AcceptContext};
mod retention;
pub(crate) use retention::retain_archives;
use retention::retain_with_inputs;
mod response;
#[cfg(test)]
pub(crate) use response::note_engine_stall;
#[cfg(test)]
pub(crate) use response::respond;
pub(crate) use response::respond_with_wake;
mod operations;
#[cfg(test)]
pub(crate) use operations::{
    answer_runner_info, check_log_with, operation_other, report_frozen_duration,
};
pub(crate) use operations::{check_log, protected_image_names, quarantine_reason};
use operations::{move_cpuset, operation, placement_report, settled_history};
mod start;
#[cfg(test)]
pub(crate) use start::recorded_attempt;
use start::{
    attempt_error_safe_to_release, check_start_confirmation_request, close_model_start,
    saved_preparation_refusal, start,
};
pub(crate) use start::{close_start, settle_lent_create, start_closed, start_reply};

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
    /// Manager's iroh endpoint address or endpoint identity.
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
    serve_runner_with_quic(
        root,
        config,
        limits,
        None,
        ServiceShutdown::flag_only(shutdown),
    )
}

/// Run one host's execution service, optionally maintaining an outbound `noq` QUIC link to a pool
/// manager that forwards manager commands to the local runner socket with automatic reconnect.
/// A managed runner refuses to start with an incompatible telemetry database.
pub fn serve_runner_with_quic(
    root: &Path,
    config: RunnerConfig,
    limits: ArchiveLimits,
    quic: Option<QuicRunnerOptions>,
    shutdown: ServiceShutdown<'_>,
) -> Result<()> {
    crate::usage::begin();
    crate::service::name_tick();
    serve_with_interval(
        root,
        config,
        limits,
        quic,
        shutdown,
        Duration::from_secs(180),
    )
}

#[cfg(test)]
pub(crate) fn serve_inner(
    root: &Path,
    config: RunnerConfig,
    limits: ArchiveLimits,
    shutdown: &AtomicBool,
    maintenance_interval: Duration,
) -> Result<()> {
    serve_with_interval(
        root,
        config,
        limits,
        None,
        ServiceShutdown::flag_only(shutdown),
        maintenance_interval,
    )
}

fn serve_with_interval(
    root: &Path,
    config: RunnerConfig,
    limits: ArchiveLimits,
    quic: Option<QuicRunnerOptions>,
    shutdown: ServiceShutdown<'_>,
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
    Runner::check_combined_storage(root)?;
    let quic = quic
        .map(|opts| {
            RunnerEventLog::open(&root.join("runner-events.sqlite"))
                .map(|event_log| (opts, event_log))
        })
        .transpose()?;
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
    let mut publisher = None;
    let (inventory, changes) = tokio::sync::watch::channel(());
    let _bridge = quic.map(|(opts, event_log)| {
        let sock_path = path.clone();
        let host = runner.config().host.clone();
        let (stop, cancelled) = tokio::sync::oneshot::channel();
        let samples = opts
            .host_config
            .as_ref()
            .and_then(wrq_core::HostConfig::tests_pool)
            .map(|_| {
                let (send, receive) = tokio::sync::watch::channel(Arc::default());
                publisher = Some(send);
                receive
            });
        let handle = wrq_runner::spawn_named("wrq-quic-runner", move || {
            run_quic_bridge(
                &sock_path, &host, &opts, cancelled, event_log, samples, changes,
            );
        });
        BridgeGuard {
            stop: Some(stop),
            handle: Some(handle),
        }
    });
    let mut retry = crate::docker_retry::DockerRetry::default();
    maintain_until_ready(&runner, &mut retry, shutdown.flag)?;
    // As in the combined service: readings every second for the polls and the samples.
    crate::service::sample_apart(&runner, publisher);
    let (wake_send, wake_receive) = mpsc::channel();
    let _signals = shutdown.listen(wake_send.clone())?;
    runner.set_exit_wake(wake_send.clone());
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
            wake: wake_send,
        },
    )?;
    let mut polls = Polls::new();
    // Discover attempts left by the previous process before relying on socket notifications.
    let mut poll_due = true;
    let faults = Arc::new(Mutex::new(PollFaults::default()));
    let mut upkeep = None::<thread::JoinHandle<Result<bool>>>;
    let mut maintained = Instant::now();
    let mut next_probe = maintained;
    let mut image_sweep = crate::image_sweep::ImageSweep::default();
    let mut stalled = false;
    let mut image_recording = crate::update_startup::ImageRecording::default();
    crate::Startup::report(root, "service up", None);
    while !shutdown.flag.load(Ordering::Relaxed) && !restart.load(Ordering::Relaxed) {
        let pass = Instant::now();
        let volume_in = runner.poll_state_volume(root);
        image_recording.tick(root, runner.config(), true, false, Instant::now());
        // Expire stale coordinator build keys on every tick, even mid-sweep, so an
        // in-flight image sweep fails closed if the coordinator stops polling.
        let remote_sweep_keys = runner.remote_sweep_keys(Duration::from_secs(60));
        let sweeping = image_sweep.running();
        image_sweep.tick_when_ready_with_keys(
            &runner,
            root,
            started.elapsed(),
            launcher_interval,
            None,
            || Some(remote_sweep_keys),
        );
        // Reuse existing observations: the hint itself never scans the engine or disk.
        let stall_in = runner.engine_stall_in(runner.config().engine_stall_after, pass);
        let engine_stalled = stall_in.is_zero();
        if (sweeping && !image_sweep.running()) || stalled != engine_stalled {
            inventory.send_replace(());
            stalled = engine_stalled;
        }
        if let Some(task) = upkeep.take_if(|task| task.is_finished()) {
            if finish_maintenance(&mut retry, task)? {
                maintained = Instant::now();
                inventory.send_replace(());
            }
            poll_due = true;
        }
        if poll_due {
            poll_attempts(root, &runner, &locks, &maintenance, &mut polls, &faults)?;
        }
        let at = Instant::now();
        let maintenance_in = maintenance_interval
            .saturating_sub(at.duration_since(maintained))
            .max(next_probe.saturating_duration_since(at))
            .max(retry.delay(at));
        if upkeep.is_none() && maintenance_in.is_zero() {
            // Pace lock probes regardless of the result, without changing the Docker retry clock.
            next_probe = at + Duration::from_secs(1);
            upkeep = Some(maintain(
                root.to_path_buf(),
                Arc::clone(&runner),
                Arc::clone(&maintenance),
                image_recording.retention_ready(started.elapsed() >= launcher_interval),
            ));
        }
        let active = !polls.is_empty()
            || upkeep.is_some()
            || image_sweep.running()
            || image_recording.blocks_switch();
        // Drain only here: a start committed after poll_ids must trigger another pass.
        let timeout = if active {
            // Collect background tasks, expire in-flight sweep keys and observe attempts.
            Duration::from_millis(100)
        } else {
            let images_in = image_sweep.next_in(&runner, started.elapsed(), launcher_interval);
            let remaining = maintenance_in
                .min(images_in)
                .min(volume_in.saturating_sub(pass.elapsed()));
            // During a stall, notice recovery promptly even without a socket request.
            runner_wait(
                remaining,
                stall_in.saturating_sub(pass.elapsed()),
                stalled || shutdown.signals.is_empty(),
            )
        };
        let woke = wait_for_runner_wake(&wake_receive, timeout);
        if woke {
            // Starts and exits can change persistent volumes and free space.
            inventory.send_replace(());
        }
        poll_due = woke || !polls.is_empty();
    }
    drop(image_sweep);
    accept_loop.stop_and_join();
    join_service(polls, upkeep)?;
    runner.stop_exit_waiters();
    fs::remove_file(path)?;
    Ok(())
}

struct BridgeGuard {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for BridgeGuard {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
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

pub(crate) fn runner_wait(upkeep_in: Duration, stall_in: Duration, poll: bool) -> Duration {
    if poll {
        upkeep_in.min(Duration::from_millis(500))
    } else {
        upkeep_in.min(stall_in)
    }
}

pub(crate) fn wait_for_runner_wake(wake: &mpsc::Receiver<()>, timeout: Duration) -> bool {
    if wake.recv_timeout(timeout).is_err() {
        return false;
    }
    for _ in 0..31 {
        if wake.try_recv().is_err() {
            break;
        }
    }
    true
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
    for id in runner.poll_ids()? {
        if polls.contains_key(&id) || !root.join("attempts").join(&id).exists() {
            continue;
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
                    let path = runner.directory(&poll_id);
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

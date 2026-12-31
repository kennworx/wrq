//! Pool coordinator: commit placement, then issue one bounded operation per attempt. The runner
//! owns Docker and original logs; atomic local snapshots preserve the existing HTTP log API.
use crate::forge_adapter::ForgeStartup;
use crate::{
    controls::Step,
    runner_transport::{Remote, RunnerClient, RunnerFault, RunnerReply, RunnerRequest, Runners},
    ArchiveLimits, Job, Manager, SqliteStore, Store,
};
use anyhow::{Context, Error, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::net::UnixListener,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use wrq_core::UnixMillis;
use wrq_runner::Phase;

mod registration;
#[cfg(test)]
pub(crate) use registration::sync_registered_runners;
pub(crate) use registration::{
    build_remotes, init_elastic_dry_run_from_hub, start_quic_hub, sync_hub_if_present,
};
use registration::{
    ensure_observed_host_present, is_departed_elastic_host, update_runner_capabilities,
};
mod retention;
use retention::refresh_retention;
#[cfg(test)]
pub(crate) use retention::retention_targets;
pub(crate) use retention::{retired_attempts, runner_checkpoint_refs, runner_live_attempts};
mod settlement;
#[cfg(test)]
pub(crate) use settlement::settle_task;
use settlement::{cleanup_held, load_hold_runner, proves_absence, settle_task_at};
mod observation;
pub(crate) use observation::{cache, observe_retention};
use observation::{observe, observe_load};
mod images;
pub(crate) use images::image_probe;
#[cfg(test)]
pub(crate) use images::refresh_reservations;
use images::{clear_host_image_checks, refresh_images, refresh_reservations_at};
mod admission;
use admission::tick_unix;
pub(crate) use admission::SUCCESSOR_WAIT;
#[cfg(test)]
pub(crate) use admission::{poll_request, request_start_proofs, tick, tick_at};

pub(crate) type Tasks = BTreeMap<String, JoinHandle<Result<RunnerReply>>>;

/// Optional iroh listener settings for accepting remote and cloud runner connections.
#[derive(Clone)]
pub struct IrohPoolOptions {
    /// Manager's private mgr key (`[mgr] key_file`).
    pub secret_key: iroh_base::SecretKey,
    /// Relay configuration (`default`, self-hosted URL, or `disabled` in tests).
    pub relay: crate::pool_config::IrohRelayConfig,
    /// Configured static runner endpoint identities mapped to host names.
    pub host_identities: BTreeMap<iroh_base::EndpointId, String>,
    /// Optional runtime elastic enrollment authority (when `[[elastic]]` groups are configured).
    pub enrollment: Option<Arc<crate::enrollment::EnrollmentAuthority>>,
}

/// Optional QUIC/iroh listener settings for accepting outbound runner connections in pool mode.
#[derive(Clone)]
pub struct QuicPoolOptions {
    /// Optional local UDP address to bind the manager `noq` QUIC hub on.
    pub listen_addr: Option<std::net::SocketAddr>,
    /// Optional iroh listener settings on ALPN `wrq/runner/1`.
    pub iroh: Option<IrohPoolOptions>,
    /// Shared secret token required in every runner's `Hello`.
    pub auth_token: String,
}

/// Serve the global queue for configured remote runners. Clients use the same coordinator
/// socket and Docker-context transport as the combined single-host service.
pub fn serve_pool(
    root: &Path,
    pool: wrq_core::Pool,
    grace_ms: u64,
    limits: ArchiveLimits,
    shutdown: &AtomicBool,
) -> Result<()> {
    serve_pool_with_quic(root, pool, grace_ms, limits, None, shutdown)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal pool tick helper threading hub, reconciler, peer runtime, remotes, and tasks"
)]
fn sync_and_tick<S: Store>(
    hub: Option<&Arc<crate::runner_quic::QuicRunnerHub>>,
    last_epoch: &mut u64,
    coordinator: &mut Manager<S>,
    remotes: &mut Runners,
    tasks: &mut Tasks,
    elastic_reconciler: &mut crate::elastic_reconciler::ElasticReconciler,
    peer_runtime: Option<&mut crate::peer_runtime::PeerRuntime>,
    now: UnixMillis,
) -> Result<()> {
    sync_hub_if_present(hub, coordinator, remotes, last_epoch)?;
    let result = tick_unix(coordinator, remotes, tasks, now);
    coordinator.tick_elastic_dry_run(now.as_millis());
    let _ = elastic_reconciler.poll_async(coordinator, hub, now.as_millis());
    if let Some(peer) = peer_runtime {
        peer.tick(coordinator, now.as_millis());
    }
    result
}

/// Serve the global queue, optionally accepting outbound `noq` QUIC runner connections in addition
/// to the configured Docker-context fallback transport.
pub fn serve_pool_with_quic(
    root: &Path,
    pool: wrq_core::Pool,
    grace_ms: u64,
    limits: ArchiveLimits,
    quic: Option<QuicPoolOptions>,
    shutdown: &AtomicBool,
) -> Result<()> {
    serve_pool_with_options(root, pool, grace_ms, limits, quic, None, shutdown)
}

/// Serve the global queue with optional QUIC/iroh runner hub and optional live `PeerLink` runtime.
pub fn serve_pool_with_options(
    root: &Path,
    pool: wrq_core::Pool,
    grace_ms: u64,
    limits: ArchiveLimits,
    quic: Option<QuicPoolOptions>,
    peer: Option<crate::peer_runtime::PeerRuntimeConfig>,
    shutdown: &AtomicBool,
) -> Result<()> {
    struct HubGuard(Arc<crate::runner_quic::QuicRunnerHub>);
    impl Drop for HubGuard {
        fn drop(&mut self) {
            self.0.shutdown();
        }
    }

    fs::create_dir_all(root)?;
    let label = pool
        .hosts
        .keys()
        .next()
        .cloned()
        .unwrap_or_else(|| "manager".to_owned());
    anyhow::ensure!(
        !pool.hosts.is_empty() || quic.is_some(),
        "pool requires at least one host or --listen-runners"
    );
    anyhow::ensure!(
        quic.as_ref().and_then(|q| q.iroh.as_ref()).is_none() || peer.is_none(),
        "cannot start both iroh runner hub and peer runtime on the same coordinator"
    );
    let lock = claim_pool(root)?;
    crate::service::name_tick();
    let hub = quic
        .map(|opts| start_quic_hub(opts, &label).map(HubGuard))
        .transpose()?;
    let mut peer_runtime = peer
        .map(crate::peer_runtime::PeerRuntime::start)
        .transpose()?;
    let snapshots = crate::http::ListSnapshots::shared(&label);
    let remotes = build_remotes(&pool, hub.as_ref().map(|guard| &guard.0));
    let history = crate::http_attempt_log::RemoteHistory::new(
        root.to_path_buf(),
        remotes.clone(),
        Arc::clone(&snapshots),
    );
    let auth_config = pool
        .hosts
        .values()
        .find_map(|host| host.ledger.config().auth.clone());
    let http = crate::http::HttpServer::bind_with_source(
        &std::env::var("WRQ_HTTP_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into()),
        root,
        &label,
        snapshots,
        Arc::new(history),
    )?
    .with_auth(auth_config)?
    .with_replay(crate::replay_listener::configured()?)?;
    let result = serve_inner_with_peer(
        root,
        lock,
        pool,
        grace_ms,
        limits,
        shutdown,
        Some(http),
        &remotes,
        hub.as_ref().map(|guard| Arc::clone(&guard.0)),
        peer_runtime.as_mut(),
    );
    if let Some(mut peer) = peer_runtime {
        peer.shutdown();
    }
    drop(hub);
    result
}

pub(crate) fn claim_pool(root: &Path) -> Result<fs::File> {
    let lock = crate::service::lock_state(root)?;
    crate::service::check_coordinator_storage(root, None)?;
    Ok(lock)
}

#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "internal pool loop entry threading optional QUIC hub alongside existing test params"
)]
pub(crate) fn serve_inner(
    root: &Path,
    startup: impl Into<ForgeStartup<wrq_core::Pool>>,
    grace_ms: u64,
    limits: ArchiveLimits,
    shutdown: &AtomicBool,
    http: Option<crate::http::HttpServer>,
    initial_remotes: &Runners,
    quic_hub: Option<Arc<crate::runner_quic::QuicRunnerHub>>,
) -> Result<()> {
    fs::create_dir_all(root)?;
    serve_inner_with_peer(
        root,
        claim_pool(root)?,
        startup,
        grace_ms,
        limits,
        shutdown,
        http,
        initial_remotes,
        quic_hub,
        None,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal pool loop entry threading optional QUIC hub and peer runtime"
)]
pub(crate) fn serve_inner_with_peer(
    root: &Path,
    _lock: fs::File,
    startup: impl Into<ForgeStartup<wrq_core::Pool>>,
    grace_ms: u64,
    limits: ArchiveLimits,
    shutdown: &AtomicBool,
    mut http: Option<crate::http::HttpServer>,
    initial_remotes: &Runners,
    quic_hub: Option<Arc<crate::runner_quic::QuicRunnerHub>>,
    mut peer_runtime: Option<&mut crate::peer_runtime::PeerRuntime>,
) -> Result<()> {
    let cache_max_age = crate::http_attempt_log::configured_max_age()?;
    let mut remotes = initial_remotes.clone();
    let mut last_reg_epoch = 0u64;
    let startup = startup.into();
    let absolute = fs::canonicalize(root)?;
    let root = absolute.as_path();
    let sampling = crate::thread_cpu::start(crate::thread_cpu::INTERVAL);
    let path = root.join("coordinator.sock");
    if path.exists() {
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let pool = &startup.config;
    let host = pool.hosts.keys().next().context("pool requires a host")?;
    let snapshots = crate::http::list_snapshots(http.as_ref(), host);
    let allocation_host = host.clone();
    let mut coordinator = Manager::open_pool_with_forge(
        SqliteStore::open(&root.join("state.sqlite"))?,
        root.into(),
        startup,
        grace_ms,
    )?;
    coordinator.limits = limits;
    coordinator.runners.clone_from(&remotes);
    let mut elastic_reconciler =
        init_elastic_dry_run_from_hub(&mut coordinator, quic_hub.as_ref(), crate::service::now());
    let cap = coordinator.limits.compressed.saturating_mul(4).div_ceil(3) + 1024 * 1024;
    coordinator.start_contact_clocks_at(crate::service::now_unix());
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
        allocation_host,
        Arc::clone(&snapshots.lock().unwrap().snapshot),
    );
    let acceptor = crate::service::SocketAcceptor::with_snapshots(
        listener,
        cap,
        Duration::from_secs(5),
        &snapshots,
    );
    let mut tasks = recover_admissions(&coordinator, &remotes)?;
    let mut inventory_at = UnixMillis::default();
    let mut cpu_load_at = UnixMillis::default();
    let mut cache_maintenance_at = UnixMillis::default();
    let mut metric_maintenance_at = UnixMillis::default();
    let mut metric_maintenance = None;
    let mut forge = coordinator.forge.poller();
    crate::Startup::report(root, "service up", None);
    while !shutdown.load(Ordering::Relaxed) {
        let mut timing = crate::service::PassTiming::new();
        forge.step(&mut coordinator, crate::service::now());
        if poll_pool_http(&mut http, &mut coordinator, &remotes, shutdown, &mut timing)? {
            break;
        }
        timing.mark("forgejo_and_http");
        let request = match acceptor.receive.try_recv() {
            Ok((socket, command)) => Some(respond_socket(
                &mut coordinator,
                &remotes,
                socket,
                &command,
                &snapshots,
            )),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                anyhow::bail!("socket acceptor stopped")
            }
        };
        timing.mark_request(request);
        let now = crate::service::now_unix();
        sync_and_tick(
            quic_hub.as_ref(),
            &mut last_reg_epoch,
            &mut coordinator,
            &mut remotes,
            &mut tasks,
            &mut elastic_reconciler,
            peer_runtime.as_deref_mut(),
            now,
        )?;
        crate::sample_store::maintain(
            &coordinator,
            now,
            &mut metric_maintenance_at,
            &mut metric_maintenance,
        );
        timing.mark("observe_and_admit");
        if now.saturating_duration_since(inventory_at) >= Duration::from_secs(5) {
            refresh(&mut coordinator, &remotes, &mut tasks)?;
            inventory_at = now;
        }
        refresh_cpu_load(&coordinator, &remotes, &mut tasks, &mut cpu_load_at, now);
        timing.mark("inventory");
        if now.saturating_duration_since(cache_maintenance_at) >= Duration::from_mins(1) {
            crate::http_attempt_log::maintain_state(root, &coordinator.state, now, cache_max_age);
            crate::build_log::expire(&coordinator, now.as_millis());
            cache_maintenance_at = now;
        }
        crate::http::publish_list_snapshot_if_due(&snapshots, &mut coordinator);
        timing.mark("publish_list");
        idle(&mut http, &mut coordinator, &mut timing)?;
        timing.mark("sleep");
    }
    drop(acceptor.stop(|socket, command| {
        respond_socket(&mut coordinator, &remotes, socket, &command, &snapshots);
    })?);
    forge.finish();
    let now = crate::service::now_unix();
    for (id, task) in tasks {
        settle_task_at(&mut coordinator, &id, join(task), now)?;
    }
    fs::remove_file(path)?;
    Ok(())
}

fn poll_pool_http<S: Store>(
    http: &mut Option<crate::http::HttpServer>,
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    shutdown: &AtomicBool,
    timing: &mut crate::service::PassTiming,
) -> Result<bool> {
    if let Some(http) = http {
        http.sync_pool_remotes(remotes);
        http.poll(coordinator)?;
        http.poll_fleet_restart(coordinator, Some(remotes), shutdown);
        timing.add_requests(http.take_request_costs());
    }
    Ok(shutdown.load(Ordering::Relaxed))
}

pub(crate) fn idle<S: Store>(
    http: &mut Option<crate::http::HttpServer>,
    coordinator: &mut Manager<S>,
    timing: &mut crate::service::PassTiming,
) -> Result<()> {
    let duration = Duration::from_millis(100);
    if let Some(http) = http {
        // A wait woken by publication needs its keyed read before the next tick.
        http.poll_pool_idle(coordinator, duration)?;
        timing.add_requests(http.take_request_costs());
    } else {
        thread::sleep(duration);
    }
    Ok(())
}

pub(crate) fn respond_socket<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    socket: std::os::unix::net::UnixStream,
    command: &crate::Request,
    snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
) -> String {
    if command.verb == "submit" {
        return respond_submit(
            coordinator,
            socket,
            command,
            snapshots,
            crate::service::now_unix(),
        );
    }
    let replied = std::cell::RefCell::new(Vec::new());
    let detail = crate::service::respond_parsed(
        coordinator,
        &|job, after| fetch_logs(remotes, job, after, &replied),
        socket,
        command,
        &|coordinator| crate::http::publish_list_snapshot(snapshots, coordinator),
    );
    for host in replied.take() {
        coordinator.host_answered_at(&host, crate::service::now_unix());
    }
    detail
}

/// Poll load independently of inventory, with headroom before its five-second expiry.
pub(crate) fn refresh_cpu_load<S: Store>(
    coordinator: &Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    last: &mut UnixMillis,
    now: UnixMillis,
) {
    if now.saturating_duration_since(*last) < Duration::from_secs(1) {
        return;
    }
    *last = now;
    for (name, remote) in remotes {
        if coordinator
            .state
            .pool
            .as_ref()
            .and_then(|pool| pool.hosts.get(name))
            .and_then(|host| host.ledger.config().tests_pool())
            .is_none()
        {
            continue;
        }
        tasks.entry(format!("%load:{name}")).or_insert_with(|| {
            let remote = remote.clone();
            wrq_runner::spawn_named("runner-load", move || {
                let started = std::time::Instant::now();
                let mut reply =
                    remote.call(&RunnerRequest::new(crate::runner_transport::CPU_LOAD, ""))?;
                reply.cpu_load_requested = Some(started);
                Ok(reply)
            })
        });
    }
}

fn respond_submit<S: Store>(
    coordinator: &mut Manager<S>,
    socket: std::os::unix::net::UnixStream,
    command: &crate::Request,
    snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
    now: UnixMillis,
) -> String {
    let mut result = coordinator.handle(command, now.as_millis());
    let mut socket = Some(socket);
    if let Err(error) = &mut result {
        if coordinator.defer_intake_at(error, now, || {
            let socket = socket.take().expect("exec reply socket");
            let command = command.clone();
            let snapshots = Arc::clone(snapshots);
            let version = command.version;
            (
                Box::new(move |coordinator, now| {
                    let mut response = coordinator.handle(&command, now)?;
                    response.recovering = coordinator.recovering;
                    crate::http::publish_list_snapshot(&snapshots, coordinator);
                    Ok(response)
                }),
                Box::new(move |result| crate::service::write_response(socket, result, version)),
            )
        }) {
            return "verb=submit".into();
        }
    }
    reply_submit(
        coordinator,
        socket.expect("immediate reply socket"),
        command,
        snapshots,
        result,
    );
    "verb=submit".into()
}

fn reply_submit<S: Store>(
    coordinator: &mut Manager<S>,
    socket: std::os::unix::net::UnixStream,
    command: &crate::Request,
    snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
    result: Result<crate::Response>,
) {
    let version = if wrq_core::accepts(command.version) {
        command.version
    } else {
        wrq_core::PROTOCOL_VERSION
    };
    crate::http::publish_list_snapshot(snapshots, coordinator);
    crate::service::write_response(
        socket,
        result.map(|mut response| {
            response.recovering = coordinator.recovering;
            response
        }),
        version,
    );
}

pub(crate) fn refresh<S: Store>(
    coordinator: &mut Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
) -> Result<()> {
    for (host, remote) in remotes {
        let key = format!("@{host}");
        if let std::collections::btree_map::Entry::Vacant(entry) = tasks.entry(key) {
            coordinator.model_info_contact.remove(host);
            let mut request = RunnerRequest::new("runner-info", "");
            request.sweep_build_keys = coordinator.image_checks.protected();
            let remote = remote.clone();
            entry.insert(wrq_runner::spawn_named("runner-info", move || {
                remote.call(&request)
            }));
        }
        let key = format!("${host}");
        if let std::collections::btree_map::Entry::Vacant(entry) = tasks.entry(key) {
            let mut request = RunnerRequest::new("runner-retain", "");
            request.checkpoint_refs = runner_checkpoint_refs(coordinator, host);
            request.retired_attempts = retired_attempts(coordinator, host);
            request.live_attempts = runner_live_attempts(coordinator, host);
            request.coverage = coordinator.coverage.get(host).cloned();
            let remote = remote.clone();
            entry.insert(wrq_runner::spawn_named("runner-retain", move || {
                remote.call(&request)
            }));
        }
    }
    refresh_retention(coordinator, remotes, tasks);
    poll_retired_placements(coordinator, remotes, tasks);
    coordinator.retain_archives()
}

fn poll_retired_placements<S: Store>(
    coordinator: &Manager<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
) {
    let Some(pool) = &coordinator.state.pool else {
        return;
    };
    for (attempt, retired) in &pool.retired_placements {
        let key = format!("!lost:{attempt}");
        tasks.entry(key).or_insert_with(|| {
            let remote = remotes[&retired.host].clone();
            let mut request = RunnerRequest::new("runner-recover", attempt);
            request.expected_host = Some(retired.host.clone());
            request.placement_cleanup = Some(crate::runner_transport::PlacementGrant {
                instance: retired.instance.clone(),
                deadline_ms: retired.deadline_ms,
            });
            wrq_runner::spawn_named("runner-recover", move || remote.call(&request))
        });
    }
}

#[cfg(test)]
pub(crate) fn settle_retired_placement<S: Store>(
    coordinator: &mut Manager<S>,
    attempt: &str,
    result: Result<RunnerReply>,
    now: u64,
) -> Result<()> {
    settle_retired_placement_at(coordinator, attempt, result, UnixMillis::from_millis(now))
}

fn settle_retired_placement_at<S: Store>(
    coordinator: &mut Manager<S>,
    attempt: &str,
    result: Result<RunnerReply>,
    now: UnixMillis,
) -> Result<()> {
    let pool = coordinator.state.pool.as_mut().context("missing pool")?;
    let Some(retired) = pool.retired_placements.get(attempt) else {
        return Ok(());
    };
    let Ok(reply) = result else {
        return Ok(());
    };
    if reply.placement_cleaned
        && reply.host.as_ref() == Some(&retired.host)
        && reply.instance.as_ref() == Some(&retired.instance)
    {
        let host = retired.host.clone();
        pool.release_retired_placement(attempt);
        if reply.engine_stalled_secs.is_none() {
            coordinator.host_answered_at(&host, now);
        }
        coordinator.urgent_unsaved = true;
    }
    Ok(())
}

pub(crate) fn recover_admissions<S: Store>(
    coordinator: &Manager<S>,
    remotes: &Runners,
) -> Result<Tasks> {
    let mut tasks = Tasks::new();
    // Observe committed attempt identities; never replay a start after coordinator restart.
    for job in coordinator.state.jobs.values().filter(|job| {
        cleanup_held(coordinator, job)
            || !matches!(job.phase, Phase::Queued | Phase::Ended | Phase::Paused)
    }) {
        let remote = remote_for(remotes, job)?.clone();
        let request = observing(coordinator, "runner-recover", job)?;
        tasks.insert(
            job.id.clone(),
            wrq_runner::spawn_named("runner-recover", move || remote.call(&request)),
        );
    }
    Ok(tasks)
}

/// A request that observes a job's attempt, acknowledging the level facts already stored.
pub(crate) fn observing<S: Store>(
    coordinator: &Manager<S>,
    verb: &str,
    job: &crate::Job,
) -> Result<RunnerRequest> {
    let id = job.attempt_id();
    let mut request = RunnerRequest::new(verb, &id);
    request.acknowledged = coordinator.store.acknowledged(&id)?;
    request.check_lent_create = job.checks_launch_settlement();
    if verb == "runner-recover" {
        request
            .model_dispatch_instance
            .clone_from(&job.model_dispatch_instance);
        if cleanup_held(coordinator, job) {
            request.placement_cleanup = job
                .placement_lease
                .as_ref()
                .map(|issued| issued.grant.clone())
                .or_else(|| {
                    job.placement_preparation.as_ref().map(|pending| {
                        crate::runner_transport::PlacementGrant {
                            instance: pending.instance.clone(),
                            deadline_ms: pending.until_ms,
                        }
                    })
                });
        }
        request.settled_history = job.settled_lease_history();
    }
    bind_expected_host(&mut request, job);
    Ok(request)
}

pub(crate) fn bind_expected_host(request: &mut RunnerRequest, job: &crate::Job) {
    let lent_admission = request
        .admission
        .as_ref()
        .and_then(|admission| admission.tests_pool.as_ref())
        .is_some_and(|share| share.lent);
    if request.image_reservation.is_some()
        || request.placement_cleanup.is_some()
        || request.check_lent_create
        || lent_admission
        || job.direct_lent_launch_cpus.is_some()
        || job.host_lost_cpu_hold
        || request.model_dispatch_instance.is_some()
        || job.start_confirmation_instance.is_some()
    {
        request.expected_host.clone_from(&job.host);
    }
}

fn remote_for<'a>(remotes: &'a Runners, job: &crate::Job) -> Result<&'a Arc<dyn RunnerClient>> {
    remotes
        .get(job.host.as_deref().context("job has no placement")?)
        .context("job host is absent from pool")
}

/// A log page from the job's runner. The host is noted in `replied` when its runner itself replied,
/// so the caller counts it as contact once the request is done. A page from an older runner that
/// names no host is accepted and counted too, with its identity unverified.
pub(crate) fn fetch_logs(
    remotes: &Runners,
    job: &crate::Job,
    after: u64,
    replied: &std::cell::RefCell<Vec<String>>,
) -> Result<wrq_runner::LogPage> {
    let result = remote_for(remotes, job)?.logs_checked(job, after);
    let host = job.host.as_deref().unwrap_or_default();
    if result.as_ref().is_ok_and(|(_, engine_ok)| *engine_ok)
        || result
            .as_ref()
            .err()
            .is_some_and(|e| crate::pool_contact::fault_replied(host, e))
    {
        replied.borrow_mut().push(host.to_owned());
    }
    result.map(|(page, _)| page)
}

pub(crate) fn join(task: JoinHandle<Result<RunnerReply>>) -> Result<RunnerReply> {
    task.join()
        .map_err(|_panic| anyhow::anyhow!("runner operation panicked"))?
}

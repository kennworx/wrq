//! The LAN listener. Queue decisions stay on the coordinator loop; HTTP I/O runs natively on
//! Axum/Hyper over the single shared Tokio runtime.
#![expect(
    clippy::indexing_slicing,
    reason = "JSON field access is on objects created by this module; missing fields read as null"
)]
use crate::{
    http_attempt_log::{answer, AttemptLogAnswer},
    Coordinator, Request, Response as Reply, State, Store,
};
use anyhow::{Context, Result};
use axum::{
    body::Body,
    extract::{Extension, State as AxumState},
    http::{header, HeaderName, HeaderValue, StatusCode},
    response::Response,
    Router,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{oneshot, Semaphore},
    task::JoinSet,
};
use tower::ServiceExt;

#[cfg(test)]
#[path = "tests/http_update_tests.rs"]
mod update_tests;

thread_local! {
    static REQUEST_ORIGIN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    static READ_PATH: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn request_origin() -> Option<String> {
    REQUEST_ORIGIN.with(|origin| origin.borrow().clone())
}

pub(crate) fn with_request_origin<T>(
    path: &str,
    peer: Option<SocketAddr>,
    f: impl FnOnce() -> T,
) -> T {
    let label = peer.map_or_else(
        || format!("http path={path:?}"),
        |peer| format!("http path={path:?} client={peer}"),
    );
    REQUEST_ORIGIN.with(|origin| *origin.borrow_mut() = Some(label));
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REQUEST_ORIGIN.with(|origin| *origin.borrow_mut() = None);
        }
    }
    let _reset = Reset;
    f()
}

struct Operation {
    origin: Option<String>,
    command: Option<Request>,
    snapshot: bool,
    history: bool,
    job_id: Option<String>,
    reply: OperationReply,
}

enum OperationReply {
    Sync(SyncSender<Result<Answer>>),
    Replay(
        tokio::sync::oneshot::Sender<Result<Answer>>,
        tokio::sync::OwnedSemaphorePermit,
    ),
    Lease(
        tokio::sync::oneshot::Sender<Result<Answer>>,
        tokio::sync::OwnedSemaphorePermit,
    ),
    Cancel(
        tokio::sync::oneshot::Sender<Result<Answer>>,
        Arc<tokio::sync::OwnedSemaphorePermit>,
    ),
    Wait(
        tokio::sync::oneshot::Sender<Result<Answer>>,
        Arc<tokio::sync::OwnedSemaphorePermit>,
    ),
}

pub(crate) struct Answer {
    pub(crate) state: Option<Arc<State>>,
    job: Option<Arc<crate::Job>>,
    pub(crate) response: Reply,
}

/// The copy of the queue that page reads share: one clone of the whole state serves every read for
/// a second, not one clone per request, unless the coordinator's revision moved (a request
/// or a save that matters) since it was taken.
#[derive(Default)]
pub(crate) struct Snapshot {
    at: u64,
    revision: u64,
    state: Option<Arc<State>>,
}

/// How long a read may be served from the shared copy.
const SNAPSHOT_MS: u64 = 1000;

impl Snapshot {
    /// The shared copy if it is younger than [`SNAPSHOT_MS`] and was taken at this `revision`; else
    /// `take` makes a new one, which is kept.
    pub(crate) fn get(
        &mut self,
        now: u64,
        revision: u64,
        take: impl FnOnce() -> Result<State>,
    ) -> Result<Arc<State>> {
        if let Some(state) = &self.state {
            if revision == self.revision && now.saturating_sub(self.at) < SNAPSHOT_MS {
                return Ok(Arc::clone(state));
            }
        }
        let state = Arc::new(take()?);
        self.state = Some(Arc::clone(&state));
        self.at = now;
        self.revision = revision;
        Ok(state)
    }
}

pub(crate) struct HttpServer {
    snapshot: Snapshot,
    lease_revision: u64,
    list_snapshots: Arc<Mutex<ListSnapshots>>,
    #[cfg(any(test, feature = "fixtures"))]
    local_addr: SocketAddr,
    receiver_stop: Option<oneshot::Sender<()>>,
    receiver_start: Option<oneshot::Sender<()>>,
    receiver_done: Option<Receiver<()>>,
    receiver_errors: Receiver<String>,
    context: Arc<ContextData>,
    operations: Receiver<Operation>,
    pending_operation: Option<Operation>,
    update_switches: Receiver<crate::update_status::SwitchRequest>,
    fleet_actions: Receiver<crate::fleet_restart::FleetActionRequest>,
    update_reply: std::sync::Weak<()>,
    wake: Option<Receiver<()>>,
    request_costs: Vec<String>,
    replay_listener: Option<crate::replay_listener::Listener>,
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) blocking_runtime: tokio::runtime::Handle,
}

struct HttpInbox {
    operations: Receiver<Operation>,
    update_switches: Receiver<crate::update_status::SwitchRequest>,
    fleet_actions: Receiver<crate::fleet_restart::FleetActionRequest>,
    wake: Receiver<()>,
}

pub(crate) struct ContextData {
    pub(crate) root: PathBuf,
    ended_reader: Arc<dyn crate::storage::EndedJobReader>,
    historical: Arc<dyn crate::http_attempt_log::HistoricalLogSource + Send + Sync>,
    figures_store: Option<Mutex<crate::sample_store::SqliteSampleStore>>,
    figures_error_logged: AtomicBool,
    pub(crate) host: String,
    pub(crate) host_snapshot: Arc<arc_swap::ArcSwapOption<crate::jobs::ListSnapshot>>,
    live_runner: std::sync::OnceLock<Arc<wrq_runner::Runner>>,
    pub(crate) pool_remotes: Arc<Mutex<crate::runner_transport::Runners>>,
    pub(crate) pending_restart: Arc<Mutex<Option<crate::fleet_restart::PendingRestart>>>,
    pub(crate) update_checks: Arc<crate::update::Checks>,
    pub(crate) update_switch: mpsc::SyncSender<crate::update_status::SwitchRequest>,
    pub(crate) fleet_action: mpsc::SyncSender<crate::fleet_restart::FleetActionRequest>,
    loaded_ms: u64,
    send: mpsc::Sender<Operation>,
    pub(crate) wake: mpsc::Sender<()>,
    stop: AtomicBool,
    /// How many running jobs the start is still reconciling, plus one; zero when it is not.
    pub(crate) recovering: AtomicUsize,
    #[cfg(test)]
    handler_ids: Arc<Mutex<std::collections::HashSet<std::thread::ThreadId>>>,
    #[cfg(test)]
    handler_barrier: Mutex<Option<Arc<std::sync::Barrier>>>,
    #[cfg(test)]
    ask_count: Arc<AtomicUsize>,
    pub(crate) active_http: Arc<AtomicUsize>,
    #[cfg(test)]
    status_count: Arc<AtomicUsize>,
    #[cfg(test)]
    pub(crate) page_now: Mutex<Option<u64>>,
    pub(crate) poll_clock: crate::http_replay::PollClock,
    pub(crate) replay_indexes: crate::replay_index::ReplayIndexes,
    pub(crate) replay_dispatch: Arc<crate::replay_http::Dispatch>,
    replay_tick: Arc<tokio::sync::Semaphore>,
    pub(crate) replay_reads: Arc<tokio::sync::Semaphore>,
    pub(crate) wait_slots: Arc<tokio::sync::Semaphore>,
    pub(crate) lease_slots: Arc<tokio::sync::Semaphore>,
    pub(crate) cancel_slots: Arc<tokio::sync::Semaphore>,
    pub(crate) wait_changes: Arc<tokio::sync::watch::Sender<()>>,
    pub(crate) auth: Arc<arc_swap::ArcSwapOption<crate::auth::AuthState>>,
}

impl ContextData {
    fn new(
        root: &Path,
        host: &str,
        list_snapshots: &Mutex<ListSnapshots>,
        historical: Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
        figures_store: Option<Mutex<crate::sample_store::SqliteSampleStore>>,
    ) -> Result<(Arc<Self>, HttpInbox)> {
        let (send, operations) = mpsc::channel();
        let (update_switch, update_switches) = mpsc::sync_channel(1);
        let (fleet_action, fleet_actions) = mpsc::sync_channel(4);
        let (wake_send, wake) = mpsc::channel();
        let (host_snapshot, wait_changes) = {
            let snapshots = list_snapshots
                .lock()
                .map_err(|_poison| anyhow::anyhow!("list snapshot lock poisoned"))?;
            (
                Arc::clone(&snapshots.snapshot),
                Arc::clone(&snapshots.wait_changes),
            )
        };
        let context = Arc::new(Self {
            root: root.into(),
            ended_reader: Arc::new(crate::storage::SqliteEndedJobReader::new(root.into())),
            historical,
            figures_store,
            figures_error_logged: AtomicBool::new(false),
            host: host.into(),
            host_snapshot,
            live_runner: std::sync::OnceLock::new(),
            pool_remotes: Arc::new(Mutex::new(crate::runner_transport::Runners::new())),
            pending_restart: Arc::new(Mutex::new(None)),
            update_checks: Arc::default(),
            update_switch,
            fleet_action,
            loaded_ms: crate::service::now(),
            send,
            wake: wake_send,
            stop: AtomicBool::new(false),
            recovering: AtomicUsize::new(0),
            #[cfg(test)]
            page_now: Mutex::new(None),
            poll_clock: crate::http_replay::PollClock::default(),
            replay_indexes: crate::replay_index::ReplayIndexes::default(),
            #[cfg(test)]
            handler_ids: Arc::new(Mutex::new(std::collections::HashSet::new())),
            #[cfg(test)]
            handler_barrier: Mutex::new(None),
            #[cfg(test)]
            ask_count: Arc::new(AtomicUsize::new(0)),
            active_http: Arc::default(),
            replay_dispatch: Arc::default(),
            replay_tick: Arc::new(tokio::sync::Semaphore::new(64)),
            replay_reads: Arc::new(tokio::sync::Semaphore::new(
                crate::replay_listener::REPLAY_READS,
            )),
            wait_slots: Arc::new(tokio::sync::Semaphore::new(
                crate::replay_listener::WAIT_SLOTS,
            )),
            lease_slots: Arc::new(tokio::sync::Semaphore::new(32)),
            cancel_slots: Arc::new(tokio::sync::Semaphore::new(32)),
            wait_changes,
            auth: Arc::new(arc_swap::ArcSwapOption::empty()),
            #[cfg(test)]
            status_count: Arc::new(AtomicUsize::new(0)),
        });
        Ok((
            context,
            HttpInbox {
                operations,
                update_switches,
                fleet_actions,
                wake,
            },
        ))
    }

    pub(crate) fn attach_client_waiting(&self, response: &mut crate::Response) -> Result<()> {
        let Some(snapshot) = self.host_snapshot.load_full() else {
            return Ok(());
        };
        let base_bytes = serde_json::to_vec(response)?.len() + response.jobs.len() * 32;
        crate::client_waiting::attach(
            response,
            &snapshot.waiting,
            snapshot.pool.as_ref(),
            crate::client_waiting::RESPONSE_LIMIT.saturating_sub(base_bytes),
        )
    }

    /// Active jobs precede ended jobs newest first. The default page holds up to 50 jobs;
    /// explicit limits use the same order and a maximum of 200. Every omitted job is reachable
    /// via `next`. A page also
    /// stops before 900 KiB of encoded jobs (the first job always goes in), so it can be shorter.
    pub(crate) fn client_ls(
        &self,
        request: &crate::Request,
        limit: Option<&str>,
        before: Option<&str>,
    ) -> Result<wrq_api::types::ClientLs> {
        let limit = limit.map_or(Ok(50), str::parse::<usize>)?.min(200);
        anyhow::ensure!(limit > 0, "limit must be positive");
        let snapshot = self
            .host_snapshot
            .load_full()
            .ok_or_else(|| anyhow::anyhow!("job snapshot not yet available"))?;
        let read_snapshot = self.ended_reader.open_snapshot()?;
        let jobs = read_snapshot
            .list_rows(
                &snapshot,
                crate::ended_list::Filter::Client(request),
                before,
                limit + 1,
            )?
            .ok_or_else(|| anyhow::anyhow!("unknown job cursor: {}", before.unwrap_or_default()))?;
        let mut reply = client_list_envelope(&snapshot)?;
        let (mut bytes, total) = (serde_json::to_vec(&reply)?.len(), jobs.len());
        let mut append = |encoded: wrq_api::types::ClientJobSummary, index| -> Result<bool> {
            let job_bytes = serde_json::to_vec(&encoded)?.len() + 1;
            let next_bytes = serde_json::to_vec(&encoded.id)?.len() + 8;
            if !reply.jobs.is_empty() && bytes + job_bytes + next_bytes >= 900 * 1024 {
                reply.next = reply.jobs.last().map(|job| job.id.clone());
                return Ok(false);
            }
            bytes += job_bytes;
            reply.next = (index + 1 < total).then(|| encoded.id.clone());
            reply.jobs.push(encoded);
            Ok(true)
        };
        for (index, entry) in jobs.into_iter().enumerate().take(limit) {
            let Some(job) = entry.job.as_deref() else {
                let encoded = read_snapshot.read_client_job(&snapshot, request, &entry.id)?;
                if !append(encoded, index)? {
                    break;
                }
                continue;
            };
            let scope = request.worktree.as_deref();
            let host_state = job.host.as_ref().and_then(|host| {
                snapshot.pool.as_ref().map_or_else(
                    || Some("up".to_owned()),
                    |pool| pool.host_state(host).map(|state| state.name().to_owned()),
                )
            });
            let reference = job
                .references
                .iter()
                .filter(|r| scope == Some(r.source.worktree.as_str()))
                .max_by_key(|r| r.submitted_ms.unwrap_or(job.submitted_ms));
            let progress = if request.id.is_some() && job.phase == wrq_runner::Phase::Queued {
                Some(snapshot.queued_progress(job))
            } else {
                job.progress.clone()
            };
            let source = reference.map(|r| job.source.with_reference(&r.source));
            let mut value = serde_json::json!({
                "id": job.id, "name": reference.map_or(&job.name, |r| &r.name),
                "source": source.as_ref().unwrap_or(&job.source),
                "forgejo": snapshot.forge_names.source(job.forgejo.as_ref(), request.id.is_some()),
                "phase": job.reported_phase(), "outcome": job.outcome, "submitted_ms": job.submitted_ms,
                "original_selection": (job.phase != wrq_runner::Phase::Ended).then(|| job.saved_selection()).flatten(),
                "next_steps": job.paused_report(),
                "ended_ms": job.ended_ms, "host": job.host, "host_state": host_state,
                "admitted": job.admitted, "privileged_services": job.privileged_services,
                "main_service": request.id.as_ref().map(|_| crate::coordinator::listing_main_service(job)),
                "image_build_warning": job.image_build_warning,
                "attempt": job.attempt.as_ref().map(|a| serde_json::json!({"last_output_ms": a.last_output_ms, "written_bytes": a.usage.written_bytes, "scratch_dir": a.scratch_dir})),
                "priority": job.priority, "held": job.held, "frozen": job.frozen,
                "pause_requested": job.pause_requested, "progress": progress,
                "waiting": (job.phase == wrq_runner::Phase::Queued).then(|| snapshot.waiting.get(&job.id)).flatten(),
                "waiting_truncated": (job.phase == wrq_runner::Phase::Queued && snapshot.waiting.contains_key(&job.id) && crate::client_waiting::hosts_omitted(snapshot.pool.as_ref())).then_some(true),
                "contact": job.contact, "grace_left_secs": job.grace_left_secs
            });
            if job.is_cleaning_up() {
                value["cleaning_up"] = serde_json::json!(true);
            }
            let paused = job.pause_kind().is_some();
            if paused {
                value["size"] = serde_json::json!(job.size);
                value["checkpoint_workers"] =
                    serde_json::json!(job.tlc_checkpoint_cpus().ok().flatten());
            }
            if paused || job.attempt_number > 0 {
                value["attempts"] = serde_json::json!(job.attempts);
                if let Some(attempt) = &job.attempt {
                    value["attempt"]["started_ms"] = serde_json::json!(attempt.started_ms);
                    value["attempt"]["ended_ms"] = serde_json::json!(attempt.ended_ms);
                }
            }
            if job.attempt_number > 0 {
                let lines = if job.attempt.is_none() {
                    Some(0)
                } else {
                    job.attempt_lines
                };
                if let Some(lines) = lines {
                    value["attempt_lines"] = serde_json::json!(lines);
                }
                value["attempt_number"] = serde_json::json!(job.attempt_number);
            }
            let mut encoded: wrq_api::types::ClientJobSummary = serde_json::from_value(value)?;
            encoded.archive_sha256 = job.archive_sha256.clone();
            encoded.source_tree_sha256 = job.source_tree_sha256.clone();
            encoded.written_bytes = job.written_bytes.map(i64::try_from).transpose()?.map(Some);
            encoded.log_bytes = job.log_bytes;
            if !append(encoded, index)? {
                break;
            }
        }
        Ok(reply)
    }
}

fn client_list_envelope(snapshot: &crate::jobs::ListSnapshot) -> Result<wrq_api::types::ClientLs> {
    let envelope = crate::Response {
        version: wrq_core::PROTOCOL_VERSION,
        queue_hold: snapshot
            .pool
            .as_ref()
            .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
            .cloned(),
        recovering: snapshot.recovering,
        recovery_checked: snapshot.recovery_checked,
        snapshot_age_ms: Some(snapshot.age_ms()),
        ..crate::Response::default()
    };
    Ok(serde_json::from_value(serde_json::to_value(&envelope)?)?)
}

pub(crate) struct ListSnapshots {
    cache: crate::jobs::ListViewCache,
    host: String,
    retention_policies: BTreeMap<String, crate::historical_log::RetentionPolicy>,
    pub(crate) snapshot: Arc<arc_swap::ArcSwapOption<crate::jobs::ListSnapshot>>,
    wait_changes: Arc<tokio::sync::watch::Sender<()>>,
    last_revision: Option<(u64, u64)>,
    last_published: Option<Instant>,
    #[cfg(test)]
    pub(crate) publications: usize,
}

impl ListSnapshots {
    pub(crate) fn shared(host: &str) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            cache: crate::jobs::ListViewCache::default(),
            host: host.to_owned(),
            retention_policies: BTreeMap::new(),
            snapshot: Arc::new(arc_swap::ArcSwapOption::empty()),
            wait_changes: Arc::new(tokio::sync::watch::channel(()).0),
            last_revision: None,
            last_published: None,
            #[cfg(test)]
            publications: 0,
        }))
    }

    pub(crate) fn retention_policy(
        &self,
        host: &str,
    ) -> Option<crate::historical_log::RetentionPolicy> {
        self.retention_policies.get(host).cloned()
    }

    fn publish_if_due<S: Store>(&mut self, coordinator: &mut Coordinator<S>) -> bool {
        let rev = (coordinator.revision, coordinator.lease_revision);
        if self.last_revision == Some(rev)
            && !coordinator.state.jobs.has_dirty()
            && self
                .last_published
                .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return false;
        }
        self.publish(coordinator);
        true
    }

    fn publish<S: Store>(&mut self, coordinator: &mut Coordinator<S>) {
        self.last_revision = Some((coordinator.revision, coordinator.lease_revision));
        self.last_published = Some(Instant::now());
        self.retention_policies
            .clone_from(&coordinator.retention_policies);
        let mut snapshot = self.cache.publish(&mut coordinator.state, &self.host);
        for job in &mut snapshot.client_jobs {
            if job.lease.is_some()
                && !matches!(
                    job.phase,
                    wrq_runner::Phase::Ended
                        | wrq_runner::Phase::Paused
                        | wrq_runner::Phase::Stopping
                )
            {
                let deadline = coordinator.public_lease_deadline(job);
                Arc::make_mut(job).lease_until = deadline;
            }
        }
        let durable = |job: &Arc<crate::Job>| coordinator.store.durable_ended(job);
        snapshot.http_indices = snapshot.client_jobs.iter().position(durable).map(|first| {
            (0..first)
                .chain(
                    snapshot
                        .client_jobs
                        .iter()
                        .enumerate()
                        .skip(first + 1)
                        .filter_map(|(index, job)| (!durable(job)).then_some(index)),
                )
                .collect()
        });
        snapshot.recovering = coordinator.recovering;
        snapshot.recovery_checked = coordinator.recovery_checked;
        let snapshot = Arc::new(snapshot);
        let previous = self.snapshot.swap(Some(Arc::clone(&snapshot)));
        publish_attempt_views(&coordinator.root, previous.as_deref(), &snapshot);
        let _sent = self.wait_changes.send(());
        #[cfg(test)]
        {
            self.publications += 1;
        }
    }
}

fn publish_attempt_views(
    root: &Path,
    previous: Option<&crate::jobs::ListSnapshot>,
    current: &crate::jobs::ListSnapshot,
) {
    for (id, job) in &current.replay_jobs {
        if job.attempt.is_some()
            && previous
                .and_then(|view| view.replay_jobs.get(id))
                .is_none_or(|old| old.attempt.is_none() || old.attempt_number != job.attempt_number)
        {
            wrq_runner::publish_log(&crate::http_replay::attempt_view_key(root, id), 1);
        }
    }
}

impl HttpServer {
    pub(crate) fn attach_live_runner(&self, runner: &Arc<wrq_runner::Runner>) {
        drop(self.context.live_runner.set(Arc::clone(runner)));
    }

    pub(crate) fn sync_pool_remotes(&self, remotes: &crate::runner_transport::Runners) {
        if let Ok(mut guard) = self.context.pool_remotes.lock() {
            *guard = remotes.clone();
        }
    }

    pub(crate) fn poll_fleet_restart<S: Store>(
        &mut self,
        c: &mut Coordinator<S>,
        remotes: Option<&crate::runner_transport::Runners>,
        shutdown: &AtomicBool,
    ) {
        let mut changed = false;
        while let Ok((action, reply)) = self.fleet_actions.try_recv() {
            let result = crate::fleet_restart::handle_action(
                c,
                &self.context.pending_restart,
                action,
                crate::service::now(),
            );
            changed |= result.is_ok();
            let _sent = reply.send(result);
        }
        let step_changed =
            crate::fleet_restart::step_restart(c, &self.context.pending_restart, remotes, shutdown);
        if changed || step_changed {
            self.publish_list_snapshot(c);
        }
    }

    pub(crate) fn poll_update<S: Store>(
        &mut self,
        c: &mut Coordinator<S>,
        runner: &wrq_runner::Runner,
    ) {
        if let Ok((prepared, reply, sending)) = self.update_switches.try_recv() {
            let scheduled = prepared.schedule(c, runner);
            if scheduled.is_ok() {
                self.update_reply = sending;
            }
            let _sent = reply.send(scheduled);
        }
    }

    pub(crate) fn update_reply_pending(&self) -> bool {
        self.update_reply.strong_count() > 0
    }

    pub(crate) fn update_checks(&self) -> Arc<crate::update::Checks> {
        Arc::clone(&self.context.update_checks)
    }
    #[cfg(any(test, feature = "fixtures"))]
    pub(crate) fn bind(address: &str, root: &Path, host: &str) -> Result<Self> {
        Self::bind_shared(address, root, host, ListSnapshots::shared(host))
    }

    #[cfg(any(test, feature = "fixtures"))]
    pub(crate) fn bind_shared(
        address: &str,
        root: &Path,
        host: &str,
        list_snapshots: Arc<Mutex<ListSnapshots>>,
    ) -> Result<Self> {
        Self::bind_with_source(
            address,
            root,
            host,
            list_snapshots,
            Arc::new(crate::http_attempt_log::NoHistory),
        )
    }

    pub(crate) fn bind_with_source(
        address: &str,
        root: &Path,
        host: &str,
        list_snapshots: Arc<Mutex<ListSnapshots>>,
        historical: Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
    ) -> Result<Self> {
        Self::from_listener(
            std::net::TcpListener::bind(address)?,
            root,
            host,
            list_snapshots,
            historical,
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "listener startup keeps its existing lifecycle together"
    )]
    pub(crate) fn from_listener(
        listener: std::net::TcpListener,
        root: &Path,
        host: &str,
        list_snapshots: Arc<Mutex<ListSnapshots>>,
        historical: Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
    ) -> Result<Self> {
        #[cfg(any(test, feature = "fixtures"))]
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let runtime = wrq_runner::io_runtime();
        let tcp = {
            let _entered = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (context, inbox) = ContextData::new(
            root,
            host,
            &list_snapshots,
            historical,
            crate::sample_store::open_beside(root),
        )?;
        let adapter = Arc::new(crate::http_adapter::Adapter::new(Arc::clone(&context))?);
        let app = Arc::new(HttpApp {
            context: Arc::clone(&context),
            adapter,
            active_slots: Arc::new(Semaphore::new(32)),
        });
        let router = Router::new().fallback(handle_http).with_state(app);
        let (receiver_start, ready) = oneshot::channel();
        let (receiver_stop, stopped) = oneshot::channel();
        let (done_send, receiver_done) = mpsc::channel();
        let (error_send, receiver_errors) = mpsc::channel();
        #[cfg(all(test, target_os = "linux"))]
        let blocking_runtime = runtime.clone();
        runtime.spawn(async move {
            serve_http(tcp, router, ready, stopped, error_send).await;
            let _sent = done_send.send(());
        });
        Ok(Self {
            snapshot: Snapshot::default(),
            lease_revision: 0,
            list_snapshots,
            #[cfg(any(test, feature = "fixtures"))]
            local_addr,
            receiver_stop: Some(receiver_stop),
            receiver_start: Some(receiver_start),
            receiver_done: Some(receiver_done),
            receiver_errors,
            context,
            operations: inbox.operations,
            pending_operation: None,
            update_switches: inbox.update_switches,
            fleet_actions: inbox.fleet_actions,
            update_reply: std::sync::Weak::new(),
            wake: Some(inbox.wake),
            request_costs: Vec::new(),
            replay_listener: None,
            #[cfg(all(test, target_os = "linux"))]
            blocking_runtime,
        })
    }

    pub(crate) fn with_replay(mut self, listener: Option<std::net::TcpListener>) -> Result<Self> {
        listener
            .map(|listener| {
                crate::replay_listener::Listener::new(listener, Arc::clone(&self.context))
            })
            .transpose()
            .map(|replay| {
                self.replay_listener = replay;
                self
            })
    }

    pub(crate) fn with_auth(self, config: Option<wrq_core::AuthConfig>) -> Result<Self> {
        self.set_auth(config)?;
        Ok(self)
    }

    pub(crate) fn set_auth(&self, config: Option<wrq_core::AuthConfig>) -> Result<()> {
        let state = crate::auth::AuthState::from_config(config)?.map(Arc::new);
        self.context.auth.store(state);
        Ok(())
    }

    #[cfg(any(test, feature = "fixtures"))]
    pub(crate) fn address(&self) -> String {
        self.local_addr.to_string()
    }

    #[cfg(test)]
    pub(crate) fn client_list_context(&self) -> Arc<ContextData> {
        Arc::clone(&self.context)
    }

    #[cfg(test)]
    pub(crate) fn drop_test_operation(&self) {
        drop(
            self.operations
                .recv_timeout(Duration::from_secs(2))
                .unwrap(),
        );
    }

    #[cfg(test)]
    pub(crate) fn close_test_operations(&mut self) {
        let (_send, receive) = mpsc::channel();
        self.operations = receive;
    }

    #[cfg(test)]
    pub(crate) fn execute_then_drop_test_operation<S: Store>(
        &self,
        coordinator: &mut Coordinator<S>,
    ) {
        let operation = self
            .operations
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        coordinator
            .handle(operation.command.as_ref().unwrap(), crate::service::now())
            .unwrap();
    }

    #[cfg(test)]
    pub(crate) fn enqueue_test_operations(&self, count: usize) -> Vec<Receiver<Result<Answer>>> {
        (0..count)
            .map(|_| self.enqueue_test_operation(None))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn enqueue_test_operation(
        &self,
        command: Option<Request>,
    ) -> Receiver<Result<Answer>> {
        let (reply, receive) = mpsc::sync_channel(1);
        self.context
            .send
            .send(Operation {
                origin: None,
                command,
                snapshot: false,
                history: false,
                job_id: None,
                reply: OperationReply::Sync(reply),
            })
            .unwrap();
        self.context.wake.send(()).unwrap();
        receive
    }

    #[cfg(test)]
    pub(crate) fn ask_count(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.context.ask_count)
    }

    #[cfg(test)]
    pub(crate) fn status_count(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.context.status_count)
    }

    #[cfg(test)]
    pub(crate) fn set_handler_barrier(&self, barrier: Arc<std::sync::Barrier>) {
        *self.context.handler_barrier.lock().unwrap() = Some(barrier);
    }

    #[cfg(test)]
    pub(crate) fn poll_clock(&self) -> crate::http_replay::PollClockControl {
        Arc::clone(&self.context.poll_clock.control)
    }

    #[cfg(test)]
    pub(crate) fn handler_ids(
        &self,
    ) -> Arc<Mutex<std::collections::HashSet<std::thread::ThreadId>>> {
        Arc::clone(&self.context.handler_ids)
    }

    #[cfg(test)]
    pub(crate) fn old_jobs_view(
        &self,
        state: &State,
        query: &BTreeMap<String, String>,
    ) -> Result<serde_json::Value> {
        let records = state
            .jobs
            .values()
            .map(|job| view(state, job, &self.context, false))
            .collect::<Result<Vec<_>>>()?;
        Ok(crate::http_views::filter_records(records, query))
    }

    #[cfg(test)]
    pub(crate) fn parity_jobs_at(
        &self,
        state: &State,
        snapshot: &crate::jobs::ListSnapshot,
        now: u64,
    ) -> Result<(serde_json::Value, serde_json::Value)> {
        let records = state
            .jobs
            .values()
            .map(|job| {
                let mut value =
                    crate::http_views::job_at(state, job, &self.context.host, false, now)?;
                let counted = job
                    .attempt
                    .as_ref()
                    .and_then(|attempt| attempt.log_lines)
                    .filter(|_| job.phase == wrq_runner::Phase::Ended);
                if let Some(lines) = counted {
                    value["lines"] = serde_json::json!(lines);
                } else {
                    scan_view_log(&mut value, log_file(&self.context, job));
                }
                Ok(value)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok((
            serde_json::json!(records),
            snapshot_jobs(&self.context, snapshot, &BTreeMap::new(), now)?,
        ))
    }

    #[cfg(test)]
    pub(crate) fn parity_detail_at(
        &self,
        state: &State,
        snapshot: &crate::jobs::ListSnapshot,
        id: &str,
        now: u64,
    ) -> Result<(serde_json::Value, serde_json::Value)> {
        let job = &state.jobs[id];
        let mut old = crate::http_views::job_at(state, job, &self.context.host, true, now)?;
        add_build_log_presence(&self.context, id, &mut old);
        add_resource_figures(
            &self.context,
            &mut old,
            &crate::http_figures::Input::new(job),
            now,
        );
        add_usage_profile(
            self.context.figures_store.as_ref(),
            &mut old,
            job,
            state.jobs.values(),
            &state.ledger.config().admit_by_history,
            now,
        );
        scan_view_log(&mut old, log_file(&self.context, job));
        let compact = snapshot.jobs[id]
            .as_ref()
            .as_ref()
            .map_err(|error| anyhow::anyhow!(error.clone()))?;
        Ok((
            old,
            snapshot_record(&self.context, snapshot, compact, now, true)?,
        ))
    }

    #[cfg(test)]
    pub(crate) fn snapshot_queue_at(&self, now: u64) -> Result<Reply> {
        self.context.queue_at(now)
    }

    #[cfg(test)]
    pub(crate) fn unpublished_queue_and_capabilities_status(&self) -> (bool, bool) {
        (
            self.context.queue().is_err(),
            self.context.capabilities().is_err(),
        )
    }

    #[cfg(test)]
    pub(crate) fn unpublished_hosts_status(&self) -> u16 {
        let error = self.context.hosts().unwrap_err();
        error
            .downcast_ref::<HttpError>()
            .map_or(500, |error| error.status)
    }

    #[cfg(test)]
    pub(crate) fn has_snapshot(&self) -> bool {
        self.snapshot.state.is_some()
    }

    pub(crate) fn publish_list_snapshot<S: Store>(&mut self, coordinator: &mut Coordinator<S>) {
        publish_list_snapshot(&self.list_snapshots, coordinator);
    }

    pub(crate) fn take_request_costs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.request_costs)
    }

    pub(crate) fn wake_sender(&self) -> mpsc::Sender<()> {
        self.context.wake.clone()
    }

    pub(crate) fn take_wake(&mut self) -> Receiver<()> {
        self.wake.take().expect("wake receiver already taken")
    }

    pub(crate) fn poll<S: Store>(&mut self, coordinator: &mut Coordinator<S>) -> Result<()> {
        self.request_costs.clear();
        let wake = self.wake.as_ref().expect("pool retains its wake receiver");
        while wake.try_recv().is_ok() {}
        self.poll_limit(coordinator, usize::MAX)
    }

    pub(crate) fn poll_pool_idle<S: Store>(
        &mut self,
        coordinator: &mut Coordinator<S>,
        duration: Duration,
    ) -> Result<()> {
        let deadline = Instant::now() + duration;
        while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
            let wake = self.wake.as_ref().expect("pool retains its wake receiver");
            if wake.recv_timeout(remaining).is_err() {
                break;
            }
            if crate::service::coalesce_wakes(wake, &self.context.wake, deadline) {
                self.poll_bounded(coordinator)?;
            }
        }
        Ok(())
    }

    pub(crate) fn poll_bounded<S: Store>(
        &mut self,
        coordinator: &mut Coordinator<S>,
    ) -> Result<()> {
        self.poll_limit(coordinator, 64)
    }

    fn defer_submit<S: Store>(
        &self,
        coordinator: &mut Coordinator<S>,
        command: Option<&Request>,
        reply: &SyncSender<Result<Answer>>,
        error: &mut anyhow::Error,
        now: u64,
    ) -> bool {
        coordinator.defer_intake(error, now, || {
            let request = command.expect("deferred submission").clone();
            let reply = reply.clone();
            let snapshots = Arc::clone(&self.list_snapshots);
            (
                Box::new(move |coordinator, now| {
                    let mut response = coordinator.handle(&request, now)?;
                    response.recovering = coordinator.recovering;
                    publish_list_snapshot(&snapshots, coordinator);
                    Ok(response)
                }),
                Box::new(move |result| {
                    let _sent = reply.send(result.map(|response| Answer {
                        state: None,
                        job: None,
                        response,
                    }));
                }),
            )
        })
    }

    fn poll_limit<S: Store>(
        &mut self,
        coordinator: &mut Coordinator<S>,
        limit: usize,
    ) -> Result<()> {
        self.context.recovering.store(
            coordinator.recovering.map_or(0, |jobs| jobs + 1),
            Ordering::Relaxed,
        );
        if self.context.host_snapshot.load().is_none() {
            self.publish_list_snapshot(coordinator);
        }
        if let Some(start) = self.receiver_start.take() {
            let _sent = start.send(());
        }
        if let Some(replay) = &mut self.replay_listener {
            replay.start();
        }
        for _ in 0..limit {
            let Some(operation) = self
                .pending_operation
                .take()
                .or_else(|| self.operations.try_recv().ok())
            else {
                break;
            };
            // Skip cancelled wait reads; they never mutate state.
            if matches!(&operation.reply, OperationReply::Wait(reply, _) if reply.is_closed()) {
                continue;
            }
            let revision = coordinator.revision;
            let lease_revision = coordinator.lease_revision;
            let started = Instant::now();
            let origin = operation
                .origin
                .clone()
                .unwrap_or_else(|| "http path=unknown".into());
            let now = crate::service::now();
            let mut result = operation.command.as_ref().map_or_else(
                || Ok(Reply::default()),
                |request| {
                    let mut response = coordinator.handle(request, now)?;
                    response.recovering = coordinator.recovering;
                    response.recovery_checked = coordinator.recovery_checked;
                    Ok(response)
                },
            );
            if let (Err(error), OperationReply::Sync(reply)) = (&mut result, &operation.reply) {
                if self.defer_submit(coordinator, operation.command.as_ref(), reply, error, now) {
                    continue;
                }
            }
            let answer = result.and_then(|response| {
                let state = if operation.snapshot {
                    if self.lease_revision != coordinator.lease_revision {
                        self.snapshot.state = None;
                        self.lease_revision = coordinator.lease_revision;
                    }
                    let now = crate::service::now();
                    let mut state = self.snapshot.get(now, coordinator.revision, || {
                        Ok(coordinator.snapshot_with_leases())
                    })?;
                    if operation.history {
                        Arc::make_mut(&mut state).history = Some(coordinator.history_disk()?);
                    }
                    Some(state)
                } else {
                    None
                };
                Self::read_answer(coordinator, &operation, state, response)
            });
            if coordinator.revision != revision || coordinator.lease_revision != lease_revision {
                self.publish_list_snapshot(coordinator);
            }
            match operation.reply {
                OperationReply::Sync(reply) => {
                    let _sent = reply.send(answer);
                }
                OperationReply::Replay(reply, _slot) | OperationReply::Lease(reply, _slot) => {
                    let _sent = reply.send(answer);
                }
                OperationReply::Wait(reply, _slot) | OperationReply::Cancel(reply, _slot) => {
                    let _sent = reply.send(answer);
                }
            }
            self.request_costs.push(format!(
                "{origin} elapsed_ms={}",
                started.elapsed().as_millis()
            ));
        }
        if let Ok(operation) = self.operations.try_recv() {
            self.pending_operation = Some(operation);
            let _sent = self.context.wake.send(());
        }
        if let Ok(error) = self.receiver_errors.try_recv() {
            anyhow::bail!(error);
        }
        Ok(())
    }

    fn read_answer<S: Store>(
        coordinator: &Coordinator<S>,
        operation: &Operation,
        state: Option<Arc<State>>,
        response: Reply,
    ) -> Result<Answer> {
        Ok(Answer {
            state,
            job: operation
                .job_id
                .as_deref()
                .map(|id| coordinator.job_by_id(id))
                .transpose()?
                .flatten(),
            response,
        })
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.replay_listener.take();
        self.context.stop.store(true, Ordering::Relaxed);
        self.receiver_start.take();
        self.receiver_stop.take();
        if let Some(done) = self.receiver_done.take() {
            let _finished = done.recv();
        }
    }
}

#[cfg(test)]
pub(crate) fn get_status_in_process(
    coordinator: &mut Coordinator<crate::SqliteStore>,
) -> serde_json::Value {
    let snapshots = ListSnapshots::shared("fixture");
    publish_list_snapshot(&snapshots, coordinator);
    let (context, inbox) = ContextData::new(
        &coordinator.root,
        "fixture",
        &snapshots,
        Arc::new(crate::http_attempt_log::NoHistory),
        None,
    )
    .unwrap();
    let adapter = crate::http_adapter::Adapter::new(context).unwrap();
    let (status, body) = std::thread::scope(|scope| {
        // Drive the status operation when it arrives, without a listener or polling loop.
        let operations = inbox.operations;
        let answer = scope.spawn(move || {
            let operation = operations.recv_timeout(Duration::from_secs(2)).unwrap();
            let request = operation.command.unwrap();
            assert_eq!(request.verb, "status");
            assert!(request.http_status);
            let OperationReply::Sync(reply) = operation.reply else {
                panic!("expected a status reply channel");
            };
            let response = coordinator.handle(&request, 1_000).map(|response| Answer {
                state: None,
                job: None,
                response,
            });
            reply.send(response).unwrap();
        });
        let response = adapter.get_in_process("/api/v1/client/status").unwrap();
        answer.join().unwrap();
        response
    });
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    serde_json::from_slice(&body).unwrap()
}

pub(crate) fn list_snapshots(http: Option<&HttpServer>, host: &str) -> Arc<Mutex<ListSnapshots>> {
    http.map_or_else(
        || ListSnapshots::shared(host),
        |http| Arc::clone(&http.list_snapshots),
    )
}

pub(crate) fn publish_list_snapshot_if_due<S: Store>(
    snapshots: &Arc<Mutex<ListSnapshots>>,
    coordinator: &mut Coordinator<S>,
) {
    let started = std::time::Instant::now();
    let published = snapshots
        .lock()
        .expect("list snapshot lock poisoned")
        .publish_if_due(coordinator);
    if published {
        wrq_runner::log_sample_copy(format_args!(
            "stage=snapshot end elapsed_ms={}",
            started.elapsed().as_millis()
        ));
    }
}

pub(crate) fn publish_list_snapshot<S: Store>(
    snapshots: &Arc<Mutex<ListSnapshots>>,
    coordinator: &mut Coordinator<S>,
) {
    let started = std::time::Instant::now();
    wrq_runner::log_sample_copy(format_args!(
        "stage=snapshot start ms={}",
        crate::service::now()
    ));
    snapshots
        .lock()
        .expect("list snapshot lock poisoned")
        .publish(coordinator);
    wrq_runner::log_sample_copy(format_args!(
        "stage=snapshot end elapsed_ms={}",
        started.elapsed().as_millis()
    ));
}

#[derive(Debug, thiserror::Error)]
#[error("coordinator status read exceeded its snapshot wait")]
struct StatusTickTimeout;

impl ContextData {
    pub(crate) fn live_status(&self, request: Request) -> Result<Reply> {
        let mut response = match self.ask(Some(request.clone()), false) {
            Ok(answer) => {
                let mut response = answer.response;
                self.attach_client_waiting(&mut response)?;
                response
            }
            Err(error) if error.is::<StatusTickTimeout>() => {
                let snapshot = self
                    .host_snapshot
                    .load_full()
                    .context("job snapshot unavailable")?;
                crate::coordinator::snapshot_status(&snapshot, &request, &self.host)?
            }
            Err(error) => return Err(error),
        };
        if let Some(runner) = self.live_runner.get() {
            for job in &mut response.jobs {
                crate::live_readings::status(runner, job);
            }
        }
        Ok(response)
    }

    pub(crate) fn ask(&self, command: Option<Request>, snapshot: bool) -> Result<Answer> {
        self.ask_inner(command, snapshot, false, None)
    }

    fn ask_inner(
        &self,
        command: Option<Request>,
        snapshot: bool,
        history: bool,
        job_id: Option<&str>,
    ) -> Result<Answer> {
        #[cfg(test)]
        {
            self.ask_count.fetch_add(1, Ordering::Relaxed);
            if command
                .as_ref()
                .is_some_and(|request| request.verb == "status")
            {
                self.status_count.fetch_add(1, Ordering::Relaxed);
            }
        }
        let operation = command
            .as_ref()
            .map_or("snapshot", |request| request.verb.as_str())
            .to_owned();
        let retryable = command.is_none();
        let bounded_status = self.live_runner.get().is_some()
            && command.as_ref().is_some_and(|request| request.http_status)
            && self.host_snapshot.load().is_some();
        let (reply, receive) = mpsc::sync_channel(1);
        self.send
            .send(Operation {
                origin: request_origin(),
                command,
                snapshot,
                history,
                job_id: job_id.map(str::to_owned),
                reply: OperationReply::Sync(reply),
            })
            .map_err(|_error| request_not_accepted(&operation))?;
        let _sent = self.wake.send(());
        if bounded_status {
            return match receive.recv_timeout(Duration::from_millis(250)) {
                Ok(reply) => reply,
                Err(mpsc::RecvTimeoutError::Timeout) => Err(StatusTickTimeout.into()),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    Err(dropped_request(&operation, retryable))
                }
            };
        }
        // A mutation may have committed before its reply sender was dropped.
        receive
            .recv()
            .map_err(|_error| dropped_request(&operation, retryable))?
    }

    pub(crate) async fn cancel_at(
        &self,
        request: Request,
        direct: crate::replay_listener::DirectCancel,
    ) -> Result<Answer> {
        let (reply, receive) = tokio::sync::oneshot::channel();
        let path = wrq_api::api::wrq::Operation::CLIENT_CANCEL.as_ref().path;
        self.send
            .send(Operation {
                origin: Some(format!("http path={path:?} client={}", direct.peer)),
                command: Some(request),
                snapshot: false,
                history: false,
                job_id: None,
                // Once enqueued, the tick owns the mutation and retains admission
                // even if the HTTP listener drops its reply receiver.
                reply: OperationReply::Cancel(reply, direct.slot),
            })
            .map_err(|_closed| request_not_accepted("cancel"))?;
        let _sent = self.wake.send(());
        receive
            .await
            .map_err(|_closed| dropped_request("cancel", false))?
    }

    pub(crate) async fn renew_lease_at(
        &self,
        request: Request,
        peer: std::net::SocketAddr,
    ) -> Result<()> {
        const OP: &str = "wait"; // The existing exec operation that renews the lease.
        let slot = Arc::clone(&self.lease_slots)
            .try_acquire_owned()
            .map_err(|_full| request_not_accepted(OP))?;
        let (reply, receive) = tokio::sync::oneshot::channel();
        let path = wrq_api::api::wrq::Operation::CLIENT_LEASE.as_ref().path;
        self.send
            .send(Operation {
                origin: Some(format!("http path={path} peer={peer}")),
                command: Some(request),
                snapshot: false,
                history: false,
                job_id: None,
                // Once accepted, the tick owns both the renewal and its permit,
                // even if the connection drops before it can receive the reply.
                reply: OperationReply::Lease(reply, slot),
            })
            .map_err(|_closed| request_not_accepted(OP))?;
        let _sent = self.wake.send(());
        receive
            .await
            .map_err(|_closed| dropped_request(OP, false))??;
        Ok(())
    }

    pub(crate) fn version(&self, all: bool) -> Result<Reply> {
        let mut reply = Reply {
            version: wrq_core::PROTOCOL_VERSION,
            recovering: self.recovering.load(Ordering::Relaxed).checked_sub(1),
            ..Reply::default()
        };
        crate::reload::answer_version(&self.root, all, &mut reply)?;
        if let Some(snapshot) = self.host_snapshot.load_full() {
            reply.image_reports =
                crate::model::image_reports(&snapshot.ledger, snapshot.pool.as_ref(), &self.host);
        }
        Ok(reply)
    }

    pub(crate) fn capabilities(&self) -> Result<Reply> {
        let snapshot = self
            .host_snapshot
            .load_full()
            .ok_or_else(|| fault(503, "host snapshot not yet available"))?;
        Ok(Reply {
            version: wrq_core::PROTOCOL_VERSION,
            tla_policy: Some(snapshot.ledger.config().tla.clone()),
            recovering: self.recovering.load(Ordering::Relaxed).checked_sub(1),
            ..Reply::default()
        })
    }

    pub(crate) fn queue(&self) -> Result<Reply> {
        self.queue_at(crate::service::now())
    }

    fn queue_at(&self, now: u64) -> Result<Reply> {
        let snapshot = self
            .host_snapshot
            .load_full()
            .ok_or_else(|| fault(503, "queue snapshot not yet available"))?;
        let queue_hold = snapshot
            .pool
            .as_ref()
            .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
            .cloned();
        let drain = snapshot
            .drain
            .as_ref()
            .map_err(|error| anyhow::anyhow!(error.clone()))?
            .at(now);
        Ok(Reply {
            version: wrq_core::PROTOCOL_VERSION,
            progress: crate::deploy_hold::note(
                queue_hold.as_ref(),
                snapshot.ledger.deploy_hold_limit_minutes,
                now,
            ),
            queue_hold,
            drain: Some(drain),
            head_waiting: snapshot.head_waiting.clone(),
            head_memory_split: snapshot.head_memory_split,
            elastic_targets: snapshot.elastic_targets.clone(),
            recovering: self.recovering.load(Ordering::Relaxed).checked_sub(1),
            ..Reply::default()
        })
    }

    fn hosts(&self) -> Result<(serde_json::Value, String)> {
        let snapshot = self
            .host_snapshot
            .load_full()
            .ok_or_else(|| fault(503, "host snapshot not yet available"))?;
        // A failed drain snapshot cannot supply reliable holder timing; retain the host view
        // and leave first-end timing unknown rather than guessing.
        let timings =
            snapshot.drain.as_ref().ok().map(|drain| {
                drain.estimate_timings(crate::service::now(), &snapshot.duration_history)
            });
        let holders: Vec<_> = timings
            .iter()
            .flatten()
            .filter_map(|timing| {
                Some(wrq_core::HolderInfo {
                    id: timing.id.clone(),
                    cap_secs: timing.cap_secs?,
                    elapsed_secs: timing.elapsed_secs,
                })
            })
            .collect();
        let body = hosts_view(
            &self.host,
            &crate::model::HostViewInput {
                pool: snapshot.pool.as_ref(),
                ledger: &snapshot.ledger,
                service_waits: &snapshot.service_waits,
                holders: &holders,
                estimate_timings: Some(timings.as_deref().unwrap_or(&[])),
            },
        );
        Ok((body, snapshot.publication_stamp()))
    }

    pub(crate) fn state(&self, command: Option<Request>, history: bool) -> Result<Arc<State>> {
        self.ask_inner(command, true, history, None)?
            .state
            .context("the coordinator sent no snapshot")
    }

    pub(crate) fn job(&self, id: &str) -> Result<Arc<crate::Job>> {
        self.ask_inner(None, false, false, Some(id))?
            .job
            .ok_or_else(|| crate::http_replay::NoSuchJob.into())
    }

    pub(crate) async fn wait_direct(
        &self,
        id: &str,
        direct: &crate::replay_listener::DirectWait,
    ) -> Result<wrq_api::types::ClientWaitResult> {
        let until = tokio::time::Instant::now() + crate::http_replay::WAIT_POLL_BOUND;
        // Subscribe before the first observation so a concurrent change is not lost.
        let mut changes = self.wait_changes.subscribe();
        let mut last = None;
        let observe = async {
            loop {
                let job = self.wait_job_at(id, direct).await?;
                if job.outcome.is_some()
                    || last
                        .as_ref()
                        .is_some_and(|old: &Arc<crate::Job>| old.phase != job.phase)
                {
                    return Ok::<_, anyhow::Error>(job);
                }
                last = Some(job);
                #[cfg(test)]
                self.poll_clock.wait_parked.fetch_add(1, Ordering::Release);
                changes.changed().await?;
            }
        };
        let job = match tokio::time::timeout_at(until, observe).await {
            Ok(result) => result?,
            Err(_) => last.ok_or_else(|| {
                fault(
                    503,
                    "the coordinator did not answer the wait read in time; retry",
                )
            })?,
        };
        drop(changes);
        // The saved submission may need parsing. Keep it off the executor.
        direct
            .project(move || crate::http_replay::wait_result(&job))
            .await?
    }

    async fn wait_job_at(
        &self,
        id: &str,
        direct: &crate::replay_listener::DirectWait,
    ) -> Result<Arc<crate::Job>> {
        const OP: &str = "snapshot";
        let (reply, receive) = tokio::sync::oneshot::channel();
        let path = wrq_api::api::wrq::Operation::CLIENT_WAIT.as_ref().path;
        self.send
            .send(Operation {
                origin: Some(format!("http path={path} peer={}", direct.peer)),
                command: None,
                snapshot: false,
                history: false,
                job_id: Some(id.to_owned()),
                // The queued read keeps its share of the bound even if the peer drops.
                reply: OperationReply::Wait(reply, Arc::clone(&direct.slot)),
            })
            .map_err(|_closed| request_not_accepted(OP))?;
        let _sent = self.wake.send(());
        receive
            .await
            .map_err(|_closed| dropped_request(OP, true))??
            .job
            .ok_or_else(|| crate::http_replay::NoSuchJob.into())
    }

    pub(crate) fn job_with_state(&self, id: &str) -> Result<(Arc<crate::Job>, Arc<State>)> {
        Self::replay_job(self.ask_inner(None, true, false, Some(id))?)
    }

    pub(crate) async fn replay_job_at(
        &self,
        id: String,
        peer: std::net::SocketAddr,
    ) -> Result<(Arc<crate::Job>, Arc<State>)> {
        const OP: &str = "snapshot";
        let slot = Arc::clone(&self.replay_tick)
            .try_acquire_owned()
            .map_err(|_full| request_not_accepted(OP))?;
        let (reply, receive) = tokio::sync::oneshot::channel();
        self.send
            .send(Operation {
                origin: Some(format!(
                    "http path={} peer={peer}",
                    crate::replay_http::PATH
                )),
                command: None,
                snapshot: true,
                history: false,
                job_id: Some(id),
                reply: OperationReply::Replay(reply, slot),
            })
            .map_err(|_closed| request_not_accepted(OP))?;
        let _sent = self.wake.send(());
        Self::replay_job(
            receive
                .await
                .map_err(|_closed| dropped_request(OP, true))??,
        )
    }

    fn replay_job(answer: Answer) -> Result<(Arc<crate::Job>, Arc<State>)> {
        Ok((
            answer.job.ok_or(crate::http_replay::NoSuchJob)?,
            answer.state.context("the coordinator sent no snapshot")?,
        ))
    }
}

struct HttpApp {
    context: Arc<ContextData>,
    adapter: Arc<crate::http_adapter::Adapter>,
    active_slots: Arc<Semaphore>,
}

async fn serve_http(
    listener: tokio::net::TcpListener,
    router: Router,
    ready: oneshot::Receiver<()>,
    mut stopped: oneshot::Receiver<()>,
    _error_send: mpsc::Sender<String>,
) {
    if ready.await.is_err() {
        return;
    }
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            Some(_) = connections.join_next() => {},
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    let router = router.clone();
                    connections.spawn(async move {
                        let io = TokioIo::new(stream);
                        let service = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                            let router = router.clone();
                            async move {
                                req.extensions_mut().insert(peer);
                                let req = req.map(Body::new);
                                router.oneshot(req).await
                            }
                        });
                        let _served = hyper::server::conn::http1::Builder::new()
                            .timer(TokioTimer::new())
                            .serve_connection(io, service)
                            .await;
                    });
                }
                Err(error) => {
                    eprintln!("wrq: HTTP accept: {error}");
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            },
        }
    }
    connections.shutdown().await;
}

async fn handle_http(
    AxumState(app): AxumState<Arc<HttpApp>>,
    peer: Option<Extension<SocketAddr>>,
    request: axum::http::Request<Body>,
) -> Response {
    let started = Instant::now();
    let peer_addr = peer.map(|Extension(addr)| addr);
    let uri_str = request.uri().to_string();
    let path = request.uri().path().to_owned();
    let query = request.uri().query().map(ToOwned::to_owned);
    let method = request.method().clone();

    if path == "/.well-known/oauth-protected-resource" || path.starts_with("/auth/") {
        let Ok(_auth_slot) = Arc::clone(&app.active_slots).try_acquire_owned() else {
            return json_response(503, &serde_json::json!({"error":"too many HTTP requests"})).0;
        };
        let headers = request.headers().clone();
        let auth_state = app.context.auth.load_full();
        let auth_method = method.clone();
        let auth_path = path.clone();
        let auth_response = tokio::task::spawn_blocking(move || {
            crate::auth::handle_auth_route(
                &auth_method,
                &auth_path,
                query.as_deref(),
                &headers,
                auth_state.as_deref(),
            )
        })
        .await
        .ok()
        .flatten();
        if let Some(response) = auth_response {
            return response;
        }
    }

    if crate::auth::requires_auth(&path) {
        if let Some(auth_state) = app.context.auth.load_full() {
            let now_secs = crate::auth::unix_now_secs();
            if auth_state
                .authenticate_headers(request.headers(), now_secs)
                .is_none()
            {
                return crate::auth::unauthorized_response();
            }
        }
    }

    if crate::replay_http::is_replay(&method, &path) {
        if !crate::replay_http::bodyless(request.headers()) {
            let measure = crate::http_route_costs::Measurement::start(started);
            let response = crate::replay_http::reject_body(started);
            measure.finish(&uri_str, 400, crate::replay_http::UNEXPECTED_BODY.len());
            return response;
        }
        let Some(_slot) = app.context.replay_dispatch.try_slot() else {
            let measure = crate::http_route_costs::Measurement::start(started);
            app.context
                .replay_dispatch
                .report_refusal(peer_addr.map(|addr| addr.ip()));
            let response = crate::replay_http::refuse_response(started);
            measure.finish(&uri_str, 503, crate::replay_http::FULL.len());
            return response;
        };
        let parked = crate::replay_http::Parked::default();
        let (mut parts, body) = request.into_parts();
        parts.extensions.insert(parked.clone());
        let input = axum::http::Request::from_parts(parts, body);
        let result = crate::http_adapter::proxy_response(app.adapter.router(), input, &path).await;
        let measure = crate::http_route_costs::Measurement::start(started);
        let (mut response, len) =
            crate::http_adapter::Adapter::generated_axum_response(result, &path);
        app.context.replay_dispatch.report_direct(
            peer_addr.map(|addr| addr.ip()),
            started,
            &parked,
        );
        add_server_timing(&mut response, started.elapsed());
        measure.finish(&uri_str, response.status().as_u16(), len);
        return response;
    }

    let Ok(slot) = Arc::clone(&app.active_slots).try_acquire_owned() else {
        let measure = crate::http_route_costs::Measurement::start(started);
        log_http_error(&path, 503, "too many HTTP requests");
        let (mut response, len) =
            json_response(503, &serde_json::json!({"error":"too many HTTP requests"}));
        if uri_str.starts_with("/api/") {
            add_server_timing(&mut response, started.elapsed());
        }
        measure.finish(&uri_str, 503, len);
        return response;
    };
    app.context.active_http.fetch_add(1, Ordering::AcqRel);
    struct ActiveGuard(Arc<AtomicUsize>);
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let _active = ActiveGuard(Arc::clone(&app.context.active_http));

    #[cfg(test)]
    {
        let barrier = app.context.handler_barrier.lock().unwrap().clone();
        if let Some(barrier) = barrier {
            let _ = tokio::task::spawn_blocking(move || barrier.wait()).await;
        }
    }

    if path == "/mcp" {
        let context = Arc::clone(&app.context);
        let sub_slots = Arc::new(tokio::sync::Semaphore::new(4));
        let router = app
            .adapter
            .router()
            .fallback(move |req: axum::http::Request<Body>| {
                let context = Arc::clone(&context);
                let sub_slots = Arc::clone(&sub_slots);
                async move {
                    let Ok(inner_slot) = sub_slots.try_acquire_owned() else {
                        return json_response(
                            503,
                            &serde_json::json!({"error":"too many HTTP requests"}),
                        )
                        .0;
                    };
                    respond(req, &context, None, Instant::now(), inner_slot).await
                }
            });
        return crate::mcp::handle_mcp(request, router).await;
    }

    if !(method == axum::http::Method::OPTIONS && !path.starts_with("/api/v1/client/"))
        && crate::http_adapter::Adapter::handles_path(&path)
    {
        return app.adapter.respond_axum(request, peer_addr, started).await;
    }
    respond(request, &app.context, peer_addr, started, slot).await
}

pub(crate) fn log_http_error(path: &str, status: u16, reason: &str) {
    eprintln!("wrq: HTTP {path} {status}: {reason}");
}

fn json_response(code: u16, value: &serde_json::Value) -> (Response, usize) {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let len = bytes.len();
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::CONTENT_LENGTH, len)
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    (response, len)
}

fn add_server_timing(response: &mut Response, elapsed: Duration) {
    if let Ok(value) = HeaderValue::from_str(&timing_value(elapsed)) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("server-timing"), value);
    }
}

fn insert_header(response: &mut Response, name: &'static str, value: &str) {
    if let Ok(val) = HeaderValue::from_str(value) {
        response
            .headers_mut()
            .insert(HeaderName::from_static(name), val);
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct HttpError {
    pub(crate) status: u16,
    message: String,
    retention_age_s: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Priority {
    priority: i32,
}

/// The body of a resume: the same overrides `wrq tla resume` takes.
#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct ResumeBody {
    size: Option<wrq_core::Size>,
    timeout_secs: Option<u64>,
    memory_mib: Option<u64>,
}

/// The body of a hold: why the job waits.
#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct HoldBody {
    reason: Option<String>,
}

pub(crate) fn request_not_accepted(operation: &str) -> anyhow::Error {
    fault(
        503,
        format!("the runner did not accept the request ({operation}); retry"),
    )
}

fn dropped_request(operation: &str, retryable: bool) -> anyhow::Error {
    if retryable {
        fault(
            503,
            format!("the runner dropped the request before answering ({operation}); retry"),
        )
    } else {
        fault(500, format!("the runner lost the reply to the request ({operation}); its outcome is unknown; check the job before acting again"))
    }
}

fn fault(status: u16, message: impl Into<String>) -> anyhow::Error {
    HttpError {
        status,
        message: message.into(),
        retention_age_s: None,
    }
    .into()
}

/// Where the page's files are: beside the running version in the volume (`versions/<v>/ui`, which
/// `just runner-deploy` places, so a rolled-back version serves its own page), else the volume's
/// `ui`, the image's copy, or the checkout's build.
fn ui_base(root: &Path) -> PathBuf {
    let beside = root
        .join("versions")
        .join(crate::switch::running_version())
        .join("ui");
    [
        beside,
        root.join("ui"),
        PathBuf::from("/usr/local/share/wrq/ui"),
    ]
    .into_iter()
    .find(|dir| dir.exists())
    .unwrap_or_else(|| PathBuf::from("ui/dist"))
}

pub(crate) const SLOW_READ_THRESHOLD: Duration = Duration::from_millis(100);

pub(crate) fn slow_read_line(path: &str, elapsed: Duration) -> Option<String> {
    (elapsed > SLOW_READ_THRESHOLD).then(|| {
        let path = path.split('?').next().unwrap_or_default();
        format!(
            "wrq: slow HTTP read elapsed_ms={} path={path:?}",
            elapsed.as_millis()
        )
    })
}

pub(crate) fn timing_value(elapsed: Duration) -> String {
    format!("total;dur={:.3}", elapsed.as_secs_f64() * 1000.0)
}

struct LegacyRequest {
    method: String,
    url: String,
    body: String,
    body_too_large: bool,
    #[cfg(test)]
    measure_allocations: bool,
}

#[expect(
    clippy::too_many_lines,
    reason = "prepare and measure each response on the handler task"
)]
async fn respond(
    request: axum::http::Request<Body>,
    context: &Arc<ContextData>,
    peer: Option<SocketAddr>,
    started: Instant,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Response {
    let url = request.uri().to_string();
    let path = request.uri().path().to_owned();
    let method = request.method().as_str().to_owned();
    #[cfg(test)]
    let measure_allocations = request.headers().contains_key("x-wrq-measure-allocations");

    if method == "OPTIONS" {
        let measure = crate::http_route_costs::Measurement::start(started);
        let mut response = Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                "GET, POST, PATCH, OPTIONS",
            )
            .header(header::ACCESS_CONTROL_ALLOW_HEADERS, "Content-Type")
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty()));
        if url.starts_with("/api/") {
            add_server_timing(&mut response, started.elapsed());
        }
        measure.finish(&url, 204, 0);
        return response;
    }

    if method == "GET" {
        if let Some(reply) = crate::download::reply(&url, &context.root) {
            let measure = crate::http_route_costs::Measurement::start(started);
            let len = reply
                .headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            measure.finish(&url, reply.status().as_u16(), len);
            return reply;
        }
        if let Some(name) = page_path(&path).map(str::to_owned) {
            let measure = crate::http_route_costs::Measurement::start(started);
            let root = context.root.clone();
            let read_result = tokio::task::spawn_blocking(move || {
                std::fs::read(ui_base(&root).join(&name)).map(|data| (data, name))
            })
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("join error")));
            let (response, status, len) = match read_result {
                Ok((data, name)) => {
                    let extension = Path::new(&name).extension();
                    let content_type =
                        if extension.is_some_and(|ext| ext.eq_ignore_ascii_case("js")) {
                            "text/javascript"
                        } else if extension.is_some_and(|ext| ext.eq_ignore_ascii_case("css")) {
                            "text/css"
                        } else {
                            "text/html; charset=utf-8"
                        };
                    let len = data.len();
                    let response = Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, content_type)
                        .header(header::CONTENT_LENGTH, len)
                        .body(Body::from(data))
                        .unwrap_or_else(|_| Response::new(Body::empty()));
                    (response, 200, len)
                }
                Err(_) => {
                    let body = "not found";
                    let response = Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .header(header::CONTENT_TYPE, "text/plain")
                        .header(header::CONTENT_LENGTH, body.len())
                        .body(Body::from(body))
                        .unwrap_or_else(|_| Response::new(Body::empty()));
                    (response, 404, body.len())
                }
            };
            measure.finish(&url, status, len);
            return response;
        }
    }

    let (body, body_too_large) = if matches!(method.as_str(), "POST" | "PATCH") {
        match axum::body::to_bytes(request.into_body(), 1024).await {
            Ok(bytes) => (String::from_utf8_lossy(&bytes).into_owned(), false),
            Err(error)
                if std::error::Error::source(&error)
                    .is_some_and(|source| source.is::<http_body_util::LengthLimitError>()) =>
            {
                (String::new(), true)
            }
            Err(_) => (String::new(), false),
        }
    } else {
        (String::new(), false)
    };

    let req = LegacyRequest {
        method,
        url: url.clone(),
        body,
        body_too_large,
        #[cfg(test)]
        measure_allocations,
    };
    let ctx = Arc::clone(context);
    let client = peer
        .map(|addr| format!(" client={addr}"))
        .unwrap_or_default();

    enum BlockingOutcome {
        Raw {
            file: Option<crate::http_logs::LogSource>,
            stream: Option<String>,
            id: String,
        },
        Tail {
            id: String,
            attempt_id: String,
            from: u64,
            after: Option<u64>,
            filter: crate::http_logs::Filter,
        },
        Json(Response),
    }

    let outcome = tokio::task::spawn_blocking(move || {
        let measure = crate::http_route_costs::Measurement::start(started);
        #[cfg(test)]
        ctx.handler_ids
            .lock()
            .unwrap()
            .insert(std::thread::current().id());
        let path_only = req.url.split('?').next().unwrap_or_default();
        READ_PATH.with(|read| {
            *read.borrow_mut() = (req.method == "GET" && path_only.starts_with("/api/"))
                .then(|| path_only.to_owned());
        });
        REQUEST_ORIGIN
            .with(|origin| *origin.borrow_mut() = Some(format!("http path={path_only:?}{client}")));
        let outcome = match prepare_stream(&req, &ctx) {
            Ok(Some(StreamReply::Raw { file, stream, id })) => {
                BlockingOutcome::Raw { file, stream, id }
            }
            Ok(Some(StreamReply::Tail {
                id,
                attempt_id,
                from,
                after,
                filter,
            })) => BlockingOutcome::Tail {
                id,
                attempt_id,
                from,
                after,
                filter,
            },
            other => {
                #[cfg(test)]
                let allocation = req.measure_allocations.then(crate::allocation_tests::start);
                let result = other.and_then(|_| page_or_route(&req, &ctx));
                let (code, body, next, snapshot_age_ms, publication) = match result {
                    Ok(((value, next, snapshot_age_ms), publication)) => {
                        (200, value, next, snapshot_age_ms, publication)
                    }
                    Err(error) => {
                        let code = error
                            .downcast_ref::<HttpError>()
                            .map_or(500, |error| error.status);
                        if code >= 500 {
                            log_http_error(path_only, code, &error.to_string());
                        }
                        let mut body = serde_json::json!({"error":error.to_string()});
                        if let Some(age) = error
                            .downcast_ref::<HttpError>()
                            .and_then(|error| error.retention_age_s)
                        {
                            body["retention_age_s"] = serde_json::json!(age);
                        }
                        (code, body, None, None, None)
                    }
                };
                let (mut response, len) = json_response(code, &body);
                #[cfg(test)]
                let peak = allocation.map(crate::allocation_tests::Measurement::finish_peak);
                #[cfg(test)]
                if let Some(peak) = peak {
                    insert_header(&mut response, "x-wrq-peak-live-bytes", &peak.to_string());
                }
                if let Some(next) = next {
                    insert_header(&mut response, "x-wrq-next-before", &next);
                }
                if let Some(age) = snapshot_age_ms {
                    insert_header(&mut response, "x-wrq-snapshot-age-ms", &age.to_string());
                }
                if let Some(publication) = publication {
                    insert_header(&mut response, "x-wrq-snapshot", &publication);
                    insert_header(
                        &mut response,
                        "access-control-expose-headers",
                        "X-Wrq-Next-Before, X-Wrq-Snapshot-Age-Ms, X-Wrq-Snapshot",
                    );
                }
                if req.url.starts_with("/api/") {
                    let elapsed = started.elapsed();
                    READ_PATH.with(|read| {
                        if let Some(line) = read
                            .borrow()
                            .as_deref()
                            .and_then(|path| slow_read_line(path, elapsed))
                        {
                            eprintln!("{line}");
                        }
                    });
                    add_server_timing(&mut response, elapsed);
                }
                measure.finish(&req.url, code, len);
                BlockingOutcome::Json(response)
            }
        };
        REQUEST_ORIGIN.with(|origin| *origin.borrow_mut() = None);
        READ_PATH.with(|read| *read.borrow_mut() = None);
        outcome
    })
    .await;

    match outcome {
        Ok(BlockingOutcome::Json(response)) => response,
        Ok(BlockingOutcome::Raw { file, stream, id }) => raw(&url, file, stream, &id, started),
        Ok(BlockingOutcome::Tail {
            id,
            attempt_id,
            from,
            after,
            filter,
        }) => tail(
            &url,
            Arc::clone(context),
            id,
            attempt_id,
            from,
            after,
            filter,
            started,
            slot,
        ),
        Err(error) => {
            log_http_error(&path, 500, &error.to_string());
            json_response(500, &serde_json::json!({"error": error.to_string()})).0
        }
    }
}

pub(crate) fn page_path(path: &str) -> Option<&str> {
    if matches!(
        path,
        "/" | "/hosts"
            | "/config"
            | "/ended"
            | "/updates"
            | "/stats"
            | "/stats/tla"
            | "/stats/quint"
    ) || path
        .strip_prefix("/stats/tla/")
        .or_else(|| path.strip_prefix("/stats/quint/"))
        .is_some_and(|project| !project.is_empty() && !project.contains('/'))
        || path
            .strip_prefix("/stats/job/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(project, name)| {
                !project.is_empty() && !name.is_empty() && !name.contains('/')
            })
        || path.strip_prefix("/jobs/").is_some_and(|id| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Some("index.html");
    }
    let name = path.strip_prefix("/assets/")?;
    if !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.contains("..")
    {
        path.strip_prefix('/')
    } else {
        None
    }
}

enum StreamReply {
    Raw {
        file: Option<crate::http_logs::LogSource>,
        stream: Option<String>,
        id: String,
    },
    Tail {
        id: String,
        attempt_id: String,
        from: u64,
        after: Option<u64>,
        filter: crate::http_logs::Filter,
    },
}

fn prepare_stream(request: &LegacyRequest, context: &ContextData) -> Result<Option<StreamReply>> {
    let url = request.url.as_str();
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let Some(rest) = path.strip_prefix("/api/v1/jobs/") else {
        return Ok(None);
    };
    let Some((id, suffix)) = rest.split_once('/') else {
        return Ok(None);
    };
    if !matches!(suffix, "log/raw" | "tail") {
        return Ok(None);
    }
    if request.method != "GET" {
        return Err(fault(405, "method not allowed"));
    }
    let job = context.job(id).map_err(job_read_fault)?;
    let mut file = log_file(context, &job)?;
    let query: BTreeMap<String, String> = form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    if suffix == "log/raw" {
        if let Some(file) = &mut file {
            crate::http_logs::scan(file.try_clone()?, |_, _| Ok(()))?;
            file.rewind()?;
        }
        let stream = query.get("stream").cloned();
        if stream
            .as_ref()
            .is_some_and(|stream| !matches!(stream.as_str(), "stdout" | "stderr"))
        {
            return Err(fault(400, "stream must be stdout or stderr"));
        }
        Ok(Some(StreamReply::Raw {
            file,
            stream,
            id: id.into(),
        }))
    } else {
        let filter = log_filter(&query)?;
        let snapshot = file
            .as_ref()
            .map(crate::http_logs::LogSource::try_clone)
            .transpose()?;
        let total = crate::http_logs::window_stream(snapshot, 0, 0, None, &filter)?["total"]
            .as_u64()
            .unwrap_or(0);
        if let Some(file) = &mut file {
            file.rewind()?;
        }
        let requested = number(&query, "from", total)?;
        let from = if query.contains_key("after") {
            requested
        } else {
            requested.min(total)
        };
        let after = if query.contains_key("after") {
            Some(number(&query, "after", 0)?)
        } else if from > 0 {
            crate::http_logs::window_stream(file, from - 1, 1, None, &filter)?["sequences"]
                .get(0)
                .and_then(serde_json::Value::as_u64)
        } else {
            None
        };
        Ok(Some(StreamReply::Tail {
            id: id.into(),
            attempt_id: job.attempt_id(),
            from,
            after,
            filter,
        }))
    }
}

fn raw(
    url: &str,
    file: Option<crate::http_logs::LogSource>,
    stream: Option<String>,
    id: &str,
    started: Instant,
) -> Response {
    let measure = crate::http_route_costs::Measurement::start(started);
    let count = measure.finish(url, 200, 0);
    let (send, receive) = tokio::sync::mpsc::channel::<std::io::Result<axum::body::Bytes>>(2);
    wrq_runner::io_runtime().spawn_blocking(move || {
        if let Some(file) = file {
            let mut chunk = Vec::new();
            let result = crate::http_logs::scan(file, |_, line| {
                if stream
                    .as_ref()
                    .is_none_or(|stream| stream == crate::http_logs::stream(line.stream))
                {
                    chunk.extend_from_slice(line.text.as_bytes());
                    if line.newline {
                        chunk.push(b'\n');
                    }
                    if chunk.len() >= 16_384 {
                        let bytes = axum::body::Bytes::from(std::mem::take(&mut chunk));
                        count.add(bytes.len() as u64);
                        send.blocking_send(Ok(bytes))
                            .map_err(|_| anyhow::anyhow!("client disconnected"))?;
                    }
                }
                Ok(())
            });
            if result.is_ok() && !chunk.is_empty() {
                let bytes = axum::body::Bytes::from(chunk);
                count.add(bytes.len() as u64);
                let _sent = send.blocking_send(Ok(bytes));
            }
            if let Err(error) = result {
                eprintln!("wrq: HTTP log download: {error}");
            }
        }
    });
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{id}.log\""),
        )
        .body(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(receive),
        ))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    add_server_timing(&mut response, started.elapsed());
    response
}

#[expect(
    clippy::too_many_arguments,
    reason = "stream parameters and response timing are independent"
)]
fn tail(
    url: &str,
    context: Arc<ContextData>,
    id: String,
    attempt_id: String,
    mut from: u64,
    mut after: Option<u64>,
    filter: crate::http_logs::Filter,
    started: Instant,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Response {
    let measure = crate::http_route_costs::Measurement::start(started);
    let count = measure.finish(url, 200, 0);
    let (send, receive) = tokio::sync::mpsc::channel::<std::io::Result<axum::body::Bytes>>(4);
    let filter = Arc::new(filter);
    tokio::spawn(async move {
        let _slot = slot;
        let mut done = false;
        while !done && !context.stop.load(Ordering::Relaxed) {
            let ctx = Arc::clone(&context);
            let job_id = id.clone();
            let att_id = attempt_id.clone();
            let flt = Arc::clone(&filter);
            let step = tokio::task::spawn_blocking(
                move || -> Result<(Vec<u8>, u64, Option<u64>, bool, bool)> {
                    let file = crate::http_logs::open(&ctx.root, &att_id)?;
                    let missing = file.is_none();
                    let mut page = crate::http_logs::window_stream(file, from, 2000, after, &flt)?;
                    if missing {
                        let job = ctx.job(&job_id)?;
                        let replaced = job.attempt_id() != att_id;
                        anyhow::ensure!(
                            replaced || job.attempt.is_none(),
                            "retained log is missing"
                        );
                        page["ended"] =
                            serde_json::json!(replaced || job.phase == wrq_runner::Phase::Ended);
                    }
                    let mut step_done = page["ended"] == true;
                    let next_from =
                        page["from"].as_u64().unwrap_or(0) + page["count"].as_u64().unwrap_or(0);
                    let next_after = page["sequences"]
                        .as_array()
                        .and_then(|sequences| sequences.last())
                        .and_then(serde_json::Value::as_u64)
                        .or(after);
                    if page["count"] == 0 && page["reset"] != true {
                        if step_done {
                            return Ok((Vec::new(), next_from, next_after, true, false));
                        }
                        return Ok((
                            b": keepalive\n\n".to_vec(),
                            next_from,
                            next_after,
                            false,
                            true,
                        ));
                    }
                    step_done = step_done && next_from >= page["total"].as_u64().unwrap_or(0);
                    let bytes = format!("data: {}\n\n", serde_json::to_string(&page)?).into_bytes();
                    Ok((bytes, next_from, next_after, step_done, false))
                },
            )
            .await;

            match step {
                Ok(Ok((bytes, next_from, next_after, step_done, keepalive))) => {
                    from = next_from;
                    after = next_after;
                    done = step_done;
                    if keepalive {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    if !bytes.is_empty() {
                        count.add(bytes.len() as u64);
                        if send.send(Ok(axum::body::Bytes::from(bytes))).await.is_err() {
                            break;
                        }
                    }
                }
                Ok(Err(error)) => {
                    let bytes = format!(
                        "event: error\ndata: {}\n\n",
                        serde_json::json!({"error": error.to_string()})
                    )
                    .into_bytes();
                    count.add(bytes.len() as u64);
                    let _sent = send.send(Ok(axum::body::Bytes::from(bytes))).await;
                    break;
                }
                Err(_) => break,
            }
        }
    });
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(receive),
        ))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    add_server_timing(&mut response, started.elapsed());
    response
}

fn route(request: &LegacyRequest, context: &ContextData) -> Result<serde_json::Value> {
    let url = request.url.as_str();
    let method = request.method.as_str();
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let query: BTreeMap<String, String> = form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    if path == "/api/v1/status" && method == "GET" {
        // Recovery remains an atomic so it is visible while the next snapshot is prepared.
        let recovering = context.recovering.load(Ordering::Relaxed).checked_sub(1);
        let snapshot = context.host_snapshot.load_full();
        let queue_hold = snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .pool
                .as_ref()
                .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
        });
        let version = crate::switch::running_version();
        let mut status = serde_json::json!({
            "recovering": recovering,
            "queue_hold": queue_hold,
            "version": version,
            "usage": crate::own_usage().map(|usage| usage.line()),
            "startup_fallback": crate::startup::fallback_notice(&context.root),
        });
        attach_snapshot_status_fields(&mut status, snapshot.as_deref());
        return Ok(status);
    }
    if let Some(history) = history_route(context, method, path, &query)? {
        return Ok(history);
    }
    if path == "/api/v1/queue" {
        if method != "GET" {
            return Err(fault(405, "method not allowed"));
        }
        let answer = context.queue()?;
        return Ok(serde_json::json!({ "queue_hold": answer.queue_hold, "drain": answer.drain }));
    }
    if let Some(verb) = path.strip_prefix("/api/v1/queue/") {
        return queue_route(request, context, verb);
    }
    if method == "GET" && path == "/api/v1/stats" {
        let window = query
            .get("window")
            .map_or(Some(crate::stats::Window::All), |text| {
                crate::stats::Window::parse(text)
            })
            .ok_or_else(|| fault(400, "window is 1h, 24h, 7d or all"))?;
        return stats_read(context, &query, window);
    }
    if method == "GET" {
        if let Some(id) = path
            .strip_prefix("/api/v1/jobs/")
            .filter(|id| !id.contains('/'))
        {
            let snapshot = context
                .host_snapshot
                .load_full()
                .ok_or_else(|| fault(503, "job snapshot not yet available"))?;
            if let Some(Ok(compact)) = snapshot.jobs.get(id).map(AsRef::as_ref) {
                if compact.detail.is_some() {
                    return snapshot_record(
                        context,
                        &snapshot,
                        compact,
                        crate::service::now(),
                        true,
                    );
                }
            }
        }
    }
    if let Some(rest) = path.strip_prefix("/api/v1/jobs/") {
        return job_request(request, context, rest, &query);
    }
    if method != "GET" {
        return Err(fault(405, "method not allowed"));
    }
    // Only the configuration page displays run history disk usage.
    let state = context.state(None, path == "/api/v1/config")?;
    get_route(context, &state, path, &query)
}

fn job_request(
    request: &LegacyRequest,
    context: &ContextData,
    rest: &str,
    query: &BTreeMap<String, String>,
) -> Result<serde_json::Value> {
    let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
    let method = request.method.as_str();
    let required = match suffix {
        "priority" => Some("PATCH"),
        "cancel" | "pause" | "resume" | "freeze" | "unfreeze" | "hold" | "release" => Some("POST"),
        _ => None,
    };
    if required.is_none() && method == "GET" {
        return job_route(context, id, suffix, query);
    }
    if required != Some(method) {
        context.job(id).map_err(job_read_fault)?;
        return Err(fault(405, "method not allowed"));
    }
    let state = context.state(None, false)?;
    if !state.jobs.contains_key(id) {
        return Err(fault(404, "no such job"));
    }
    control(request, context, &state, id, suffix)
}

fn stats_read(
    context: &ContextData,
    query: &BTreeMap<String, String>,
    window: crate::stats::Window,
) -> Result<serde_json::Value> {
    let snapshot = context
        .host_snapshot
        .load_full()
        .ok_or_else(|| fault(503, "stats snapshot not yet available"))?;
    let (input, choices) =
        context
            .ended_reader
            .read_stats(&snapshot, window, crate::service::now())?;
    let mut result = crate::stats::stats(&input, query, window);
    result["metrics"] = serde_json::Value::Null;
    result["totals"]["used_cpu_h"] = serde_json::json!(0.0);
    if let Some(store) = &context.figures_store {
        let store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = crate::service::now();
        crate::stats_metrics::apply(&store, &mut result, window.since(now), now)?;
        if let Some(usage) = store.runner_usage_stats(now)? {
            result["runner_usage"] = serde_json::to_value(usage)?;
        }
    }
    result["choices"] = serde_json::to_value(choices)?;
    Ok(result)
}

// Body, continuation and age of the snapshot from which the rows were read.
type PageAnswer = (serde_json::Value, Option<String>, Option<u64>);
// When present, the publication stamp belongs to the snapshot used to form the body.
type RouteAnswer = (PageAnswer, Option<String>);

fn page_or_route(request: &LegacyRequest, context: &ContextData) -> Result<RouteAnswer> {
    let (path, query) = request.url.split_once('?').unwrap_or((&request.url, ""));
    let query: BTreeMap<String, String> = form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    if request.method == "GET" && path == "/api/v1/jobs" {
        let snapshot = context
            .host_snapshot
            .load_full()
            .ok_or_else(|| fault(503, "job snapshot not yet available"))?;
        let page = page_jobs(context, &snapshot, &query)?;
        Ok((page, Some(snapshot.publication_stamp())))
    } else if request.method == "GET" && matches!(path, "/api/v1/hosts" | "/api/v1/ledger") {
        let (body, stamp) = context.hosts()?;
        Ok(((body, None, None), Some(stamp)))
    } else {
        route(request, context).map(|value| ((value, None, None), None))
    }
}

/// `GET /api/v1/jobs` defaults to a bounded page; its array continuation is in `X-Wrq-Next-Before`.
pub(crate) fn page_jobs(
    context: &ContextData,
    snapshot: &crate::jobs::ListSnapshot,
    query: &BTreeMap<String, String>,
) -> Result<PageAnswer> {
    let read_snapshot = context.ended_reader.open_snapshot()?;
    page_jobs_in_snapshot(context, snapshot, read_snapshot.as_ref(), query)
}

pub(crate) fn page_jobs_in_snapshot(
    context: &ContextData,
    snapshot: &crate::jobs::ListSnapshot,
    read_snapshot: &dyn crate::storage::EndedJobSnapshot,
    query: &BTreeMap<String, String>,
) -> Result<PageAnswer> {
    let all = query.get("all").is_some_and(|all| all == "1");
    let (limit, before) = if all {
        (usize::MAX - 1, None)
    } else {
        let limit = query.get("limit").map_or(Ok(200), |limit| {
            limit
                .parse::<usize>()
                .map_err(|_error| fault(400, "invalid limit"))
        })?;
        if limit == 0 {
            return Err(fault(400, "limit must be positive"));
        }
        (limit.min(200), query.get("before").map(String::as_str))
    };
    let mut jobs = read_snapshot
        .list_rows(
            snapshot,
            crate::ended_list::Filter::Page(query),
            before,
            limit + 1,
        )?
        .ok_or_else(|| fault(400, "unknown job cursor"))?;
    let limit = if all {
        // The unbounded variant predates pagination and has always used ID order.
        jobs.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        limit
    } else if before.is_none() {
        limit.min(jobs.iter().take_while(|job| !job.ended()).count() + 100)
    } else {
        limit
    };
    #[cfg(not(test))]
    let now = crate::service::now();
    #[cfg(test)]
    let now = context
        .page_now
        .lock()
        .unwrap()
        .unwrap_or_else(crate::service::now);
    let mut records = Vec::new();
    let mut bytes = 2;
    let mut next = None;
    let pending_state = std::cell::OnceCell::new();
    for (index, job) in jobs.iter().enumerate().take(limit) {
        let projected;
        let compact = if job.pending {
            let state = pending_state.get_or_init(|| snapshot.page_state());
            projected = crate::jobs::compact_list(
                state,
                job.job.as_deref().context("missing pending job")?,
                &snapshot.host,
            )?;
            &projected
        } else if job.job.is_some() {
            snapshot
                .jobs
                .get(&job.id)
                .context("job absent from snapshot")?
                .as_ref()
                .as_ref()
                .map_err(|error| anyhow::anyhow!(error.clone()))?
        } else {
            projected = read_snapshot.read_page_job(snapshot, &job.id, now)?;
            &projected
        };
        let mut record = snapshot_record(context, snapshot, compact, now, false)?;
        if all {
            records.push(record);
            continue;
        }
        if let Some(fields) = record.as_object_mut() {
            for field in ["platforms", "cache_id"] {
                fields.remove(field);
            }
            let mut truncated = false;
            for (key, value) in fields.iter_mut() {
                if key != "id" && key != "state" {
                    truncated |= truncate_page_text(value);
                }
            }
            if truncated {
                fields.insert("truncated".into(), serde_json::Value::Bool(true));
            }
        }
        let size = serde_json::to_vec(&record)?.len() + usize::from(!records.is_empty());
        if bytes + size >= 200_000 {
            break;
        }
        bytes += size;
        records.push(record);
        if index + 1 < jobs.len() {
            next = Some(job.id.clone());
        } else {
            next = None;
        }
    }
    Ok((
        serde_json::Value::Array(records),
        next,
        (!all).then(|| snapshot.age_ms()),
    ))
}

/// Maximum UTF-8 bytes per display string in a page row, including the ellipsis.
const PAGE_TEXT_MAX: usize = 512;
/// Maximum number of entries in any page-row array or map.
const PAGE_COLLECTION_MAX: usize = 64;

pub(crate) fn truncate_page_text(value: &mut serde_json::Value) -> bool {
    match value {
        serde_json::Value::String(text) if text.len() > PAGE_TEXT_MAX => {
            let mut end = PAGE_TEXT_MAX - '…'.len_utf8();
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push('…');
            true
        }
        serde_json::Value::Array(values) => {
            let mut changed = values.len() > PAGE_COLLECTION_MAX;
            values.truncate(PAGE_COLLECTION_MAX);
            for value in values {
                changed |= truncate_page_text(value);
            }
            changed
        }
        serde_json::Value::Object(values) => {
            let mut changed = values.len() > PAGE_COLLECTION_MAX;
            if changed {
                let keys: Vec<_> = values.keys().skip(PAGE_COLLECTION_MAX).cloned().collect();
                for key in keys {
                    values.remove(&key);
                }
            }
            for value in values.values_mut() {
                changed |= truncate_page_text(value);
            }
            changed
        }
        _ => false,
    }
}

#[cfg(test)]
fn snapshot_jobs(
    context: &ContextData,
    snapshot: &crate::jobs::ListSnapshot,
    query: &BTreeMap<String, String>,
    now: u64,
) -> Result<serde_json::Value> {
    let records = snapshot
        .jobs
        .values()
        .map(|view| {
            let compact = view
                .as_ref()
                .as_ref()
                .map_err(|error| anyhow::anyhow!(error.clone()))?;
            snapshot_record(context, snapshot, compact, now, false)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(crate::http_views::filter_records(records, query))
}

fn add_resource_figures(
    context: &ContextData,
    value: &mut serde_json::Value,
    input: &crate::http_figures::Input,
    now: u64,
) {
    attach_resource_figures(
        context.figures_store.as_ref(),
        &context.figures_error_logged,
        value,
        input,
        now,
    );
}

pub(crate) fn attach_resource_figures(
    store: Option<&Mutex<crate::sample_store::SqliteSampleStore>>,
    logged: &AtomicBool,
    value: &mut serde_json::Value,
    input: &crate::http_figures::Input,
    now: u64,
) {
    let result = store.map(|store| {
        let store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::http_figures::query(&*store, input, now)
    });
    match result {
        Some(Ok(figures)) => value["resource_figures"] = figures,
        result => {
            if let Some(Err(error)) = result {
                if !logged.swap(true, Ordering::Relaxed) {
                    eprintln!("wrq: job resource figures unavailable: {error:#}");
                }
            }
            value["resource_figures"] = serde_json::Value::Null;
            value["resource_figures_unavailable"] = serde_json::json!("metric store unavailable");
        }
    }
}

pub(crate) fn add_usage_profile<'a>(
    store: Option<&Mutex<crate::sample_store::SqliteSampleStore>>,
    value: &mut serde_json::Value,
    job: &crate::Job,
    jobs: impl Iterator<Item = &'a crate::Job>,
    history: &wrq_core::AdmitByHistory,
    now: u64,
) {
    let result = store.map(|store| {
        let store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::http_usage_profile::query(&*store, job, jobs, history, now)
    });
    match result {
        Some(Ok(profile)) => value["usage_profile"] = profile,
        _ => {
            value["usage_profile"] = serde_json::Value::Null;
            value["usage_profile_unavailable"] = serde_json::json!("metric store unavailable");
        }
    }
}

fn snapshot_record(
    context: &ContextData,
    snapshot: &crate::jobs::ListSnapshot,
    compact: &crate::http_views::CommonListRecord,
    now: u64,
    detail: bool,
) -> Result<serde_json::Value> {
    let mut value = serde_json::to_value(compact)?;
    crate::http_views::hide_build_wait(&mut value, &snapshot.service_waits, &compact.id);
    crate::http_views::set_forge_name(
        &mut value,
        snapshot
            .forge_names
            .visible(compact.recorded_forge_name.as_deref(), detail),
    );
    if detail {
        value
            .as_object_mut()
            .expect("compact is an object")
            .remove("cpu_series");
        add_build_log_presence(context, &compact.id, &mut value);
        if let Some(job) = snapshot.client_jobs.iter().find(|job| job.id == compact.id) {
            if job.phase == wrq_runner::Phase::Queued {
                if let Some(reason) = snapshot.queued_progress(job).waiting_for {
                    value["waiting_for"] = serde_json::json!(reason);
                }
            }
            let ledger = snapshot
                .pool
                .as_ref()
                .and_then(|pool| job.host.as_ref().and_then(|host| pool.hosts.get(host)))
                .map_or(&snapshot.ledger, |host| &host.ledger);
            crate::http_views::add_lent_placement(&mut value, job, ledger);
            add_usage_profile(
                context.figures_store.as_ref(),
                &mut value,
                job,
                snapshot.client_jobs.iter().map(AsRef::as_ref),
                &ledger.config().admit_by_history,
                now,
            );
        }
        if let Some(detail) = &compact.detail {
            add_resource_figures(context, &mut value, &detail.figures, now);
        }
        if let Some(fields) = compact
            .detail
            .as_ref()
            .and_then(|detail| detail.value.as_object())
        {
            value
                .as_object_mut()
                .expect("compact is an object")
                .extend(fields.clone());
        }
        value["last_output_s_ago"] = serde_json::json!(compact
            .detail
            .as_ref()
            .and_then(|detail| detail.last_output_ms)
            .map(|time| now.saturating_sub(time) / 1000));
    }
    crate::live_readings::snapshot_page(
        context.live_runner.get().map(Arc::as_ref),
        snapshot,
        &compact.id,
        detail,
        &mut value,
    );
    let (elapsed, position, host) = crate::jobs::list_dynamic(snapshot, compact, now);
    let (memory, cpus, workers, cap, mut pause, note) =
        crate::jobs::list_config_figures(snapshot, compact);
    if let (Some((prior, last)), Some(tla)) = (compact.cap_running, pause.get_mut("tla")) {
        let elapsed_ms = compact
            .attempt_times
            .map_or(0, |(start, end)| end.unwrap_or(now).saturating_sub(start));
        tla["running_s"] = serde_json::json!(prior.saturating_add(elapsed_ms).max(last) / 1000);
    }
    value["elapsed_s"] = serde_json::json!(elapsed);
    value["position"] = serde_json::json!(position);
    value["host"] = serde_json::json!(host);
    value["queued_s_ago"] =
        serde_json::json!(now.saturating_sub(value["submitted_ms"].as_u64().unwrap_or(0)) / 1000);
    value["stopping_s"] = serde_json::json!(compact
        .stopping_ms
        .map(|since| now.saturating_sub(since) / 1000));
    value["mem_gib"] = serde_json::json!(memory);
    value["cpus"] = serde_json::json!(cpus);
    if detail && value["admitted_cpus"].is_null() {
        value["declared_cpus"] = serde_json::json!(cpus);
    }
    if let Some(workers) = workers {
        value["workers"] = serde_json::json!(workers);
    }
    value["cap_s"] = serde_json::json!(cap);
    if let Some(enforced) = compact
        .observed_cap_s
        .filter(|&enforced| cap.is_some_and(|size| size != enforced))
    {
        value["enforced_cap_s"] = serde_json::json!(enforced);
    } else if let Some(object) = value.as_object_mut() {
        object.remove("enforced_cap_s");
    }
    value["pause"] = pause;
    value["memory_note"] = serde_json::json!(note);
    if detail {
        if let Some(tla) = value.get_mut("tla") {
            if let Some((prior, last)) = compact.cap_running {
                let elapsed_ms = compact
                    .attempt_times
                    .map_or(0, |(start, end)| end.unwrap_or(now).saturating_sub(start));
                tla["running_s"] =
                    serde_json::json!(prior.saturating_add(elapsed_ms).max(last) / 1000);
            }
            tla["cap_s"] = serde_json::json!(compact
                .detail
                .as_ref()
                .and_then(|detail| detail.timeout_secs)
                .or(cap));
        }
    }
    if let Some((number, has_attempt)) = compact.log {
        let id = if number == 0 {
            compact.id.clone()
        } else {
            format!("{}-{number}", compact.id)
        };
        scan_view_log(&mut value, open_log(context, &id, has_attempt));
    }
    Ok(value)
}

/// The GET routes that read the queue snapshot.
fn get_route(
    context: &ContextData,
    state: &State,
    path: &str,
    query: &BTreeMap<String, String>,
) -> Result<serde_json::Value> {
    match path {
        "/api/v1/config" => Ok(config_view(state, context)),
        "/api/v1/history" => crate::http_views::history(
            state,
            &context.host,
            query,
            number(query, "from", 0)?,
            number(query, "to", u64::MAX)?,
            (
                usize::try_from(number(query, "offset", 0)?).unwrap_or(usize::MAX),
                usize::try_from(number(query, "limit", u64::MAX)?).unwrap_or(usize::MAX),
            ),
        ),
        _ => Err(fault(404, "not found")),
    }
}

/// Every host of the pool as the page reads it, or this host alone without a pool.
fn hosts_view(host: &str, input: &crate::model::HostViewInput<'_>) -> serde_json::Value {
    let names: Vec<_> = input.pool.map_or_else(
        || vec![host],
        |pool| pool.hosts.keys().map(String::as_str).collect(),
    );
    let pool_view = input.pool.map(|pool| pool.waiting_view(input.holders));
    serde_json::json!(names
        .into_iter()
        .map(|host| crate::http_views::host_with_view(input, host, pool_view.as_ref()))
        .collect::<Vec<_>>())
}

fn job_read_fault(error: anyhow::Error) -> anyhow::Error {
    if error.is::<crate::http_replay::NoSuchJob>() {
        fault(404, "no such job")
    } else {
        error
    }
}

/// The GET routes under `/api/v1/jobs/<id>`: the job itself, its log window and its log search.
fn job_route(
    context: &ContextData,
    id: &str,
    suffix: &str,
    query: &BTreeMap<String, String>,
) -> Result<serde_json::Value> {
    if suffix.is_empty() {
        return keyed_detail(context, id);
    }
    let job = context.job(id).map_err(job_read_fault)?;
    let job = job.as_ref();
    if let Some(rest) = suffix.strip_prefix("attempts/") {
        return attempt_log_route(context, job, rest, query);
    }
    let file = if suffix.starts_with("log") {
        log_file(context, job)?
    } else {
        None
    };
    match suffix {
        "build-log" => {
            let from = if query.contains_key("from") {
                Some(usize::try_from(number(query, "from", 0)?)?)
            } else {
                None
            };
            crate::build_log::window(&context.root, job, from)
        }
        "log" => crate::http_logs::window_stream(
            file,
            number(query, "from", 0)?,
            number(query, "count", 100)?.min(2000),
            None,
            &log_filter(query)?,
        ),
        "log/search" => crate::http_logs::search(
            file,
            query.get("q").map_or("", String::as_str),
            usize::try_from(number(query, "limit", 200)?.min(1000))?,
        ),
        "comparison" => comparison(context, id),
        _ => Err(fault(404, "not found")),
    }
}

fn keyed_detail(context: &ContextData, id: &str) -> Result<serde_json::Value> {
    let (job, state) = context.job_with_state(id).map_err(job_read_fault)?;
    let mut value = view(&state, &job, context, true)?;
    let now = crate::service::now();
    add_resource_figures(
        context,
        &mut value,
        &crate::http_figures::Input::new(&job),
        now,
    );
    let ledger = state
        .pool
        .as_ref()
        .and_then(|pool| job.host.as_ref().and_then(|host| pool.hosts.get(host)))
        .map_or(&state.ledger, |host| &host.ledger);
    add_usage_profile(
        context.figures_store.as_ref(),
        &mut value,
        &job,
        state.jobs.values(),
        &ledger.config().admit_by_history,
        now,
    );
    Ok(value)
}

fn attempt_log_route(
    context: &ContextData,
    job: &crate::Job,
    rest: &str,
    query: &BTreeMap<String, String>,
) -> Result<serde_json::Value> {
    let (n, operation) = rest
        .split_once('/')
        .ok_or_else(|| fault(404, "not found"))?;
    let attempt_number = n
        .parse::<u32>()
        .map_err(|_error| fault(404, "no such attempt"))?;
    if operation != "log" {
        let earlier = attempt_number.checked_sub(1).is_some_and(|n| {
            u64::from(n) < job.attempt_number && job.attempts.iter().any(|row| row.attempt == n)
        });
        if earlier && matches!(operation, "log/search" | "log/raw") {
            return Err(fault(405, "not available for an earlier attempt"));
        }
        return Err(fault(404, "not found"));
    }
    let policy = context
        .historical
        .retention(job.host.as_deref().unwrap_or(""));
    match answer(
        job,
        attempt_number,
        |_| context.historical.historical(job, attempt_number),
        policy.as_ref(),
    ) {
        AttemptLogAnswer::Window {
            attempts_root,
            attempt_id,
            stale_as_of,
            lease: _lease,
        } => {
            let version = wrq_runner::attempt_version_readonly(&attempts_root, &attempt_id)
                .ok_or_else(|| fault(404, "missing or legacy"))?;
            let mut page = crate::http_logs::window_stream(
                Some(crate::http_logs::LogSource::Db {
                    attempts: attempts_root,
                    id: attempt_id,
                    version,
                }),
                number(query, "from", 0)?,
                number(query, "count", 100)?.min(2000),
                None,
                &log_filter(query)?,
            )?;
            if let Some(stale) = stale_as_of {
                page["stale_as_of"] = serde_json::json!(stale);
            }
            Ok(page)
        }
        AttemptLogAnswer::Expired { retention_age_s } => Err(HttpError {
            status: 410,
            message: "logs expired".into(),
            retention_age_s,
        }
        .into()),
        AttemptLogAnswer::Unavailable { reason } => Err(fault(404, reason)),
        AttemptLogAnswer::HostUnreachable => Err(fault(
            503,
            if context.historical.not_configured() {
                "historical log source not yet available"
            } else {
                "host unreachable"
            },
        )),
        AttemptLogAnswer::CacheBusy => Err(fault(503, "historical log cache busy; retry")),
        AttemptLogAnswer::CacheUnavailable => Err(fault(503, "historical log cache unavailable")),
        AttemptLogAnswer::UnknownAttempt => Err(fault(404, "no such attempt")),
    }
}

/// `GET /api/v1/jobs/<id>/comparison`: a running TLA job against the earlier runs of its configuration,
/// as `wrq status --json` carries it, with the line `wrq status` shows. Only the coordinator can read those runs from its store, so it
/// is asked; any other job has `null`.
fn comparison(context: &ContextData, id: &str) -> Result<serde_json::Value> {
    let mut command = Request::new("status");
    command.id = Some(id.into());
    let answer = context.ask(Some(command), false)?.response;
    let comparison = answer
        .jobs
        .first()
        .and_then(|job| job.progress.as_ref())
        .and_then(|progress| progress.comparison.as_ref());
    Ok(
        serde_json::json!({ "comparison": comparison, "text": comparison.map(wrq_runner::RunComparison::render) }),
    )
}

/// Keep internal storage mappings and runner-only settings out of the page contract.
pub(super) fn page_config(config: &wrq_core::HostConfig) -> serde_json::Value {
    let mut value = serde_json::json!(config);
    if let Some(host) = value.as_object_mut() {
        host.remove("build");
        host.remove("image_keep_base_versions");
        host.remove("image_sweep_interval_secs");
        host.remove("image_inspect_batch");
        host.remove("image_job_min_age_secs");
        host.remove("image_prepared_min_age_secs");
        host.remove("image_teardown_grace_secs");
        host.remove("logs"); // Deployment-only path; the host view exposes the charge.
        host.remove("retention");
        host.remove("update");
        // Keep the single-forge view until the named forge API change.
        host.remove("forges");
        host.insert("forgejo".into(), serde_json::json!(config.only_forgejo()));
        if let Some(update) = &config.update {
            host.insert("autoupdate".into(), serde_json::json!(update.autoupdate));
            host.insert(
                "autoupdate_max_failures".into(),
                serde_json::json!(update.autoupdate_max_failures),
            );
        }
    }
    if let Some(pool) = value
        .get_mut("tests_pool")
        .and_then(serde_json::Value::as_object_mut)
    {
        pool.insert("mode".into(), "limit".into());
    }
    if let Some(disk) = value
        .get_mut("disk")
        .and_then(serde_json::Value::as_object_mut)
    {
        disk.remove("storage_mounts");
    }
    value
}

/// The host config as the page reads it, with the disk the run history uses.
fn config_view(state: &State, context: &ContextData) -> serde_json::Value {
    let fallback = crate::startup::fallback_notice(&context.root);
    if let Some(pool) = &state.pool {
        let hosts: Vec<_> = pool.hosts.values().map(|host| serde_json::json!({"host":host.name,"platform":host.platform,"kinds":host.kinds,"config":page_config(host.ledger.config())})).collect();
        serde_json::json!({"loaded_ms":context.loaded_ms,"volume_margin":pool.volume_margin,"history":state.history,"hosts":hosts,"startup_fallback":fallback})
    } else {
        serde_json::json!({"host":context.host, "loaded_ms":context.loaded_ms, "history":state.history, "config":page_config(state.ledger.config()), "startup_fallback":fallback})
    }
}

/// The run history routes: a key's runs, and one run's series. They ask the coordinator for the
/// verbs `wrq tla runs` and `wrq tla series` send, and read no snapshot of the queue.
fn history_route(
    context: &ContextData,
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
) -> Result<Option<serde_json::Value>> {
    let series = path
        .strip_prefix("/api/v1/history/runs/")
        .and_then(|rest| rest.strip_suffix("/series"));
    if path != "/api/v1/history/runs" && series.is_none() {
        return Ok(None);
    }
    if method != "GET" {
        return Err(fault(405, "method not allowed"));
    }
    let answer = if let Some(run) = series {
        let mut command = Request::new("series");
        command.id = Some(run.into());
        context.ask(Some(command), false)
    } else {
        let required = |name: &str| {
            query
                .get(name)
                .cloned()
                .ok_or_else(|| fault(400, format!("{name} is required")))
        };
        let flag = |name: &str| {
            query
                .get(name)
                .map(|value| {
                    value
                        .parse::<bool>()
                        .map_err(|_invalid| fault(400, format!("{name} must be true or false")))
                })
                .transpose()
        };
        let mut command = Request::new("runs");
        command.runs = Some(crate::RunQuery {
            key: crate::RunKey {
                project: required("project")?,
                job: required("job")?,
                configuration: required("configuration")?,
            },
            outcome: query.get("outcome").cloned(),
            complete: flag("complete")?,
            engine: query.get("engine").cloned(),
            spec_hash: query.get("spec").cloned(),
            config_hash: query.get("config").cloned(),
            comparable: flag("comparable")?,
        });
        context.ask(Some(command), false)
    }
    .map_err(|error| {
        if error.is::<crate::history_query::NoSuchRun>() {
            fault(404, error.to_string())
        } else {
            error
        }
    })?
    .response;
    Ok(Some(match (answer.runs, answer.series) {
        (Some(runs), _) => serde_json::to_value(runs),
        (None, series) => serde_json::to_value(series),
    }?))
}

/// `POST /api/v1/queue/hold` (with an optional reason) and `POST /api/v1/queue/release`: the CLI's
/// `queue-hold` and `queue-release` for the whole queue. The answer is the hold now in force.
fn queue_route(
    request: &LegacyRequest,
    context: &ContextData,
    verb: &str,
) -> Result<serde_json::Value> {
    if !matches!(verb, "hold" | "release") {
        return Err(fault(404, "not found"));
    }
    if request.method != "POST" {
        return Err(fault(405, "method not allowed"));
    }
    let mut command = Request::new(&format!("queue-{verb}"));
    if verb == "hold" {
        if request.body_too_large || request.body.len() > 1024 {
            return Err(fault(413, "request body too large"));
        }
        let body = if request.body.trim().is_empty() {
            "{}"
        } else {
            &request.body
        };
        command.reason = serde_json::from_str::<HoldBody>(body)
            .map_err(|error| fault(400, error.to_string()))?
            .reason;
    }
    let answer = context.ask(Some(command), false)?.response;
    Ok(serde_json::json!({ "queue_hold": answer.queue_hold }))
}

fn control(
    request: &LegacyRequest,
    context: &ContextData,
    state: &State,
    id: &str,
    suffix: &str,
) -> Result<serde_json::Value> {
    // The verb is the CLI's: the page and `wrq` ask the coordinator for the same operations.
    let mut command = Request::new(suffix);
    command.id = Some(id.into());
    if matches!(suffix, "priority" | "resume" | "hold") {
        if request.body_too_large || request.body.len() > 1024 {
            return Err(fault(413, "request body too large"));
        }
        // Resume and hold take an optional body.
        let body = if request.body.trim().is_empty() && suffix != "priority" {
            "{}"
        } else {
            request.body.as_str()
        };
        let invalid = |error: serde_json::Error| fault(400, error.to_string());
        match suffix {
            "priority" => {
                command.priority = Some(
                    serde_json::from_str::<Priority>(body)
                        .map_err(invalid)?
                        .priority,
                );
            }
            "resume" => {
                let body: ResumeBody = serde_json::from_str(body).map_err(invalid)?;
                command.resume = Some(crate::Resume {
                    size: body.size,
                    timeout_secs: body.timeout_secs,
                    memory_mib: body.memory_mib,
                });
            }
            _ => {
                command.reason = serde_json::from_str::<HoldBody>(body)
                    .map_err(invalid)?
                    .reason;
            }
        }
    }
    if suffix == "priority"
        && state
            .jobs
            .get(id)
            .is_some_and(|job| job.phase != wrq_runner::Phase::Queued)
    {
        return Err(fault(409, "only a queued job can change priority"));
    }
    let state = context.state(Some(command), false).map_err(|error| {
        if error.is::<crate::coordinator::PriorityConflict>()
            || error.is::<crate::controls::ControlRefused>()
            || error.is::<wrq_core::SubmitError>()
            || error.is::<wrq_core::PoolError>()
        {
            fault(409, error.to_string())
        } else {
            error
        }
    })?;
    view(
        &state,
        state.jobs.get(id).context("committed job missing")?,
        context,
        true,
    )
}

fn log_filter(query: &BTreeMap<String, String>) -> Result<crate::http_logs::Filter> {
    let stream = query.get("stream").cloned();
    if stream
        .as_deref()
        .is_some_and(|value| !matches!(value, "stdout" | "stderr" | "none"))
    {
        return Err(fault(400, "stream must be stdout, stderr or none"));
    }
    Ok(crate::http_logs::Filter {
        stream,
        service: query.get("service").cloned(),
    })
}

fn number(query: &BTreeMap<String, String>, key: &str, default: u64) -> Result<u64> {
    query.get(key).map_or(Ok(default), |value| {
        value
            .parse()
            .map_err(|_invalid| fault(400, format!("invalid {key}")))
    })
}

fn log_file(
    context: &ContextData,
    job: &crate::Job,
) -> Result<Option<crate::http_logs::LogSource>> {
    open_log(context, &job.attempt_id(), job.attempt.is_some())
}

fn open_log(
    context: &ContextData,
    id: &str,
    has_attempt: bool,
) -> Result<Option<crate::http_logs::LogSource>> {
    let file = crate::http_logs::open(&context.root, id).map_err(|error| {
        if error.is::<crate::http_logs::Expired>() {
            fault(410, "logs expired")
        } else {
            error
        }
    })?;
    anyhow::ensure!(file.is_some() || !has_attempt, "retained log is missing");
    Ok(file)
}

fn view(
    state: &State,
    job: &crate::Job,
    context: &ContextData,
    detail: bool,
) -> Result<serde_json::Value> {
    let mut value = crate::http_views::job(state, job, &context.host, detail)?;
    if detail {
        add_build_log_presence(context, &job.id, &mut value);
    }
    // The list never opens an ended job's attempt file: it counted its lines when it ended.
    let counted = job.attempt.as_ref().and_then(|attempt| attempt.log_lines);
    if let Some(lines) = counted.filter(|_| !detail && job.phase == wrq_runner::Phase::Ended) {
        value["lines"] = serde_json::json!(lines);
        return Ok(value);
    }
    scan_view_log(&mut value, log_file(context, job));
    Ok(value)
}

fn add_build_log_presence(context: &ContextData, id: &str, value: &mut serde_json::Value) {
    if crate::build_log::retained(&context.root, id) {
        value["has_build_log"] = serde_json::json!(true);
    }
}

fn scan_view_log(value: &mut serde_json::Value, file: Result<Option<crate::http_logs::LogSource>>) {
    match file {
        Ok(Some(file)) => {
            let facts = crate::http_logs::scan(file, |index, line| {
                if let Some(steps) = value["steps"].as_array_mut() {
                    if let Some(marker) =
                        wrq_runner::parse_step(&line).filter(|marker| marker.status == "started")
                    {
                        for step in steps {
                            if step["line"].is_null()
                                && step["timestamp_ms"] == marker.timestamp_ms
                                && step["depth"] == marker.depth
                                && step["name"] == marker.name
                            {
                                step["line"] = serde_json::json!(index);
                                break;
                            }
                        }
                    }
                }
                Ok(())
            });
            match facts {
                Ok(facts) => value["lines"] = serde_json::json!(facts.total),
                Err(error) => value["log_error"] = serde_json::json!(error.to_string()),
            }
        }
        Ok(None) => {}
        Err(error) => value["log_error"] = serde_json::json!(error.to_string()),
    }
}

pub(crate) fn attach_snapshot_status_fields(
    status: &mut serde_json::Value,
    snapshot: Option<&crate::jobs::ListSnapshot>,
) {
    let Some(snapshot) = snapshot else {
        return;
    };
    if !snapshot.elastic_targets.is_empty() {
        status["elastic_targets"] = serde_json::json!(&snapshot.elastic_targets);
    }
    if !snapshot.peer_queues.is_empty() {
        status["peer_queues"] = serde_json::json!(&snapshot.peer_queues);
    }
    if !snapshot.steal_placeholders.is_empty() {
        status["steal_placeholders"] = serde_json::json!(&snapshot.steal_placeholders);
    }
}

//! The LAN listener. Queue decisions stay on the coordinator loop; HTTP I/O runs natively on
//! Axum/Hyper over the single shared Tokio runtime.
#![expect(
    clippy::indexing_slicing,
    reason = "JSON field access is on objects created by this module; missing fields read as null"
)]
use crate::{Request, Response as Reply, State};
use anyhow::Result;
use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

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
    at: Option<Instant>,
    revision: u64,
    state: Option<Arc<State>>,
}

/// How long a read may be served from the shared copy.
const SNAPSHOT_TTL: Duration = Duration::from_secs(1);

impl Snapshot {
    /// The shared copy if it is younger than [`SNAPSHOT_TTL`] and was taken at this `revision`; else
    /// `take` makes a new one, which is kept.
    pub(crate) fn get(
        &mut self,
        now: Instant,
        revision: u64,
        take: impl FnOnce() -> Result<State>,
    ) -> Result<Arc<State>> {
        if let (Some(at), Some(state)) = (self.at, &self.state) {
            if revision == self.revision && now.saturating_duration_since(at) < SNAPSHOT_TTL {
                return Ok(Arc::clone(state));
            }
        }
        let state = Arc::new(take()?);
        self.state = Some(Arc::clone(&state));
        self.at = Some(now);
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
    idle: Arc<crate::telemetry::idle::History>,
    figures_error_logged: AtomicBool,
    pub(crate) host: String,
    pub(crate) host_snapshot: Arc<arc_swap::ArcSwapOption<crate::jobs::ListSnapshot>>,
    live_runner: std::sync::OnceLock<Arc<wrq_runner::Runner>>,
    pub(crate) pool_remotes: Arc<Mutex<crate::runner_transport::Runners>>,
    pub(crate) pending_restart: Arc<Mutex<Option<crate::fleet_restart::PendingRestart>>>,
    pub(crate) update_checks: Arc<crate::update::Checks>,
    pub(crate) update_switch: mpsc::SyncSender<crate::update_status::SwitchRequest>,
    pub(crate) fleet_action: mpsc::SyncSender<crate::fleet_restart::FleetActionRequest>,
    loaded_ms: wrq_core::UnixMillis,
    send: mpsc::Sender<Operation>,
    pub(crate) wake: mpsc::Sender<()>,
    forge_wakes: Mutex<std::collections::BTreeSet<String>>,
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

mod list_snapshots;
pub(crate) use list_snapshots::ListSnapshots;
mod server;
#[cfg(test)]
pub(crate) use server::get_status_in_process;
pub(crate) use server::{list_snapshots, publish_list_snapshot, publish_list_snapshot_if_due};
mod context;
mod response;
mod transport;
mod webhook;
pub(crate) use response::{
    log_http_error, page_path, request_not_accepted, slow_read_line, timing_value, HttpError,
    SLOW_READ_THRESHOLD,
};
mod job_page;
mod route;
#[cfg(test)]
pub(crate) use job_page::{
    add_usage_profile, attach_resource_figures, page_jobs_in_snapshot, truncate_page_text,
};
mod job_routes;
pub(crate) use job_routes::attach_snapshot_status_fields;
#[cfg(test)]
use job_routes::config_view;
#[cfg(test)]
pub(super) use job_routes::page_config;

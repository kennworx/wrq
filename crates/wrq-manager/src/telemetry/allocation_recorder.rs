//! Record published allocation snapshots away from the coordinator loop.
//! Only active samples and the first idle sample after work reach the durable store.
use super::idle::History;
use crate::allocation_snapshot::capture_snapshot;
use crate::sample_store::{SampleStore, SqliteSampleStore};
use std::{
    path::PathBuf,
    sync::{mpsc, Arc},
    time::Duration,
};

const INTERVAL: Duration = Duration::from_secs(5);
/// Sample store window in signed milliseconds.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the interval is five seconds"
)]
pub(crate) const INTERVAL_MS: i64 = INTERVAL.as_millis() as i64;

pub(super) struct Writer {
    path: PathBuf,
    store: Option<SqliteSampleStore>,
    idle: Arc<History>,
    was_active: bool,
    extending_idle: bool,
}

impl Writer {
    pub(super) fn new(path: PathBuf, idle: Arc<History>) -> Self {
        Self {
            path,
            store: None,
            idle,
            was_active: false,
            extending_idle: false,
        }
    }

    pub(super) fn tick(&mut self, snapshot: &crate::jobs::ListSnapshot, host: &str, now: u64) {
        let rows = capture_snapshot(snapshot, host, now);
        let active = snapshot.has_work();
        let durable = active || self.was_active;
        let age = snapshot.ledger.config().metrics.raw_retention;
        let cutoff = now.saturating_sub(u64::try_from(age.as_millis()).unwrap_or(u64::MAX));
        if !durable {
            self.idle.record(rows, now, cutoff, !self.extending_idle);
            self.extending_idle = true;
            return;
        }
        self.extending_idle = false;
        self.idle.record(Vec::new(), now, cutoff, false);
        let result = match &self.store {
            Some(store) => store.record_allocation(&rows),
            None => SqliteSampleStore::open(&self.path).and_then(|store| {
                store.record_allocation(&rows)?;
                self.store = Some(store);
                Ok(())
            }),
        };
        if let Err(error) = result {
            eprintln!("wrq: allocation recording failed: {error}");
            self.store = None;
        } else {
            self.was_active = active;
        }
    }
}

/// Stop sampling when the service stops. Idle history is never flushed to disk.
pub(crate) struct Recorder {
    stop: mpsc::Sender<()>,
    task: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _sent = self.stop.send(());
        if let Some(task) = self.task.take() {
            let _finished = task.join();
        }
    }
}

pub(crate) fn start(
    path: PathBuf,
    host: String,
    snapshots: &crate::http::ListSnapshots,
) -> Recorder {
    start_with_interval(
        path,
        host,
        Arc::clone(&snapshots.snapshot),
        Arc::clone(&snapshots.idle),
        INTERVAL,
    )
}

pub(super) fn start_with_interval(
    path: PathBuf,
    host: String,
    snapshots: Arc<arc_swap::ArcSwapOption<crate::jobs::ListSnapshot>>,
    idle: Arc<History>,
    interval: Duration,
) -> Recorder {
    let mut writer = Writer::new(path, idle);
    spawn(interval, move || {
        // Stamp before checking membership: a move after that check cannot affect this tick.
        let now = crate::service::now();
        if let Some(snapshot) = snapshots.load_full() {
            writer.tick(&snapshot, &host, now);
        }
    })
}

pub(super) fn spawn(interval: Duration, mut record: impl FnMut() + Send + 'static) -> Recorder {
    let (stop, receive) = mpsc::channel();
    let task = wrq_runner::spawn_named("alloc-recorder", move || {
        while let Err(mpsc::RecvTimeoutError::Timeout) = receive.recv_timeout(interval) {
            record();
        }
    });
    Recorder {
        stop,
        task: Some(task),
    }
}

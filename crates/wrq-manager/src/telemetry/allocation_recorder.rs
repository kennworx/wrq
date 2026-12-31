//! Record published allocation snapshots away from the coordinator loop.
use crate::sample_store::{SampleStore, StoreError};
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

pub(crate) fn record_tick<S: SampleStore>(
    store: &S,
    snapshot: &crate::jobs::ListSnapshot,
    host: &str,
    now: u64,
) -> Result<(), StoreError> {
    for allocation in crate::allocation_snapshot::capture_snapshot(snapshot, host, now) {
        store.record_allocation(&allocation)?;
    }
    Ok(())
}

/// Dropping the returned sender stops the recorder, without waiting for a write.
pub(crate) fn start(
    path: PathBuf,
    host: String,
    snapshots: Arc<arc_swap::ArcSwapOption<crate::jobs::ListSnapshot>>,
) -> mpsc::Sender<()> {
    start_with_interval(path, host, snapshots, INTERVAL)
}

pub(crate) fn start_with_interval(
    path: PathBuf,
    host: String,
    snapshots: Arc<arc_swap::ArcSwapOption<crate::jobs::ListSnapshot>>,
    interval: Duration,
) -> mpsc::Sender<()> {
    let mut store: Option<crate::sample_store::SqliteSampleStore> = None;
    spawn(interval, move || {
        let now = crate::service::now();
        let Some(snapshot) = snapshots.load_full() else {
            return;
        };
        let result = match store.as_ref() {
            Some(opened) => record_tick(opened, &snapshot, &host, now),
            None => crate::sample_store::SqliteSampleStore::open(&path).and_then(|opened| {
                let res = record_tick(&opened, &snapshot, &host, now);
                if res.is_ok() {
                    store = Some(opened);
                }
                res
            }),
        };
        if let Err(error) = result {
            eprintln!("wrq: allocation recording failed: {error}");
            store = None;
        }
    })
}

#[cfg(test)]
pub(crate) fn record_latest(
    path: &std::path::Path,
    host: &str,
    snapshots: &arc_swap::ArcSwapOption<crate::jobs::ListSnapshot>,
) {
    // Stamp before checking membership: a move after that check cannot affect this tick.
    let now = crate::service::now();
    let Some(snapshot) = snapshots.load_full() else {
        return;
    };
    let result = crate::sample_store::SqliteSampleStore::open(path)
        .and_then(|store| record_tick(&store, &snapshot, host, now));
    if let Err(error) = result {
        eprintln!("wrq: allocation recording failed: {error}");
    }
}

pub(crate) fn spawn(
    interval: Duration,
    mut record: impl FnMut() + Send + 'static,
) -> mpsc::Sender<()> {
    let (stop, receive) = mpsc::channel();
    wrq_runner::spawn_named("alloc-recorder", move || {
        while let Err(mpsc::RecvTimeoutError::Timeout) = receive.recv_timeout(interval) {
            record();
        }
    });
    stop
}

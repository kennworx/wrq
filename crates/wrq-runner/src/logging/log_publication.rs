//! Signals from atomic log publication to in-process replay readers.
use arc_swap::ArcSwap;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};
use tokio::sync::mpsc::{Sender, WeakSender};

#[cfg(test)]
#[path = "tests/log_publication_tests.rs"]
mod tests;

type Readers = HashMap<PathBuf, Vec<(u64, WeakSender<()>)>>;
static READERS: LazyLock<ArcSwap<Readers>> = LazyLock::new(ArcSwap::default);
static REGISTER: Mutex<()> = Mutex::new(());

impl crate::Attempt {
    /// Signal replay readers of this newly published attempt snapshot.
    pub fn publish_log(&self, path: &Path) {
        let tail = self.log.last().map_or(0, |line| line.sequence);
        publish_log(path, self.next_log_sequence.max(tail));
    }
}

/// Register a replay cursor before opening the file. Give each read a one-slot channel;
/// a publication racing the read leaves a message even before the receiver is polled.
pub fn watch_log(path: PathBuf, sequence: u64, ready: &Sender<()>) {
    let _register = REGISTER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut readers = (**READERS.load()).clone();
    readers.retain(|_, cursors| {
        cursors.retain(|(_, ready)| ready.strong_count() != 0);
        !cursors.is_empty()
    });
    readers
        .entry(path)
        .or_default()
        .push((sequence, ready.downgrade()));
    READERS.store(Arc::new(readers));
}

/// Signal readers whose cursor is covered, after the atomic rename becomes visible.
pub fn publish_log(path: &Path, last_sequence: u64) {
    // Read the immutable directory without taking the registration lock. A full channel
    // already has a signal: its reader will open the latest file, not the one first signalled.
    if let Some(cursors) = READERS.load().get(path) {
        for (sequence, ready) in cursors {
            if *sequence <= last_sequence {
                if let Some(ready) = ready.upgrade() {
                    let _sent = ready.try_send(());
                }
            }
        }
    }
}

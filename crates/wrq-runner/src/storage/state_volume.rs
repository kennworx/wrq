//! Bounded, metadata-only scans of the runner's state volume.
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wrq_core::StateVolumeSize;

const INTERVAL: Duration = Duration::from_secs(60);
const ENTRIES_PER_KIND: usize = 10_000;
const TIME_PER_KIND: Duration = Duration::from_millis(50);
const DEPTH_LIMIT: u8 = 64;

#[derive(Default)]
pub(crate) struct Watch {
    started: Option<Instant>,
    task: Option<JoinHandle<StateVolumeSize>>,
    latest: Option<StateVolumeSize>,
}

impl Watch {
    fn poll(&mut self, root: &Path, now: Instant) -> Duration {
        if let Some(task) = self.task.take_if(|task| task.is_finished()) {
            self.latest = task.join().ok();
        }
        if self.task.is_none() && self.started.is_none_or(|at| now - at >= INTERVAL) {
            let root = root.to_owned();
            self.task = thread::Builder::new()
                .name("wrq-state-volume".into())
                .spawn(move || scan(&root, ENTRIES_PER_KIND, TIME_PER_KIND))
                .ok();
            self.started = Some(now);
        }
        if self.task.is_some() {
            Duration::from_millis(500)
        } else {
            INTERVAL.saturating_sub(now - self.started.unwrap_or(now))
        }
    }
}

impl crate::Runner {
    /// Collect or start a state volume scan and return the delay until the next check.
    pub fn poll_state_volume(&self, root: &Path) -> Duration {
        self.state_volume
            .lock()
            .map_or(INTERVAL, |mut watch| watch.poll(root, Instant::now()))
    }

    /// The last state volume measurement, if the first scan has finished.
    pub fn state_volume_size(&self) -> Option<StateVolumeSize> {
        self.state_volume.lock().ok()?.latest.clone()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    File,
    Directory,
    Either,
}

fn backup_kind(name: &OsStr) -> Option<EntryKind> {
    let name = name.as_encoded_bytes();
    if name == b"ledger-backups" || name.starts_with(b"backup-") {
        Some(EntryKind::Directory)
    } else if name.starts_with(b"state.sqlite.bak-") {
        Some(EntryKind::File)
    } else {
        None
    }
}

struct Scan {
    remaining: usize,
    deadline: Instant,
    bytes: Option<u64>,
    partial: bool,
}

impl Scan {
    // Check anew before each filesystem call; the deadline cannot interrupt a call in flight.
    fn on_time(&mut self) -> bool {
        let on_time = Instant::now() < self.deadline;
        self.partial |= !on_time;
        on_time
    }

    fn directory(&mut self, path: &Path, depth: u8) -> io::Result<()> {
        if !self.on_time() {
            return Ok(());
        }
        let mut entries = fs::read_dir(path)?;
        while self.remaining > 0 && self.on_time() {
            let Some(entry) = entries.next() else {
                return Ok(());
            };
            self.remaining -= 1;
            let read = entry.and_then(|entry| self.listed(&entry, depth));
            self.partial |= read.is_err();
        }
        self.partial = true;
        Ok(())
    }

    fn listed(&mut self, entry: &fs::DirEntry, depth: u8) -> io::Result<()> {
        let expected = if depth == 0 {
            backup_kind(&entry.file_name())
        } else {
            Some(EntryKind::Either)
        };
        if let Some(expected) = expected {
            self.entry(&entry.path(), depth, expected)?;
        }
        Ok(())
    }

    fn entry(&mut self, path: &Path, depth: u8, expected: EntryKind) -> io::Result<()> {
        if !self.on_time() {
            return Ok(());
        }
        let meta = fs::symlink_metadata(path)?;
        if meta.is_file() && expected != EntryKind::Directory {
            let total = self.bytes.get_or_insert(0);
            *total = total.saturating_add(meta.len());
        } else if meta.is_dir() && expected != EntryKind::File {
            if depth < DEPTH_LIMIT {
                return self.directory(path, depth + 1);
            }
            self.partial = true;
        }
        Ok(())
    }

    fn probe(&mut self, path: &Path, expected: EntryKind) {
        // A known path need not exist (e.g. the ledger on a split runner).
        let read = self.entry(path, 0, expected);
        self.partial |= read.is_err_and(|error| error.kind() != io::ErrorKind::NotFound);
    }

    fn sqlite(&mut self, root: &Path, name: &str) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            self.probe(&root.join(format!("{name}{suffix}")), EntryKind::File);
        }
    }
}

enum Kind {
    Database,
    Backups,
    Attempts,
    Archives,
    Samples,
}

fn scan(root: &Path, entries_per_kind: usize, time_per_kind: Duration) -> StateVolumeSize {
    let deadline = Instant::now() + 5 * time_per_kind;
    let mut incomplete = BTreeMap::new();
    let mut measure = |kind| {
        let mut scan = Scan {
            remaining: entries_per_kind,
            deadline: deadline.min(Instant::now() + time_per_kind),
            bytes: None,
            partial: false,
        };
        let name = match kind {
            Kind::Database => {
                scan.sqlite(root, "state.sqlite");
                "database"
            }
            Kind::Samples => {
                scan.sqlite(root, "samples.sqlite");
                "samples"
            }
            Kind::Attempts => {
                scan.probe(&root.join("attempts"), EntryKind::Directory);
                "attempts"
            }
            Kind::Archives => {
                scan.probe(&root.join("archives"), EntryKind::Directory);
                "archives"
            }
            Kind::Backups => {
                let read = scan.directory(root, 0);
                scan.partial |= read.is_err();
                "backups"
            }
        };
        if scan.partial {
            let status = if scan.bytes.is_some() {
                "partial"
            } else {
                "unknown"
            };
            incomplete.insert(name.into(), status.into());
        }
        scan.bytes.unwrap_or_default()
    };
    // Probe the known SQLite paths first; each kind gets its own allowance.
    let database_bytes = measure(Kind::Database);
    let samples_bytes = measure(Kind::Samples);
    StateVolumeSize {
        database_bytes,
        samples_bytes,
        attempts_bytes: measure(Kind::Attempts),
        archives_bytes: measure(Kind::Archives),
        backups_bytes: measure(Kind::Backups),
        partial: !incomplete.is_empty(),
        incomplete,
    }
}

#[cfg(test)]
#[path = "tests/state_volume_tests.rs"]
mod tests;

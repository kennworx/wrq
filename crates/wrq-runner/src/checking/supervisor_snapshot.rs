//! Preserve tlx's immutable committed directory before a layout restart unlinks it.
use crate::snapshot_db;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

pub(crate) const POINTER: &str = "snapshot.sqlite";
/// The settlement deadline matches the state-copy limit in openspec/specs/tla-execution/spec.md.
pub(crate) const CHECKPOINT_COPY_DEADLINE: Duration = Duration::from_secs(600);

#[cfg(test)]
pub(crate) static COPY_DELAY_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
pub(crate) static COPY_TIMEOUT_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(CHECKPOINT_COPY_DEADLINE.as_secs() * 1000);

#[cfg(test)]
struct PublishHook {
    events: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileStamp {
    fn optional(path: &Path) -> io::Result<Option<Self>> {
        match Self::read(path) {
            Ok(stamp) => Ok(Some(stamp)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

/// The pointer is committed only after the copied inventory is verified and synced.
#[derive(Debug)]
pub(crate) struct Snapshot {
    generation: u64,
    elapsed_ms: u64,
}

/// Write a committed checkpoint pointer for container integration fixtures.
#[cfg(feature = "test-fixture")]
pub fn publish_test_snapshot(path: &Path, generation: u64) -> io::Result<()> {
    Snapshot::publish(path, Some(Snapshot::new(generation, Duration::ZERO)))
}

impl Snapshot {
    pub(crate) fn new(generation: u64, elapsed: Duration) -> Self {
        Self {
            generation,
            elapsed_ms: millis(elapsed),
        }
    }

    // A TLX attempt starts with a durable empty pointer, distinct from an absent
    // file (which permits scratch discovery). Never interpret a missing row as empty.
    pub(crate) fn publish(path: &Path, snapshot: Option<Self>) -> io::Result<()> {
        snapshot_db::publish(path, |db| {
            db.execute_batch(
                "CREATE TABLE checkpoint_pointer (
                    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                    generation INTEGER CHECK (generation <> 0),
                    elapsed_ms INTEGER,
                    CHECK ((generation IS NULL) = (elapsed_ms IS NULL))
                ) STRICT;",
            )?;
            let (generation, elapsed_ms) = snapshot
                .map(|s| (s.generation.cast_signed(), s.elapsed_ms.cast_signed()))
                .unzip();
            db.execute(
                "INSERT INTO checkpoint_pointer (singleton, generation, elapsed_ms) VALUES (1, ?1, ?2)",
                [generation, elapsed_ms],
            )?;
            Ok(())
        })
    }

    pub(crate) fn load(path: &Path) -> io::Result<Option<Self>> {
        let row = snapshot_db::load(path, |db| {
            db.query_one(
                "SELECT singleton, generation, elapsed_ms FROM checkpoint_pointer",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                },
            )
        })?;
        match row {
            (1, None, None) => Ok(None),
            (1, Some(generation), Some(elapsed_ms)) if generation != 0 => Ok(Some(Self {
                generation: generation.cast_unsigned(),
                elapsed_ms: elapsed_ms.cast_unsigned(),
            })),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid checkpoint pointer",
            )),
        }
    }

    pub(crate) fn directory(&self) -> PathBuf {
        format!("snapshot-{}", self.generation).into()
    }

    pub(crate) fn read(state: &Path) -> io::Result<Option<Self>> {
        match Self::load(&state.join(POINTER)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            result => result,
        }
    }

    pub(crate) fn reason(&self, elapsed: Duration) -> String {
        // Keep the legacy limit on elapsed milliseconds before subtracting the persisted stamp.
        let age = elapsed
            .min(crate::model::MAX_ATTEMPT_DURATION)
            .saturating_sub(Duration::from_millis(self.elapsed_ms));
        format!(
            "checkpoint {} ({}ms old)",
            self.directory().display(),
            age.as_millis()
        )
    }
}

#[derive(Default)]
pub(crate) struct Snapshots {
    manifest: Option<FileStamp>,
    generation: u64,
    recovering: bool,
    recovery_manifest: Option<fs::File>,
    #[cfg(test)]
    publish_hook: Option<PublishHook>,
}

impl Snapshots {
    pub(crate) fn start(state: &Path, recovering: bool) -> io::Result<Self> {
        Snapshot::publish(&state.join(POINTER), None)?;
        // The copied input is not a newly completed checkpoint. Refused recovery
        // must not publish it as this attempt's checkpoint; its host copy stays kept.
        let manifest = if recovering {
            FileStamp::optional(&state.join("recover/checkpoint/MANIFEST"))?
        } else {
            None
        };
        // Hold its inode even if a layout restart unlinks the copied input.
        let recovery_manifest = manifest
            .as_ref()
            .map(|_| fs::File::open(state.join("recover/checkpoint/MANIFEST")))
            .transpose()?;
        Ok(Self {
            manifest,
            recovering,
            recovery_manifest,
            ..Self::default()
        })
    }

    /// The final tlx directory is immutable and published after all its files are closed.
    /// Missing files or changed inventories mean a concurrent replacement, never a pause.
    #[cfg(test)]
    pub(crate) fn observe(&mut self, state: &Path, elapsed: Duration) -> io::Result<bool> {
        self.observe_with(state, elapsed, &AtomicBool::new(false), &|_| {})
    }

    fn observe_with(
        &mut self,
        state: &Path,
        elapsed: Duration,
        cancelled: &AtomicBool,
        confirmed: &impl Fn(u64),
    ) -> io::Result<bool> {
        let source = state.join(if self.recovering {
            "recover/checkpoint"
        } else {
            "scratch/checkpoint"
        });
        let Some(manifest) = FileStamp::optional(&source.join("MANIFEST"))? else {
            return Ok(false);
        };
        if self.manifest.as_ref() == Some(&manifest) {
            return Ok(false);
        }
        let staging = state.join("snapshot.new");
        if staging.exists() {
            fs::remove_dir_all(&staging)?;
        }
        fs::create_dir_all(staging.join("checkpoint"))?;
        let copied = copy_verified_with_cancel(&source, &staging.join("checkpoint"), cancelled);
        match copied {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                ) =>
            {
                fs::remove_dir_all(staging)?;
                return Ok(false);
            }
            other => other?,
        }
        self.generation += 1;
        let snapshot = Snapshot::new(self.generation, elapsed);
        fs::File::open(&staging)?.sync_all()?;
        fs::rename(staging, state.join(snapshot.directory()))?;
        fs::File::open(state)?.sync_all()?;
        #[cfg(test)]
        if let Some(hook) = &self.publish_hook {
            hook.events.send(()).unwrap();
            hook.release.recv().unwrap();
        }
        Snapshot::publish(&state.join(POINTER), Some(snapshot))?;
        confirmed(self.generation);
        #[cfg(test)]
        if let Some(hook) = self.publish_hook.take() {
            hook.events.send(()).unwrap();
        }
        self.manifest = Some(manifest);
        drop(self.recovery_manifest.take());
        // Keep the previous generation until the next is confirmed. A worker may
        // outlive settlement, which can still name the previous generation.
        if self.generation > 2 {
            fs::remove_dir_all(state.join(format!("snapshot-{}", self.generation - 2)))?;
        }
        Ok(true)
    }
}

/// Copy one checkpoint at a time without blocking the engine's control loop.
pub(crate) struct AsyncSnapshots {
    snapshots: Option<Snapshots>,
    copying: Option<std::thread::JoinHandle<(Snapshots, io::Result<bool>)>>,
    published_generation: Arc<AtomicU64>,
    confirmed_elapsed: Arc<AtomicU64>,
    cancelled: Arc<AtomicBool>,
}

impl AsyncSnapshots {
    pub(crate) fn start(state: &Path, recovering: bool) -> io::Result<Self> {
        Ok(Self {
            snapshots: Some(Snapshots::start(state, recovering)?),
            copying: None,
            published_generation: Arc::new(AtomicU64::new(0)),
            confirmed_elapsed: Arc::new(AtomicU64::new(0)),
            cancelled: Arc::new(AtomicBool::new(false)),
        })
    }

    fn collect(&mut self) -> io::Result<bool> {
        let mut completed = false;
        if self
            .copying
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
        {
            let (snapshots, result) = self
                .copying
                .take()
                .unwrap()
                .join()
                .map_err(|_| io::Error::other("checkpoint copy thread panicked"))?;
            self.snapshots = Some(snapshots);
            completed = result?;
        }
        Ok(completed)
    }

    pub(crate) fn observe(&mut self, state: &Path, elapsed: Duration) -> io::Result<bool> {
        let completed = self.collect()?;
        if let Some(snapshots) = self.snapshots.as_ref() {
            let path = state.join(if snapshots.recovering {
                "recover/checkpoint/MANIFEST"
            } else {
                "scratch/checkpoint/MANIFEST"
            });
            let manifest = FileStamp::optional(&path)?;
            if manifest.is_some() && manifest != snapshots.manifest {
                let mut snapshots = self.snapshots.take().unwrap();
                let state = state.to_owned();
                let confirmed = Arc::clone(&self.published_generation);
                let confirmed_elapsed = Arc::clone(&self.confirmed_elapsed);
                let cancelled = Arc::clone(&self.cancelled);
                self.copying = Some(crate::spawn_named("engine-snapshot", move || {
                    let result =
                        snapshots.observe_with(&state, elapsed, &cancelled, &|generation| {
                            confirmed_elapsed.store(millis(elapsed), Ordering::Relaxed);
                            confirmed.store(generation, Ordering::Release);
                        });
                    (snapshots, result)
                }));
            }
        }
        Ok(completed)
    }

    /// Wait only until the settlement deadline, then leave any blocked publisher detached.
    pub(crate) fn finish(
        &mut self,
        state: &Path,
        elapsed: Duration,
    ) -> io::Result<Option<Snapshot>> {
        #[cfg(test)]
        let limit = Duration::from_millis(COPY_TIMEOUT_MS.load(Ordering::Relaxed));
        #[cfg(not(test))]
        let limit = CHECKPOINT_COPY_DEADLINE;
        let started = Instant::now();
        self.finish_until(state, elapsed, &mut || started.elapsed() >= limit)
    }

    fn finish_until(
        &mut self,
        state: &Path,
        elapsed: Duration,
        expired: &mut impl FnMut() -> bool,
    ) -> io::Result<Option<Snapshot>> {
        for phase in 0..2 {
            if phase == 1 && !expired() {
                self.observe(state, elapsed)?;
            }
            while self.copying.is_some() {
                if expired() {
                    let confirmed = self.confirmed();
                    self.cancelled.store(true, Ordering::Release);
                    self.copying.take();
                    return Ok(confirmed);
                }
                self.collect()?;
                if self.copying.is_some() {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
        Ok(self.confirmed())
    }

    pub(crate) fn confirmed(&self) -> Option<Snapshot> {
        let generation = self.published_generation.load(Ordering::Acquire);
        (generation != 0).then(|| {
            Snapshot::new(
                generation,
                Duration::from_millis(self.confirmed_elapsed.load(Ordering::Relaxed)),
            )
        })
    }
}

fn millis(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// tlx's committed checkpoint contains a flat set of regular files, including MANIFEST.
fn inventory(directory: &Path) -> io::Result<BTreeMap<PathBuf, FileStamp>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "checkpoint contains a non-regular file",
            ));
        }
        files.insert(entry.file_name().into(), FileStamp::read(&entry.path())?);
    }
    Ok(files)
}

/// Copy and sync the files, then reject a concurrently replaced checkpoint.
#[cfg(test)]
fn copy_verified(source: &Path, target: &Path) -> io::Result<()> {
    copy_verified_with_cancel(source, target, &AtomicBool::new(false))
}

#[expect(
    clippy::indexing_slicing,
    reason = "Read returns at most the buffer length"
)]
fn copy_verified_with_cancel(
    source: &Path,
    target: &Path,
    cancelled: &AtomicBool,
) -> io::Result<()> {
    let directory = FileStamp::read(source)?;
    let files = inventory(source)?;
    #[cfg(test)]
    std::thread::sleep(Duration::from_millis(
        COPY_DELAY_MS.load(std::sync::atomic::Ordering::Relaxed),
    ));
    if !files.contains_key(Path::new("MANIFEST")) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "checkpoint has no manifest",
        ));
    }
    for name in files.keys() {
        let mut input = fs::File::open(source.join(name))?;
        let mut output = fs::File::create(target.join(name))?;
        let mut buffer = [0; 16 * 1024];
        loop {
            if cancelled.load(Ordering::Acquire) {
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "checkpoint copy cancelled",
                ));
            }
            let count = input.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            output.write_all(&buffer[..count])?;
        }
        output.sync_all()?;
    }
    verify_copy(source, target, &files, &directory)?;
    fs::File::open(target)?.sync_all()
}

fn verify_copy(
    source: &Path,
    target: &Path,
    files: &BTreeMap<PathBuf, FileStamp>,
    directory: &FileStamp,
) -> io::Result<()> {
    let copied = inventory(target)?;
    if files.len() != copied.len()
        || files
            .iter()
            .any(|(name, stamp)| copied.get(name).is_none_or(|copy| copy.size != stamp.size))
        || *files != inventory(source)?
        || *directory != FileStamp::read(source)?
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "checkpoint changed while copying",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/supervisor_snapshot_tests.rs"]
mod tests;

//! Publish a log-confirmed TLC checkpoint independently of engine scratch.
use crate::supervisor_snapshot::Snapshot;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

pub(crate) const POINTER: &str = "tlc-snapshot.sqlite";
const STAGED_POINTER: &str = "tlc-snapshot.sqlite.new.";

/// A completion line's ending offset and the scratch directory it confirms.
#[derive(Clone)]
pub(crate) struct Completion {
    pub(crate) directory: PathBuf,
    pub(crate) log_offset: u64,
}

#[derive(PartialEq, Eq)]
struct Stamp {
    directory: bool,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    inode: u64,
}

type Inventory = BTreeMap<PathBuf, Stamp>;

fn inventory(root: &Path, relative: &Path, result: &mut Inventory) -> io::Result<()> {
    for entry in fs::read_dir(root.join(relative))? {
        let entry = entry?;
        let path = relative.join(entry.file_name());
        let meta = fs::symlink_metadata(entry.path())?;
        if !meta.is_dir() && !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "non-regular checkpoint entry",
            ));
        }
        result.insert(
            path.clone(),
            Stamp {
                directory: meta.is_dir(),
                size: meta.len(),
                modified: (meta.mtime(), meta.mtime_nsec()),
                changed: (meta.ctime(), meta.ctime_nsec()),
                inode: meta.ino(),
            },
        );
        if meta.is_dir() {
            inventory(root, &path, result)?;
        }
    }
    Ok(())
}

fn files(root: &Path) -> io::Result<Inventory> {
    let mut result = Inventory::new();
    inventory(root, Path::new(""), &mut result)?;
    Ok(result)
}

/// Check both the completion at the token and every later checkpoint start.
fn still_complete(state: &Path, token: &Completion) -> io::Result<bool> {
    let mut log = fs::File::open(state.join("engine.log"))?;
    let length = log.metadata()?.len();
    if token.log_offset > length || token.log_offset == 0 {
        return Ok(false);
    }
    let start = token.log_offset.saturating_sub(256);
    log.seek(SeekFrom::Start(start))?;
    let mut prefix = vec![0; usize::try_from(token.log_offset - start).map_err(io::Error::other)?];
    log.read_exact(&mut prefix)?;
    if !prefix.ends_with(b"\n") {
        return Ok(false);
    }
    let line = prefix
        .strip_suffix(b"\n")
        .unwrap_or_default()
        .split(|b| *b == b'\n')
        .next_back()
        .unwrap_or_default();
    if !line.starts_with(b"Checkpointing completed") {
        return Ok(false);
    }
    let mut suffix = String::new();
    log.take(length - token.log_offset)
        .read_to_string(&mut suffix)?;
    Ok(!suffix
        .lines()
        .any(|line| line.starts_with("Checkpointing of run")))
}

#[derive(Default)]
struct Fence {
    allowed: AtomicU64,
    commit: Mutex<()>,
}

impl Fence {
    fn issue(&self) -> u64 {
        self.allowed.fetch_add(1, Ordering::SeqCst) + 1
    }
    fn available(&self) -> bool {
        self.commit.try_lock().is_ok()
    }
    fn revoke(&self) -> bool {
        if let Ok(_guard) = self.commit.try_lock() {
            self.issue();
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
fn publish(state: &Path, token: &Completion, elapsed: Duration) -> io::Result<bool> {
    publish_with(state, token, elapsed, &|| Ok(()))
}

#[cfg(test)]
fn publish_with(
    state: &Path,
    token: &Completion,
    elapsed: Duration,
    copied: &impl Fn() -> io::Result<()>,
) -> io::Result<bool> {
    let fence = Fence::default();
    let generation = next_generation(state)?;
    fence.allowed.store(generation, Ordering::SeqCst);
    publish_fenced(state, token, elapsed, &fence, generation, copied)
}

struct Staging {
    directory: PathBuf,
    pointer: PathBuf,
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _removed_directory = fs::remove_dir_all(&self.directory);
        let _removed_pointer = fs::remove_file(&self.pointer);
    }
}

fn publish_fenced(
    state: &Path,
    token: &Completion,
    elapsed: Duration,
    fence: &Fence,
    generation: u64,
    copied: &impl Fn() -> io::Result<()>,
) -> io::Result<bool> {
    if !matches!(
        token.directory.components().collect::<Vec<_>>().as_slice(),
        [Component::Normal(_)]
    ) || !still_complete(state, token)?
    {
        return Ok(false);
    }
    let source = state.join("scratch").join(&token.directory);
    let before = files(&source)?;
    if before
        .get(Path::new("queue.chkpt"))
        .is_none_or(|stamp| stamp.directory)
    {
        return Ok(false);
    }
    let paths = Staging {
        directory: state.join(format!("tlc-snapshot.new.{generation}")),
        pointer: state.join(format!("{STAGED_POINTER}{generation}")),
    };
    let staging = &paths.directory;
    copy_files(&source, staging, &before)?;
    copied()?;
    if fence.allowed.load(Ordering::SeqCst) != generation || before != files(&source)? {
        return Ok(false);
    }
    sync_directories(staging)?;
    let pointer_path = &paths.pointer;
    // Prepare the complete database before entering the fence so a blocked write
    // can still be revoked. Only a current generation can rename it into place.
    Snapshot::publish(pointer_path, Some(Snapshot::new(generation, elapsed)))?;
    let _guard = fence
        .commit
        .lock()
        .map_err(|_error| io::Error::other("publication lock poisoned"))?;
    if fence.allowed.load(Ordering::SeqCst) != generation || !still_complete(state, token)? {
        return Ok(false);
    }
    let previous = read_snapshot(state)?.map(|snapshot| snapshot.directory());
    fs::rename(staging, state.join(format!("snapshot-{generation}")))?;
    fs::File::open(state)?.sync_all()?;
    fs::rename(pointer_path, state.join(POINTER))?;
    fs::File::open(state)?.sync_all()?;
    prune_generations(state, generation, previous.as_deref())?;
    Ok(true)
}

const RETAINED_GENERATIONS: usize = 2;

// Called while holding the publication fence, after the new pointer is durable.
fn prune_generations(state: &Path, current: u64, previous: Option<&Path>) -> io::Result<()> {
    let current = PathBuf::from(format!("snapshot-{current}"));
    let retained: Vec<_> = std::iter::once(current.as_path())
        .chain(
            previous
                .into_iter()
                .take(RETAINED_GENERATIONS.saturating_sub(1)),
        )
        .collect();
    for entry in fs::read_dir(state)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(text) = name.to_str() else { continue };
        if text
            .strip_prefix("snapshot-")
            .and_then(|s| s.parse::<u64>().ok())
            .is_some()
            && !retained.contains(&Path::new(&name))
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    fs::File::open(state)?.sync_all()
}

fn copy_files(source: &Path, staging: &Path, files: &Inventory) -> io::Result<()> {
    fs::create_dir(staging)?;
    for (path, stamp) in files {
        let target = staging.join(path);
        if stamp.directory {
            fs::create_dir_all(target)?;
        } else {
            fs::create_dir_all(target.parent().expect("checkpoint parent"))?;
            fs::copy(source.join(path), &target)?;
            fs::File::open(target)?.sync_all()?;
        }
    }
    Ok(())
}

fn sync_directories(path: &Path) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_directories(&entry.path())?;
        }
    }
    fs::File::open(path)?.sync_all()
}

/// TLC publication runs off the supervisor loop, with at most one eligible copy.
pub(crate) struct TlcSnapshots {
    fence: Arc<Fence>,
    copying: Option<(Instant, std::thread::JoinHandle<io::Result<bool>>)>,
    last: Duration,
    token: Option<Completion>,
    reported: bool,
    interval: Duration,
}

pub(crate) const INTERVAL: Duration = Duration::from_secs(60);

impl TlcSnapshots {
    #[cfg(test)]
    pub(crate) fn start(state: &Path) -> io::Result<Self> {
        Self::start_with_interval(state, INTERVAL)
    }

    pub(crate) fn start_with_interval(state: &Path, interval: Duration) -> io::Result<Self> {
        cleanup_staging(state, u64::MAX)?;
        let fence = Arc::new(Fence::default());
        fence
            .allowed
            .store(next_generation(state)?.saturating_sub(1), Ordering::SeqCst);
        Ok(Self {
            fence,
            copying: None,
            last: Duration::ZERO,
            token: None,
            reported: false,
            interval,
        })
    }

    pub(crate) fn completed(&mut self, state: &Path, offset: u64) -> io::Result<()> {
        let mut directories = Vec::new();
        for entry in fs::read_dir(state.join("scratch"))? {
            let entry = entry?;
            if entry.path().join("queue.chkpt").is_file() {
                directories.push(entry.file_name());
            }
        }
        if let Some(directory) = directories.into_iter().max() {
            self.token = Some(Completion {
                directory: directory.into(),
                log_offset: offset,
            });
        }
        Ok(())
    }

    pub(crate) fn poll(&mut self, state: &Path, elapsed: Duration, stop: bool) {
        if self
            .copying
            .as_ref()
            .is_some_and(|(_, task)| task.is_finished())
        {
            if let Some((_, task)) = self.copying.take() {
                match task.join() {
                    Ok(Ok(true)) => {},
                    Ok(Ok(false)) => eprintln!("wrq: TLC checkpoint publication discarded: checkpoint changed or incomplete"),
                    Ok(Err(error)) => eprintln!("wrq: TLC checkpoint publication failed: {error}"),
                    Err(_) => eprintln!("wrq: TLC checkpoint publication thread panicked"),
                }
            }
            self.reported = false;
        }
        if self.copying.as_ref().is_some_and(|(started, _)| {
            started.elapsed() >= crate::supervisor_snapshot::CHECKPOINT_COPY_DEADLINE
        }) {
            if self.fence.revoke() {
                eprintln!("wrq: TLC checkpoint publication timed out during copy");
                self.copying.take();
            } else if !self.reported {
                eprintln!("wrq: TLC checkpoint publication in progress past deadline");
                self.reported = true;
            }
        }
        if self.copying.is_some()
            || !self.fence.available()
            || (!stop && elapsed.saturating_sub(self.last) < self.interval)
        {
            return;
        }
        let Some(token) = self.token.clone() else {
            return;
        };
        self.last = elapsed;
        self.reported = false;
        let generation = self.fence.issue();
        let state = state.to_owned();
        let fence = Arc::clone(&self.fence);
        self.copying = Some((
            Instant::now(),
            crate::spawn_named("tlc-snapshot", move || {
                publish_fenced(&state, &token, elapsed, &fence, generation, &|| Ok(()))
            }),
        ));
    }

    pub(crate) fn finish(
        &mut self,
        state: &Path,
        elapsed: Duration,
    ) -> io::Result<Option<Snapshot>> {
        let had_copy = self.copying.is_some();
        self.poll(state, elapsed, true);
        let started = Instant::now();
        for phase in 0..2 {
            while self
                .copying
                .as_ref()
                .is_some_and(|(_, task)| !task.is_finished())
                && started.elapsed() < crate::supervisor_snapshot::CHECKPOINT_COPY_DEADLINE
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            self.last = elapsed;
            self.poll(state, elapsed, false);
            if phase == 0
                && had_copy
                && self.copying.is_none()
                && started.elapsed() < crate::supervisor_snapshot::CHECKPOINT_COPY_DEADLINE
            {
                self.poll(state, elapsed, true);
            } else {
                break;
            }
        }
        read_snapshot(state)
    }
}

pub(crate) fn read_snapshot(state: &Path) -> io::Result<Option<Snapshot>> {
    match load_snapshot(state) {
        Ok(snapshot) => Ok(Some(snapshot)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn load_snapshot(state: &Path) -> io::Result<Snapshot> {
    Snapshot::load(&state.join(POINTER))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty TLC checkpoint pointer"))
}

fn cleanup_staging(state: &Path, generation: u64) -> io::Result<()> {
    for entry in fs::read_dir(state)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(n) = name
            .strip_prefix("tlc-snapshot.new.")
            .and_then(|s| s.parse::<u64>().ok())
        {
            if n < generation {
                let _removed = fs::remove_dir_all(entry.path());
            }
        } else if let Some(n) = name
            .strip_prefix(STAGED_POINTER)
            .and_then(|s| s.parse::<u64>().ok())
        {
            if n < generation {
                let _removed = fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

fn next_generation(state: &Path) -> io::Result<u64> {
    let mut max = 0_u64;
    for entry in fs::read_dir(state)? {
        let name = entry?.file_name();
        if let Some(n) = name
            .to_str()
            .and_then(|s| {
                s.strip_prefix("snapshot-")
                    .or_else(|| s.strip_prefix("tlc-snapshot.new."))
                    .or_else(|| s.strip_prefix(STAGED_POINTER))
            })
            .and_then(|s| s.parse::<u64>().ok())
        {
            max = max.max(n);
        }
    }
    max.checked_add(1)
        .ok_or_else(|| io::Error::other("snapshot generation exhausted"))
}

#[cfg(test)]
#[path = "tests/supervisor_tlc_snapshot_tests.rs"]
mod tests;

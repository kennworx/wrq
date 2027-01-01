//! Durable samples of a checker's progress.
#![allow(
    missing_docs,
    reason = "sample fields and units are documented in the TLA execution guide"
)]
use crate::{snapshot_db, Counts};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

#[path = "series_rows.rs"]
pub(crate) mod rows;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resources {
    pub memory_current: Option<u64>,
    pub memory_peak: Option<u64>,
    pub engine_rss: Option<u64>,
    pub engine_accounted: Option<u64>,
    pub disk_bytes: u64,
    pub disk_incomplete: bool,
}

/// Progress printed less often than tlx's makes a level time coarse.
fn coarse(resolution: Duration) -> bool {
    resolution > crate::supervisor::progress_resolution(wrq_core::Engine::Tlx)
}

pub(crate) fn accounted(line: &str) -> Option<u64> {
    let mut words = line
        .trim()
        .strip_prefix("accounted at search end")?
        .split_whitespace();
    let number = words.next()?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    let factor = match words.next()? {
        "KiB" => 1024,
        "MiB" => 1024 * 1024,
        _ => return None,
    };
    Some(crate::lifecycle::scaled(number, factor))
}

pub(crate) fn memory(sample: &mut Resources, cgroup: &Path, pid: u32) {
    let number = |name: &str| {
        fs::read_to_string(cgroup.join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    sample.memory_current = number("memory.current");
    sample.memory_peak = number("memory.peak");
    sample.engine_rss = fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix("VmRSS:")?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
                    .map(|n| n.saturating_mul(1024))
            })
        });
}

/// The longest a sample's walk of the engine's data may take: it runs on the supervisor's loop.
const WALK_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

pub(crate) fn resources(cgroup: &Path, state: &Path, scratch: &Path, pid: u32) -> Resources {
    resources_within(cgroup, state, scratch, pid, WALK_LIMIT)
}

/// A sample whose disk figure is the summed length of the files under `scratch`, `recover` and
/// `emit`, walked for at most `limit`; a walk cut short is `disk_incomplete` and its figure a lower
/// bound, which is still enough to find a cap passed.
pub(crate) fn resources_within(
    cgroup: &Path,
    state: &Path,
    scratch: &Path,
    pid: u32,
    limit: std::time::Duration,
) -> Resources {
    let mut sample = Resources::default();
    memory(&mut sample, cgroup, pid);
    let started = std::time::Instant::now();
    (sample.disk_bytes, sample.disk_incomplete) =
        walk_disk(state, scratch, &mut || started.elapsed() >= limit);
    sample
}

/// The summed length of the files under `scratch`, `recover` and `emit`, and whether the walk was
/// cut short. `out_of_time` is asked before each path is read and before each directory entry is
/// queued, so a directory of millions of entries is cut mid-listing, not read whole.
pub(crate) fn walk_disk(
    state: &Path,
    scratch: &Path,
    out_of_time: &mut impl FnMut() -> bool,
) -> (u64, bool) {
    let mut pending = vec![
        scratch.to_path_buf(),
        state.join("recover"),
        state.join("emit"),
    ];
    let mut bytes = 0_u64;
    let mut incomplete = false;
    while let Some(path) = pending.pop() {
        if out_of_time() {
            incomplete = true;
            break;
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => bytes = bytes.saturating_add(meta.len()),
            Ok(meta) if meta.is_dir() => match fs::read_dir(path) {
                Ok(entries) => {
                    for entry in entries {
                        if out_of_time() {
                            incomplete = true;
                            break;
                        }
                        match entry {
                            Ok(entry)
                                if !entry.file_name().to_string_lossy().starts_with(".wrq-") =>
                            {
                                pending.push(entry.path());
                            }
                            Ok(_) => {}
                            Err(_) => incomplete = true,
                        }
                    }
                }
                Err(_) => incomplete = true,
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) | Err(_) => incomplete = true,
        }
    }
    (bytes, incomplete)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub kind: String,
    pub from_depth: u64,
    pub to_depth: u64,
    pub size: u64,
    pub counts: Counts,
    pub level_baseline: Counts,
    pub counts_known: bool,
    pub running_ms: u64,
    pub resolution_ms: u64,
    /// The engine printed progress less often than tlx's ten seconds, so a level time is coarser.
    #[serde(default)]
    pub coarse: bool,
    pub merged: bool,
    pub resumes: u64,
    pub wall_ms: u64,
    pub resources: Resources,
}

/// A sequenced supervisor report carried by versioned runner observations.
/// Sequence numbers are immutable and scoped to the attempt id, including heartbeats.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Fact {
    Level { sequence: u64, record: Record },
}

pub(crate) struct Series {
    resources: Resources,
    last_level: Counts,
    latest: Counts,
    counts_known: bool,
    /// Last sequence durably published by this attempt; prior attempts do not count.
    sequence: u64,
    path: PathBuf,
}

impl Series {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut series = Self {
            resources: Resources::default(),
            last_level: Counts::default(),
            latest: Counts::default(),
            counts_known: false,
            sequence: 0,
            path: path.to_owned(),
        };
        visit_facts(path, |sequence, record| {
            series.sequence = sequence;
            series.last_level = record.level_baseline;
            series.latest = record.counts;
            series.counts_known = record.counts_known;
        })?;
        Ok(series)
    }

    pub fn set_resources(&mut self, resources: Resources) {
        self.resources = resources;
    }

    pub fn level(
        &mut self,
        counts: Counts,
        running: Duration,
        resolution: Duration,
    ) -> std::io::Result<()> {
        self.latest = counts;
        self.counts_known = true;
        if counts.depth <= self.last_level.depth {
            return Ok(());
        }
        let record = Record {
            kind: "level".into(),
            from_depth: self.last_level.depth.saturating_add(1),
            to_depth: counts.depth,
            size: counts.distinct.saturating_sub(self.last_level.distinct),
            counts,
            level_baseline: counts,
            counts_known: true,
            running_ms: crate::runner::millis(running),
            resolution_ms: crate::runner::millis(resolution),
            coarse: coarse(resolution),
            merged: false,
            resumes: 0,
            wall_ms: crate::clock::now_unix().as_millis(),
            resources: self.resources.clone(),
        };
        self.append(&record)?;
        self.last_level = counts;
        Ok(())
    }

    pub fn heartbeat(&mut self, running: Duration, resolution: Duration) -> std::io::Result<()> {
        self.marker("heartbeat", running, resolution)
    }

    pub fn resume(&mut self, running: Duration, resolution: Duration) -> std::io::Result<()> {
        self.marker("resume", running, resolution)
    }

    pub fn engine_memory(
        &mut self,
        running: Duration,
        resolution: Duration,
    ) -> std::io::Result<()> {
        self.marker("engine_memory", running, resolution)
    }

    fn marker(
        &mut self,
        kind: &str,
        running: Duration,
        resolution: Duration,
    ) -> std::io::Result<()> {
        let counts = self.latest;
        let record = Record {
            kind: kind.into(),
            from_depth: counts.depth,
            to_depth: counts.depth,
            size: 0,
            counts,
            level_baseline: self.last_level,
            counts_known: self.counts_known,
            running_ms: crate::runner::millis(running),
            resolution_ms: crate::runner::millis(resolution),
            coarse: coarse(resolution),
            merged: false,
            resumes: u64::from(kind == "resume"),
            wall_ms: crate::clock::now_unix().as_millis(),
            resources: self.resources.clone(),
        };
        self.append(&record)
    }

    // Docker copies the file without SQLite locks. Never modify a published inode: a copy
    // started before this sample must be a complete, readable prefix after we commit it.
    fn append(&mut self, record: &Record) -> io::Result<()> {
        let sequence = self.sequence + 1;
        if self.sequence == 0 {
            snapshot_db::publish_noclobber(&self.path, |db| {
                rows::create(db)?;
                rows::insert(db, sequence, record)
            })?;
        } else {
            snapshot_db::update(&self.path, |db| rows::append(db, sequence, record))?;
        }
        self.sequence = sequence;
        Ok(())
    }

    /// Start from the series of earlier attempts, unless this attempt's own spool has records:
    /// after a supervisor restart those are newer, and seeding again would repeat levels.
    pub fn seed(&mut self, rows: &[Record]) {
        if self.sequence != 0 {
            return;
        }
        if let Some(last) = rows.last() {
            self.last_level = last.level_baseline;
            self.latest = last.counts;
            self.counts_known = last.counts_known;
        }
    }
}

fn visit_facts(path: &Path, accept: impl FnMut(u64, Record)) -> io::Result<()> {
    let db = match snapshot_db::open(path) {
        Ok(db) => db,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    // A live series is first published with its first sample. Only a prior-level seed
    // inside an execution request may legitimately have a table without rows.
    if rows::visit(&db, accept).map_err(io::Error::other)? == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "empty series snapshot",
        ));
    }
    Ok(())
}

pub(crate) fn read_facts(path: &Path) -> io::Result<Vec<Fact>> {
    let mut facts = Vec::new();
    visit_facts(path, |sequence, record| {
        facts.push(Fact::Level { sequence, record })
    })?;
    Ok(facts)
}

#[cfg(feature = "test-fixture")]
impl Fact {
    /// Stage committed supervisor records in a simulated container.
    pub fn write_series_fixture(path: &Path, facts: &[Self]) -> io::Result<()> {
        snapshot_db::publish(path, |db| {
            rows::create(db)?;
            for Self::Level { sequence, record } in facts {
                rows::insert(db, *sequence, record)?;
            }
            Ok(())
        })
    }
}

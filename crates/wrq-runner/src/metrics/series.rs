//! Durable samples of a checker's progress.
#![allow(
    missing_docs,
    reason = "sample fields and units are documented in the TLA execution guide"
)]
use crate::Counts;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    time::Duration,
};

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
    /// The spool already holds this attempt's records, so they are the baseline.
    spooled: bool,
    path: PathBuf,
}

impl Series {
    pub fn open(path: &Path, _cap: usize) -> std::io::Result<Self> {
        drop_torn_tail(&path.with_extension("facts.jsonl"))?;
        let facts = read_facts(&path.with_extension("facts.jsonl"))?;
        let (last_level, latest, counts_known) = facts.last().map_or(
            (Counts::default(), Counts::default(), false),
            |fact| match fact {
                Fact::Level { record, .. } => {
                    (record.level_baseline, record.counts, record.counts_known)
                }
            },
        );
        Ok(Self {
            resources: Resources::default(),
            last_level,
            latest,
            counts_known,
            spooled: !facts.is_empty(),
            path: path.with_extension("facts.jsonl"),
        })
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
        self.last_level = counts;
        self.append(record)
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
        self.append(record)
    }

    fn append(&mut self, record: Record) -> std::io::Result<()> {
        let sequence = read_facts(&self.path)?
            .last()
            .map_or(0, |fact| match fact {
                Fact::Level { sequence, .. } => *sequence,
            })
            .saturating_add(1);
        let mut bytes = serde_json::to_vec(&Fact::Level {
            sequence,
            record: record.clone(),
        })
        .map_err(std::io::Error::other)?;
        bytes.push(b'\n');
        let append = || -> std::io::Result<()> {
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            if let Some(parent) = self.path.parent() {
                fs::File::open(parent)?.sync_all()?;
            }
            Ok(())
        };
        append()
    }

    /// Start from the series of earlier attempts, unless this attempt's own spool has records:
    /// after a supervisor restart those are newer, and seeding again would repeat levels.
    pub fn seed(&mut self, rows: &[Record]) {
        if self.spooled {
            return;
        }
        if let Some(last) = rows.last() {
            self.last_level = last.level_baseline;
            self.latest = last.counts;
            self.counts_known = last.counts_known;
        }
    }
}

/// Cut an incomplete last line, left by a kill mid-write, so the next record starts a line of
/// its own instead of being glued onto the partial text.
fn drop_torn_tail(path: &Path) -> std::io::Result<()> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if bytes.last().is_none_or(|last| *last == b'\n') {
        return Ok(());
    }
    let keep = bytes
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |at| at + 1);
    let file = fs::OpenOptions::new().write(true).open(path)?;
    file.set_len(keep as u64)?;
    file.sync_all()
}

pub(crate) fn read_facts(path: &Path) -> std::io::Result<Vec<Fact>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut reader = std::io::BufReader::new(file);
    let mut facts = Vec::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        if line.last() != Some(&b'\n') {
            break;
        }
        facts.push(serde_json::from_slice(&line)?);
        line.clear();
    }
    Ok(facts)
}

//! Cgroup discovery and resource readings.
//! Caches container paths and CPU baselines while preserving unknown measurements.

use super::{
    fs, oom, BTreeMap, BTreeSet, Duration, Instant, Path, PathBuf, Reading, Readings, Sampler,
};
#[cfg(test)]
use super::{Mutex, PoisonError};

/// Reads containers from a cgroup v2 tree: `memory.current`, `memory.stat` and `cpu.stat` in the
/// group of each. CPU is the cumulative `usage_usec` over the time since the last reading, so a
/// container's first reading has none.
pub(crate) struct Cgroups {
    pub(super) root: PathBuf,
    #[cfg(test)]
    pub(super) state: Mutex<(Groups, Tree)>,
}

/// Retry missing paths at this cadence; newly listed containers are looked for at once.
pub(crate) const SEARCH_AGAIN: Duration = Duration::from_secs(5);

/// Shared cgroup discovery. The sampler searches for all missing paths on one walk.
#[derive(Clone, Default)]
pub(crate) struct Groups {
    pub(super) paths: BTreeMap<String, PathBuf>,
    pub(super) searched: BTreeSet<String>,
    pub(super) walked_at: Option<Instant>,
}

impl Groups {
    pub(super) fn locate(&mut self, root: &Path, ids: &[String], now: Instant) {
        self.paths.retain(|id, _| ids.contains(id));
        self.searched.retain(|id| ids.contains(id));
        let lost: BTreeSet<String> = ids
            .iter()
            .filter(|id| !self.paths.contains_key(*id))
            .cloned()
            .collect();
        let new = lost.iter().any(|id| !self.searched.contains(id));
        let due = self
            .walked_at
            .is_none_or(|at| now.saturating_duration_since(at) >= SEARCH_AGAIN);
        if !lost.is_empty() && (new || due) {
            self.walked_at = Some(now);
            let found = oom::locate(root, &lost);
            self.searched = lost;
            self.paths.extend(found);
        }
    }

    pub(super) fn forget_unread(&mut self, ids: &[String], readings: &Readings) {
        for id in ids {
            if !readings.iter().any(|(read, _)| read == id) && self.paths.remove(id).is_some() {
                self.searched.insert(id.clone());
            }
        }
    }
}

/// Each in-flight job owns its CPU baselines; a read never holds the shared discovery state.
#[derive(Default)]
pub(crate) struct Tree {
    pub(super) seen: BTreeMap<String, Seen>,
}

impl Tree {
    pub(super) fn prepare(&mut self, ids: &[String], groups: &Groups) {
        self.seen
            .retain(|id, seen| ids.contains(id) && groups.paths.get(id) == Some(&seen.group));
        for id in ids {
            if let Some(group) = groups.paths.get(id) {
                self.seen.entry(id.clone()).or_insert_with(|| Seen {
                    group: group.clone(),
                    cpu: None,
                });
            }
        }
    }

    pub(super) fn read(&mut self, now: Instant) -> Readings {
        let mut readings = Vec::new();
        self.seen.retain(|id, group| {
            if let Some(reading) = group.read(now) {
                readings.push((id.clone(), reading));
                true
            } else {
                false
            }
        });
        readings
    }
}

/// A container's group, found once, and its CPU time at the last reading.
pub(super) struct Seen {
    pub(super) group: PathBuf,
    pub(super) cpu: Option<(u64, Instant)>,
}

impl Cgroups {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            #[cfg(test)]
            state: Mutex::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn read_at(&self, ids: &[String], now: Instant) -> Readings {
        let (groups, tree) = &mut *self.state.lock().unwrap_or_else(PoisonError::into_inner);
        groups.locate(&self.root, ids, now);
        tree.prepare(ids, groups);
        let readings = tree.read(now);
        groups.forget_unread(ids, &readings);
        readings
    }
}

impl Sampler for Cgroups {
    fn discover(&self, ids: &[String], groups: &mut Groups) {
        groups.locate(&self.root, ids, crate::clock::std_instant());
    }

    fn read(&self, _: &[String], tree: &mut Tree) -> Readings {
        tree.read(crate::clock::std_instant())
    }
}

impl Seen {
    pub(super) fn read(&mut self, now: Instant) -> Option<Reading> {
        let current = number(&self.group.join("memory.current"))?;
        let stat = fs::read_to_string(self.group.join("memory.stat")).ok();
        let value = |name| stat.as_deref().and_then(|text| stat_field(text, name));
        let inactive = value("inactive_file").unwrap_or(0);
        let split = (|| {
            Some(crate::ContainerMemory {
                anon_mib: value("anon")? >> 20,
                file_mib: value("file")? >> 20,
                active_file_mib: value("active_file")? >> 20,
                current_mib: current >> 20,
                container_name: None,
            })
        })();
        // `kernel` includes kernel_stack, pagetables and slab; subtract its reclaimable
        // slab to avoid counting it. Shmem is file-backed but not clean file cache.
        // Dirty and writeback pages cannot be reclaimed until written. Missing fields
        // make the quota watch fall back to the displayed memory instead of zero.
        let quota_memory = (|| {
            Some(
                value("anon")?
                    .saturating_add(value("shmem")?)
                    .saturating_add(value("kernel")?.saturating_sub(value("slab_reclaimable")?))
                    .saturating_add(value("file_dirty")?)
                    .saturating_add(value("file_writeback")?),
            )
        })();
        let clean_file = (|| {
            Some(
                value("file")?
                    .saturating_sub(value("shmem")?)
                    .saturating_sub(value("file_dirty")?)
                    .saturating_sub(value("file_writeback")?),
            )
        })();
        let cpu_stat = fs::read_to_string(self.group.join("cpu.stat")).ok();
        let cpu_field = |key: &str| {
            cpu_stat.as_deref().and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix(key)?.trim().parse::<u64>().ok())
            })
        };
        let usec = cpu_field("usage_usec ");
        let before = std::mem::replace(&mut self.cpu, usec.map(|usec| (usec, now)));
        let delta = before.zip(usec);
        let cpu_millis = delta.map_or(0, |((was, at), usec)| {
            let micros =
                u64::try_from(now.saturating_duration_since(at).as_micros()).unwrap_or(u64::MAX);
            usec.saturating_sub(was)
                .saturating_mul(1000)
                .checked_div(micros)
                .unwrap_or(0)
        });
        let written = fs::read_to_string(self.group.join("io.stat"))
            .ok()
            .and_then(|text| parse_io_stat(&text));
        Some(Reading {
            written,
            cpu_millis,
            cpu_sampled_at: delta.map(|_| crate::clock::now_unix()),
            cpu_usage_usec: usec,
            cpu_throttled_usec: cpu_field("throttled_usec "),
            cpu_pressure_usec: fs::read_to_string(self.group.join("cpu.pressure"))
                .ok()
                .and_then(|text| crate::cpu_pressure::some_field(&text, "total")),
            memory_peak: number(&self.group.join("memory.peak")),
            memory: current.saturating_sub(inactive),
            quota_memory,
            clean_file,
            split,
        })
    }
}

/// Device write counters; an empty file is a valid empty reading, malformed records are unknown.
pub(crate) fn parse_io_stat(text: &str) -> Option<BTreeMap<String, u64>> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut words = line.split_whitespace();
            let device = words.next()?;
            let (major, minor) = device.split_once(':')?;
            major.parse::<u32>().ok()?;
            minor.parse::<u32>().ok()?;
            let value = words
                .find_map(|word| word.strip_prefix("wbytes="))?
                .parse::<u64>()
                .ok()?;
            Some((device.to_owned(), value))
        })
        .collect()
}

/// The one number a cgroup file holds.
pub(super) fn number(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

pub(super) fn stat_field(text: &str, name: &str) -> Option<u64> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(' ')?;
        (key == name).then(|| value.trim().parse().ok())?
    })
}

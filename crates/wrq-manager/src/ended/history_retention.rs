//! Retention of the run history: the newest runs of each key, the disk all of it may use, and
//! what it uses. The choice of what to drop is pure code over [`StoredRun`] values.
use crate::{Manager, RunEntry, RunKey, Store};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// What the store holds of the history: runs, series, and the bytes of both together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryUse {
    /// Run entries stored.
    pub runs: u64,
    /// Level series stored; fewer than the entries once the disk cap evicted some.
    pub series: u64,
    /// Bytes the entries and the series take.
    pub bytes: u64,
}

/// The disk the history uses against its cap, as `wrq status --json` and the host config view
/// show it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryDisk {
    /// Run entries stored.
    pub runs: u64,
    /// Level series stored.
    pub series: u64,
    /// Bytes the entries and the series take.
    pub used_bytes: u64,
    /// The host config's cap on `used_bytes`, which only the runs retention always keeps can
    /// exceed.
    pub cap_bytes: u64,
}

/// One stored run with the bytes its parts take, as retention reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRun {
    /// The entry.
    pub entry: RunEntry,
    /// Bytes of the entry.
    pub entry_bytes: u64,
    /// Bytes of the series, or none when it is absent or was evicted.
    pub series_bytes: Option<u64>,
}

/// What the disk cap drops, in order: series first, then entries.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Eviction {
    pub series: Vec<String>,
    pub entries: Vec<String>,
}

/// The runs of one key retention never drops: the one that ended last of the complete runs, and
/// the one with the longest running time (the newer on a tie).
fn protected<'a>(runs: impl Iterator<Item = &'a RunEntry> + Clone) -> BTreeSet<&'a str> {
    let latest = runs
        .clone()
        .filter(|entry| entry.complete)
        .max_by_key(|entry| (entry.ended_ms, &entry.run));
    let longest = runs.max_by_key(|entry| (entry.running_ms, entry.ended_ms, &entry.run));
    latest
        .into_iter()
        .chain(longest)
        .map(|entry| entry.run.as_str())
        .collect()
}

/// The runs of one key, newest first, that fall outside the newest `keep` and are not protected.
fn beyond_keep(runs: &[RunEntry], keep: usize, active: &BTreeSet<String>) -> Vec<String> {
    let safe = protected(runs.iter());
    runs.iter()
        .skip(keep)
        .filter(|entry| !safe.contains(entry.run.as_str()) && !active.contains(entry.run.as_str()))
        .map(|entry| entry.run.clone())
        .collect()
}

/// What to drop so the stored bytes fit `cap`: the series of the oldest unprotected runs first,
/// and only when none is left, their entries, oldest first. Protected runs stay whole, so a cap
/// below what they take cannot be met.
fn over_cap(stored: &[StoredRun], cap: u64, active: &BTreeSet<String>) -> Eviction {
    let mut total: u64 = stored
        .iter()
        .map(|run| {
            run.entry_bytes
                .saturating_add(run.series_bytes.unwrap_or(0))
        })
        .sum();
    let mut keys: BTreeMap<(&str, &str, &str), Vec<&RunEntry>> = BTreeMap::new();
    for run in stored {
        let key = &run.entry.key;
        keys.entry((&key.project, &key.job, &key.configuration))
            .or_default()
            .push(&run.entry);
    }
    let safe: BTreeSet<&str> = keys
        .values()
        .flat_map(|runs| protected(runs.iter().copied()))
        .collect();
    let mut oldest: Vec<&StoredRun> = stored
        .iter()
        .filter(|run| !safe.contains(run.entry.run.as_str()))
        .collect();
    oldest.sort_by_key(|run| (run.entry.ended_ms, &run.entry.run));
    let mut plan = Eviction::default();
    for run in &oldest {
        if total <= cap {
            return plan;
        }
        if let Some(bytes) = run.series_bytes {
            total = total.saturating_sub(bytes);
            plan.series.push(run.entry.run.clone());
        }
    }
    for run in &oldest {
        if total <= cap {
            break;
        }
        if active.contains(run.entry.run.as_str()) {
            continue;
        }
        total = total.saturating_sub(run.entry_bytes);
        plan.entries.push(run.entry.run.clone());
    }
    plan
}

impl<S: Store> Manager<S> {
    /// Apply the host config's limits after the run of `key` was recorded.
    pub(crate) fn retain_history(&mut self, key: &RunKey) -> Result<()> {
        let policy = self.state.ledger.config().history;
        self.retain_history_within(key, policy.keep_runs, policy.max_bytes())
    }

    /// Keep the newest `keep` runs of `key` besides the protected ones, then evict others until
    /// the history fits `cap` bytes.
    pub(crate) fn retain_history_within(
        &mut self,
        key: &RunKey,
        keep: u32,
        cap: u64,
    ) -> Result<()> {
        let runs = self.store.runs(key)?;
        // A run can already have an entry after a pause or a crash between recording
        // the run and saving the job. The live attempt still needs its receipts.
        let active: BTreeSet<_> = self
            .state
            .jobs
            .values()
            .filter(|job| {
                job.phase != wrq_runner::Phase::Ended
                    && (!job.run.id.is_empty()
                        || (job.tla.is_some() && job.phase != wrq_runner::Phase::Paused))
            })
            .map(crate::Job::run_id)
            .collect();
        let stale = beyond_keep(&runs, usize::try_from(keep)?, &active);
        if !stale.is_empty() {
            self.store.drop_runs(&stale)?;
        }
        if self.store.history_use()?.bytes > cap {
            let plan = over_cap(&self.store.stored_runs()?, cap, &active);
            self.store.drop_series(&plan.series)?;
            self.store.drop_runs(&plan.entries)?;
        }
        Ok(())
    }

    /// The disk the history uses against the host config's cap.
    pub fn history_disk(&self) -> Result<HistoryDisk> {
        let used = self.store.history_use()?;
        Ok(HistoryDisk {
            runs: used.runs,
            series: used.series,
            used_bytes: used.bytes,
            cap_bytes: self.state.ledger.config().history.max_bytes(),
        })
    }
}

//! Counts successful ledger saves independently of their caller.
use crate::{HistoryUse, RunEntry, RunKey, State, Store, StoredRun};
use anyhow::Result;
use std::time::Duration;
use wrq_core::UnixMillis;
use wrq_runner::LevelRecord;

pub(crate) struct SaveMetrics<S> {
    inner: S,
    saves: u64,
    row_bytes: u64,
    causes: std::collections::BTreeMap<&'static str, u64>,
    total_saves: u64,
    #[cfg(test)]
    pub(crate) breakdowns: u64,
    last_report: Option<UnixMillis>,
    last_bytes: Option<u64>,
}

impl<S> SaveMetrics<S> {
    pub(crate) fn new(inner: S) -> Self {
        Self {
            inner,
            saves: 0,
            row_bytes: 0,
            causes: std::collections::BTreeMap::new(),
            total_saves: 0,
            #[cfg(test)]
            breakdowns: 0,
            last_report: None,
            last_bytes: process_bytes(),
        }
    }

    #[cfg(test)]
    pub(crate) fn total_saves(&self) -> u64 {
        self.total_saves
    }

    pub(crate) fn line(&mut self, bytes: Option<u64>) -> String {
        let causes = std::mem::take(&mut self.causes)
            .into_iter()
            .map(|(cause, count)| format!("{cause}:{count}"))
            .collect::<Vec<_>>()
            .join(",");
        let line = format!(
            "saves={} bytes={} state_row_bytes={} by={}",
            self.saves,
            bytes.map_or_else(|| "na".to_owned(), |n| n.to_string()),
            self.row_bytes,
            if causes.is_empty() { "none" } else { &causes }
        );
        self.saves = 0;
        self.row_bytes = 0;
        line
    }

    pub(crate) fn report(&mut self, now: u64) {
        let now = UnixMillis::from_millis(now);
        let Some(last) = self.last_report else {
            self.last_report = Some(now);
            return;
        };
        let interval = Duration::from_secs(if self.saves > 0 { 10 } else { 60 });
        if now.saturating_duration_since(last) < interval {
            return;
        }
        let current = process_bytes();
        let delta = current
            .zip(self.last_bytes)
            .map(|(a, b)| a.saturating_sub(b));
        eprintln!("{}", self.line(delta));
        self.last_bytes = current;
        self.last_report = Some(now);
    }
}

/// The bytes in each persisted top-level value and the largest individual jobs.
pub(crate) fn breakdown(state: &State) -> Result<String> {
    fn size<T: serde::Serialize>(value: &T) -> Result<usize> {
        Ok(serde_json::to_vec(value)?.len())
    }
    let mut jobs = Vec::with_capacity(state.jobs.len());
    let mut ended = 0;
    for (id, job) in state.jobs.iter() {
        let bytes = size(job)?;
        if job.phase == wrq_runner::Phase::Ended {
            ended += bytes;
        }
        jobs.push((bytes, id));
    }
    jobs.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    let top = jobs
        .iter()
        .take(10)
        .map(|(size, id)| format!("{id}:{size}"))
        .collect::<Vec<_>>()
        .join(",");
    Ok(format!("state_sizes jobs={} ended_jobs_sum={} ledger={} pool={} duration_history={} ci_handles={} top_jobs=[{}]",
        size(&state.jobs)?, ended, size(&state.ledger)?, size(&state.pool)?,
        size(&state.duration_history)?, size(&state.ci_handles)?, top))
}

pub(crate) fn format_breakdown(result: Result<String>) -> String {
    match result {
        Ok(line) => line,
        Err(error) => format!("state_sizes error={error}"),
    }
}

pub(crate) fn report_breakdown(state: &State) {
    eprintln!("{}", format_breakdown(breakdown(state)));
}

#[cfg(target_os = "linux")]
fn process_bytes() -> Option<u64> {
    let io = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
    io.lines()
        .find_map(|line| line.strip_prefix("write_bytes:")?.trim().parse().ok())
}

#[cfg(not(target_os = "linux"))]
fn process_bytes() -> Option<u64> {
    None
}

impl<S: Store> SaveMetrics<S> {
    pub(crate) fn save_as(&mut self, state: &State, cause: &'static str) -> Result<()> {
        self.inner.save(state)?;
        self.saves += 1;
        *self.causes.entry(cause).or_default() += 1;
        self.row_bytes += self.inner.last_save_bytes();
        self.total_saves += 1;
        if self.total_saves.is_multiple_of(1000) {
            report_breakdown(state);
            #[cfg(test)]
            {
                self.breakdowns += 1;
            }
        }
        Ok(())
    }
}

impl<S: Store> Store for SaveMetrics<S> {
    fn load(&self) -> Result<Option<State>> {
        self.inner.load()
    }
    fn job_by_id(
        &self,
        id: &str,
        current: Option<&std::sync::Arc<crate::Job>>,
    ) -> Result<Option<std::sync::Arc<crate::Job>>> {
        self.inner.job_by_id(id, current)
    }

    fn durable_ended(&self, job: &std::sync::Arc<crate::Job>) -> bool {
        self.inner.durable_ended(job)
    }

    fn save(&mut self, state: &State) -> Result<()> {
        self.save_as(state, "other")
    }
    fn last_save_bytes(&self) -> u64 {
        self.inner.last_save_bytes()
    }
    fn append_level(
        &mut self,
        owner: &str,
        run: &str,
        sequence: u64,
        record: &LevelRecord,
        cap: usize,
    ) -> Result<()> {
        self.inner.append_level(owner, run, sequence, record, cap)
    }
    fn levels(&self, run: &str) -> Result<Vec<(u64, LevelRecord)>> {
        self.inner.levels(run)
    }
    fn acknowledged(&self, run: &str) -> Result<u64> {
        self.inner.acknowledged(run)
    }
    fn merge_levels(&mut self, run: &str, first: u64, second: u64) -> Result<()> {
        self.inner.merge_levels(run, first, second)
    }
    fn record_run(&mut self, entry: &RunEntry, series: &[LevelRecord]) -> Result<()> {
        self.inner.record_run(entry, series)
    }
    fn runs(&self, key: &RunKey) -> Result<Vec<RunEntry>> {
        self.inner.runs(key)
    }
    fn run_series(&self, run: &str) -> Result<Option<Vec<LevelRecord>>> {
        self.inner.run_series(run)
    }
    fn history_use(&self) -> Result<HistoryUse> {
        self.inner.history_use()
    }
    fn stored_runs(&self) -> Result<Vec<StoredRun>> {
        self.inner.stored_runs()
    }
    fn drop_series(&mut self, runs: &[String]) -> Result<()> {
        self.inner.drop_series(runs)
    }
    fn drop_runs(&mut self, runs: &[String]) -> Result<()> {
        self.inner.drop_runs(runs)
    }
    fn forget_ended_cache(&self, id: &str) {
        self.inner.forget_ended_cache(id);
    }
}

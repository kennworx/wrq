//! Persist immutable runner reports before publishing their observation.
use crate::{Manager, Store};
use anyhow::{ensure, Context, Result};
use wrq_runner::{Attempt, LevelRecord, RunnerFact};

/// Rows kept per run: the store merges older adjacent rows past it, and so does a report.
pub(crate) const LEVEL_CAP: usize = 1000;

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_LEVEL_CAP: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// What an observation publishes of a run's levels: at most `LEVEL_CAP` rows and the latest
/// sequence the coordinator has stored.
pub(crate) struct LevelReport {
    pub series: Vec<LevelRecord>,
    pub sequence: u64,
}

/// Merge the oldest adjacent rows into one until at most `cap` remain.
pub(crate) fn bounded(mut series: Vec<LevelRecord>, cap: usize) -> Vec<LevelRecord> {
    if series.len() > cap {
        let rest = series.split_off(series.len() - cap + 1);
        let head = series
            .into_iter()
            .reduce(|first, second| crate::store::merged(&first, &second));
        series = head.into_iter().chain(rest).collect();
    }
    series
}

/// Publish the level report of an observation. One without new facts keeps the series and latest
/// sequence the attempt's previous status holds, since the runner no longer replays them.
pub(crate) fn publish(
    status: &mut crate::AttemptStatus,
    report: Option<LevelReport>,
    previous: Option<&mut crate::AttemptStatus>,
) {
    if let Some(report) = report {
        status.level_series = report.series;
        status.level_sequence = report.sequence;
    } else if let Some(previous) = previous.filter(|previous| previous.level_sequence > 0) {
        status.level_series = std::mem::take(&mut previous.level_series);
        status.level_sequence = previous.level_sequence;
    }
}

/// Restore a published report whose rows were committed after the last ledger snapshot.
pub(crate) fn restore<S: Store>(store: &S, state: &mut crate::State) -> Result<bool> {
    let mut changed = false;
    let snapshot = state.jobs.snapshot();
    for (job_id, job) in snapshot {
        let id = job.attempt_id();
        let Some(status) = job.attempt.as_ref() else {
            continue;
        };
        if store.acknowledged(&id)? <= status.level_sequence {
            continue;
        }
        let rows = store.levels(&id)?;
        let sequence = rows.last().map_or(0, |(sequence, _)| *sequence);
        let mut series = job.prior_level_series.clone();
        series.extend(rows.into_iter().map(|(_, record)| record));
        if let Some(status) = state
            .jobs
            .get_mut(&job_id)
            .and_then(|job| job.attempt.as_mut())
        {
            status.level_series = bounded(series, LEVEL_CAP);
            status.level_sequence = sequence;
            changed = true;
        }
    }
    Ok(changed)
}

impl<S: Store> Manager<S> {
    pub(crate) fn fault_stale_level_facts(
        &mut self,
        id: &str,
        result: &Result<Attempt>,
    ) -> Result<bool> {
        let Ok(attempt) = result else {
            return Ok(false);
        };
        if attempt.level_facts.is_empty() {
            return Ok(false);
        }
        let job = self.state.jobs.get(id).context("unknown observed job")?;
        if attempt.id == job.attempt_id() {
            return Ok(false);
        }
        self.state
            .jobs
            .get_mut(id)
            .context("unknown observed job")?
            .fault = Some("facts belong to another attempt".into());
        Ok(true)
    }

    pub(crate) fn observe_levels(
        &mut self,
        id: &str,
        result: &Result<Attempt>,
    ) -> Result<Option<LevelReport>> {
        let Ok(attempt) = result else {
            return Ok(None);
        };
        let job = self.state.jobs.get(id).context("unknown observed job")?;
        if attempt.level_facts.is_empty()
            && (job.attempt.is_some()
                || attempt.id != job.attempt_id()
                || self.store.acknowledged(&attempt.id)? == 0)
        {
            return Ok(None);
        }
        ensure!(
            attempt.id == job.attempt_id(),
            "facts belong to another attempt"
        );
        #[cfg(test)]
        let cap = TEST_LEVEL_CAP.get().unwrap_or(LEVEL_CAP);
        #[cfg(not(test))]
        let cap = LEVEL_CAP;
        let owner = if job.run.id.is_empty() {
            &attempt.id
        } else {
            &job.run.id
        };
        for fact in &attempt.level_facts {
            match fact {
                RunnerFact::Level { sequence, record } => {
                    self.store
                        .append_level(owner, &attempt.id, *sequence, record, cap)?;
                }
            }
        }
        let rows = self.store.levels(&attempt.id)?;
        let sequence = rows.last().map_or(0, |(sequence, _)| *sequence);
        let mut series = job.prior_level_series.clone();
        series.extend(rows.into_iter().map(|(_, record)| record));
        Ok(Some(LevelReport {
            series: bounded(series, cap),
            sequence,
        }))
    }
}

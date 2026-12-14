//! A running TLA job against the earlier runs of its configuration in the run history.
use crate::{Coordinator, Job, RunKey, Store};
use anyhow::Result;
use wrq_runner::{EarlierRun, LevelRecord, RunComparison};

/// How many of a configuration's newest comparable complete runs a job is compared with.
const COMPARED_RUNS: usize = 5;

impl Job {
    /// The id of the run this job belongs to: its first attempt's id, kept across resumes.
    pub(crate) fn run_id(&self) -> String {
        if self.run.id.is_empty() {
            self.attempt_id()
        } else {
            self.run.id.clone()
        }
    }
}

impl<S: Store> Coordinator<S> {
    /// The comparison of a running TLA job with the newest complete runs of its project, job and
    /// configuration whose spec and configuration hashes equal its own, or none for a job with no
    /// level series yet. The job's own run and a run whose series the disk cap evicted are left out.
    pub(crate) fn compare_with_runs(&self, job: &Job) -> Result<Option<RunComparison>> {
        let (Some(input), Some(attempt)) = (&job.tla, &job.attempt) else {
            return Ok(None);
        };
        let key = RunKey {
            project: job.source.project.clone(),
            job: job.name.clone(),
            configuration: input.configuration.clone(),
        };
        let own = job.run_id();
        let same =
            |ours: &Option<String>, theirs: &Option<String>| ours.is_some() && ours == theirs;
        let mut series: Vec<(u64, Vec<LevelRecord>)> = Vec::new();
        for entry in self.store.runs(&key)? {
            if series.len() == COMPARED_RUNS {
                break;
            }
            if entry.complete
                && entry.run != own
                && same(&job.run.spec_hash, &entry.spec_hash)
                && same(&job.run.config_hash, &entry.config_hash)
            {
                if let Some(stored) = self.store.run_series(&entry.run)? {
                    series.push((entry.running_ms, stored));
                }
            }
        }
        let earlier: Vec<EarlierRun> = series
            .iter()
            .map(|(running_ms, series)| EarlierRun {
                complete: true,
                comparable: true,
                running_ms: *running_ms,
                series,
            })
            .collect();
        Ok(wrq_runner::compare_with_history(
            &attempt.level_series,
            &earlier,
        ))
    }
}

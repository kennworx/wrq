//! Where a job stands: its place in the queue and what it waits for, or a TLA job's counters.
use crate::{Job, Manager, Progress, Store};
use anyhow::Result;
use wrq_core::{JobId, UnixMillis};
use wrq_runner::Phase;

impl<S: Store> Manager<S> {
    /// The standing of `job`, given the waiting ids in the order they are considered.
    pub(crate) fn progress_of(&self, job: &Job, waiting: &[JobId]) -> Result<Progress> {
        let mut progress = Progress {
            memory_cap: self.state.memory_cap(job),
            ..Progress::default()
        };
        match job.phase {
            Phase::Queued => {
                let id = JobId::new(&job.id);
                progress.position = waiting
                    .iter()
                    .position(|queued| *queued == id)
                    .map(|index| index as u64 + 1);
                progress.waiting_for = self.state.queued_reason(job);
            }
            Phase::Running if job.tla.is_some() => {
                running_tla_progress(
                    job,
                    &self.state.ledger,
                    self.state.pool.as_ref(),
                    &mut progress,
                );
                progress.comparison = self.compare_with_runs(job)?;
            }
            _ => {}
        }
        Ok(progress)
    }
}

pub(crate) fn running_tla_progress(
    job: &Job,
    ledger: &wrq_core::Ledger,
    pool: Option<&wrq_core::Pool>,
    progress: &mut Progress,
) {
    if job.phase != Phase::Running || job.tla.is_none() {
        return;
    }
    if job.frozen {
        let id = JobId::new(&job.id);
        progress.waiting_for = match (pool, &job.host) {
            (Some(pool), Some(host)) => pool.waiting_reason(host, &id),
            (None, _) => ledger.waiting_reason(&id),
            _ => None,
        };
    }
    progress.tla = job
        .attempt
        .as_ref()
        .and_then(|attempt| wrq_runner::progress_tla(&attempt.level_series));
    let cpus = job.admitted.as_ref().map_or_else(
        || u32::try_from(job.cpu_ids.len()).unwrap_or(u32::MAX),
        |admitted| admitted.cpus,
    );
    progress.workers = job.workers(cpus).ok();
    progress.disk = job.disk_use();
}

fn waiting_text(reason: &str) -> std::borrow::Cow<'_, str> {
    if reason.starts_with("waiting for ")
        || reason.starts_with(crate::service::AdmissionWait::PREFIX)
    {
        reason.into()
    } else {
        format!("waiting for {reason}").into()
    }
}

impl Progress {
    /// What `wrq status` adds to a job's line, or none when there is nothing to say.
    #[must_use]
    pub fn describe(&self) -> Option<String> {
        let standing = if let Some(tla) = &self.tla {
            Some(tla.render_against(self.comparison.as_ref()))
        } else {
            let place = self.position.map(|position| match &self.waiting_for {
                Some(reason) => format!("position {position}, {}", waiting_text(reason)),
                None => format!("position {position}"),
            });
            match (place, &self.memory_cap) {
                (Some(place), Some(cap)) => Some(format!("{place}; {cap}")),
                (Some(place), None) => Some(place),
                (None, cap) => cap.map(|cap| cap.to_string()),
            }
        };
        let parts: Vec<String> = standing
            .into_iter()
            .chain(
                self.waiting_for
                    .as_ref()
                    .filter(|_| self.position.is_none())
                    .map(|reason| waiting_text(reason).into_owned()),
            )
            .chain(self.disk.map(|disk| disk.to_string()))
            .chain(self.workers.map(|workers| workers.to_string()))
            .collect();
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    /// The one `wrq:` waiting line of `job` at `now`, in Unix milliseconds.
    pub fn line(&self, job: &Job, now: u64) -> String {
        match job.phase {
            Phase::Queued => {
                let mut line = format!("queued, position {}", self.position.unwrap_or(1));
                if let Some(reason) = &self.waiting_for {
                    line.push_str("; ");
                    line.push_str(&waiting_text(reason));
                }
                line
            }
            Phase::Running => {
                let mut line = format!(
                    "{}, elapsed {}s{}",
                    if job.frozen { "frozen" } else { "running" },
                    job.attempt.as_ref().map_or(0, |a| {
                        UnixMillis::from_millis(now)
                            .saturating_duration_since(a.started_at())
                            .as_secs()
                    }),
                    job.attempt
                        .as_ref()
                        .and_then(|a| a.steps.last())
                        .map_or_else(String::new, |s| format!(", {}: {}", s.name, s.status))
                );
                if let Some(reason) = &self.waiting_for {
                    line.push_str("; ");
                    line.push_str(&waiting_text(reason));
                }
                if let Some(tla) = &self.tla {
                    line.push_str("; ");
                    line.push_str(&tla.render_against(self.comparison.as_ref()));
                }
                line
            }
            Phase::Stopping => "stopping".into(),
            Phase::Paused => "paused".into(),
            Phase::Ended => "ended".into(),
        }
    }
}

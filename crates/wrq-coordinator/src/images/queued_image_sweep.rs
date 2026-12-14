//! Combined-service queue proof and registration for a prospective sweep candidate.
use crate::{Coordinator, Job, Store};
use anyhow::Result;
use std::{
    ops::Deref as _,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use wrq_runner::{Phase, QueuedImageReservation, Runner};

#[cfg(test)]
#[path = "tests/queued_image_sweep_tests.rs"]
mod tests;

/// An off-loop queue view that can attempt a prospective per-ID reservation.
pub struct QueuedImageSweep {
    runner: Arc<Runner>,
    jobs: Vec<Arc<Job>>,
    epoch: u64,
    intake: Arc<Mutex<u64>>,
}

impl<S: Store> Coordinator<S> {
    /// Capture queue inputs on the combined service. Resolve them on the sweep thread, never
    /// under admission. Split runners have no such authority.
    pub fn queued_image_sweep(&self) -> Option<QueuedImageSweep> {
        if self.state.pool.is_some() || self.recovering.is_some() {
            return None;
        }
        let runner = Arc::clone(self.local_runner.as_ref()?);
        let epoch = *self.queued_image_epoch.try_lock().ok()?;
        let jobs = self
            .state
            .jobs
            .deref()
            .values()
            .filter(|job| job.tla.is_none() && job.phase != Phase::Ended)
            .cloned()
            .collect();
        Some(QueuedImageSweep {
            runner,
            jobs,
            epoch,
            intake: Arc::clone(&self.queued_image_epoch),
        })
    }

    pub(crate) fn register_queued_image_intake(&self) -> Result<()> {
        let Some(runner) = &self.local_runner else {
            return Ok(());
        };
        let mut epoch = self.queued_image_epoch.try_lock().map_err(|_busy| {
            anyhow::anyhow!("queued image sweep is registering a reservation; retry")
        })?;
        runner.check_queued_image_intake()?;
        // The same coordinator thread owns queue capture and commit. Any already dispatched
        // sweep view is now stale, even if this submission later rolls back.
        *epoch = epoch
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("queued image epoch exhausted"))?;
        Ok(())
    }
}

impl QueuedImageSweep {
    /// Resolve queued uses, then check the intake epoch while persisting the per-ID marker.
    /// This is only a queue-use veto: the caller still owes eligibility and engine checks.
    /// Use freshly inspected candidate tags/digests before deleting; no reference is pinned
    /// against external tag mutation by this queue proof.
    pub fn reserve(&self, id: &str) -> Result<Option<QueuedImageReservation>> {
        let at = Instant::now();
        for job in &self.jobs {
            if at.elapsed() >= Duration::from_secs(2)
                || job_uses(&self.runner, job, id) != Some(false)
            {
                return Ok(None);
            }
        }
        let Ok(epoch) = self.intake.try_lock() else {
            return Ok(None);
        };
        if *epoch != self.epoch {
            return Ok(None);
        }
        Ok(self.runner.reserve_queued_image(id)?)
    }
}

fn job_uses(runner: &Runner, job: &Job, id: &str) -> Option<bool> {
    // Keep already launched jobs in the view too: an unconfirmed start can requeue.
    // Forgejo may delegate image selection to a workflow that is not captured here.
    (!job.is_ci()).then_some(())?;
    let file = wrq_core::JobFile::parse_saved(&job.job_file).ok()?;
    let ids = runner.queued_image_ids(&job.tree, &job.launch_id(), file.job(&job.name).ok()?)?;
    Some(ids.contains(id))
}

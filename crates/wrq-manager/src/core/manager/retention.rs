//! Retains ended jobs and prunes unreferenced local artifacts.
//! Keeps referenced inputs and checkpoints while applying configured retention ages.

use super::{Manager, Phase, Result, Store};
use std::time::Duration;
use wrq_core::UnixMillis;

impl<S: Store> Manager<S> {
    /// Evict oldest ended jobs above `keep` from in-memory `state.jobs` (SQLite retains them).
    pub(crate) fn evict_old_ended_jobs(&mut self, keep: usize) {
        let mut ended: Vec<(u64, String)> = self
            .state
            .jobs
            .values()
            .filter(|job| job.phase == Phase::Ended)
            .map(|job| (job.ended_ms.unwrap_or(job.submitted_ms), job.id.clone()))
            .collect();
        if ended.len() <= keep {
            return;
        }
        ended.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let drop_count = ended.len() - keep;
        for (_, id) in ended.into_iter().take(drop_count) {
            self.state.jobs.remove(&id);
            self.store.forget_ended_cache(&id);
        }
    }

    /// Remove the inputs of ended jobs once job `id` has ended and its ending was saved.
    pub(super) fn drop_input_of_ended(&self, id: &str) {
        if self
            .state
            .jobs
            .get(id)
            .is_some_and(|job| job.phase == Phase::Ended)
        {
            self.drop_ended_inputs();
        }
    }

    /// The trees and archives of the jobs that have not ended: a queued, running or paused job
    /// still starts or resumes from its input, an ended job never does. Identical inputs share one
    /// tree, so it stays until the last job that names it has ended.
    fn needed_inputs(&self) -> Result<std::collections::BTreeSet<std::path::PathBuf>> {
        let mut needed = std::collections::BTreeSet::new();
        for job in self
            .state
            .jobs
            .values()
            .filter(|job| job.phase != Phase::Ended)
        {
            needed.insert(job.tree.clone());
            needed.insert(job.tree.with_extension("tar.gz"));
            if let Some(ci) = &job.ci {
                needed.extend(ci.registration_snapshot_path(&self.root)?);
            }
        }
        for tree in self.image_checks.inputs() {
            needed.insert(tree.clone());
            needed.insert(tree.with_extension("tar.gz"));
        }
        Ok(needed)
    }

    /// Remove the input of every job that has ended. Call it only after the state that ended the
    /// job was saved, so a crash in between never leaves a paused job without its input. A failure
    /// is logged: the next maintenance pass repeats it.
    pub(crate) fn drop_ended_inputs(&self) {
        if self.defer_artifact_pruning {
            return;
        }
        if let Err(error) = self.retain_input_archives().map(|removed| {
            if let Some(line) =
                crate::archive::report_sweep(Some(crate::archive::Removed::default()), removed)
            {
                eprintln!("{line}");
            }
        }) {
            eprintln!("wrq: removing the input of an ended job failed: {error:#}");
        }
    }

    /// Startup retention may have evicted logs after recovery published the outcome.
    pub(crate) fn invalidate_expired_logs(&mut self) -> Result<()> {
        let expired = self.root.join("attempts/expired");
        let mut changed = self
            .state
            .forget_ended_beyond(crate::model::ended_kept(), Some(&self.root))
            != 0;
        for job in self.state.jobs.values_mut() {
            let marker = expired.join(job.attempt_id());
            let Some(attempt) = job.attempt.as_mut() else {
                continue;
            };
            if attempt.log_lines.is_some() && marker.try_exists()? {
                attempt.log_lines = None;
                changed = true;
            }
        }
        if changed {
            self.save_now(crate::service::now(), "startup retention")?;
        }
        Ok(())
    }

    pub(super) fn retain_input_archives(&self) -> Result<crate::archive::Removed> {
        let needed = self.needed_inputs()?;
        let now = std::time::SystemTime::now();
        let age = self.state.ledger.config().retention.archives;
        let mut removed = crate::archive::prune_archives(&self.root, &needed, now, age)?;
        let snapshots = self.root.join(crate::forgejo_job::REGISTRATION_SNAPSHOTS);
        if snapshots.try_exists()? {
            crate::forgejo_job::check_snapshot_directory(&snapshots)?;
            let registrations = crate::archive::prune_directory(&snapshots, &needed, now, age)?;
            removed.entries += registrations.entries;
            removed.bytes = removed.bytes.saturating_add(registrations.bytes);
        }
        Ok(removed)
    }

    /// Sweep expired state on the coordinator, which can confirm local attempts synchronously.
    pub(crate) fn retain_archives(&mut self) -> Result<()> {
        if self.defer_artifact_pruning {
            return Ok(());
        }
        let timing = crate::upkeep_journal::Timing::start("retention tail");
        let mut lock_ms = 0;
        let retained = self.retain_artifacts(&mut lock_ms);
        timing.finish(lock_ms);
        retained
    }

    pub(super) fn retain_artifacts(&mut self, lock_ms: &mut u128) -> Result<()> {
        let archives = self.retain_input_archives()?;
        let (attempts, held_ms) = self.retain_local_attempts(crate::service::now());
        *lock_ms = held_ms;
        let pruned = attempts.entries != 0;
        if let Some(line) = crate::archive::report_sweep(Some(attempts), archives) {
            eprintln!("{line}");
        }
        if pruned {
            self.invalidate_expired_logs()?;
        }
        crate::archive::prune_checkpoints(&self.root, |name| {
            self.state.jobs.values().any(|job| {
                (!matches!(job.phase, Phase::Ended | Phase::Paused)
                    && name == job.attempt_id().as_str())
                    || job
                        .kept_checkpoint()
                        .is_some_and(|checkpoint| name == checkpoint.attempt.as_str())
            })
        })
    }

    pub(crate) fn retain_local_attempts(&self, now: u64) -> (crate::archive::Removed, u128) {
        let now = UnixMillis::from_millis(now);
        let mut removed = crate::archive::Removed::default();
        let Some(runner) = &self.local_runner else {
            return (removed, 0);
        };
        let Ok(attempt_writes) = self.admission_lock.try_write() else {
            return (removed, 0);
        };
        let acquired = std::time::Instant::now();
        // Retention compares whole persisted milliseconds, including for a sub-millisecond age.
        let age = Duration::from_millis(
            u64::try_from(runner.config().retention_age.as_millis()).unwrap_or(u64::MAX),
        );
        let old = |ended: UnixMillis| now >= ended && now.saturating_duration_since(ended) >= age;
        // The coordinator loop owns job state; no submit or recovery settlement can interleave
        // these checks and removal. The runner also verifies the exact on-disk attempt.
        for job in self.state.jobs.values() {
            if job.phase != Phase::Ended || !job.ended_at().is_some_and(old) {
                continue;
            }
            let history = job.attempts.iter().filter_map(|row| {
                row.ended_at
                    .filter(|ended| old(*ended))
                    .map(|ended| (u64::from(row.attempt), ended))
            });
            let current = job
                .attempt
                .as_ref()
                .and_then(crate::AttemptStatus::ended_at)
                .filter(|ended| old(*ended))
                .map(|ended| (job.attempt_number, ended));
            for (number, ended) in history
                .filter(|(number, _)| *number < job.attempt_number)
                .chain(current)
            {
                let id = job.attempt_id_at(number);
                match runner.prune_attempt(&id, now.as_millis(), || {
                    self.state.jobs.get(&job.id).is_some_and(|current| {
                        current.phase == Phase::Ended
                            && current.attempt_number == job.attempt_number
                            && current.ended_at().is_some_and(old)
                            && if number == current.attempt_number {
                                current
                                    .attempt
                                    .as_ref()
                                    .and_then(crate::AttemptStatus::ended_at)
                                    == Some(ended)
                            } else {
                                current.attempts.iter().any(|row| {
                                    u64::from(row.attempt) == number && row.ended_at == Some(ended)
                                })
                            }
                    })
                }) {
                    Ok(Some(bytes)) => removed.add(bytes),
                    Ok(None) => (),
                    Err(error) => eprintln!("wrq: state retention left attempt {id}: {error}"),
                }
            }
        }
        drop(attempt_writes);
        (removed, acquired.elapsed().as_millis())
    }
}

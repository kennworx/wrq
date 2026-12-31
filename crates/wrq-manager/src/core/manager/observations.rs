//! Settles runner observations and publishes the resulting job state.
//! Merges attempt facts, records settlement and schedules durable state saves.

use super::{Attempt, Context, JobId, Manager, Outcome, Pause, PauseKind, Phase, Result, Store};
use wrq_core::UnixMillis;

// A supervisor that exits without facts has not delivered a checker verdict.
// Preserve the failed attempt's exit status, but let the job retry its checkpoint.
fn resume_failure(attempt: &Attempt) -> Option<Outcome> {
    let reason = match attempt.outcome.as_ref()? {
        Outcome::Error(reason) => format!("after resume failed: {reason}"),
        Outcome::Timeout => "after resume failed: reached its time cap".into(),
        Outcome::Failed(code) if attempt.facts.is_none() => {
            format!(
                "after resume failed: supervisor exited with status {code} without recording facts"
            )
        }
        _ => return None,
    };
    Some(Outcome::Paused(Pause::new(PauseKind::ResumeFailed, reason)))
}

impl<S: Store> Manager<S> {
    pub(super) fn accept_observation(
        &mut self,
        id: &str,
        result: &Result<Attempt>,
    ) -> Result<bool> {
        if self.fault_stale_level_facts(id, result)? {
            return Ok(false);
        }
        if self.state.pool.is_some() {
            return Ok(true);
        }
        let now = crate::service::now();
        let bound = self
            .state
            .jobs
            .get(id)
            .is_some_and(|job| job.start_confirmation_instance.is_some());
        let id = JobId::new(id);
        let ledger = &mut self.state.ledger;
        if ledger.start_confirmation_expired(&id, now) {
            if bound {
                return Ok(false);
            }
            ledger.disarm_start_confirmation(&id);
        }
        if result.is_ok() {
            self.unsaved |= if ledger.starts_on_lent_cpus(&id) {
                ledger.disarm_start_confirmation(&id)
            } else {
                ledger.confirm_tests_start(&id, now)
            };
        }
        Ok(true)
    }

    pub(crate) fn receive_observation(
        &mut self,
        id: &str,
        result: Result<Attempt>,
        safe_to_release: bool,
    ) -> Result<()> {
        if result
            .as_ref()
            .is_ok_and(|attempt| self.rejects_start_observation(id, attempt))
            || self.forgejo_ends.contains_key(id)
            || self
                .state
                .jobs
                .get(id)
                .is_some_and(|job| job.is_ci() && job.phase == Phase::Ended)
        {
            return Ok(());
        }
        match result {
            Ok(attempt)
                if self.state.jobs.get(id).is_some_and(|job| {
                    crate::forgejo_conclusion::needs_conclusion(job, &attempt)
                }) =>
            {
                self.await_forgejo(id, attempt)
            }
            result => self.observed(id, result, safe_to_release),
        }
    }

    pub(super) fn observe_manual_freeze(&mut self, id: &str, result: &Result<Attempt>) {
        if let Ok(attempt) = result {
            let ledger = match &mut self.state.pool {
                Some(pool) => {
                    &mut pool
                        .hosts
                        .get_mut(&attempt.host)
                        .expect("observed host")
                        .ledger
                }
                None => &mut self.state.ledger,
            };
            self.unsaved |= ledger.observe_manual_freeze(&JobId::new(id), attempt.frozen);
        }
    }

    pub(crate) fn observed(
        &mut self,
        id: &str,
        mut result: Result<Attempt>,
        safe_to_release: bool,
    ) -> Result<()> {
        if !self.accept_observation(id, &result)? {
            return Ok(());
        }
        // Samples go to the metric store, never into the saved state.
        let samples = result
            .as_mut()
            .map(|attempt| std::mem::take(&mut attempt.usage.samples))
            .unwrap_or_default();
        let levels = self.observe_levels(id, &result)?;
        self.observe_manual_freeze(id, &result);
        crate::overload_freeze::acknowledge_withdrawal(self, id, &result);
        let job = self
            .state
            .jobs
            .get_mut(id)
            .context("unknown observed job")?;
        let sample_host = result.as_ref().ok().map(|attempt| attempt.host.as_str());
        crate::sample_store::keep(self.samples.as_ref(), job, sample_host, &samples);
        let history = self
            .state
            .pool
            .as_ref()
            .and_then(|pool| job.host.as_ref().and_then(|host| pool.hosts.get(host)))
            .map_or(&self.state.ledger, |host| &host.ledger)
            .config();
        crate::sample_store::finish_observed(
            self.samples.as_ref(),
            job,
            &result,
            &history.admit_by_history,
        );
        crate::forgejo_ci::observe_log_result(job, &result);
        let (phase_before, fault_before, ends_before) =
            (job.phase, job.fault.clone(), job.attempts.len());
        job.record_observed_attempt(&result);
        match result {
            Ok(attempt) if attempt.phase == Phase::Ended && !attempt.cleaned => {
                // Snapshot reads can see a saved outcome before Docker cleanup succeeds.
                // Keep its CPUs and memory reserved until the runner confirms cleanup.
                job.fault = Some(crate::model::ATTEMPT_CLEANUP_PENDING.into());
                job.cleaning_up = true;
            }
            Ok(attempt) => {
                job.fault = None;
                job.cleaning_up = false;
                if job.phase != Phase::Stopping || attempt.phase == Phase::Ended {
                    job.phase = attempt.phase;
                }
                job.outcome.clone_from(&attempt.outcome);
                job.ended_ms = attempt.ended_ms;
                if attempt.checkpoint.is_some() {
                    job.checkpoint.clone_from(&attempt.checkpoint);
                    job.checkpoint_bytes = attempt.checkpoint_bytes;
                }
                if attempt.phase == Phase::Ended {
                    job.record_attempt_bytes(phase_before, &attempt);
                    if job.resume.is_some() && job.checkpoint.is_some() {
                        if let Some(paused) = resume_failure(&attempt) {
                            job.outcome = Some(paused);
                        }
                    }
                    if matches!(job.outcome, Some(Outcome::Paused(_)))
                        || (job.outcome == Some(Outcome::Oom) && job.checkpoint.is_some())
                    {
                        job.phase = Phase::Paused;
                    } else {
                        // Only a paused job keeps a checkpoint: nobody can resume an ended one.
                        job.checkpoint = None;
                        job.checkpoint_bytes = None;
                    }
                }
                // A stop the runner began (time cap, memory) counts from when it was first seen; leaving Stopping resets it.
                job.stopping_ms = (job.phase == Phase::Stopping)
                    .then(|| job.stopping_ms.unwrap_or_else(crate::service::now));
                let mut status: crate::AttemptStatus = (&attempt).into();
                crate::level_facts::publish(&mut status, levels, job.attempt.as_mut());
                let sampled_at = attempt.usage.cpu_sampled_at_ms.map(UnixMillis::from_millis);
                if let Some(at) =
                    sampled_at.filter(|&at| at > UnixMillis::from_millis(job.meter.used_at_ms))
                {
                    job.meter.used(
                        at.as_millis(),
                        attempt.usage.cpu_millis,
                        attempt.usage.memory,
                    );
                }
                status.record_usage(
                    job.attempt.as_mut(),
                    sampled_at,
                    job.phase == Phase::Running,
                );
                status.log_lines = ended_lines(&self.root, job);
                job.attempt_lines = (job.attempt_number > 0)
                    .then(|| attempt.replay_line_count())
                    .flatten();
                job.attempt = Some(status);
            }
            Err(error) => {
                // Docker or storage can fail while a sibling container still runs. Never return
                // its reservation to the ledger until the attempt was settled by the runner.
                job.fault = Some(error.to_string());
                job.invalidate_cpu_inventory();
                if safe_to_release {
                    job.cleaning_up = false;
                    if job.resume.is_some() && job.checkpoint.is_some() {
                        job.phase = Phase::Paused;
                        job.outcome = Some(Outcome::Paused(Pause::new(
                            PauseKind::ResumeFailed,
                            format!("after resume failed: {error}"),
                        )));
                    } else {
                        job.phase = Phase::Ended;
                        job.outcome = Some(Outcome::Error(error.to_string()));
                    }
                    job.ended_ms = Some(crate::service::now());
                }
            }
        }
        self.state
            .duration_history
            .record_settled(job, phase_before);
        let settled =
            job.phase != phase_before && matches!(job.phase, Phase::Ended | Phase::Paused);
        if matches!(job.phase, Phase::Ended | Phase::Paused) {
            job.frozen = false;
            job.pause_requested = false;
            self.state.finish(&JobId::new(id));
        }
        self.record_settled(id)?;
        self.save_observed(id, &(phase_before, fault_before, ends_before))?;
        self.remove_settled_lease(id);
        self.mark_ended(id, phase_before);
        if settled {
            self.publish_settlement();
        }
        self.drop_input_of_ended(id);
        Ok(())
    }

    /// Make the saved terminal state visible before cleanup or more work in this pass.
    pub(crate) fn publish_settlement(&mut self) {
        if let Some(snapshots) = self.list_snapshots.clone() {
            crate::http::publish_list_snapshot(&snapshots, self);
        }
    }

    pub(crate) fn remove_settled_lease(&mut self, id: &str) {
        if let Some(job) = self.state.jobs.get(id) {
            if matches!(job.phase, Phase::Ended | Phase::Paused) {
                if let Some(lease) = &job.lease {
                    self.lease_deadlines.remove(id, lease);
                }
            }
        }
    }

    pub(super) fn mark_ended(&self, id: &str, phase_before: Phase) {
        if phase_before != Phase::Ended
            && self
                .state
                .jobs
                .get(id)
                .is_some_and(|job| job.phase == Phase::Ended)
        {
            eprintln!(
                "phase job={id} name=coordinator_ended ms={}",
                crate::service::now()
            );
        }
    }

    /// Save what observing job `id` changed, at once if it moved the job's phase or fault (the
    /// `before` the observation); usage and level facts wait for the loop's next save.
    pub(super) fn save_observed(
        &mut self,
        id: &str,
        before: &(Phase, Option<String>, usize),
    ) -> Result<()> {
        let job = self.state.jobs.get(id).context("unknown observed job")?;
        let urgent =
            job.phase != before.0 || job.fault != before.1 || job.attempts.len() != before.2;
        if urgent || !self.pending_history.is_empty() {
            self.save_now(crate::service::now(), "poll")
        } else {
            self.unsaved = true;
            Ok(())
        }
    }
}

/// The lines of an ended job's log, counted from its attempt's file.
fn ended_lines(root: &std::path::Path, job: &crate::Job) -> Option<u64> {
    (job.phase == Phase::Ended)
        .then(|| crate::http_logs::count(root, &job.attempt_id()))
        .flatten()
}

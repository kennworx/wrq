//! Attempt cancellation and final settlement.
//! Saves the decision and captured facts before publishing an ended attempt.

use super::{
    attempt_end, checkpoint_end, detailed_mark, detailed_poll_enabled, directory_bytes, docker,
    end_line, fs, is_main, logs, missing_supervisor_facts, needs_stop, phase_mark,
    record_output_error, settle_tla_facts, stop_signal, uses_cap_deadline, Attempt, Container,
    Outcome, PauseKind, Phase, Result, Runner,
};

impl Runner {
    /// Record that the runner is stopping while this attempt runs. Its containers are left alone
    /// (they are siblings and keep running); the next start adopts them, or, if they are gone
    /// (a host stop), ends the attempt `interrupted by a runner stop`. An attempt that has ended keeps the
    /// marker, which nothing reads.
    pub fn note_runner_stop(&self, id: &str) -> Result<()> {
        let mut attempt = self.attempt(id)?;
        attempt.runner_stopped = true;
        self.save(&attempt)
    }

    /// Cancel an active job. Docker sends TERM and, after the host's grace period, KILL. Repeating
    /// cancel on an ended attempt keeps its original outcome.
    pub fn cancel(&self, id: &str) -> Result<Attempt> {
        let mut pending = self.attempt(id)?;
        if pending.phase == Phase::Queued && pending.placement_preparation.is_some() {
            self.end(&mut pending, Outcome::Cancelled)?;
            return Ok(pending);
        }
        if pending.phase != Phase::Ended
            && pending.stop_reason.is_none()
            && self.note_for_poll(id).is_some()
        {
            pending.stop_reason = Some(Outcome::Cancelled);
            self.save(&pending)?;
        }
        let mut attempt = self.poll(id)?;
        if attempt.phase != Phase::Ended {
            self.stop(&mut attempt, Outcome::Cancelled)?;
            if attempt.phase == Phase::Ended {
                self.sampled.samples.finish_job(&attempt.id);
            }
        }
        Ok(attempt)
    }

    pub(crate) fn stop(&self, attempt: &mut Attempt, reason: Outcome) -> Result<()> {
        attempt.phase = Phase::Stopping;
        attempt.stop_reason = Some(reason.clone());
        if attempt.frozen && attempt.expectation.is_some() {
            // A frozen model's CPUs can be lent. Capture its retained facts and let cleanup
            // remove paused containers without ever resuming them.
            self.save(attempt)?;
            if let Some(containers) = self.settlement_inspect(attempt, &reason)? {
                self.complete(attempt, &containers, reason)?;
            }
            return Ok(());
        }
        if matches!(&reason, Outcome::Paused(pause) if pause.kind == PauseKind::Cap) {
            let ids: Vec<String> = if let Some(identities) = &attempt.container_identities {
                identities.iter().map(|item| item.id.clone()).collect()
            } else {
                self.save(attempt)?;
                let id = attempt.id.clone();
                let instance = self.instance.clone();
                let host = self.config.host.clone();
                let Some(containers) = self.cap_inspect(attempt, move || {
                    let ids =
                        docker::owned_ids(&docker::Local, "container", &instance, &host, Some(&id))
                            .map_err(|error| std::io::Error::other(error.to_string()))?;
                    docker::inspect(&ids).map_err(|error| std::io::Error::other(error.to_string()))
                })?
                else {
                    return Ok(());
                };
                let paused: Vec<String> = containers
                    .iter()
                    .filter(|c| c.state.status == "paused")
                    .map(|c| c.id.clone())
                    .collect();
                if !self.cap_unpause(attempt, &paused)? {
                    return Ok(());
                }
                attempt.frozen = false;
                containers.into_iter().map(|c| c.id).collect()
            };
            return self.stop_recorded_cap(attempt, reason, &ids);
        }
        self.thaw(attempt)?;
        self.save(attempt)?;
        let containers = self.inspect(&attempt.id)?;
        let main_signal = stop_signal(attempt, &containers);
        let ids = self.resources(&attempt.id)?;
        if !ids.is_empty() {
            let mut args = docker::words(&[
                "stop",
                "--time",
                &self.config.stop_grace.as_secs().to_string(),
            ]);
            args.extend(ids);
            docker::command(&args)?;
            if main_signal.is_some() {
                attempt.sent_stop_signal = main_signal;
                self.save(attempt)?;
            }
        }
        let containers = self.inspect(&attempt.id)?;
        self.complete(attempt, &containers, reason)
    }

    pub(crate) fn settlement_stop(
        &self,
        attempt: &mut Attempt,
        outcome: &Outcome,
        args: Vec<String>,
    ) -> Result<bool> {
        if uses_cap_deadline(attempt, outcome) {
            self.cap_stop_command(attempt, args)
        } else {
            docker::command(&args)?;
            Ok(true)
        }
    }

    pub(super) fn settlement_inspect(
        &self,
        attempt: &mut Attempt,
        outcome: &Outcome,
    ) -> Result<Option<Vec<Container>>> {
        if uses_cap_deadline(attempt, outcome) {
            self.inspect_legacy_cap(attempt)
        } else {
            self.inspect(&attempt.id).map(Some)
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "settlement keeps outcome precedence together"
    )]
    pub(super) fn complete(
        &self,
        attempt: &mut Attempt,
        containers: &[Container],
        mut outcome: Outcome,
    ) -> Result<()> {
        let running: Vec<String> = containers
            .iter()
            .filter(|c| needs_stop(attempt, c))
            .map(|c| c.id.clone())
            .collect();
        if !running.is_empty() {
            let main_signal = stop_signal(attempt, containers);
            let mut args = docker::words(&[
                "stop",
                "--time",
                &self.config.stop_grace.as_secs().to_string(),
            ]);
            args.extend(running);
            if !self.settlement_stop(attempt, &outcome, args)? {
                return Ok(());
            }
            if main_signal.is_some() {
                attempt.sent_stop_signal = main_signal;
                self.save(attempt)?;
            }
        }
        let Some(settled) = self.settlement_inspect(attempt, &outcome)? else {
            return Ok(());
        };
        self.record_placement_settlement(&attempt.id);
        let detailed = detailed_poll_enabled(attempt.started_at(), crate::clock::now_unix());
        detailed_mark(&attempt.id, "log_capture_begin", detailed);
        let captured = logs::capture(
            attempt,
            &settled,
            &self.job_logs,
            self.config.log_cap,
            self.config.log_retry_interval,
            std::time::Duration::from_secs(30),
        );
        detailed_mark(&attempt.id, "log_capture_end", detailed);
        if !self.finish_log_capture(attempt, captured)? {
            return Ok(());
        }
        if attempt.stop_reason.is_none()
            && matches!(
                outcome,
                Outcome::Passed | Outcome::Failed(_) | Outcome::Timeout
            )
            && settled.iter().any(|c| c.state.oom || c.kernel_oom)
        {
            outcome = Outcome::Oom;
        }
        let mut outputs_complete = true;
        if !(attempt.expectation.is_some() && outcome == Outcome::Cancelled) {
            if let Some(main) = settled.iter().find(|c| is_main(attempt, c)) {
                phase_mark(&attempt.id, "outputs_copy_begin", crate::clock::now_unix());
                let copied = self.outputs(attempt, main);
                phase_mark(&attempt.id, "outputs_copy_end", crate::clock::now_unix());
                if let Err(error) = copied {
                    outputs_complete = record_output_error(attempt, &mut outcome, &error);
                }
            }
        }
        if let Some(expected) = &attempt.expectation {
            attempt.level_facts = crate::series::read_facts(
                &self
                    .directory(&attempt.id)
                    .join("outputs/state/series.facts.jsonl"),
            )?;
            let path = self.directory(&attempt.id).join("outputs/state/facts.json");
            let missing = fs::read(&path);
            let early_failure = if outputs_complete
                && missing
                    .as_ref()
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                && matches!(outcome, Outcome::Passed | Outcome::Failed(_))
            {
                let status = settled
                    .iter()
                    .find(|c| is_main(attempt, c))
                    .map_or(0, |c| c.state.exit_code);
                missing_supervisor_facts(status, &attempt.log)
            } else {
                None
            };
            match missing
                .map_err(crate::Error::from)
                .and_then(|bytes| Ok(serde_json::from_slice::<crate::ExecFacts>(&bytes)?))
            {
                Ok(facts) => {
                    if matches!(outcome, Outcome::Passed | Outcome::Failed(_)) {
                        outcome = settle_tla_facts(&facts, expected, attempt.timeout());
                    }
                    attempt.facts = Some(facts);
                }
                Err(error) if matches!(outcome, Outcome::Passed | Outcome::Failed(_)) => {
                    if let Some((status, note)) = early_failure {
                        attempt
                            .diagnostics
                            .push(format!("supervisor failure: {note}"));
                        outcome = Outcome::Failed(status);
                    } else {
                        let detail = fs::read_to_string(
                            self.directory(&attempt.id)
                                .join("outputs/state/.facts-copy-error"),
                        )
                        .map_or_else(|_| String::new(), |note| format!("; {note}"));
                        outcome = Outcome::Error(format!(
                            "cannot read supervisor facts: {error}{detail}"
                        ));
                    }
                }
                Err(_) => {}
            }
            if !matches!(
                outcome,
                Outcome::Passed
                    | Outcome::Unexpected
                    | Outcome::Cancelled
                    | Outcome::Failed(crate::tla_result::TLA_PARSE_ERROR_EXIT)
            ) {
                attempt.checkpoint = self.keep_checkpoint(attempt, outputs_complete)?;
                // The size is only shown, so a snapshot that cannot be measured never fails the settle.
                attempt.checkpoint_bytes = attempt.checkpoint.as_ref().and_then(|checkpoint| {
                    let path = self.checkpoint_directory(checkpoint).ok()?;
                    directory_bytes(&path).ok()
                });
                let main = settled.iter().find(|c| is_main(attempt, c));
                let (settled_outcome, end) =
                    checkpoint_end(attempt, main, outcome, attempt.checkpoint.is_some());
                outcome = settled_outcome;
                attempt.end = Some(end);
            }
        }
        let main = settled.iter().find(|c| is_main(attempt, c));
        attempt.end = Some(
            attempt
                .end
                .take()
                .unwrap_or_else(|| attempt_end(attempt, main, &outcome)),
        );
        self.end(attempt, outcome)
    }

    pub(crate) fn finish_log_capture(
        &self,
        attempt: &mut Attempt,
        captured: Result<()>,
    ) -> Result<bool> {
        match captured {
            Ok(()) => Ok(true),
            Err(error) => {
                let message = format!("log capture failed: {error}");
                if !attempt.diagnostics.contains(&message) {
                    attempt.diagnostics.push(message);
                }
                Ok(true)
            }
        }
    }

    pub(crate) fn end_failed_start(
        &self,
        attempt: &mut Attempt,
        error: &crate::Error,
        leased: bool,
    ) -> Result<()> {
        self.end(attempt, Outcome::Error(error.to_string()))?;
        if leased && attempt.cleaned {
            self.record_placement_settlement(&attempt.id);
        }
        Ok(())
    }

    pub(crate) fn end(&self, attempt: &mut Attempt, outcome: Outcome) -> Result<()> {
        attempt.phase = Phase::Ended;
        attempt.usage.running_container_ids = None;
        if attempt.end.is_none() {
            attempt.end = Some(attempt_end(attempt, None, &outcome));
        }
        attempt.outcome = Some(outcome);
        let ended = crate::clock::now_unix();
        attempt.ended_ms = Some(ended.as_millis());
        attempt.overload_freeze.close(ended);
        self.save(attempt)?;
        if let Some(end) = &attempt.end {
            eprintln!("{}", end_line(attempt, end));
        }
        phase_mark(&attempt.id, "ended_recorded", crate::clock::now_unix());
        self.cleanup(attempt)
    }
}

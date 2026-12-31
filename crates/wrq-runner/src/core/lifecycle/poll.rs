//! Attempt observation and live resource sampling.
//! Uses retained exit notes and inventory to capture running state or begin settlement.

use super::{
    boot_id, cap_stop_due, decide, detailed_mark, detailed_poll_enabled, docker, fs, is_main, logs,
    now, phase_mark, stats, Attempt, Container, Duration, ExitTrace, IoContext, Outcome, Pause,
    PauseKind, Phase, PollMark, Result, Round, Runner, RUNNING_CAPTURE_BOUND,
    RUNNING_FACTS_COPY_BOUND,
};
use crate::{clock::now_unix, runner::phase_mark_source};

impl Runner {
    /// Observe an attempt, applying its timeout and settling a completed attempt. Ended attempts
    /// are immutable except for repeating cleanup interrupted by a previous runner restart.
    pub fn poll(&self, id: &str) -> Result<Attempt> {
        self.poll_traced(id, &self.round(), "runner")
    }

    pub(super) fn register_waiters(&self, id: &str, containers: &[Container]) {
        for container in containers {
            self.waiters.start(id, &container.id);
        }
    }

    pub(super) fn inspect_from_note(&self, attempt: &Attempt) -> Option<Vec<Container>> {
        if attempt.forgejo_cleanup.is_some() {
            return None;
        }
        let note = self.note_for_poll(&attempt.id)?;
        let container = match docker::inspect_one(&note.container_id) {
            docker::Seen::Present(container) => container,
            docker::Seen::Absent { confirmed } => {
                debug_assert!(confirmed);
                return None;
            }
            docker::Seen::Unknown(error) => {
                drop(error);
                return None;
            }
        };
        if container.state.running {
            return None;
        }
        let mut containers = vec![container];
        self.oom
            .observe(&self.directory(&attempt.id), &mut containers);
        Some(containers)
    }

    pub(super) fn inspect_for_poll(
        &self,
        attempt: &Attempt,
        round: &Round,
        detailed: bool,
    ) -> Result<(Vec<Container>, Option<&'static str>)> {
        if let Some(containers) = self.inspect_from_note(attempt) {
            return Ok((containers, Some("note")));
        }
        Ok((self.inspect_in(&attempt.id, round, detailed)?, None))
    }

    /// [`Runner::poll`] reading Docker through `round`, which the polls of one pass share.
    pub fn poll_in(&self, id: &str, round: &Round) -> Result<Attempt> {
        self.poll_traced(id, round, "coordinator")
    }

    pub(super) fn poll_traced(&self, id: &str, round: &Round, service: &str) -> Result<Attempt> {
        let observed = std::time::Instant::now();
        let result = self.poll_attempt(id, round, service);
        self.record_poll_inventory(id, observed, &result);
        let attempt = result?;
        if attempt.phase == Phase::Ended {
            self.sampled.samples.finish_job(&attempt.id);
        }
        Ok(attempt)
    }

    pub(super) fn record_poll_inventory(
        &self,
        id: &str,
        observed: std::time::Instant,
        result: &Result<Attempt>,
    ) {
        if let Ok(mut inventory) = self.sampled.poll_inventory.lock() {
            inventory
                .retain(|_, entry| entry.observed.elapsed() <= crate::runner::POLL_INVENTORY_AGE);
            if let Some(attempt) = result.as_ref().ok().filter(|a| a.phase == Phase::Running) {
                if let Some(ids) = &attempt.usage.running_container_ids {
                    inventory.insert(
                        id.into(),
                        crate::runner::PollInventory {
                            started: attempt.started_at(),
                            observed,
                            ids: ids.clone(),
                        },
                    );
                    return;
                }
            }
            inventory.remove(id);
        }
    }

    pub(super) fn attempt_for_poll(&self, id: &str) -> Result<Attempt> {
        let mut attempt = self.attempt(id)?;
        if attempt.phase != Phase::Ended {
            if let Err(error) = self.reconcile_freeze(&mut attempt) {
                // A pending CI pause must not prevent one-job from settling or timing out.
                if attempt.forgejo_cleanup.is_none() || attempt.frozen {
                    return Err(error);
                }
                eprintln!("wrq: {id} CI freeze reconciliation: {error}");
            }
        }
        Ok(attempt)
    }

    pub(super) fn poll_attempt(&self, id: &str, round: &Round, service: &str) -> Result<Attempt> {
        let poll_start = now_unix();
        let mut attempt = self.attempt_for_poll(id)?;
        let detailed = detailed_poll_enabled(attempt.started_at(), now_unix());
        detailed_mark(id, "poll_begin", detailed);
        let _mark = PollMark(id, detailed);
        if self.poll_without_inventory(&mut attempt)? {
            return Ok(attempt);
        }
        let inspect_start = now_unix();
        let Some((containers, source)) = self.poll_containers(&mut attempt, round, detailed)?
        else {
            return Ok(attempt);
        };
        self.recover_cap_observation(&mut attempt, &containers)?;
        self.register_waiters(id, &containers);
        let inspect_end = now_unix();
        let (round_start, round_end) = round.times();
        if self.stop_overdue_model(&mut attempt, &containers)? {
            return Ok(attempt);
        }
        let decision = decide(&attempt, &containers, boot_id()? != attempt.boot_id);
        if decision.is_none() {
            if self.stop_pending_attempt(&mut attempt)? {
                return Ok(attempt);
            }
            self.read_running_facts(&mut attempt, &containers)?;
            self.restore_launch_pool(&attempt);
        }
        let log_start = now_unix();
        if !self.capture_running(&mut attempt, &containers, detailed, decision.is_none())? {
            return Ok(attempt);
        }
        let log_end = now_unix();
        if let Some(outcome) = decision {
            if let Some(main) = containers.iter().find(|c| is_main(&attempt, c)) {
                let trace = ExitTrace {
                    id,
                    service,
                    poll_start,
                    round_start,
                    round_end,
                    inspect_start,
                    inspect_end,
                    log_start,
                    log_end,
                };
                trace.emit(main, now_unix);
                for (name, timestamp) in [
                    ("process_started", &main.state.started_at),
                    ("process_exited", &main.state.finished_at),
                ] {
                    if let Ok(time) = chrono::DateTime::parse_from_rfc3339(timestamp) {
                        if let Ok(ms) = u64::try_from(time.timestamp_millis()) {
                            phase_mark(&attempt.id, name, wrq_core::UnixMillis::from_millis(ms));
                        }
                    }
                }
            }
            phase_mark_source(&attempt.id, "exit_seen", now_unix(), source);
            if outcome == Outcome::Oom
                && attempt.oom_reason.is_none()
                && !attempt.usage.containers.is_empty()
            {
                let readings = attempt
                    .usage
                    .containers
                    .iter()
                    .map(|(name, memory)| format!("`{name}` ({})", stats::memory_split(memory)))
                    .collect::<Vec<_>>()
                    .join(", ");
                attempt.oom_reason = Some(format!(
                    "kernel OOM; last sampled container memory: {readings}"
                ));
            }
            self.complete(&mut attempt, &containers, outcome)?;
        } else {
            attempt.phase = Phase::Running;
            // Its containers outlived the runner's stop: the job carries on.
            attempt.runner_stopped = false;
            let copy_started = std::time::Instant::now();
            stats::log_sample_copy(format_args!(
                "stage=attempt job={} start ms={}",
                attempt.id,
                now()
            ));
            let quota = self.sample(&mut attempt, &containers);
            stats::log_sample_copy(format_args!(
                "stage=attempt job={} end elapsed_ms={}",
                attempt.id,
                copy_started.elapsed().as_millis()
            ));
            if let Some(reason) = quota {
                attempt.oom_reason = Some(reason);
                self.stop(&mut attempt, Outcome::Oom)?;
            } else {
                self.save(&attempt)?;
            }
        }
        Ok(attempt)
    }

    pub(super) fn poll_without_inventory(&self, attempt: &mut Attempt) -> Result<bool> {
        if attempt.phase == Phase::Ended {
            self.cleanup(attempt)?;
            return Ok(true);
        }
        if let Some(preparation) = attempt.placement_preparation {
            if preparation == crate::model::PlacementPreparation::Preparing {
                self.end(
                    attempt,
                    Outcome::Error("placement preparation interrupted".into()),
                )?;
            } else if attempt
                .placement_prepare_until_ms
                .is_some_and(|until| now_unix() >= until)
                || attempt.boot_id != boot_id()?
            {
                self.end(
                    attempt,
                    Outcome::Error(
                        "placement preparation expired or interrupted by host restart".into(),
                    ),
                )?;
            }
            return Ok(true);
        }
        self.stop_saved_cap(attempt)
    }

    pub(super) fn poll_containers(
        &self,
        attempt: &mut Attempt,
        round: &Round,
        detailed: bool,
    ) -> Result<Option<(Vec<Container>, Option<&'static str>)>> {
        if attempt.expectation.is_some() {
            self.inspect_cap_poll(attempt, round, detailed)
        } else {
            self.inspect_for_poll(attempt, round, detailed).map(Some)
        }
    }

    pub(super) fn capture_running(
        &self,
        attempt: &mut Attempt,
        containers: &[Container],
        detailed: bool,
        running: bool,
    ) -> Result<bool> {
        if !running {
            return Ok(true);
        }
        detailed_mark(&attempt.id, "log_capture_begin", detailed);
        let captured = logs::capture(
            attempt,
            containers,
            &self.job_logs,
            self.config.log_cap,
            self.config.log_retry_interval,
            RUNNING_CAPTURE_BOUND,
        );
        detailed_mark(&attempt.id, "log_capture_end", detailed);
        self.finish_log_capture(attempt, captured)
    }

    pub(super) fn read_running_facts(
        &self,
        attempt: &mut Attempt,
        containers: &[Container],
    ) -> Result<()> {
        if attempt.expectation.is_some() {
            if let Some(main) = containers
                .iter()
                .find(|c| is_main(attempt, c) && c.state.running)
            {
                let reports = self.directory(&attempt.id).join("series.facts.jsonl");
                let source = format!("{}:/job/state/series.facts.jsonl", main.id);
                if docker::command_within(
                    RUNNING_FACTS_COPY_BOUND,
                    &docker::words(&["cp", &source, &reports.to_string_lossy()]),
                )
                .is_ok()
                {
                    attempt.level_facts = crate::series::read_facts(&reports)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn stop_overdue_model(
        &self,
        attempt: &mut Attempt,
        containers: &[Container],
    ) -> Result<bool> {
        if attempt.expectation.is_some()
            && attempt.stop_reason.is_none()
            && decide(attempt, containers, boot_id()? != attempt.boot_id).is_none()
        {
            if let Some(reason) = self.timeout_backstop(attempt)? {
                self.stop(attempt, reason)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn timeout_backstop(&self, attempt: &Attempt) -> Result<Option<Outcome>> {
        use crate::model::MAX_ATTEMPT_DURATION;

        let cap = attempt.timeout();
        let elapsed = attempt.active_time(now_unix());
        if attempt.expectation.is_none() {
            return Ok((elapsed >= cap).then_some(Outcome::Timeout));
        }
        if attempt.started_ms == 0 {
            return Ok(None);
        }
        let path = self.directory(&attempt.id).join("exec.json");
        let exec: crate::ExecRequest =
            serde_json::from_slice(&fs::read(&path).at("read attempt execution", &path)?)?;
        let grace = if exec.engine == wrq_core::Engine::Tlx && exec.quint.is_none() {
            crate::supervisor::checkpoint_grace(Duration::from_secs(exec.cap_secs))
        } else {
            Duration::ZERO
        };
        // Keep the millisecond counters' saturation limit when adding durations.
        let elapsed =
            (elapsed + Duration::from_millis(exec.prior_running_ms)).min(MAX_ATTEMPT_DURATION);
        let due = if exec.quint.is_some() {
            cap_stop_due(elapsed, cap, self.config.stop_grace)
        } else {
            elapsed >= (cap + grace + Duration::from_mins(1)).min(MAX_ATTEMPT_DURATION)
        };
        Ok(due.then(|| {
            Outcome::Paused(Pause::new(
                PauseKind::Cap,
                format!("at its {}s cap", cap.as_secs()),
            ))
        }))
    }

    /// Take the containers' usage from the readings [`Runner::sample_stats`] kept last. A container
    /// with no reading is no sample; with none at all, the last usage stays. The reason the containers
    /// together passed the job's memory quota, when they did.
    pub(super) fn sample(&self, attempt: &mut Attempt, containers: &[Container]) -> Option<String> {
        let ids: Vec<String> = containers
            .iter()
            .filter(|c| c.state.running)
            .map(|c| c.id.clone())
            .collect();
        let (answers, failure) = self.sampled_job(&attempt.id, &ids);
        attempt.usage.running_container_ids = Some(ids);
        self.sampled.update_writes(attempt);
        attempt.usage.cpu_reading_partial = false;
        if let Some(failure) = failure {
            attempt.usage.cpu_reading_reason = Some(failure.to_owned());
            return None;
        }
        // A partial rate uses the oldest timestamp of the containers that supplied one.
        let cpu_at = answers
            .iter()
            .filter_map(|(_, reading)| reading.cpu_sampled_at)
            .min();
        attempt.usage.cpu_reading_reason = stats::missing_cpu_reason(
            containers
                .iter()
                .filter(|c| c.state.running)
                .map(|c| (c.id.as_str(), c.name.as_str())),
            &answers,
        );
        attempt.usage.cpu_reading_partial =
            cpu_at.is_some() && attempt.usage.cpu_reading_reason.is_some();
        if answers.is_empty() {
            return None;
        }
        let (cpu, memory) = stats::usage(&answers);
        attempt.usage.container_count = Some(containers.len());
        if cpu_at
            > attempt
                .usage
                .cpu_sampled_at_ms
                .map(wrq_core::UnixMillis::from_millis)
        {
            attempt.usage.cpu_sampled_at_ms = cpu_at.map(wrq_core::UnixMillis::as_millis);
            attempt.usage.cpu_millis = cpu;
            attempt.usage.peak_cpu_millis = attempt.usage.peak_cpu_millis.max(cpu);
        }
        attempt.usage.memory = memory;
        attempt.usage.containers =
            stats::container_memory(&answers, containers, attempt.forgejo_cleanup.is_some());
        attempt.usage.peak_memory = attempt.usage.peak_memory.max(memory);
        stats::quota_breach(
            &answers,
            containers,
            attempt.memory_limit,
            attempt.forgejo_cleanup.is_some(),
        )
    }
}

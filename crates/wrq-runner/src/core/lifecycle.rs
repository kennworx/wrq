//! Observe facts, settle once, and clean only labelled resources. Saving the stop reason before
//! signalling containers preserves timeout/cancel outcomes across a runner restart.

use crate::{
    checkpoint::directory_bytes,
    docker::{self, Container, Docker},
    logs,
    model::{Attempt, AttemptEnd, EndReason, Outcome, Phase, Signal},
    pause::{Pause, PauseKind},
    retention::VolumeRemoval,
    round::Round,
    runner::{
        boot_id, detailed_mark, detailed_poll_enabled, now, phase_mark, IoContext, Result, Runner,
    },
    stats,
};
use std::{fs, path::Path, time::Duration};

// This is conditional timing arithmetic, not a scheduler or Docker latency guarantee:
// a 1 s poll interval, 1 s facts copy, 5 s running capture, 1 s timeout rounding,
// 1 s timeout kill allowance, and up to 5 s Docker latency fit below one minute with default 10 s stop
// grace. A configured grace above 30 s voids that claim.
pub(crate) const RUNNING_CAPTURE_BOUND: Duration = Duration::from_secs(5);
pub(crate) const RUNNING_FACTS_COPY_BOUND_SECS: u64 = 1;
pub(crate) const CAP_STOP_ALLOWANCE: Duration = Duration::from_secs(32);

pub(crate) fn cap_stop_due(elapsed: Duration, cap: Duration, grace: Duration) -> bool {
    elapsed >= cap.saturating_add(CAP_STOP_ALLOWANCE.saturating_sub(grace))
}

pub(crate) const COPY_STILL_RUNNING: &str = "copy process still running; partial state retained";

pub(crate) fn uses_cap_deadline(attempt: &Attempt, outcome: &Outcome) -> bool {
    attempt.cap_stop_requested_ms.is_some()
        || matches!(outcome, Outcome::Paused(pause) if pause.kind == PauseKind::Cap)
}

pub(crate) fn exited_before_cap_stop(main: &Container, requested_ms: u64) -> bool {
    // At equal precision the order is unknowable; favour an exit over blaming the cap.
    !main.state.running
        && chrono::DateTime::parse_from_rfc3339(&main.state.finished_at)
            .ok()
            .and_then(|time| u64::try_from(time.timestamp_millis()).ok())
            .is_some_and(|finished| finished <= requested_ms)
}

fn needs_stop(attempt: &Attempt, container: &Container) -> bool {
    container.state.running
        && !(attempt.frozen && attempt.expectation.is_some() && container.state.status == "paused")
}

fn stop_signal(attempt: &Attempt, containers: &[Container]) -> Option<String> {
    let main = containers
        .iter()
        .find(|c| is_main(attempt, c) && c.state.running)?;
    let signal = main
        .config
        .stop_signal
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("SIGTERM");
    (signal.len() <= 16
        && signal
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()))
    .then(|| signal.to_owned())
}

pub(crate) fn attempt_end(
    attempt: &Attempt,
    main: Option<&Container>,
    outcome: &Outcome,
) -> AttemptEnd {
    let reason = match outcome {
        Outcome::Paused(pause) => match pause.kind {
            PauseKind::Cap => EndReason::Cap,
            PauseKind::Requested => EndReason::Paused,
            PauseKind::Interrupted | PauseKind::ResumeFailed => EndReason::Recovered,
        },
        Outcome::Cancelled => EndReason::Cancelled,
        Outcome::Timeout => EndReason::Cap,
        Outcome::Error(reason) if reason == HOST_RESTART || reason == RUNNER_STOP => {
            EndReason::Recovered
        }
        _ if attempt.stop_reason.is_some() => EndReason::StoppedByWrq,
        _ => EndReason::Exited,
    };
    let exit_code = main
        .filter(|c| !c.state.running)
        .map(|c| i64::from(c.state.exit_code));
    let oom_killed = main.is_some_and(|c| c.state.oom || c.kernel_oom);
    let signal = if oom_killed {
        Signal::Named("SIGKILL".into())
    } else if exit_code == Some(0) {
        Signal::None
    } else {
        Signal::Unknown
    };
    let error = main.and_then(|c| {
        let error = &c.state.error;
        if error.is_empty() {
            return None;
        }
        let mut end = error.len().min(200);
        while !error.is_char_boundary(end) {
            end -= 1;
        }
        error.get(..end).map(str::to_owned)
    });
    let id = attempt.id.as_str();
    let number = id
        .split_once('-')
        .filter(|(base, _)| base.len() == 64 && base.bytes().all(|c| c.is_ascii_hexdigit()))
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(0);
    let parse_ms = |s: &str| {
        chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .and_then(|t| u64::try_from(t.timestamp_millis()).ok())
    };
    let active_ms = main
        .and_then(|c| {
            let finished = parse_ms(&c.state.finished_at)?;
            Some(
                finished
                    .saturating_sub(parse_ms(&c.state.started_at)?)
                    .saturating_sub(attempt.overload_freeze.elapsed_ms(finished)),
            )
        })
        .unwrap_or_else(|| attempt.active_ms(now()));
    let ran_s = active_ms / 1000;
    AttemptEnd {
        attempt: number,
        exit_code,
        signal,
        oom_killed,
        error,
        reason,
        ran_s,
        started_at: None,
        ended_at: None,
        waited_s: None,
    }
}

pub(crate) fn end_line(attempt: &Attempt, end: &AttemptEnd) -> String {
    let id = attempt.id.as_str();
    let id = if end.attempt == 0 {
        id
    } else {
        id.rsplit_once('-').map_or(id, |(id, _)| id)
    };
    let signal = match &end.signal {
        Signal::Named(name) => name.as_str(),
        Signal::None => "none",
        Signal::Unknown => "unknown",
    };
    let reason = match end.reason {
        EndReason::Exited => "exited",
        EndReason::Cap => "cap",
        EndReason::Paused => "paused",
        EndReason::StoppedByWrq => "stopped_by_wrq",
        EndReason::Cancelled => "cancelled",
        EndReason::Recovered => "recovered",
    };
    let exit_code = end
        .exit_code
        .map_or_else(|| "none".to_owned(), |code| code.to_string());
    let over = end.ran_s.saturating_sub(attempt.timeout_ms / 1000);
    let suffix = if over > 0 {
        format!(" over_cap_s={over}")
    } else {
        String::new()
    };
    format!("attempt_end job={id} attempt={} exit_code={exit_code} signal={signal} oom_killed={} reason={reason} ran_s={}{suffix}", end.attempt, end.oom_killed, end.ran_s)
}

pub(crate) struct ExitTrace<'a> {
    pub(crate) id: &'a str,
    pub(crate) service: &'a str,
    pub(crate) poll_start: u64,
    pub(crate) round_start: u64,
    pub(crate) round_end: u64,
    pub(crate) inspect_start: u64,
    pub(crate) inspect_end: u64,
    pub(crate) log_start: u64,
    pub(crate) log_end: u64,
}

impl ExitTrace<'_> {
    pub(crate) fn emit(&self, main: &Container, clock: impl FnOnce() -> u64) {
        if let Some(line) = self.line(main, clock) {
            eprintln!("{line}");
        }
    }

    pub(crate) fn line(&self, main: &Container, clock: impl FnOnce() -> u64) -> Option<String> {
        let exited = chrono::DateTime::parse_from_rfc3339(&main.state.finished_at).ok()?;
        let exited = u64::try_from(exited.timestamp_millis()).ok()?;
        let seen = clock();
        if seen.saturating_sub(exited) <= 1_200 {
            return None;
        }
        Some(format!("phase job={} name=late_exit service={} poll_start_ms={} round_start_ms={} round_end_ms={} inspection_ms={} log_capture_ms={} lock_ms=unknown sleep_ms=unknown process_exited_ms={} exit_seen_ms={}", self.id, self.service, self.poll_start, self.round_start, self.round_end, self.inspect_end.saturating_sub(self.inspect_start), self.log_end.saturating_sub(self.log_start), exited, seen))
    }
}

struct PollMark<'a>(&'a str, bool);

impl Drop for PollMark<'_> {
    fn drop(&mut self) {
        detailed_mark(self.0, "poll_end", self.1);
    }
}

pub(crate) fn missing_supervisor_facts(
    status: i32,
    log: &[logs::LogLine],
) -> Option<(i32, String)> {
    let last = log.last().map_or("", |line| line.text.as_str());
    let preparation = log
        .iter()
        .rev()
        .take(20)
        .find(|line| line.text.contains("preparation failed"));
    if status == 0 && preparation.is_none() {
        return None;
    }
    let error = log.iter().find(|line| line.text.starts_with("Error ["));
    let cause = log
        .iter()
        .rev()
        .take(20)
        .find_map(|line| line.text.strip_prefix("error: "));
    let note = if let Some(preparation) = preparation {
        let message = preparation
            .text
            .strip_prefix("wrq: ")
            .unwrap_or(&preparation.text);
        let name = message.split(": exit status").next().unwrap_or(message);
        format!("{name}: {}; {last}", cause.unwrap_or(message))
    } else {
        format!("supervisor exited with status {status}: {last}")
    };
    Some((
        status.max(1),
        format!(
            "{note}{}",
            error.map_or_else(String::new, |line| format!("; {}", line.text))
        ),
    ))
}

/// The reason of a job found gone after the runner was stopped while it ran.
pub const RUNNER_STOP: &str = "interrupted by a runner stop";

/// The reason of a job found gone, with no marker of a runner stop, after the host or Docker
/// restarted while it ran.
pub const HOST_RESTART: &str = "interrupted by a host restart";

const TEARDOWN_WARNING_SECS: u64 = 30;

pub(crate) fn watch_teardown<T>(
    step: &str,
    attempt: &str,
    after: std::time::Duration,
    report: impl FnOnce(String) + Send + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    let (send, receive) = std::sync::mpsc::channel();
    let message =
        format!("teardown step {step} still running after {TEARDOWN_WARNING_SECS} s job={attempt}");
    let watcher = crate::spawn_named("teardown-watch", move || {
        if receive.recv_timeout(after) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            report(message);
        }
    });
    let result = operation();
    let _sent = send.send(());
    let _joined = watcher.join();
    result
}

impl Runner {
    /// Observe an attempt, applying its timeout and settling a completed attempt. Ended attempts
    /// are immutable except for repeating cleanup interrupted by a previous runner restart.
    pub fn poll(&self, id: &str) -> Result<Attempt> {
        self.poll_traced(id, &self.round(), "runner")
    }

    fn register_waiters(&self, id: &str, containers: &[Container]) {
        for container in containers {
            self.waiters.start(id, &container.id);
        }
    }

    fn inspect_from_note(&self, attempt: &Attempt) -> Option<Vec<Container>> {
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

    fn inspect_for_poll(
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

    fn poll_traced(&self, id: &str, round: &Round, service: &str) -> Result<Attempt> {
        let observed = std::time::Instant::now();
        let result = self.poll_attempt(id, round, service);
        self.record_poll_inventory(id, observed, &result);
        let attempt = result?;
        if attempt.phase == Phase::Ended {
            self.sampled.samples.finish_job(&attempt.id);
        }
        Ok(attempt)
    }

    fn record_poll_inventory(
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
                            started_ms: attempt.started_ms,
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

    fn attempt_for_poll(&self, id: &str) -> Result<Attempt> {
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

    fn poll_attempt(&self, id: &str, round: &Round, service: &str) -> Result<Attempt> {
        let poll_start = now();
        let mut attempt = self.attempt_for_poll(id)?;
        let detailed = detailed_poll_enabled(attempt.started_ms, now());
        detailed_mark(id, "poll_begin", detailed);
        let _mark = PollMark(id, detailed);
        if self.poll_without_inventory(&mut attempt)? {
            return Ok(attempt);
        }
        let inspect_start = now();
        let Some((containers, source)) = self.poll_containers(&mut attempt, round, detailed)?
        else {
            return Ok(attempt);
        };
        self.recover_cap_observation(&mut attempt, &containers)?;
        self.register_waiters(id, &containers);
        let inspect_end = now();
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
        let log_start = now();
        if !self.capture_running(&mut attempt, &containers, detailed, decision.is_none())? {
            return Ok(attempt);
        }
        let log_end = now();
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
                trace.emit(main, now);
                for (name, timestamp) in [
                    ("process_started", &main.state.started_at),
                    ("process_exited", &main.state.finished_at),
                ] {
                    if let Ok(time) = chrono::DateTime::parse_from_rfc3339(timestamp) {
                        if let Ok(ms) = u64::try_from(time.timestamp_millis()) {
                            phase_mark(&attempt.id, name, ms);
                        }
                    }
                }
            }
            crate::runner::phase_mark_source(&attempt.id, "exit_seen", now(), source);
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

    fn poll_without_inventory(&self, attempt: &mut Attempt) -> Result<bool> {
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
                .is_some_and(|until| now() >= until)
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

    fn poll_containers(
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

    fn capture_running(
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

    fn inspect_cap_poll(
        &self,
        attempt: &mut Attempt,
        round: &Round,
        detailed: bool,
    ) -> Result<Option<(Vec<Container>, Option<&'static str>)>> {
        let started = attempt.started_ms != 0;
        let note = (started && attempt.forgejo_cleanup.is_none())
            .then(|| self.note_for_poll(&attempt.id))
            .flatten()
            .map(|note| note.container_id);
        let round = round.clone();
        let id = attempt.id.clone();
        let instance = self.instance.clone();
        let host = self.config.host.clone();
        let result = self.cap_inspect(attempt, move || {
            if let Some(note) = note {
                if let docker::Seen::Present(container) = docker::inspect_one(&note) {
                    if !container.state.running {
                        return Ok((vec![container], Some("note")));
                    }
                }
            }
            if started {
                let containers = round.containers_of(&id, detailed);
                if !containers.is_empty() {
                    return Ok((containers, None));
                }
            }
            let ids = docker::owned_ids(&docker::Local, "container", &instance, &host, Some(&id))
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            docker::inspect(&ids)
                .map(|containers| (containers, None))
                .map_err(|error| std::io::Error::other(error.to_string()))
        })?;
        Ok(result.map(|(mut containers, source)| {
            self.oom
                .observe(&self.directory(&attempt.id), &mut containers);
            (containers, source)
        }))
    }

    fn cap_inspect<T: Send + 'static>(
        &self,
        attempt: &mut Attempt,
        call: impl FnOnce() -> std::io::Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        self.cap_call(attempt, "inspect", self.config.docker_call_deadline, call)
    }

    fn cap_call<T: Send + 'static>(
        &self,
        attempt: &mut Attempt,
        operation: &str,
        deadline: Duration,
        call: impl FnOnce() -> std::io::Result<T> + Send + 'static,
    ) -> Result<Option<T>> {
        match crate::bounded::call_with_deadline(deadline, move || {
            docker::set_cap_deadline(deadline);
            call()
        }) {
            Ok(containers) => Ok(Some(containers)),
            Err(error) => {
                let detail = match error {
                    crate::bounded::CallFailed::TimedOut => format!("timed out after {deadline:?}"),
                    crate::bounded::CallFailed::Failed(error) => format!("failed: {error}"),
                };
                logs::append(
                    attempt,
                    vec![logs::LogLine {
                        sequence: 0,
                        newline: true,
                        timestamp_ms: now(),
                        service: "wrq".into(),
                        stream: logs::Stream::Marker,
                        text: format!("docker {operation} {detail}, retrying next poll"),
                    }],
                    0,
                    0,
                    self.config.log_cap,
                )?;
                self.save(attempt)?;
                Ok(None)
            }
        }
    }

    fn cap_stop_command(&self, attempt: &mut Attempt, args: Vec<String>) -> Result<bool> {
        // Docker stop may legitimately wait the whole grace before killing the container.
        let deadline = self
            .config
            .stop_grace
            .saturating_add(self.config.docker_call_deadline);
        Ok(self
            .cap_call(attempt, "stop", deadline, move || {
                docker::command(&args).map_err(|error| std::io::Error::other(error.to_string()))
            })?
            .is_some())
    }

    fn inspect_legacy_cap(&self, attempt: &mut Attempt) -> Result<Option<Vec<Container>>> {
        let identities = attempt
            .container_identities
            .as_ref()
            .filter(|_| attempt.started_ms != 0);
        let ids = if let Some(identities) = identities {
            identities
                .iter()
                .map(|identity| identity.id.clone())
                .collect()
        } else {
            let id = attempt.id.clone();
            let instance = self.instance.clone();
            let host = self.config.host.clone();
            let Some(ids) = self.cap_inspect(attempt, move || {
                docker::owned_ids(&docker::Local, "container", &instance, &host, Some(&id))
                    .map_err(|error| std::io::Error::other(error.to_string()))
            })?
            else {
                return Ok(None);
            };
            ids
        };
        let containers = self.cap_inspect(attempt, move || {
            docker::inspect(&ids).map_err(|error| std::io::Error::other(error.to_string()))
        })?;
        Ok(containers.map(|mut containers| {
            self.oom
                .observe(&self.directory(&attempt.id), &mut containers);
            containers
        }))
    }

    fn stop_saved_cap(&self, attempt: &mut Attempt) -> Result<bool> {
        if let Some(
            reason @ Outcome::Paused(Pause {
                kind: PauseKind::Cap,
                ..
            }),
        ) = attempt.stop_reason.clone()
        {
            self.stop(attempt, reason)?;
            return Ok(true);
        }
        if attempt.phase == Phase::Running
            && attempt.expectation.is_some()
            && attempt.started_ms != 0
            && attempt.stop_reason.is_none()
            && boot_id()? == attempt.boot_id
        {
            if let Some(reason) = self.timeout_backstop(attempt)? {
                self.stop(attempt, reason)?;
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn recover_cap_observation(
        &self,
        attempt: &mut Attempt,
        containers: &[Container],
    ) -> Result<()> {
        if attempt.started_ms == 0 {
            if let Some(started) = containers
                .iter()
                .find(|c| is_main(attempt, c))
                .and_then(|c| chrono::DateTime::parse_from_rfc3339(&c.state.started_at).ok())
                .and_then(|time| u64::try_from(time.timestamp_millis()).ok())
                .filter(|&started| started > 0)
            {
                attempt.started_ms = started;
                self.save(attempt)?;
            }
        }
        Ok(())
    }

    fn stop_pending_attempt(&self, attempt: &mut Attempt) -> Result<bool> {
        let stop = match attempt.stop_reason.clone() {
            Some(reason) => Some(reason),
            None => self.timeout_backstop(attempt)?,
        };
        if let Some(reason) = stop {
            self.stop(attempt, reason)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn read_running_facts(&self, attempt: &mut Attempt, containers: &[Container]) -> Result<()> {
        if attempt.expectation.is_some() {
            if let Some(main) = containers
                .iter()
                .find(|c| is_main(attempt, c) && c.state.running)
            {
                let reports = self.directory(&attempt.id).join("series.facts.jsonl");
                let source = format!("{}:/job/state/series.facts.jsonl", main.id);
                if docker::command_within(
                    RUNNING_FACTS_COPY_BOUND_SECS,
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

    fn stop_overdue_model(&self, attempt: &mut Attempt, containers: &[Container]) -> Result<bool> {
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

    fn timeout_backstop(&self, attempt: &Attempt) -> Result<Option<Outcome>> {
        let elapsed = attempt.active_ms(now());
        if attempt.expectation.is_none() {
            return Ok((elapsed >= attempt.timeout_ms).then_some(Outcome::Timeout));
        }
        if attempt.started_ms == 0 {
            return Ok(None);
        }
        let path = self.directory(&attempt.id).join("exec.json");
        let exec: crate::ExecRequest =
            serde_json::from_slice(&fs::read(&path).at("read attempt execution", &path)?)?;
        let grace = if exec.engine == wrq_core::Engine::Tlx && exec.quint.is_none() {
            u64::try_from(crate::supervisor::checkpoint_grace(exec.cap_secs).as_millis())
                .unwrap_or(u64::MAX)
        } else {
            0
        };
        let elapsed = elapsed.saturating_add(exec.prior_running_ms);
        let due = if exec.quint.is_some() {
            cap_stop_due(
                Duration::from_millis(elapsed),
                Duration::from_millis(attempt.timeout_ms),
                self.config.stop_grace,
            )
        } else {
            elapsed
                >= attempt
                    .timeout_ms
                    .saturating_add(grace)
                    .saturating_add(60_000)
        };
        Ok(due.then(|| {
            Outcome::Paused(Pause::new(
                PauseKind::Cap,
                format!("at its {}s cap", attempt.timeout_ms / 1000),
            ))
        }))
    }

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

    fn cap_unpause(&self, attempt: &mut Attempt, ids: &[String]) -> Result<bool> {
        if ids.is_empty() {
            return Ok(true);
        }
        let mut args = docker::words(&["unpause"]);
        args.extend_from_slice(ids);
        Ok(self
            .cap_call(
                attempt,
                "unpause",
                self.config.docker_call_deadline,
                move || {
                    docker::command(&args).map_err(|error| std::io::Error::other(error.to_string()))
                },
            )?
            .is_some())
    }

    fn unpause_for_cap_stop(&self, attempt: &mut Attempt, ids: &[String]) -> Result<bool> {
        if !attempt.frozen || ids.is_empty() {
            return Ok(true);
        }
        let recorded = ids.to_vec();
        let Some(paused) = self.cap_inspect(attempt, move || {
            let mut paused = Vec::new();
            for id in recorded {
                match docker::inspect_one(&id) {
                    docker::Seen::Present(container) if container.state.status == "paused" => {
                        paused.push(id)
                    }
                    docker::Seen::Present(_) | docker::Seen::Absent { confirmed: true } => {}
                    docker::Seen::Absent { confirmed: false } => {
                        return Err(std::io::Error::other("container absence unconfirmed"))
                    }
                    docker::Seen::Unknown(error) => {
                        return Err(std::io::Error::other(error.to_string()))
                    }
                }
            }
            Ok(paused)
        })?
        else {
            return Ok(false);
        };
        if !self.cap_unpause(attempt, &paused)? {
            return Ok(false);
        }
        attempt.frozen = false;
        self.save(attempt)?;
        Ok(true)
    }

    fn stop_recorded_cap(
        &self,
        attempt: &mut Attempt,
        reason: Outcome,
        ids: &[String],
    ) -> Result<()> {
        let requested_ms = *attempt.cap_stop_requested_ms.get_or_insert_with(now);
        self.save(attempt)?;
        if !self.unpause_for_cap_stop(attempt, ids)? {
            return Ok(());
        }
        if !ids.is_empty() {
            let mut args = docker::words(&[
                "stop",
                "--time",
                &self.config.stop_grace.as_secs().to_string(),
            ]);
            args.extend_from_slice(ids);
            if !self.cap_stop_command(attempt, args)? {
                if !attempt.log.last().is_some_and(|line| {
                    line.text.to_ascii_lowercase().contains("no such container")
                }) {
                    return Ok(());
                }
                let id = attempt.id.clone();
                let instance = self.instance.clone();
                let host = self.config.host.clone();
                let Some(present) = self.cap_inspect(attempt, move || {
                    docker::owned_ids(&docker::Local, "container", &instance, &host, Some(&id))
                        .map_err(|error| std::io::Error::other(error.to_string()))
                })?
                else {
                    return Ok(());
                };
                let remaining: Vec<String> = ids
                    .iter()
                    .filter(|id| present.contains(id))
                    .cloned()
                    .collect();
                if remaining.len() == ids.len() {
                    return Ok(());
                }
                if let Some(identities) = &mut attempt.container_identities {
                    identities.retain(|identity| remaining.contains(&identity.id));
                }
                self.save(attempt)?;
                return self.stop_recorded_cap(attempt, reason, &remaining);
            }
        }
        let ids = ids.to_vec();
        let Some(containers) = self.cap_inspect(attempt, move || {
            docker::inspect(&ids).map_err(|error| std::io::Error::other(error.to_string()))
        })?
        else {
            return Ok(());
        };
        let exited = containers
            .iter()
            .find(|c| is_main(attempt, c))
            .is_some_and(|main| exited_before_cap_stop(main, requested_ms));
        if exited {
            attempt.stop_reason = None;
            if let Some(outcome) = decide(attempt, &containers, false) {
                self.save(attempt)?;
                return self.complete(attempt, &containers, outcome);
            }
            attempt.stop_reason = Some(reason.clone());
        }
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

    fn settlement_inspect(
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
    fn complete(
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
        let detailed = detailed_poll_enabled(attempt.started_ms, now());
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
                phase_mark(&attempt.id, "outputs_copy_begin", now());
                let copied = self.outputs(attempt, main);
                phase_mark(&attempt.id, "outputs_copy_end", now());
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
                        outcome = settle_tla_facts(&facts, expected, attempt.timeout_ms);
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
        let ended = now();
        attempt.ended_ms = Some(ended);
        attempt.overload_freeze.close(ended);
        self.save(attempt)?;
        if let Some(end) = &attempt.end {
            eprintln!("{}", end_line(attempt, end));
        }
        phase_mark(&attempt.id, "ended_recorded", now());
        self.cleanup(attempt)
    }

    pub(crate) fn cleanup(&self, attempt: &mut Attempt) -> Result<()> {
        self.waiters.finish(&attempt.id);
        self.stop_container_api_proxy(&attempt.id);
        if attempt.cleaned {
            self.queue_cpu_quota_removal(&attempt.id)?;
            return self.cleanup_with(&docker::Local, attempt);
        }
        self.cleaning_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(attempt.id.clone());
        if !self.quota_removals.due(&attempt.id) {
            return Ok(());
        }
        phase_mark(&attempt.id, "teardown_begin", now());
        let id = attempt.id.clone();
        let started = std::time::Instant::now();
        let result = watch_teardown(
            "cleanup",
            &id,
            std::time::Duration::from_secs(TEARDOWN_WARNING_SECS),
            |message| eprintln!("wrq: {message}"),
            || {
                if self
                    .placement_settlement(&id)
                    .is_ok_and(|grant| grant.is_some())
                {
                    docker::with_read_deadline(
                        crate::placement_expiry::SETTLEMENT_CLEANUP_BOUND,
                        || self.cleanup_with(&docker::Local, attempt),
                    )
                } else {
                    self.cleanup_with(&docker::Local, attempt)
                }
            },
        );
        eprintln!(
            "wrq: attempt {id}: teardown step cleanup elapsed_ms={} cleaned={}",
            started.elapsed().as_millis(),
            attempt.cleaned
        );
        if result.is_ok() && attempt.cleaned {
            self.cleaning_attempts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&attempt.id);
            phase_mark(&attempt.id, "teardown_end", now());
            self.queue_cpu_quota_removal(&attempt.id)?;
        }
        result
    }

    pub(crate) fn remove_job_image(&self, daemon: &dyn Docker, id: &str) -> Result<bool> {
        let names = self.configured_images()?;
        if !names.is_empty() {
            let protected =
                docker::with_inventory_batch(self.config().image_inspect_batch, || {
                    docker::configured_image_references(&names)
                })?;
            let output = match daemon.inspect("image", id) {
                Ok(output) => output,
                Err(error) if docker::object_missing("image", id, &error) => return Ok(true),
                Err(error) => return Err(error),
            };
            let images = docker::parse_image_inspection(&output.to_string())?;
            if images.iter().any(|image| image.configured(&protected)) {
                return Ok(false);
            }
        }
        daemon.remove_image(id, &self.image_claims())
    }

    /// Remove the job's own resources: those whose inspected labels carry this runner's id, the
    /// job's id and the host, never a declared persistent volume, and an image only when this attempt
    /// built it; then what its processes made, labelled `wrq.ci.run=<job id>` ([`docker::made_by_job`]).
    /// Whatever else the listing returned is left alone.
    pub(crate) fn cleanup_with(&self, daemon: &dyn Docker, attempt: &mut Attempt) -> Result<()> {
        // Losing the Compose client does not stop Docker. As with direct lent create,
        // a changed host boot is required when the create result was never recorded.
        if attempt.placement_preparation.is_some() && !attempt.prepared_create_settled {
            if attempt.boot_id == boot_id()? {
                return Ok(());
            }
            attempt.prepared_create_settled = true;
        }
        self.oom.forget(&self.directory(&attempt.id));
        self.drop_engine_state(attempt)?;
        if attempt.cleaned {
            return Ok(());
        }
        self.cleanup_ci_tasks(attempt)?;
        self.record_log_bytes(attempt)?;
        if !self.remove_attempt_objects(daemon, attempt)? {
            return Ok(());
        }
        self.job_logs.release(&attempt.id)?;
        if let Some(path) = &attempt.scratch_dir {
            let root = path
                .parent()
                .and_then(std::path::Path::parent)
                .and_then(std::path::Path::parent)
                .ok_or_else(|| crate::Error::Invalid("invalid saved scratch directory".into()))?;
            if root
                .join(&self.instance)
                .join(&attempt.project_name)
                .join(&attempt.id)
                != *path
            {
                return Err(crate::Error::Invalid(
                    "invalid saved scratch directory".into(),
                ));
            }
            if self.config.scratch_dir.as_deref() == Some(root) {
                if let Some(scratch) = &self.scratch {
                    scratch.release(&attempt.project_name, &attempt.id)?;
                }
            } else {
                crate::ScratchDirs::new(root, &self.instance)?
                    .release(&attempt.project_name, &attempt.id)?;
            }
        }
        let remaining = docker::owned_ids(
            daemon,
            "image",
            &self.instance,
            &attempt.host,
            Some(&attempt.id),
        )?;
        attempt.built_images.retain(|id| remaining.contains(id));
        // Lease settlement still includes the quota slice. Other attempts publish Docker
        // cleanup now and retire the slice independently, using its saved marker.
        if self.has_cpu_quota_marker(&attempt.id)?
            && (attempt.placement_preparation.is_some() || self.has_placement_grant(&attempt.id)?)
            && !self.remove_cpu_quota(&attempt.id)?
        {
            return Ok(());
        }
        self.release_prepared_claim(attempt)?;
        self.publish_cleaned(attempt)
    }

    fn publish_cleaned(&self, attempt: &mut Attempt) -> Result<()> {
        attempt.cleaned = true;
        attempt.written_bytes = self.sampled.update_writes(attempt);
        if let Err(error) = self.save(attempt) {
            attempt.cleaned = false;
            return Err(error);
        }
        self.sampled.finish(&attempt.id);
        Ok(())
    }

    fn record_log_bytes(&self, attempt: &mut Attempt) -> Result<()> {
        if let Some(bytes) = attempt
            .log_bytes
            .map_or_else(|| self.job_logs.bytes(&attempt.id), |_| Ok(None))
            .unwrap_or_else(|error| {
                attempt
                    .diagnostics
                    .push(format!("engine log size unavailable: {error}"));
                None
            })
        {
            // Persist before the engine's removal can unlink the files.
            attempt.log_bytes = Some(bytes);
            self.save(attempt)?;
        }
        Ok(())
    }

    /// Tear down owned containers, networks, and non-persistent volumes for a missing attempt
    /// record (`runner-cancel` when `attempts.sqlite` / `state.json` is absent). Never removes
    /// persistent volumes (`wrq.persistent=true`) or images. Returns `Ok(false)` when a volume
    /// removal is deferred and must be retried.
    pub fn cleanup_recordless(&self, id: &str) -> Result<bool> {
        self.cleanup_recordless_with(&docker::Local, id)
    }

    pub(crate) fn cleanup_recordless_with(&self, daemon: &dyn Docker, id: &str) -> Result<bool> {
        crate::runner::valid_id(id)?;
        self.waiters.finish(id);
        self.stop_container_api_proxy(id);
        self.oom.forget(&self.directory(id));
        let (instance, host, job) = (&self.instance, &self.config.host, Some(id));
        for kind in ["container", "network", "volume"] {
            for (object_id, labels) in docker::owned_objects(daemon, kind, instance, host, job)? {
                if kind == "volume"
                    && labels
                        .get("wrq.persistent")
                        .is_some_and(|value| value == "true")
                {
                    continue;
                }
                if kind == "volume" {
                    if self.remove_named_volume(daemon, &object_id, |current| {
                        Ok(docker::labels_of("volume", current) == labels)
                    })? == VolumeRemoval::Deferred
                    {
                        return Ok(false);
                    }
                } else {
                    daemon.remove(kind, &object_id)?;
                }
            }
        }
        if !self.remove_job_made_objects(daemon, id)? {
            return Ok(false);
        }
        self.job_logs.release(id)?;
        Ok(true)
    }

    // False means a volume is still present and must not lose its backing directory.
    fn remove_attempt_objects(&self, daemon: &dyn Docker, attempt: &mut Attempt) -> Result<bool> {
        let (instance, host, job) = (&self.instance, &attempt.host, Some(attempt.id.as_str()));
        for kind in ["container", "network", "volume", "image"] {
            for (id, labels) in docker::owned_objects(daemon, kind, instance, host, job)? {
                if kind == "volume"
                    && labels
                        .get("wrq.persistent")
                        .is_some_and(|value| value == "true")
                {
                    continue;
                }
                if kind == "image" {
                    if attempt.built_images.contains(&id) && self.remove_job_image(daemon, &id)? {
                        attempt.diagnostics.push(format!("removed image {id}"));
                        attempt.built_images.retain(|image| image != &id);
                    }
                } else if kind == "volume" {
                    if self.remove_named_volume(daemon, &id, |current| {
                        Ok(docker::labels_of("volume", current) == labels)
                    })? == VolumeRemoval::Deferred
                    {
                        return Ok(false);
                    }
                } else {
                    daemon.remove(kind, &id)?;
                }
            }
        }
        self.remove_job_made_objects(daemon, &attempt.id)
    }

    // What the job's own processes made (a CI job's tests) is not this runner's: containers first.
    fn remove_job_made_objects(&self, daemon: &dyn Docker, id: &str) -> Result<bool> {
        for kind in ["container", "network", "volume"] {
            for object_id in docker::made_by_job(daemon, kind, id)? {
                if kind == "volume" {
                    if self.remove_named_volume(daemon, &object_id, |current| {
                        Ok(docker::job_made(&docker::labels_of("volume", current), id))
                    })? == VolumeRemoval::Deferred
                    {
                        return Ok(false);
                    }
                } else {
                    daemon.remove(kind, &object_id)?;
                }
            }
        }
        Ok(true)
    }

    /// An ended model check keeps the small files of its copied state directory (engine log,
    /// facts, series) and drops the engine's own directories: a checkpoint to resume from was
    /// published apart from them, so they only hold the disk. Repeating this is harmless, which
    /// lets maintenance catch an attempt that ended before this ran.
    fn drop_engine_state(&self, attempt: &Attempt) -> Result<()> {
        if attempt.expectation.is_none() || attempt.phase != Phase::Ended {
            return Ok(());
        }
        if attempt
            .diagnostics
            .iter()
            .any(|item| item.contains(COPY_STILL_RUNNING))
        {
            return Ok(());
        }
        let state = self.directory(&attempt.id).join("outputs/state");
        let entries = match fs::read_dir(&state) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    pub(super) fn outputs(&self, attempt: &Attempt, main: &Container) -> Result<()> {
        let root = self.directory(&attempt.id).join("outputs");
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        for path in &attempt.outputs {
            let target = root.join(path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let working = Path::new("/").join(main.config.working_dir.trim_start_matches('/'));
            let source_path = working.join(path);
            let source = format!("{}:{}", main.id, source_path.display());
            let args = docker::words(&["cp", &source, &target.to_string_lossy()]);
            if source_path == Path::new("/job/state") {
                let mut over_limit = || {
                    let bytes = if target.is_dir() {
                        directory_bytes(&target)?
                    } else {
                        match fs::metadata(&target) {
                            Ok(metadata) => metadata.len(),
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
                            Err(error) => return Err(error),
                        }
                    };
                    Ok(bytes > self.config.state_copy_max_bytes)
                };
                phase_mark(&attempt.id, "state_copy_begin", now());
                let copied = if attempt.expectation.is_some() {
                    crate::state_select::copy_with_delays(
                        &source,
                        &root,
                        self.config.state_copy_max_bytes,
                        self.config.state_copy_timeout,
                        self.config.state_copy_retry_delays,
                    )
                } else {
                    docker::command_reaped(
                        &args,
                        self.config.state_copy_timeout,
                        self.config.state_copy_poll,
                        &mut over_limit,
                    )
                    .map(|_| ())
                };
                phase_mark(&attempt.id, "state_copy_end", now());
                match copied {
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::TimedOut | std::io::ErrorKind::FileTooLarge
                        ) =>
                    {
                        let unreaped = matches!(error.get_ref(), Some(cause) if cause.is::<crate::bounded::Unreaped>() || cause.downcast_ref::<crate::bounded::OverLimit>().is_some_and(|limit| limit.unreaped));
                        if !unreaped {
                            if target.is_dir() {
                                fs::remove_dir_all(&target)?;
                            } else if target.exists() {
                                fs::remove_file(&target)?;
                            }
                        }
                        let limit = self.config.state_copy_max_bytes / (1024 * 1024 * 1024);
                        let secs = self.config.state_copy_timeout.as_secs();
                        let reason = if error.kind() == std::io::ErrorKind::FileTooLarge {
                            format!("over {limit} GiB")
                        } else {
                            format!("over the {secs} s limit")
                        };
                        return Err(crate::Error::Docker(format!(
                            "state not kept: {reason}{}",
                            if unreaped {
                                "; copy process still running; partial state retained"
                            } else {
                                ""
                            }
                        )));
                    }
                    Err(error) => return Err(error.into()),
                    Ok(_) => {}
                }
            } else {
                docker::command(&args)?;
            }
        }
        Ok(())
    }

    /// Take the containers' usage from the readings [`Runner::sample_stats`] kept last. A container
    /// with no reading is no sample; with none at all, the last usage stays. The reason the containers
    /// together passed the job's memory quota, when they did.
    fn sample(&self, attempt: &mut Attempt, containers: &[Container]) -> Option<String> {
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
            .filter_map(|(_, reading)| reading.cpu_sampled_at_ms)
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
        if cpu_at > attempt.usage.cpu_sampled_at_ms {
            attempt.usage.cpu_sampled_at_ms = cpu_at;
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

pub(crate) fn record_output_error(
    attempt: &mut Attempt,
    outcome: &mut Outcome,
    error: &crate::Error,
) -> bool {
    let no_recoverable = matches!(error, crate::Error::Io(error) if error.kind() == std::io::ErrorKind::NotFound && error.to_string() == "no recoverable state");
    attempt.diagnostics.push(error.to_string());
    if !no_recoverable && *outcome == Outcome::Passed {
        *outcome = Outcome::Error(error.to_string());
    }
    no_recoverable
}

pub(crate) fn is_main(attempt: &Attempt, container: &Container) -> bool {
    container.config.labels.get("com.docker.compose.service") == Some(&attempt.service)
}

/// Settle a TLA/Quint attempt from supervisor `facts`, letting clean simulation time-cap stops
/// settle as normal verdicts rather than checkpoint pauses.
pub(crate) fn settle_tla_facts(
    facts: &crate::ExecFacts,
    expected: &wrq_core::Expectation,
    timeout_ms: u64,
) -> Outcome {
    if !facts.cap_exhausted {
        return crate::settle_tla(facts.exit_status, expected, &facts.tla);
    }
    if facts.simulate_capped && facts.pause_kind == Some(crate::PauseKind::Cap) {
        let synthetic_exit = if facts.tla.out_of_memory {
            None
        } else if facts.tla.errors.is_empty() {
            Some(0)
        } else {
            Some(12)
        };
        return crate::settle_tla(synthetic_exit, expected, &facts.tla);
    }
    Outcome::Paused(cap_stop(facts, timeout_ms))
}

/// The pause of a supervisor that stopped the engine at a checkpoint. Facts from before the kind
/// was recorded give it by their text.
pub(crate) fn cap_stop(facts: &crate::ExecFacts, timeout_ms: u64) -> Pause {
    let text = facts
        .cap_reason
        .clone()
        .unwrap_or_else(|| format!("at its {}s cap", timeout_ms / 1000));
    let mut pause = Pause::from(text);
    if let Some(kind) = facts.pause_kind {
        pause.kind = kind;
    }
    pause
}

/// Preserve the attempt's decision before checkpoint settlement can turn it into a fault.
pub(crate) fn checkpoint_end(
    attempt: &Attempt,
    main: Option<&Container>,
    outcome: Outcome,
    kept: bool,
) -> (Outcome, AttemptEnd) {
    let end = attempt_end(attempt, main, &outcome);
    (with_checkpoint(outcome, kept), end)
}

/// What a model check's non-final `outcome` becomes once it is known whether a complete
/// checkpoint was kept: a job lost to a host restart or a runner stop is paused (resumable), and a
/// cap pause that kept none is a fault.
pub(crate) fn with_checkpoint(outcome: Outcome, kept: bool) -> Outcome {
    match outcome {
        Outcome::Error(reason) if kept && (reason == HOST_RESTART || reason == RUNNER_STOP) => {
            Outcome::Paused(Pause::new(PauseKind::Interrupted, reason))
        }
        // A disk cap stop names the cap and the size reached, which an error must keep.
        Outcome::Paused(pause) if !kept && pause.is_disk_cap() => {
            let reached = pause.text.split("; ").next().unwrap_or_default();
            Outcome::Error(format!("{reached}; no complete checkpoint was retained"))
        }
        Outcome::Paused(_) if !kept => {
            Outcome::Error("cap reached but no complete checkpoint was retained".into())
        }
        other => other,
    }
}

/// The outcome of an attempt whose containers are gone: `otherwise` as an error, unless the runner
/// was stopped while it ran, which is the truer reason.
fn lost(attempt: &Attempt, otherwise: &str) -> Outcome {
    Outcome::Error(if attempt.runner_stopped {
        RUNNER_STOP.into()
    } else {
        otherwise.into()
    })
}

pub(crate) fn decide(
    attempt: &Attempt,
    containers: &[Container],
    rebooted: bool,
) -> Option<Outcome> {
    if rebooted {
        return Some(lost(attempt, HOST_RESTART));
    }
    if let Some(reason) = &attempt.stop_reason {
        return containers
            .iter()
            .all(|c| !c.state.running)
            .then(|| reason.clone());
    }
    let Some(main) = containers.iter().find(|c| is_main(attempt, c)) else {
        // Its containers existed once a start completed (`Running`), so their absence is a restart
        // of the host or of Docker; a start that was cut off never created them.
        let otherwise = if attempt.phase == Phase::Running {
            HOST_RESTART
        } else {
            "attempt container missing or start interrupted"
        };
        return Some(lost(attempt, otherwise));
    };
    if containers.iter().any(|c| c.state.oom || c.kernel_oom) {
        return Some(Outcome::Oom);
    }
    if let Some(fault) = containers.iter().find(|c| !c.state.error.is_empty()) {
        return Some(Outcome::Error(fault.state.error.clone()));
    }
    if main.state.running {
        return None;
    }
    let finished = chrono::DateTime::parse_from_rfc3339(&main.state.finished_at).ok();
    // Podman briefly reports a completed container as stopped. Require a real start
    // (not the runtime's year-one zero timestamp) and a later finish; Running above
    // keeps a live container from being settled even if its timestamps are stale.
    let stopped = main.state.status == "stopped"
        && chrono::DateTime::parse_from_rfc3339(&main.state.started_at)
            .ok()
            .zip(finished)
            .is_some_and(|(start, end)| start.timestamp() > 0 && end > start);
    if !matches!(main.state.status.as_str(), "exited" | "dead") && !stopped {
        return Some(Outcome::Error("attempt start interrupted".into()));
    }
    let finished = finished.and_then(|time| u64::try_from(time.timestamp_millis()).ok());
    if attempt.expectation.is_none()
        && finished.is_some_and(|time| attempt.active_ms(time) > attempt.timeout_ms)
    {
        return Some(Outcome::Timeout);
    }
    Some(if main.state.exit_code == 0 {
        Outcome::Passed
    } else {
        Outcome::Failed(main.state.exit_code)
    })
}

pub(crate) fn scaled(number: &str, factor: u64) -> u64 {
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let decimal = 10_u64.saturating_pow(u32::try_from(fraction.len()).unwrap_or(u32::MAX));
    whole
        .parse::<u64>()
        .unwrap_or(0)
        .saturating_mul(factor)
        .saturating_add(fraction.parse::<u64>().unwrap_or(0).saturating_mul(factor) / decimal)
}

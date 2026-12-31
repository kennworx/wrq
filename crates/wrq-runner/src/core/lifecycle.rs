//! Observe facts, settle once, and clean only labelled resources. Saving the stop reason before
//! signalling containers preserves timeout/cancel outcomes across a runner restart.

mod cap;
mod cleanup;
mod poll;
mod settle;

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
use wrq_core::UnixMillis;

// This is conditional timing arithmetic, not a scheduler or Docker latency guarantee:
// a 1 s poll interval, 1 s facts copy, 5 s running capture, 1 s timeout rounding,
// 1 s timeout kill allowance, and up to 5 s Docker latency fit below one minute with default 10 s stop
// grace. A configured grace above 30 s voids that claim.
pub(crate) const RUNNING_CAPTURE_BOUND: Duration = Duration::from_secs(5);
pub(crate) const RUNNING_FACTS_COPY_BOUND: Duration = Duration::from_secs(1);
pub(crate) const CAP_STOP_ALLOWANCE: Duration = Duration::from_secs(32);

pub(crate) fn cap_stop_due(elapsed: Duration, cap: Duration, grace: Duration) -> bool {
    elapsed >= cap.saturating_add(CAP_STOP_ALLOWANCE.saturating_sub(grace))
}

pub(crate) const COPY_STILL_RUNNING: &str = "copy process still running; partial state retained";

pub(crate) fn uses_cap_deadline(attempt: &Attempt, outcome: &Outcome) -> bool {
    attempt.cap_stop_requested_ms.is_some()
        || matches!(outcome, Outcome::Paused(pause) if pause.kind == PauseKind::Cap)
}

pub(crate) fn exited_before_cap_stop(main: &Container, requested: UnixMillis) -> bool {
    // At equal precision the order is unknowable; favour an exit over blaming the cap.
    !main.state.running
        && chrono::DateTime::parse_from_rfc3339(&main.state.finished_at)
            .ok()
            .and_then(|time| u64::try_from(time.timestamp_millis()).ok())
            .is_some_and(|finished| UnixMillis::from_millis(finished) <= requested)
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
    let parse_time = |s: &str| {
        chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .and_then(|t| u64::try_from(t.timestamp_millis()).ok())
            .map(UnixMillis::from_millis)
    };
    let active = main
        .and_then(|c| {
            let finished = parse_time(&c.state.finished_at)?;
            Some(
                finished
                    .saturating_duration_since(parse_time(&c.state.started_at)?)
                    .saturating_sub(attempt.overload_freeze.elapsed_at(finished)),
            )
        })
        .unwrap_or_else(|| attempt.active_time(crate::clock::now_unix()));
    let ran_s = active.as_secs();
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
    let over = end.ran_s.saturating_sub(attempt.timeout().as_secs());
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
    pub(crate) poll_start: UnixMillis,
    pub(crate) round_start: UnixMillis,
    pub(crate) round_end: Option<UnixMillis>,
    pub(crate) inspect_start: UnixMillis,
    pub(crate) inspect_end: UnixMillis,
    pub(crate) log_start: UnixMillis,
    pub(crate) log_end: UnixMillis,
}

impl ExitTrace<'_> {
    pub(crate) fn emit(&self, main: &Container, clock: impl FnOnce() -> UnixMillis) {
        if let Some(line) = self.line(main, clock) {
            eprintln!("{line}");
        }
    }

    pub(crate) fn line(
        &self,
        main: &Container,
        clock: impl FnOnce() -> UnixMillis,
    ) -> Option<String> {
        let exited = chrono::DateTime::parse_from_rfc3339(&main.state.finished_at).ok()?;
        let exited = UnixMillis::from_millis(u64::try_from(exited.timestamp_millis()).ok()?);
        let seen = clock();
        if seen.saturating_duration_since(exited) <= Duration::from_millis(1_200) {
            return None;
        }
        Some(format!("phase job={} name=late_exit service={} poll_start_ms={} round_start_ms={} round_end_ms={} inspection_ms={} log_capture_ms={} lock_ms=unknown sleep_ms=unknown process_exited_ms={} exit_seen_ms={}",
            self.id,
            self.service,
            self.poll_start.as_millis(),
            self.round_start.as_millis(),
            self.round_end.map_or(0, UnixMillis::as_millis),
            self.inspect_end.saturating_duration_since(self.inspect_start).as_millis(),
            self.log_end.saturating_duration_since(self.log_start).as_millis(),
            exited.as_millis(),
            seen.as_millis(),
        ))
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
    timeout: Duration,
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
    Outcome::Paused(cap_stop(facts, timeout))
}

/// The pause of a supervisor that stopped the engine at a checkpoint. Facts from before the kind
/// was recorded give it by their text.
pub(crate) fn cap_stop(facts: &crate::ExecFacts, timeout: Duration) -> Pause {
    let text = facts
        .cap_reason
        .clone()
        .unwrap_or_else(|| format!("at its {}s cap", timeout.as_secs()));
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
        && finished.is_some_and(|time| {
            attempt.active_time(UnixMillis::from_millis(time)) > attempt.timeout()
        })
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

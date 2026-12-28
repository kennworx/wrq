//! Job outcome explanations and recovery advice.
//! Renders pause, memory and checker results from retained job facts.

use super::Outcome;

pub(crate) fn job_explanation(job: &wrq_manager::Job, outcome: &Outcome) -> String {
    let reading = quota_reason(job).filter(|reason| reason.starts_with("kernel OOM;"));
    let explanation = explain_outcome(
        job,
        outcome,
        quota_reason(job).filter(|_| reading.is_none()),
    );
    if let (Outcome::Oom, Some(reading)) = (outcome, reading) {
        format!("{explanation}; {reading}")
    } else {
        explanation
    }
}

pub(crate) fn explain_outcome(
    job: &wrq_manager::Job,
    outcome: &Outcome,
    reason: Option<&str>,
) -> String {
    if let (Outcome::Oom, Some(reason)) = (outcome, reason) {
        let cap = job
            .progress
            .as_ref()
            .and_then(|progress| progress.memory_cap);
        return cap.map_or_else(
            || format!("oom: {reason}"),
            |cap| format!("oom: {reason}; {}", cap.cap_note()),
        );
    }
    let size = match job.size.unwrap_or(wrq_core::Size::Small) {
        wrq_core::Size::Small => Some("medium"),
        wrq_core::Size::Medium => Some("big"),
        wrq_core::Size::Big => None,
    };
    // TLC recovers only with the threads that wrote its checkpoint, so a bigger size is no help.
    let tlc = job.checkpoint_workers;
    let size = size.filter(|_| tlc.is_none());
    let workers = tlc.map_or_else(
        || "it runs one worker per CPU of its size".into(),
        |cpus| format!("it continues with {cpus} workers, the count its TLC checkpoint fixes"),
    );
    match outcome {
        Outcome::Paused(pause) => job.pause_next_steps(pause).join("\n  "),
        Outcome::Oom if job.tla.is_some() => {
            let options = size.map_or_else(
                || "--memory <higher>".into(),
                |size| format!("--size {size}"),
            );
            if job.checkpoint.is_some() {
                format!(
                    "oom: killed at its memory limit; resume with wrq tla resume {} {options}; {workers}",
                    job.id
                )
            } else {
                format!("oom: killed at its memory limit; no kept checkpoint; resubmit with wrq submit {} {options}", job.name)
            }
        }
        Outcome::Passed => "passed (exit 0)".into(),
        Outcome::Unexpected => {
            let expected = match &job.expectation {
                Some(wrq_core::Expectation::Pass) => "all properties to pass".into(),
                Some(wrq_core::Expectation::Fail(name)) => format!("{name} to be violated"),
                None => return "unexpected result (exit 1)".into(),
            };
            let observed = job
                .attempt
                .as_ref()
                .and_then(|attempt| attempt.facts.as_ref())
                .map_or_else(
                    || "checker result unavailable".into(),
                    |facts| {
                        facts
                            .tla
                            .errors
                            .first()
                            .and_then(|line| line.lines().next())
                            .map_or_else(
                                || {
                                    if facts.exit_status == Some(0) {
                                        "checker passed".into()
                                    } else {
                                        "checker reported a different result".into()
                                    }
                                },
                                str::to_owned,
                            )
                    },
                );
            format!("unexpected result: expected {expected}; {observed} (exit 1)")
        }
        Outcome::Failed(wrq_runner::TLA_PARSE_ERROR_EXIT) if job.tla.is_some() => {
            "parse or semantic error (exit 65)".into()
        }
        Outcome::Failed(code) => {
            let near_unfreeze = job
                .ended_ms
                .zip(
                    job.attempt
                        .as_ref()
                        .and_then(|a| a.overload_freeze.as_ref()),
                )
                .is_some_and(|(ended, freeze)| freeze.recently_unfrozen(ended));
            let note = if near_unfreeze {
                "; within a minute of an overload unfreeze"
            } else {
                ""
            };
            format!("failed (exit {code}){note}")
        }
        Outcome::Oom => job
            .progress
            .as_ref()
            .and_then(|progress| progress.memory_cap)
            .map_or_else(
                || "oom: killed at its memory limit; resubmit with a higher limit".into(),
                |cap| format!("oom: {}", cap.oom_reason()),
            ),
        Outcome::Timeout => "timeout: reached its time cap".into(),
        Outcome::Cancelled => "cancelled".into(),
        Outcome::Error(reason) => format!("error: {reason}"),
    }
}

/// Why the job's containers together passed its memory quota, when that ended it.
fn quota_reason(job: &wrq_manager::Job) -> Option<&str> {
    job.attempt.as_ref()?.oom_reason.as_deref()
}

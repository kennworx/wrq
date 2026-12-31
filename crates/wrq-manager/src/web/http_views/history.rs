//! Renders history and filters public job records.
//! Shares the same outcome names and resource units as live views.
use super::job;
use crate::{Job, State};
use anyhow::Result;
use serde_json::{json, Value};
use wrq_runner::{PauseKind, Phase};

pub(crate) fn history(
    state: &State,
    host: &str,
    query: &std::collections::BTreeMap<String, String>,
    from: u64,
    to: u64,
    (offset, limit): (usize, usize),
) -> Result<Value> {
    let records = state
        .jobs
        .values()
        .filter(|job| job.phase == Phase::Ended)
        .filter(|job| {
            let time = job
                .ended_ms
                .or_else(|| job.attempt.as_ref().and_then(|attempt| attempt.ended_ms))
                .unwrap_or(job.submitted_ms);
            time >= from && time <= to
        })
        .map(|job| job_record_for_history(state, job, host))
        .collect::<Result<Vec<_>>>()?;
    let mut records = matching(records, query);
    // Newest first, the id breaking a tie, so that a page is the same page on every read.
    records.sort_by(|a, b| {
        fn key(record: &Value) -> (&str, Option<&str>) {
            (
                record
                    .get("ended_at")
                    .and_then(Value::as_str)
                    .unwrap_or("1970-01-01T00:00:00.000Z"),
                record.get("id").and_then(Value::as_str),
            )
        }
        // Fixed-width UTC text orders exactly like the underlying timestamps.
        key(b).cmp(&key(a))
    });
    let total = records.len();
    let jobs: Vec<Value> = records.into_iter().skip(offset).take(limit).collect();
    Ok(json!({"total":total, "jobs":jobs}))
}

/// What a TLA or Quint check that passed was expected to find, in words: `None` when it expected a clean pass,
/// or did not pass. A Quint job names the property its job file declared (`must_fail`), not the generated checker
/// property (`q_inv_<name>`) the expectation holds.
pub(crate) fn expected_text(job: &Job, quint: Option<&wrq_core::QuintJob>) -> Option<String> {
    match (&job.outcome, &job.expectation) {
        (Some(wrq_runner::Outcome::Passed), Some(wrq_core::Expectation::Fail(property))) => {
            let property = quint
                .and_then(|declaration| declaration.must_fail.as_deref())
                .unwrap_or(property);
            Some(if property == "deadlock" {
                "a deadlock is reached".to_owned()
            } else {
                format!("{property} is violated")
            })
        }
        _ => None,
    }
}

#[cfg(test)]
pub(crate) fn filter_records(
    records: Vec<Value>,
    query: &std::collections::BTreeMap<String, String>,
) -> Value {
    Value::Array(matching(records, query))
}

fn matching(records: Vec<Value>, query: &std::collections::BTreeMap<String, String>) -> Vec<Value> {
    records
        .into_iter()
        .filter(|record| {
            [
                ("project", &record["source"]["project"]),
                ("worktree", &record["source"]["worktree"]),
                ("kind", &record["kind"]),
                ("outcome", &record["outcome"]),
            ]
            .into_iter()
            .all(|(key, value)| {
                query
                    .get(key)
                    .is_none_or(|filter| value.as_str() == Some(filter.as_str()))
            })
        })
        .collect()
}

fn job_record_for_history(state: &State, item: &Job, host: &str) -> Result<Value> {
    let mut value = job(state, item, host, false)?;
    value["peak_mem_gib"] = json!(item
        .attempt
        .as_ref()
        .map_or(0.0, |attempt| gib(attempt.usage.peak_memory)));
    Ok(value)
}

/// The job's phase, except that a frozen or held job says so.
pub(super) fn job_state(job: &Job) -> &'static str {
    match job.reported_phase() {
        Phase::Running if job.frozen => "frozen",
        Phase::Queued if job.held.is_some() => "held",
        other => phase(other),
    }
}

fn phase(phase: Phase) -> &'static str {
    match phase {
        Phase::Queued => "queued",
        Phase::Running => "running",
        Phase::Stopping => "stopping",
        Phase::Paused => "paused",
        Phase::Ended => "ended",
    }
}

/// An outcome's name as the API and `wrq tla runs` show it: `passed`, `timeout`, `error`, ...
pub fn outcome(outcome: &wrq_runner::Outcome) -> &'static str {
    use wrq_runner::Outcome;
    match outcome {
        Outcome::Passed => "passed",
        Outcome::Unexpected => "unexpected",
        Outcome::Failed(_) => "failed",
        Outcome::Oom => "oom",
        Outcome::Timeout => "timeout",
        Outcome::Cancelled => "cancelled",
        Outcome::Paused(_) => "paused",
        Outcome::Error(_) => "error",
    }
}

/// An outcome's name where a pause and a stop at the cap are counted apart (`wrq tla runs
/// --outcome`, the stats answer and its `outcome` filter): `at_cap` for a cap stop, else the
/// name `outcome` gives. The job record keeps `paused` for both, with the kind in `pause`.
pub fn outcome_counted(outcome: &wrq_runner::Outcome) -> &'static str {
    match outcome {
        wrq_runner::Outcome::Paused(pause) if pause.kind == PauseKind::Cap => "at_cap",
        other => self::outcome(other),
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "display units do not require byte precision"
)]
pub(crate) fn gib(bytes: u64) -> f64 {
    bytes as f64 / 1_073_741_824.0
}

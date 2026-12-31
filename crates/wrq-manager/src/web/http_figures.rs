//! Resource figures for a job detail response.
use crate::run_figures::{self, AttemptWindow, FiguresKey};
use crate::sample_store::{SampleStore, StoreError};
use serde_json::{json, Value};

pub(crate) struct Input {
    job: String,
    key: Option<FiguresKey>,
    settled_freeze: Option<(u64, u64)>,
    attempts: Vec<(u64, Option<u64>, Option<u64>, bool)>,
}

impl Input {
    pub(crate) fn new(job: &crate::Job) -> Self {
        let key = job.figures_key();
        let mut attempts: Vec<_> = job
            .attempts
            .iter()
            .map(|a| {
                (
                    u64::from(a.attempt),
                    a.started_at.map(wrq_core::UnixMillis::as_millis),
                    a.ended_at.map(wrq_core::UnixMillis::as_millis),
                    false,
                )
            })
            .collect();
        if let Some(attempt) = &job.attempt {
            if !attempts
                .iter()
                .any(|(number, _, _, _)| *number == job.attempt_number)
            {
                attempts.push((
                    job.attempt_number,
                    Some(attempt.started_ms),
                    attempt.ended_ms,
                    matches!(
                        job.phase,
                        wrq_runner::Phase::Running | wrq_runner::Phase::Stopping
                    ),
                ));
            }
        }
        Self {
            job: job.id.clone(),
            key,
            settled_freeze: job.attempt.as_ref().and_then(|a| {
                Some((
                    job.attempt_number,
                    a.overload_freeze
                        .as_ref()?
                        .elapsed_ms(a.ended_ms?)
                        .saturating_mul(1000),
                ))
            }),
            attempts,
        }
    }
}

pub(crate) fn query<S: SampleStore>(
    store: &S,
    input: &Input,
    now: u64,
) -> Result<Value, StoreError> {
    let mut windows = Vec::new();
    let mut missing = Vec::new();
    let mut attempts = Vec::new();
    for &(number, start, end, current) in &input.attempts {
        let figures = store.attempt_figures(&input.job, number)?;
        let mut row = json!({"attempt": number, "figures": figures});
        if let Some((_, usec)) = input
            .settled_freeze
            .filter(|(n, _)| *n == number && figures.is_none())
        {
            row["frozen_usec"] = json!(usec);
        }
        attempts.push(row);
        let end = end.or_else(|| current.then_some(now));
        if let (Some(start), Some(end)) = (start, end) {
            let start = i64::try_from(start)?;
            windows.push(AttemptWindow {
                job: input.job.clone(),
                attempt: number,
                attempt_start: start,
                from: start,
                to: i64::try_from(end)?,
            });
        } else {
            missing.push(number);
        }
    }
    let aggregate = run_figures::aggregate(store, &windows)?;
    missing.extend(aggregate.missing.iter().map(|(_, attempt)| *attempt));
    let partial: Vec<_> = aggregate
        .partial
        .iter()
        .map(|(_, attempt)| *attempt)
        .collect();
    let coverage = if input.attempts.is_empty() || missing.len() == input.attempts.len() {
        "unknown"
    } else if missing.is_empty() && partial.is_empty() {
        "complete"
    } else {
        "partial"
    };
    let last = input
        .key
        .as_ref()
        .map(|key| run_figures::last_summary(store, key, 10))
        .transpose()?
        .flatten();
    Ok(
        json!({"attempts": attempts, "aggregate": aggregate.figures, "coverage": coverage, "missing_attempts": missing, "partial_attempts": partial, "last_n": last, "last_n_limit": 10}),
    )
}

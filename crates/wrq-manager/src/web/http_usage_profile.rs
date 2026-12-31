//! Job-detail CPU profiles assembled from recent attempt records and raw samples.
use crate::sample_store::{Sample, SampleStore, StoreError};
use crate::usage_profile::{self, Attempt};
use crate::Job;
use serde_json::{json, Value};
use wrq_core::{AdmitByHistory, UnixMillis};
use wrq_runner::Phase;

fn attempt(job: &Job, number: u64, end: u64) -> Option<Attempt> {
    let start = job
        .attempts
        .iter()
        .find(|a| u64::from(a.attempt) == number)
        .and_then(|a| a.started_at)
        .or_else(|| {
            (job.attempt_number == number)
                .then(|| job.attempt.as_ref().map(crate::AttemptStatus::started_at))
                .flatten()
        })?;
    let cpus = job
        .admitted
        .as_ref()
        .map(|a| a.cpu_rounded_from.unwrap_or(a.cpus))
        .or_else(|| {
            let file = wrq_core::JobFile::parse_saved(&job.job_file).ok()?;
            Some(file.job(&job.name).ok()?.resources.cpus)
        })?;
    Some(Attempt {
        job: job.id.clone(),
        attempt: number,
        start_ms: i64::try_from(start.as_millis()).ok()?,
        end_ms: i64::try_from(end).ok()?,
        declared_cpus: f64::from(cpus),
    })
}

fn samples<S: SampleStore>(store: &S, attempt: &Attempt) -> Result<Vec<Sample>, StoreError> {
    let mut samples = Vec::new();
    for container in store.containers(&attempt.job)? {
        samples.extend(store.read(&container, attempt.start_ms, attempt.end_ms)?);
    }
    Ok(samples)
}

pub(crate) fn query<'a, S: SampleStore>(
    store: &S,
    job: &Job,
    jobs: impl Iterator<Item = &'a Job>,
    history: &AdmitByHistory,
    now: u64,
) -> Result<Value, StoreError> {
    let jobs: std::collections::HashMap<_, _> = jobs.map(|j| (j.id.as_str(), j)).collect();
    let recent = job
        .figures_key()
        .map(|key| store.last_attempts(&key, history.cpu_history_attempts.saturating_add(1)))
        .transpose()?
        .unwrap_or_default();
    let mut missing = Vec::new();
    let mut attempts = Vec::new();
    for entry in recent
        .into_iter()
        .filter(|a| a.job != job.id || a.attempt != job.attempt_number)
        .take(usize::try_from(history.cpu_history_attempts).unwrap_or(usize::MAX))
    {
        if let Some(attempt) = jobs
            .get(entry.job.as_str())
            .and_then(|j| attempt(j, entry.attempt, entry.ended_ms))
        {
            attempts.push(attempt);
        } else {
            missing.push((entry.job, entry.attempt));
        }
    }
    let elapsed = if job.phase == Phase::Running {
        job.attempt.as_ref().map(|a| {
            UnixMillis::from_millis(now)
                .saturating_duration_since(a.started_at())
                .as_secs()
        })
    } else {
        None
    };
    let profile = usage_profile::build(
        &attempts,
        usize::try_from(history.cpu_min_attempts).unwrap_or(usize::MAX),
        elapsed,
        |a| samples(store, a),
    )?;
    missing.extend(profile.missing);
    let coverage = if profile.attempts_used == 0 {
        "unknown"
    } else if missing.is_empty() && profile.partial.is_empty() {
        "complete"
    } else {
        "partial"
    };
    let own = if matches!(job.phase, Phase::Ended | Phase::Running) {
        job.attempt
            .as_ref()
            .and_then(|a| a.ended_ms.or((job.phase == Phase::Running).then_some(now)))
            .and_then(|end| attempt(job, job.attempt_number, end))
            .map(|mut a| {
                // The current attempt is measured use, not the capped typical profile.
                a.declared_cpus = f64::INFINITY;
                usage_profile::build(&[a], 1, None, |a| samples(store, a))
            })
            .transpose()?
            .and_then(|p| p.steps)
    } else {
        None
    };
    Ok(
        json!({"steps":profile.steps, "attempts_used":profile.attempts_used, "coverage":coverage, "missing_attempts":missing, "partial_attempts":profile.partial, "reason":profile.reason, "position":profile.position, "own_steps":own}),
    )
}

//! Metric-store ingestion, settlement and scheduled retention for per-container samples.
//! Converts runner readings and saves ended-attempt figures through the storage contract.
#![allow(dead_code, reason = "reads serve the run figures of a later step")]

mod allocations;
mod model;
mod sqlite;
mod storage;

pub(crate) use model::{AllocationRecord, RecentAttempt, SampleStore};
pub use model::{ContainerId, Rollup, Sample, WindowTotal};

use crate::runner_usage::UsageMinute;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use wrq_core::UnixMillis;

const MINUTE: Duration = Duration::from_mins(1);
const PROFILE_SPAN: Duration = Duration::from_hours(6);

fn sqlite_millis(time: UnixMillis) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
}

/// A storage error.
pub type StoreError = anyhow::Error;

#[cfg(test)]
std::thread_local! {
    pub(crate) static SAMPLE_LOOKUP_STEPS: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
}

/// The metric store's file in the coordinator's state directory.
pub(crate) const FILE: &str = "samples.sqlite";

/// Opens the metric store beside the coordinator's store. Without one the coordinator still runs:
/// it says so once and keeps no samples.
pub(crate) fn open_beside(root: &Path) -> Option<Mutex<SqliteSampleStore>> {
    SqliteSampleStore::open(&root.join(FILE))
        .map_err(|error| {
            eprintln!("wrq: the metric store cannot be opened, no samples are kept: {error:#}")
        })
        .ok()
        .map(Mutex::new)
}

/// Write the coordinator's own minute through the metric store without a shared connection.
pub(crate) fn persist_runner_usage(
    path: &Path,
    minute: &UsageMinute<'_>,
) -> Result<(), StoreError> {
    SqliteSampleStore::open(path)?.write_runner_usage(minute)
}

/// Starts a retention pass off the coordinator loop, at most once a minute.
pub(crate) fn maintain<S: crate::Store>(
    coordinator: &crate::Manager<S>,
    now: UnixMillis,
    last: &mut UnixMillis,
    task: &mut Option<std::thread::JoinHandle<()>>,
) {
    if coordinator.samples.is_some() {
        let policy = &coordinator.state.ledger.config().metrics;
        maintenance_tick(
            &coordinator.root,
            now,
            policy.raw_retention,
            policy.rollup_retention,
            last,
            task,
        );
    }
}

fn maintenance_tick(
    root: &Path,
    now: UnixMillis,
    raw_age: Duration,
    rollup_age: Duration,
    last: &mut UnixMillis,
    task: &mut Option<std::thread::JoinHandle<()>>,
) {
    if task.as_ref().is_some_and(|task| !task.is_finished())
        || now.saturating_duration_since(*last) < MINUTE
    {
        return;
    }
    if let Some(finished) = task.take() {
        if finished.join().is_err() {
            eprintln!("wrq: metric store retention panicked");
        }
    }
    *last = now;
    let path = root.join(FILE);
    *task = Some(wrq_runner::spawn_named("sample-upkeep", move || {
        let timing = crate::upkeep_journal::Timing::start("sample prune");
        let result = SqliteSampleStore::open(&path)
            .and_then(|store| store.retain_ages(now, raw_age, rollup_age));
        if let Err(error) = result {
            eprintln!("wrq: metric store retention failed: {error:#}");
        }
        timing.finish(0);
    }));
}

/// A runner's sample as the metric store keeps it, with its job's name, project and host.
pub(crate) fn stored(wire: &wrq_runner::WireSample, job: &crate::Job) -> Sample {
    Sample {
        container: ContainerId {
            container_id: wire.container_id.clone(),
            job_id: job.id.clone(),
        },
        ts_ms: i64::try_from(wire.ts_ms).unwrap_or(i64::MAX),
        cpu_usage: u32::try_from(wire.cpu_usage).map_or(f64::from(u32::MAX), f64::from) / 1000.0,
        memory_usage: wire.memory_usage,
        interval_ms: wire.interval_ms,
        reading_count: wire.reading_count,
        cpu_max: wire
            .cpu_max
            .map(|value| u32::try_from(value).map_or(f64::from(u32::MAX), f64::from) / 1000.0),
        memory_max: wire.memory_max,
        job_name: Some(job.name.clone()),
        source_project: Some(job.source.project.clone()),
        kind: wire.kind.clone(),
        host: job.host.clone(),
        pool: wire.pool.clone(),
        service: wire.service.clone(),
        cpu_throttled_usec: wire.throttled_usec,
        cpu_pressure_usec: wire.cpu_pressure_usec,
        host_cpu_pressure: wire.host_cpu_pressure.clone(),
        final_cpu_usec: wire.usage_usec.filter(|_| wire.final_sample),
        final_sample: wire.final_sample,
        memory_peak: wire.memory_peak.or(wire.memory_max),
    }
}

/// Writes a poll's samples of `job` in one batch. A failed write loses that batch, and says so.
pub(crate) fn keep(
    store: Option<&Mutex<SqliteSampleStore>>,
    job: &crate::Job,
    host: Option<&str>,
    samples: &[wrq_runner::WireSample],
) {
    let Some(store) = store.filter(|_| !samples.is_empty()) else {
        return;
    };
    let batch: Vec<_> = samples
        .iter()
        .map(|wire| {
            let mut sample = stored(wire, job);
            if sample.host.is_none() {
                sample.host = host.filter(|name| !name.is_empty()).map(str::to_owned);
            }
            sample
        })
        .collect();
    let store = store.lock().unwrap_or_else(PoisonError::into_inner);
    if let Err(error) = store.write_batch(&batch) {
        eprintln!(
            "wrq: {} samples of job {} were not kept: {error:#}",
            batch.len(),
            job.id
        );
    }
}

/// Store figures for a successful observation; metric-store faults never stop settlement.
pub(crate) fn finish_observed<S: SampleStore>(
    store: Option<&Mutex<S>>,
    job: &crate::Job,
    result: &anyhow::Result<wrq_runner::Attempt>,
    history: &wrq_core::AdmitByHistory,
) {
    if let Ok(attempt) = result {
        if let Err(error) = finish(store, job, attempt, history) {
            eprintln!("wrq: figures of job {} were not kept: {error:#}", job.id);
        }
    }
}

/// Compute and store an ended attempt's figures before its ledger state is settled.
pub(crate) fn finish<S: SampleStore>(
    store: Option<&Mutex<S>>,
    job: &crate::Job,
    attempt: &wrq_runner::Attempt,
    history: &wrq_core::AdmitByHistory,
) -> Result<(), StoreError> {
    if attempt.phase != wrq_runner::Phase::Ended || !attempt.cleaned {
        return Ok(());
    }
    let Some(store) = store else {
        return Ok(());
    };
    let store = store.lock().unwrap_or_else(PoisonError::into_inner);
    if store
        .attempt_figures(&job.id, job.attempt_number)?
        .is_some()
    {
        return Ok(());
    }
    let started = UnixMillis::from_millis(attempt.started_ms);
    let ended = UnixMillis::from_millis(attempt.ended_ms.unwrap_or_else(crate::service::now));
    let from = i64::try_from(started.as_millis())?;
    let to = i64::try_from(ended.as_millis())?;
    let mut samples = Vec::new();
    for id in store.containers(&job.id)? {
        samples.extend(store.read(&id, from, to)?);
    }
    let Some(mut figures) = crate::run_figures::figures(&samples) else {
        return Ok(());
    };
    let pool = store
        .pool_contention(job, attempt, from, to, history.contention_pool_load_pct)
        .unwrap_or_else(|error| {
            eprintln!(
                "wrq: pool contention of job {} unavailable: {error:#}",
                job.id
            );
            Vec::new()
        });
    figures.contended_share =
        crate::run_figures::contended_share(&samples, pool, from, to, history);
    figures.frozen_usec = attempt
        .overload_freeze
        .elapsed_ms(ended.as_millis())
        .saturating_mul(1000);
    let profile_attempt = crate::usage_profile::Attempt {
        job: job.id.clone(),
        attempt: job.attempt_number,
        start_ms: from,
        end_ms: sqlite_millis(ended.min(started.saturating_add(PROFILE_SPAN))),
        // The stored buckets are uncapped; the requesting job's quota applies on read.
        declared_cpus: f64::MAX,
    };
    let eligible: Vec<_> = samples
        .iter()
        .filter(|sample| sample.reading_count.is_none_or(|n| n >= 5))
        .collect();
    let mut profile = Vec::new();
    for (step, cpu) in crate::usage_profile::attempt_steps(&profile_attempt, &eligible) {
        let index = usize::try_from(step / 10)?;
        if index >= 2160 {
            break;
        }
        profile.resize(index + 1, None);
        profile[index] = Some(cpu);
    }
    if !profile.is_empty() {
        store.store_profile(&job.id, job.attempt_number, &profile)?;
    }
    let key = job.figures_key();
    let outcome = match attempt.outcome {
        Some(wrq_runner::Outcome::Passed) => "passed",
        Some(wrq_runner::Outcome::Failed(_)) => "failed",
        Some(wrq_runner::Outcome::Oom) => "oom",
        _ => "other",
    };
    store.save_figures(
        &job.id,
        job.attempt_number,
        key.as_ref(),
        outcome,
        ended.as_millis(),
        &figures,
    )
}

/// SQLite sample storage in a separate database file.
pub struct SqliteSampleStore(rusqlite::Connection);

#[cfg(test)]
fn count_sample_steps(statement: &rusqlite::Statement<'_>) {
    SAMPLE_LOOKUP_STEPS
        .set(SAMPLE_LOOKUP_STEPS.get() + statement.reset_status(rusqlite::StatementStatus::VmStep));
}

#[cfg(test)]
#[path = "tests/sample_store_tests.rs"]
mod tests;

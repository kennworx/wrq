//! Durable per-container resource samples.
#![allow(dead_code, reason = "reads serve the run figures of a later step")]

use crate::runner_usage::UsageMinute;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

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
    coordinator: &crate::Coordinator<S>,
    now: u64,
    last: &mut u64,
    task: &mut Option<std::thread::JoinHandle<()>>,
) {
    if coordinator.samples.is_some() {
        let policy = &coordinator.state.ledger.config().metrics;
        maintenance_tick(
            &coordinator.root,
            now,
            policy.raw_days,
            policy.rollup_days,
            last,
            task,
        );
    }
}

fn maintenance_tick(
    root: &Path,
    now: u64,
    raw_days: u32,
    rollup_days: u32,
    last: &mut u64,
    task: &mut Option<std::thread::JoinHandle<()>>,
) {
    if task.as_ref().is_some_and(|task| !task.is_finished()) || now.saturating_sub(*last) < 60_000 {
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
        let days = |n: u32| i64::from(n) * 86_400_000;
        let result = SqliteSampleStore::open(&path).and_then(|store| {
            store.retain(
                i64::try_from(now).unwrap_or(i64::MAX),
                days(raw_days),
                days(rollup_days),
            )
        });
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
    let ended = attempt.ended_ms.unwrap_or_else(crate::service::now);
    let from = i64::try_from(attempt.started_ms)?;
    let to = i64::try_from(ended)?;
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
        .elapsed_ms(ended)
        .saturating_mul(1000);
    let profile_attempt = crate::usage_profile::Attempt {
        job: job.id.clone(),
        attempt: job.attempt_number,
        start_ms: from,
        end_ms: to.min(from.saturating_add(21_600_000)),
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
        ended,
        &figures,
    )
}

/// Stable identity of a container within a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerId {
    /// Runtime container identifier.
    pub container_id: String,
    /// Job identifier.
    pub job_id: String,
}

/// One measurement of a container.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    /// Identity of the measured container.
    pub container: ContainerId,
    /// Sampling time in Unix milliseconds.
    pub ts_ms: i64,
    /// `container.cpu.usage`.
    pub cpu_usage: f64,
    /// `container.memory.usage` in bytes.
    pub memory_usage: u64,
    /// Interval duration in milliseconds, or none for a legacy five-second sample.
    pub interval_ms: Option<u64>,
    /// Number of one-second readings in the interval, if known.
    pub reading_count: Option<u64>,
    /// Maximum one-second CPU use, in CPUs.
    pub cpu_max: Option<f64>,
    /// Maximum sampled memory use in bytes.
    pub memory_max: Option<u64>,
    /// Job name (`wrq.job.name`).
    pub job_name: Option<String>,
    /// Source project (`wrq.source.project`).
    pub source_project: Option<String>,
    /// Job kind (`wrq.kind`).
    pub kind: Option<String>,
    /// Host (`wrq.host`).
    pub host: Option<String>,
    /// Named CPU pool at sampling time (`wrq.pool`), when known.
    pub pool: Option<String>,
    /// Service (`wrq.service`).
    pub service: Option<String>,
    /// Cumulative throttled time in microseconds, when available.
    pub cpu_throttled_usec: Option<u64>,
    /// Cumulative cgroup CPU PSI `some` stall, in microseconds.
    pub cpu_pressure_usec: Option<u64>,
    /// Host CPU PSI `some` stalled shares over measured intervals.
    pub host_cpu_pressure: Vec<wrq_runner::HostPressureSegment>,
    /// The cgroup's `memory.peak` in bytes, when the kernel has it.
    pub memory_peak: Option<u64>,
    /// Final cumulative CPU time in microseconds, when known.
    pub final_cpu_usec: Option<u64>,
    /// Whether this is the container's last reading.
    #[expect(
        clippy::struct_field_names,
        reason = "matches the runner's final_sample field"
    )]
    pub final_sample: bool,
}

/// Sampled resource use in a time window, grouped by host or by host and pool.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowTotal {
    /// Host, when known.
    pub host: Option<String>,
    /// Named pool when the query groups by pool.
    pub pool: Option<String>,
    /// First included sample timestamp or rollup minute start.
    pub since_ms: i64,
    /// CPU-hours summed from sample intervals.
    pub cpu_hours: f64,
    /// GiB-hours summed from sample intervals.
    pub memory_gib_hours: f64,
    /// Sum of per-container throttled counter differences in seconds.
    pub throttled_seconds: f64,
    /// Whether retained rollups leave the throttled total incomplete.
    pub throttled_incomplete: bool,
}

/// One complete UTC minute of readings. Queries include a whole minute whenever it overlaps the
/// requested inclusive range; its end is `minute_start_ms + 60_000` (exclusive).
#[derive(Clone, Debug, PartialEq)]
pub struct Rollup {
    /// Container and job identity.
    pub container: ContainerId,
    /// Host on which the container was sampled.
    pub host: Option<String>,
    /// Inclusive UTC minute start, in Unix milliseconds.
    pub minute_start_ms: i64,
    /// Mean CPU use in CPUs.
    pub cpu_mean: f64,
    /// Maximum CPU use in CPUs.
    pub cpu_max: f64,
    /// Number of CPU readings.
    pub cpu_count: u64,
    /// Mean memory use in bytes.
    pub memory_mean: f64,
    /// Maximum memory use in bytes.
    pub memory_max: u64,
    /// Number of memory readings.
    pub memory_count: u64,
}

/// One host or tests-pool allocation observation.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AllocationRecord {
    pub ts_ms: u64,
    pub host_name: String,
    pub scope: String,
    pub figures: crate::allocation_snapshot::AllocationFigures,
    /// Waiting jobs are host candidates, not pool members.
    pub cpu_waiting: Option<usize>,
    pub memory_waiting: Option<usize>,
}

/// Identity and end time of an eligible attempt with saved figures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecentAttempt {
    pub job: String,
    pub attempt: u64,
    pub ended_ms: u64,
}

/// Durable access to resource samples and rollups.
pub(crate) trait SampleStore {
    /// Store a process minute and all its thread rows atomically.
    fn write_runner_usage(&self, minute: &UsageMinute<'_>) -> Result<(), StoreError>;
    fn record_allocation(
        &self,
        snapshot: &crate::allocation_snapshot::AllocationSnapshot,
    ) -> Result<(), StoreError>;
    fn read_allocations(&self, from: i64, to: i64) -> Result<Vec<AllocationRecord>, StoreError>;
    fn pool_contention(
        &self,
        job: &crate::Job,
        attempt: &wrq_runner::Attempt,
        from: i64,
        to: i64,
        pct: u32,
    ) -> Result<Vec<(i64, i64, bool)>, StoreError>;
    /// Store samples atomically in one transaction.
    fn write_batch(&self, samples: &[Sample]) -> Result<(), StoreError>;
    /// Store one sample.
    fn write(&self, sample: &Sample) -> Result<(), StoreError> {
        self.write_batch(std::slice::from_ref(sample))
    }
    /// Read samples in the inclusive time range, ordered by time.
    fn read(&self, id: &ContainerId, from: i64, to: i64) -> Result<Vec<Sample>, StoreError>;
    /// Sum sampled use per host over an inclusive time window.
    fn window_totals(&self, from: i64, to: i64) -> Result<Vec<WindowTotal>, StoreError> {
        self.grouped_window_totals(from, to, false)
    }
    /// With `by_pool`, return only named pools, separately for each known host.
    fn grouped_window_totals(
        &self,
        from: i64,
        to: i64,
        by_pool: bool,
    ) -> Result<Vec<WindowTotal>, StoreError>;
    /// Identify the containers of a job with retained samples.
    fn containers(&self, job_id: &str) -> Result<Vec<ContainerId>, StoreError>;
    /// Save figures once for a settled attempt.
    fn save_figures(
        &self,
        job: &str,
        attempt: u64,
        key: Option<&crate::run_figures::FiguresKey>,
        outcome: &str,
        ended: u64,
        figures: &crate::run_figures::RunFigures,
    ) -> Result<(), StoreError>;
    /// Read the newest eligible figures for a grouping key.
    fn last_figures(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
    ) -> Result<Vec<crate::run_figures::RunFigures>, StoreError> {
        self.figures_below_contention(key, limit, None)
    }
    fn figures_below_contention(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
        max_share: Option<f64>,
    ) -> Result<Vec<crate::run_figures::RunFigures>, StoreError>;
    /// Read identities of the newest eligible attempts for a grouping key.
    fn last_attempts(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
    ) -> Result<Vec<RecentAttempt>, StoreError>;
    /// Save an attempt's elapsed CPU buckets once, preserving missing buckets.
    fn store_profile(
        &self,
        job: &str,
        attempt: u64,
        profile: &[Option<f64>],
    ) -> Result<(), StoreError>;
    /// Combine the newest eligible attempts' stored profiles.
    fn last_profile(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
        minimum: u32,
        percentile: wrq_core::CpuPercentile,
        declared_cpus: f64,
    ) -> Result<Option<Vec<Option<f64>>>, StoreError> {
        self.profile_below_contention(key, limit, minimum, percentile, declared_cpus, None)
    }
    /// Filter by known contention before taking the newest attempts.
    fn profile_below_contention(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
        minimum: u32,
        percentile: wrq_core::CpuPercentile,
        declared_cpus: f64,
        max_share: Option<f64>,
    ) -> Result<Option<Vec<Option<f64>>>, StoreError>;
    /// Read figures by job id and attempt.
    fn attempt_figures(
        &self,
        job: &str,
        attempt: u64,
    ) -> Result<Option<crate::run_figures::RunFigures>, StoreError>;
    /// Read whole minute rollups overlapping the inclusive range, ordered by minute. Raw rows
    /// may also exist for a minute with a rollup if late samples await maintenance.
    fn read_rollups(&self, id: &ContainerId, from: i64, to: i64)
        -> Result<Vec<Rollup>, StoreError>;
    /// [`read`](Self::read) and [`read_rollups`](Self::read_rollups) of one range from one
    /// snapshot, so a retention pass committed meanwhile neither drops nor doubles a minute.
    fn read_with_rollups(
        &self,
        id: &ContainerId,
        from: i64,
        to: i64,
    ) -> Result<(Vec<Sample>, Vec<Rollup>), StoreError>;
    /// Atomically roll up and prune complete minutes outside the raw window and old rollups.
    fn retain(&self, now: i64, raw_ms: i64, rollup_ms: i64) -> Result<(), StoreError>;
}

/// SQLite sample storage in a separate database file.
pub struct SqliteSampleStore(rusqlite::Connection);

impl SqliteSampleStore {
    /// Keep related reads on the same WAL snapshot even if another connection writes.
    pub(crate) fn read_snapshot<T>(
        &self,
        read: impl FnOnce(&Self) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let transaction = self.0.unchecked_transaction()?;
        let result = read(self)?;
        transaction.commit()?;
        Ok(result)
    }

    pub(crate) fn sample_host_starts(
        &self,
        from: i64,
        to: i64,
    ) -> Result<Vec<(Option<String>, i64)>, StoreError> {
        let mut statement = self.0.prepare(
            "SELECT host, min(ts) FROM (
            SELECT host, ts_ms AS ts FROM samples WHERE ts_ms >= ?1 AND ts_ms <= ?2
            UNION ALL
            SELECT CASE WHEN host_known THEN host END, minute_ms FROM sample_rollups
            WHERE minute_ms <= ?2 AND minute_ms + 60000 > ?1
        ) GROUP BY host ORDER BY host",
        )?;
        let rows = statement.query_map([from, to], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub(crate) fn oldest_metrics(&self) -> Result<(Option<i64>, Option<i64>), StoreError> {
        Ok(self.0.query_row("SELECT (SELECT min(ts) FROM (SELECT min(ts_ms) AS ts FROM samples UNION ALL SELECT min(minute_ms) FROM sample_rollups)), (SELECT min(ts_ms) FROM allocation_samples)", [], |row| Ok((row.get(0)?, row.get(1)?)))?)
    }

    pub(crate) fn validate_copy(path: &Path) -> anyhow::Result<()> {
        let store = Self::open(path)?;
        let result: String = store
            .0
            .query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
        anyhow::ensure!(result == "ok", "invalid metric store: {result}");
        Ok(())
    }

    /// Open or create the sample database at `path`.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let connection = rusqlite::Connection::open(path)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
            CREATE TABLE IF NOT EXISTS samples (
                container_id TEXT NOT NULL, job_id TEXT NOT NULL, ts_ms INTEGER NOT NULL,
                cpu_usage REAL NOT NULL, memory_usage INTEGER NOT NULL, final_cpu_usec INTEGER
            );
            CREATE INDEX IF NOT EXISTS samples_container_time ON samples(job_id, container_id, ts_ms);
            CREATE TABLE IF NOT EXISTS run_figures (
                job_id TEXT NOT NULL, attempt INTEGER NOT NULL, grouping_key TEXT,
                outcome TEXT NOT NULL, ended_ms INTEGER NOT NULL, figures TEXT NOT NULL,
                PRIMARY KEY (job_id, attempt)
            );
            CREATE INDEX IF NOT EXISTS run_figures_key_end ON run_figures(grouping_key, ended_ms DESC);
            CREATE TABLE IF NOT EXISTS attempt_profiles (
                job_id TEXT NOT NULL, attempt INTEGER NOT NULL, buckets TEXT NOT NULL,
                PRIMARY KEY (job_id, attempt)
            );
            CREATE TABLE IF NOT EXISTS sample_rollups (
                job_id TEXT NOT NULL, container_id TEXT NOT NULL, minute_ms INTEGER NOT NULL,
                host TEXT NOT NULL, host_known INTEGER NOT NULL,
                cpu_mean REAL NOT NULL, cpu_max REAL NOT NULL, cpu_count INTEGER NOT NULL,
                memory_mean REAL NOT NULL, memory_max INTEGER NOT NULL, memory_count INTEGER NOT NULL,
                PRIMARY KEY(job_id, container_id, minute_ms, host, host_known)
            );
            CREATE INDEX IF NOT EXISTS sample_rollups_time ON sample_rollups(minute_ms);
            CREATE TABLE IF NOT EXISTS pool_rollups (
                minute_ms INTEGER NOT NULL, host TEXT NOT NULL, pool TEXT NOT NULL,
                cpu REAL NOT NULL, memory REAL NOT NULL,
                PRIMARY KEY(minute_ms, host, pool)
            );
            CREATE TABLE IF NOT EXISTS sample_retention (watermark_ms INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS allocation_samples (
                ts_ms INTEGER NOT NULL, host_name TEXT NOT NULL, scope TEXT NOT NULL,
                declared_cpus INTEGER NOT NULL, declared_memory_mib INTEGER NOT NULL,
                used_cpu_millis INTEGER NOT NULL, used_memory INTEGER NOT NULL, ratio REAL,
                frozen_usec INTEGER NOT NULL, reclaims INTEGER NOT NULL, freezes INTEGER NOT NULL,
                cpu_waiting INTEGER, memory_waiting INTEGER,
                PRIMARY KEY (host_name, scope, ts_ms)
            );
            CREATE INDEX IF NOT EXISTS allocation_samples_time ON allocation_samples(ts_ms);")?;
        connection.execute_batch(include_str!("runner_usage.sql"))?;
        for (name, declaration) in [
            ("job_name", "TEXT"),
            ("source_project", "TEXT"),
            ("kind", "TEXT"),
            ("host", "TEXT"),
            ("pool", "TEXT"),
            ("service", "TEXT"),
            ("cpu_throttled_usec", "INTEGER"),
            ("cpu_pressure_usec", "INTEGER"),
            ("host_cpu_pressure", "TEXT"),
            ("memory_peak", "INTEGER"),
            ("interval_ms", "INTEGER"),
            ("reading_count", "INTEGER"),
            ("cpu_max", "REAL"),
            ("memory_max", "INTEGER"),
            ("final_sample", "INTEGER NOT NULL DEFAULT 0"),
        ] {
            let mut statement = connection
                .prepare("SELECT name FROM pragma_table_info('samples') WHERE name = ?1")?;
            let exists = statement.exists([name])?;
            if !exists {
                connection.execute_batch(&format!(
                    "ALTER TABLE samples ADD COLUMN {name} {declaration}"
                ))?;
            }
        }
        let mut statement = connection.prepare(
            "SELECT name FROM pragma_table_info('sample_rollups') WHERE name = 'duration_ms'",
        )?;
        if !statement.exists([])? {
            connection
                .execute_batch("ALTER TABLE sample_rollups ADD COLUMN duration_ms INTEGER")?;
        }
        drop(statement);
        for (name, declaration) in [
            ("failed_reclaims", "INTEGER NOT NULL DEFAULT 0"),
            ("brake_held_ms", "INTEGER NOT NULL DEFAULT 0"),
            ("brake_held_admissions", "INTEGER NOT NULL DEFAULT 0"),
            ("overbooked_ms", "INTEGER NOT NULL DEFAULT 0"),
            ("overbooked_admissions", "INTEGER NOT NULL DEFAULT 0"),
            ("pool_loads", "TEXT"),
        ] {
            let exists = connection
                .prepare(
                    "SELECT name FROM pragma_table_info('allocation_samples') WHERE name = ?1",
                )?
                .exists([name])?;
            if !exists {
                connection.execute_batch(&format!(
                    "ALTER TABLE allocation_samples ADD COLUMN {name} {declaration}"
                ))?;
            }
        }
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS samples_time ON samples(ts_ms);
             CREATE INDEX IF NOT EXISTS samples_job_time ON samples(job_id, ts_ms, container_id);
             CREATE INDEX IF NOT EXISTS samples_attributed_time ON samples(ts_ms, job_id, container_id)
                 WHERE host IS NOT NULL AND pool IS NOT NULL;",
        )?;
        Ok(Self(connection))
    }

    /// Containers with readings in the requested window, without scanning a job's earlier samples.
    pub(crate) fn recent_containers(
        &self,
        job: &str,
        from: i64,
        to: i64,
    ) -> Result<Vec<ContainerId>, StoreError> {
        self.container_ids(
            "SELECT DISTINCT container_id FROM samples INDEXED BY samples_job_time WHERE job_id = ?1 AND ts_ms BETWEEN ?2 AND ?3 ORDER BY container_id",
            rusqlite::params![job, from, to],
            job,
        )
    }

    fn container_ids(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
        job: &str,
    ) -> Result<Vec<ContainerId>, StoreError> {
        let mut statement = self.0.prepare_cached(sql)?;
        let containers = statement
            .query_map(params, |row| {
                Ok(ContainerId {
                    job_id: job.to_owned(),
                    container_id: row.get(0)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        #[cfg(test)]
        count_sample_steps(&statement);
        Ok(containers)
    }

    /// Rollups, then `between`, then raw samples, in one read transaction: in WAL mode its
    /// snapshot is taken at the first read and held to the end. `between` lets a test commit a
    /// retention pass from another connection where it would otherwise lose a minute.
    fn snapshot(
        &self,
        id: &ContainerId,
        from: i64,
        to: i64,
        between: impl FnOnce() -> Result<(), StoreError>,
    ) -> Result<(Vec<Sample>, Vec<Rollup>), StoreError> {
        let transaction = self.0.unchecked_transaction()?;
        let rollups = self.read_rollups(id, from, to)?;
        between()?;
        let samples = self.read(id, from, to)?;
        transaction.commit()?;
        Ok((samples, rollups))
    }

    pub(crate) fn runner_usage_stats(
        &self,
        now: u64,
    ) -> rusqlite::Result<Option<wrq_api::types::StatsRunnerUsage>> {
        crate::runner_usage_read::stats(&self.0, now)
    }
}

impl SampleStore for SqliteSampleStore {
    fn write_runner_usage(&self, minute: &UsageMinute<'_>) -> Result<(), StoreError> {
        let gauges = &minute.gauges;
        let transaction = self.0.unchecked_transaction()?;
        let inserted = transaction.execute(
            "INSERT INTO runner_usage
                (ts_ms, build, process_cpu_ms, rss_mib, threads, open_connections, queue_waiting, queue_running)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8
             WHERE ?1 > coalesce((SELECT watermark_ms FROM runner_usage_retention), -1)
             ON CONFLICT(ts_ms) DO NOTHING",
            rusqlite::params![
                minute.ts_ms,
                minute.build,
                i64::try_from(minute.process_cpu_ms)?,
                gauges.rss_mib.map(i64::try_from).transpose()?,
                i64::try_from(gauges.threads)?,
                gauges.open_connections.map(i64::try_from).transpose()?,
                gauges.queue_waiting.map(i64::try_from).transpose()?,
                gauges.queue_running.map(i64::try_from).transpose()?,
            ],
        )?;
        if inserted > 0 {
            let mut insert = transaction.prepare_cached(
                "INSERT INTO runner_thread_usage (ts_ms, thread, cpu_ms, threads) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (name, &(cpu, count)) in minute.threads {
                insert.execute(rusqlite::params![
                    minute.ts_ms,
                    name,
                    i64::try_from(cpu)?,
                    i64::try_from(count)?,
                ])?;
            }
            let mut insert = transaction.prepare_cached(
                "INSERT INTO runner_path_usage VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            for row in minute.paths {
                insert.execute(rusqlite::params![
                    minute.ts_ms,
                    row.route,
                    row.status_class,
                    i64::try_from(row.requests)?,
                    i64::try_from(row.cpu_us)?,
                    i64::try_from(row.response_bytes)?,
                    i64::try_from(row.p50_us)?,
                    i64::try_from(row.p99_us)?,
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    fn record_allocation(
        &self,
        snapshot: &crate::allocation_snapshot::AllocationSnapshot,
    ) -> Result<(), StoreError> {
        let transaction = self.0.unchecked_transaction()?;
        {
            let mut insert = transaction.prepare("INSERT INTO allocation_samples (ts_ms, host_name, scope, declared_cpus, declared_memory_mib, used_cpu_millis, used_memory, ratio, frozen_usec, reclaims, freezes, cpu_waiting, memory_waiting, failed_reclaims, brake_held_ms, brake_held_admissions, overbooked_ms, overbooked_admissions, pool_loads) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)")?;
            for (scope, figures, waiting) in std::iter::once((
                "host",
                &snapshot.host,
                Some((snapshot.cpu_waiting, snapshot.memory_waiting)),
            ))
            .chain(snapshot.pool.iter().map(|pool| ("pool", pool, None)))
            {
                insert.execute(rusqlite::params![
                    i64::try_from(snapshot.ts_ms)?,
                    snapshot.host_name,
                    scope,
                    i64::try_from(figures.declared_cpus)?,
                    i64::try_from(figures.declared_memory_mib)?,
                    i64::try_from(figures.used_cpu_millis)?,
                    i64::try_from(figures.used_memory)?,
                    figures.ratio,
                    i64::try_from(figures.frozen_usec)?,
                    i64::try_from(figures.reclaims)?,
                    i64::try_from(figures.freezes)?,
                    waiting.map(|v| i64::try_from(v.0)).transpose()?,
                    waiting.map(|v| i64::try_from(v.1)).transpose()?,
                    i64::try_from(figures.failed_reclaims)?,
                    i64::try_from(figures.brake_held_ms)?,
                    i64::try_from(figures.brake_held_admissions)?,
                    i64::try_from(figures.overbooked_ms)?,
                    i64::try_from(figures.overbooked_admissions)?,
                    figures
                        .pool_loads
                        .as_ref()
                        .map(serde_json::to_string)
                        .transpose()?,
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    fn pool_contention(
        &self,
        job: &crate::Job,
        attempt: &wrq_runner::Attempt,
        from: i64,
        to: i64,
        pct: u32,
    ) -> Result<Vec<(i64, i64, bool)>, StoreError> {
        if job.admitted.as_ref().and_then(|a| a.pool_size).is_none() {
            return Ok(Vec::new());
        }
        let host = job.host.as_deref().unwrap_or(&attempt.host);
        let mut statement = self.0.prepare(
            "SELECT ts_ms, pool_loads FROM allocation_samples
            WHERE ts_ms > ?1 AND ts_ms <= ?2 AND host_name = ?3 AND scope = 'host'
                AND pool_loads IS NOT NULL ORDER BY ts_ms",
        )?;
        let mut rows = statement.query(rusqlite::params![from, to, host])?;
        let id = job.attempt_id();
        let mut intervals = Vec::new();
        let mut previous = from;
        while let Some(row) = rows.next()? {
            let end: i64 = row.get(0)?;
            let loads: crate::allocation_snapshot::PoolLoads =
                serde_json::from_str(&row.get::<_, String>(1)?)?;
            if let Some(member) = loads.members.get(&id) {
                let load = if member.lent { loads.lent } else { loads.tests };
                if let Some(load) = load {
                    // Do not extrapolate across gaps in the allocation recorder.
                    let start = end
                        .saturating_sub(crate::allocation_recorder::INTERVAL_MS)
                        .max(previous)
                        .max(i64::try_from(member.since_ms)?);
                    intervals.push((start, end, load.avg10 >= f64::from(pct)));
                }
            }
            previous = end;
        }
        Ok(intervals)
    }

    fn read_allocations(&self, from: i64, to: i64) -> Result<Vec<AllocationRecord>, StoreError> {
        let mut statement = self.0.prepare("SELECT ts_ms, host_name, scope, declared_cpus, declared_memory_mib, used_cpu_millis, used_memory, ratio, frozen_usec, reclaims, freezes, cpu_waiting, memory_waiting, failed_reclaims, brake_held_ms, brake_held_admissions, overbooked_ms, overbooked_admissions, pool_loads FROM allocation_samples WHERE ts_ms >= ?1 AND ts_ms <= ?2 ORDER BY ts_ms, host_name, scope")?;
        let rows = statement.query_map([from, to], |row| {
            let unsigned = |index| -> rusqlite::Result<u64> {
                let value: i64 = row.get(index)?;
                u64::try_from(value)
                    .map_err(|_error| rusqlite::Error::IntegralValueOutOfRange(index, value))
            };
            let count = |index| -> rusqlite::Result<usize> {
                let value: i64 = row.get(index)?;
                usize::try_from(value)
                    .map_err(|_error| rusqlite::Error::IntegralValueOutOfRange(index, value))
            };
            let optional_count = |index| -> rusqlite::Result<Option<usize>> {
                if row.get::<_, Option<i64>>(index)?.is_some() {
                    Ok(Some(count(index)?))
                } else {
                    Ok(None)
                }
            };
            Ok(AllocationRecord {
                ts_ms: unsigned(0)?,
                host_name: row.get(1)?,
                scope: row.get(2)?,
                figures: crate::allocation_snapshot::AllocationFigures {
                    declared_cpus: count(3)?,
                    declared_memory_mib: unsigned(4)?,
                    used_cpu_millis: unsigned(5)?,
                    used_memory: unsigned(6)?,
                    ratio: row.get(7)?,
                    frozen_usec: unsigned(8)?,
                    reclaims: unsigned(9)?,
                    failed_reclaims: unsigned(13)?,
                    brake_held_ms: unsigned(14)?,
                    brake_held_admissions: unsigned(15)?,
                    overbooked_ms: unsigned(16)?,
                    overbooked_admissions: unsigned(17)?,
                    freezes: unsigned(10)?,
                    pool_loads: row
                        .get::<_, Option<String>>(18)?
                        .map(|text| {
                            serde_json::from_str(&text).map_err(|error| {
                                rusqlite::Error::FromSqlConversionFailure(
                                    18,
                                    rusqlite::types::Type::Text,
                                    Box::new(error),
                                )
                            })
                        })
                        .transpose()?,
                },
                cpu_waiting: optional_count(11)?,
                memory_waiting: optional_count(12)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    fn grouped_window_totals(
        &self,
        from: i64,
        to: i64,
        by_pool: bool,
    ) -> Result<Vec<WindowTotal>, StoreError> {
        if from > to {
            return Ok(Vec::new());
        }
        // Rollups have no throttling counters. Use the last earlier counter, the first
        // in-window counter when an earlier trace remains, or zero for a new container.
        // Pool spans keep intervening untagged rows in the timeline. The baseline lookup
        // still reads the last earlier row, including one before the span or the window.
        let mut statement = self.0.prepare("WITH pool_spans AS (
                SELECT job_id, container_id, MIN(ts_ms) AS first_ms, MAX(ts_ms) AS last_ms
                FROM samples
                WHERE ?3 AND host IS NOT NULL AND pool IS NOT NULL AND ts_ms BETWEEN ?1 AND ?2
                GROUP BY job_id, container_id
            ), tagged AS (
                SELECT *, NULL AS scope, rowid AS sample_id
                FROM samples WHERE NOT ?3 AND ts_ms BETWEEN ?1 AND ?2
                UNION ALL
                SELECT s.*, s.pool AS scope, s.rowid AS sample_id
                FROM pool_spans p CROSS JOIN samples s
                WHERE s.job_id = p.job_id AND s.container_id = p.container_id
                  AND s.ts_ms BETWEEN p.first_ms AND p.last_ms
            ), ordered AS (
                SELECT *, ROW_NUMBER() OVER timeline AS ordinal,
                       LAG(host) OVER timeline AS previous_host, LAG(scope) OVER timeline AS previous_pool
                FROM tagged WINDOW timeline AS (PARTITION BY job_id, container_id ORDER BY ts_ms, sample_id)
            ), segments AS (
                SELECT *, SUM(CASE WHEN ordinal = 1 OR host IS NOT previous_host OR scope IS NOT previous_pool THEN 1 ELSE 0 END)
                    OVER (PARTITION BY job_id, container_id ORDER BY ts_ms, ordinal) AS segment
                FROM ordered
            ), marked AS (
                SELECT *, FIRST_VALUE(sample_id) OVER (PARTITION BY job_id, container_id, segment ORDER BY ordinal) AS start_id
                FROM segments
            ), containers AS (
                SELECT host, scope, job_id, container_id, MIN(ts_ms) AS start_ms, MIN(start_id) AS start_id, SUM(cpu_usage * COALESCE(interval_ms, 5000)) AS cpu,
                       SUM(CAST(memory_usage AS REAL) * COALESCE(interval_ms, 5000)) AS memory,
                       MIN(cpu_throttled_usec) AS first_counter, MAX(cpu_throttled_usec) AS last_counter,
                       COUNT(*) AS sample_count, COUNT(cpu_throttled_usec) AS counter_count
                FROM marked
                GROUP BY host, scope, job_id, container_id, segment
            ), baselines AS (
                SELECT c.*,
                    (SELECT s.cpu_throttled_usec FROM samples s
                     WHERE s.job_id = c.job_id AND s.container_id = c.container_id
                       AND (s.ts_ms < c.start_ms OR (s.ts_ms = c.start_ms AND s.rowid < c.start_id))
                       AND (?3 OR s.cpu_throttled_usec IS NOT NULL)
                     ORDER BY s.ts_ms DESC, s.rowid DESC LIMIT 1) AS baseline,
                    (EXISTS(SELECT 1 FROM samples s WHERE s.job_id = c.job_id
                            AND s.container_id = c.container_id
                            AND (s.ts_ms < c.start_ms OR (s.ts_ms = c.start_ms AND s.rowid < c.start_id)))
                     OR EXISTS(SELECT 1 FROM sample_rollups r WHERE r.job_id = c.job_id
                               AND r.container_id = c.container_id
                               AND r.minute_ms < CASE WHEN ?3 THEN c.start_ms ELSE ?1 END)) AS earlier_trace
                FROM containers c
            ), measured AS (
                SELECT *, COALESCE(last_counter - COALESCE(baseline,
                    CASE WHEN earlier_trace THEN first_counter ELSE 0 END), 0) AS throttled,
                    (sample_count != counter_count OR (?3 AND baseline IS NULL AND earlier_trace)) AS incomplete
                FROM baselines
            ), rolled AS (
                SELECT CASE WHEN host_known THEN host END AS host, NULL AS scope, cpu_mean * COALESCE(duration_ms, cpu_count * 5000) AS cpu,
                       memory_mean * COALESCE(duration_ms, memory_count * 5000) AS memory, 0 AS throttled, 1 AS incomplete, minute_ms
                FROM sample_rollups
                WHERE NOT ?3 AND minute_ms <= ?2 AND minute_ms + 60000 > ?1
                  AND minute_ms <= (SELECT watermark_ms FROM sample_retention)
                UNION ALL
                SELECT host, pool, cpu, memory, 0, 1, minute_ms FROM pool_rollups
                WHERE ?3 AND minute_ms <= ?2 AND minute_ms + 60000 > ?1
            )
            SELECT host, scope, SUM(cpu) / 3600000.0,
                   SUM(memory) / 3600000.0 / 1073741824.0,
                   SUM(CAST(throttled AS REAL)) / 1000000.0, MAX(incomplete), MIN(start_ms)
            FROM (SELECT host, scope, cpu, memory, throttled, incomplete, start_ms FROM measured
                  WHERE NOT ?3 OR (host IS NOT NULL AND scope IS NOT NULL)
                  UNION ALL SELECT * FROM rolled)
            GROUP BY host, scope ORDER BY host, scope")?;
        let rows = statement.query_map(rusqlite::params![from, to, by_pool], |row| {
            Ok(WindowTotal {
                host: row.get(0)?,
                pool: row.get(1)?,
                cpu_hours: row.get(2)?,
                memory_gib_hours: row.get(3)?,
                throttled_seconds: row.get(4)?,
                throttled_incomplete: row.get(5)?,
                since_ms: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    fn save_figures(
        &self,
        job: &str,
        attempt: u64,
        key: Option<&crate::run_figures::FiguresKey>,
        outcome: &str,
        ended: u64,
        figures: &crate::run_figures::RunFigures,
    ) -> Result<(), StoreError> {
        self.0.execute(
            "INSERT OR IGNORE INTO run_figures VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                job,
                i64::try_from(attempt)?,
                key.map(serde_json::to_string).transpose()?,
                outcome,
                i64::try_from(ended)?,
                serde_json::to_string(figures)?
            ],
        )?;
        Ok(())
    }

    fn figures_below_contention(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
        max_share: Option<f64>,
    ) -> Result<Vec<crate::run_figures::RunFigures>, StoreError> {
        let mut statement = self.0.prepare(
            "SELECT figures FROM run_figures WHERE grouping_key = ?1 AND outcome IN ('passed', 'failed', 'oom') AND (?3 IS NULL OR json_extract(figures, '$.contended_share') < ?3) ORDER BY ended_ms DESC, job_id DESC, attempt DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(
            rusqlite::params![serde_json::to_string(key)?, limit, max_share],
            |row| row.get::<_, String>(0),
        )?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    fn last_attempts(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
    ) -> Result<Vec<RecentAttempt>, StoreError> {
        let mut statement = self.0.prepare(
            "SELECT job_id, attempt, ended_ms FROM run_figures WHERE grouping_key = ?1 AND outcome IN ('passed', 'failed', 'oom') ORDER BY ended_ms DESC, job_id DESC, attempt DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(
            rusqlite::params![serde_json::to_string(key)?, limit],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )?;
        rows.map(|row| {
            let (job, attempt, ended_ms) = row?;
            Ok(RecentAttempt {
                job,
                attempt: u64::try_from(attempt)?,
                ended_ms: u64::try_from(ended_ms)?,
            })
        })
        .collect()
    }

    fn store_profile(
        &self,
        job: &str,
        attempt: u64,
        profile: &[Option<f64>],
    ) -> Result<(), StoreError> {
        self.0.execute(
            "INSERT OR IGNORE INTO attempt_profiles VALUES (?1, ?2, ?3)",
            rusqlite::params![
                job,
                i64::try_from(attempt)?,
                serde_json::to_string(profile)?
            ],
        )?;
        Ok(())
    }

    fn profile_below_contention(
        &self,
        key: &crate::run_figures::FiguresKey,
        limit: u32,
        minimum: u32,
        percentile: wrq_core::CpuPercentile,
        declared_cpus: f64,
        max_share: Option<f64>,
    ) -> Result<Option<Vec<Option<f64>>>, StoreError> {
        let mut statement = self.0.prepare(
            "SELECT p.buckets FROM run_figures f LEFT JOIN attempt_profiles p ON p.job_id = f.job_id AND p.attempt = f.attempt WHERE f.grouping_key = ?1 AND f.outcome IN ('passed', 'failed', 'oom') AND (?3 IS NULL OR json_extract(f.figures, '$.contended_share') < ?3) ORDER BY f.ended_ms DESC, f.job_id DESC, f.attempt DESC LIMIT ?2"
        )?;
        let rows = statement.query_map(
            rusqlite::params![serde_json::to_string(key)?, limit, max_share],
            |row| row.get::<_, Option<String>>(0),
        )?;
        let mut profiles = Vec::new();
        for row in rows {
            if let Some(json) = row? {
                profiles.push(serde_json::from_str::<Vec<Option<f64>>>(&json)?);
            }
        }
        if profiles.len() < usize::try_from(minimum)? || profiles.is_empty() {
            return Ok(None);
        }
        let length = profiles.iter().map(Vec::len).max().unwrap_or(0);
        let mut result = Vec::with_capacity(length);
        for index in 0..length {
            let mut values: Vec<_> = profiles
                .iter()
                .filter_map(|profile| profile.get(index).copied().flatten())
                .collect();
            values.sort_by(f64::total_cmp);
            result.push((!values.is_empty()).then(|| {
                crate::stats::percentile(
                    &values,
                    match percentile {
                        wrq_core::CpuPercentile::Median => 50,
                        wrq_core::CpuPercentile::P90 => 90,
                        wrq_core::CpuPercentile::Peak => 100,
                    },
                )
                .min(declared_cpus)
            }));
        }
        Ok(Some(result))
    }

    fn attempt_figures(
        &self,
        job: &str,
        attempt: u64,
    ) -> Result<Option<crate::run_figures::RunFigures>, StoreError> {
        use rusqlite::OptionalExtension;
        let value: Option<String> = self
            .0
            .query_row(
                "SELECT figures FROM run_figures WHERE job_id = ?1 AND attempt = ?2",
                rusqlite::params![job, i64::try_from(attempt)?],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|s| serde_json::from_str(&s).map_err(Into::into))
            .transpose()
    }

    fn containers(&self, job_id: &str) -> Result<Vec<ContainerId>, StoreError> {
        self.container_ids(
            "SELECT DISTINCT container_id FROM samples WHERE job_id = ?1",
            [job_id],
            job_id,
        )
    }

    fn retain(&self, now: i64, raw_ms: i64, rollup_ms: i64) -> Result<(), StoreError> {
        let cutoff = now.saturating_sub(raw_ms).div_euclid(60_000) * 60_000;
        let oldest = now.saturating_sub(rollup_ms).div_euclid(60_000) * 60_000;
        let tx = self.0.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO sample_rollups (job_id, container_id, minute_ms, host, host_known, cpu_mean, cpu_max, cpu_count, memory_mean, memory_max, memory_count, duration_ms)
             SELECT job_id, container_id, ts_ms - ((ts_ms % 60000 + 60000) % 60000),
                    coalesce(host, ''), host IS NOT NULL,
                    sum(cpu_usage * coalesce(interval_ms, 5000)) / sum(coalesce(interval_ms, 5000)), max(coalesce(cpu_max, cpu_usage)), count(*),
                    sum(CAST(memory_usage AS REAL) * coalesce(interval_ms, 5000)) / sum(coalesce(interval_ms, 5000)), max(coalesce(memory_max, memory_usage)), count(*), sum(coalesce(interval_ms, 5000))
             FROM samples WHERE ts_ms < ?1 AND coalesce(interval_ms, 5000) > 0 GROUP BY job_id, container_id, 3, 4, 5
             ON CONFLICT(job_id, container_id, minute_ms, host, host_known) DO UPDATE SET
               cpu_mean = (cpu_mean * coalesce(duration_ms, cpu_count * 5000) + excluded.cpu_mean * excluded.duration_ms) / (coalesce(duration_ms, cpu_count * 5000) + excluded.duration_ms),
               cpu_max = max(cpu_max, excluded.cpu_max), cpu_count = cpu_count + excluded.cpu_count,
               memory_mean = (memory_mean * coalesce(duration_ms, memory_count * 5000) + excluded.memory_mean * excluded.duration_ms) / (coalesce(duration_ms, memory_count * 5000) + excluded.duration_ms),
               memory_max = max(memory_max, excluded.memory_max), memory_count = memory_count + excluded.memory_count,
               duration_ms = coalesce(duration_ms, cpu_count * 5000) + excluded.duration_ms",
            [cutoff],
        )?;
        // Keep the host/container rollups and their on-disk key unchanged. The smaller pool
        // totals retain the split even when one container changes pools within a minute.
        tx.execute(
            "INSERT INTO pool_rollups (minute_ms, host, pool, cpu, memory)
             SELECT ts_ms - ((ts_ms % 60000 + 60000) % 60000), host, pool,
                    sum(cpu_usage * coalesce(interval_ms, 5000)),
                    sum(CAST(memory_usage AS REAL) * coalesce(interval_ms, 5000))
             FROM samples WHERE ts_ms < ?1 AND coalesce(interval_ms, 5000) > 0
               AND host IS NOT NULL AND pool IS NOT NULL GROUP BY 1, host, pool
             ON CONFLICT(minute_ms, host, pool) DO UPDATE SET
               cpu = cpu + excluded.cpu, memory = memory + excluded.memory",
            [cutoff],
        )?;
        tx.execute("INSERT INTO sample_retention SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM sample_retention)", [cutoff.saturating_sub(60_000)])?;
        tx.execute(
            "UPDATE sample_retention SET watermark_ms = max(watermark_ms, ?1)",
            [cutoff.saturating_sub(60_000)],
        )?;
        // Preserve the exact last-day Stats window even if job samples expire sooner.
        let runner_watermark = cutoff
            .min((now.div_euclid(60_000) * 60_000).saturating_sub(crate::runner_usage::DAY_MS))
            .saturating_sub(60_000);
        tx.execute(
            "INSERT INTO runner_usage_retention VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET watermark_ms = max(watermark_ms, excluded.watermark_ms)",
            [runner_watermark],
        )?;
        tx.execute_batch(include_str!("runner_usage_retain.sql"))?;
        let oldest_hour = oldest.div_euclid(3_600_000) * 3_600_000;
        tx.execute(
            "DELETE FROM runner_path_usage_rollups WHERE hour_ms < ?1",
            [oldest_hour],
        )?;
        tx.execute(
            "DELETE FROM runner_thread_usage_rollups WHERE hour_ms < ?1",
            [oldest_hour],
        )?;
        tx.execute(
            "DELETE FROM runner_usage_rollups WHERE hour_ms < ?1",
            [oldest_hour],
        )?;
        tx.execute("DELETE FROM samples WHERE ts_ms < ?1 AND ts_ms < (SELECT watermark_ms + 60000 FROM sample_retention)", [cutoff])?;
        tx.execute("DELETE FROM sample_rollups WHERE minute_ms < ?1", [oldest])?;
        tx.execute("DELETE FROM pool_rollups WHERE minute_ms < ?1", [oldest])?;
        tx.execute(
            "DELETE FROM allocation_samples WHERE ts_ms < ?1",
            [now.saturating_sub(raw_ms)],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn read_with_rollups(
        &self,
        id: &ContainerId,
        from: i64,
        to: i64,
    ) -> Result<(Vec<Sample>, Vec<Rollup>), StoreError> {
        self.snapshot(id, from, to, || Ok(()))
    }

    fn read_rollups(
        &self,
        id: &ContainerId,
        from: i64,
        to: i64,
    ) -> Result<Vec<Rollup>, StoreError> {
        if from > to {
            return Ok(Vec::new());
        }
        let first = from.div_euclid(60_000) * 60_000;
        let mut query = self.0.prepare("SELECT minute_ms, cpu_mean, cpu_max, cpu_count, memory_mean, memory_max, memory_count, CASE WHEN host_known THEN host END FROM sample_rollups WHERE job_id = ?1 AND container_id = ?2 AND minute_ms >= ?3 AND minute_ms <= ?4 ORDER BY minute_ms")?;
        let rows = query
            .query_map(
                rusqlite::params![id.job_id, id.container_id, first, to],
                |row| {
                    let unsigned = |index| -> rusqlite::Result<u64> {
                        let value: i64 = row.get(index)?;
                        u64::try_from(value).map_err(|_error| {
                            rusqlite::Error::IntegralValueOutOfRange(index, value)
                        })
                    };
                    Ok(Rollup {
                        container: id.clone(),
                        host: row.get(7)?,
                        minute_start_ms: row.get(0)?,
                        cpu_mean: row.get(1)?,
                        cpu_max: row.get(2)?,
                        cpu_count: unsigned(3)?,
                        memory_mean: row.get(4)?,
                        memory_max: unsigned(5)?,
                        memory_count: unsigned(6)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn write_batch(&self, samples: &[Sample]) -> Result<(), StoreError> {
        let transaction = self.0.unchecked_transaction()?;
        {
            let mut insert =
                transaction.prepare("INSERT INTO samples (container_id, job_id, ts_ms, cpu_usage, memory_usage, final_cpu_usec, job_name, source_project, kind, host, service, cpu_throttled_usec, memory_peak, final_sample, interval_ms, cpu_max, memory_max, reading_count, cpu_pressure_usec, host_cpu_pressure, pool) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)")?;
            for sample in samples {
                let memory = i64::try_from(sample.memory_usage)?;
                let final_cpu = sample.final_cpu_usec.map(i64::try_from).transpose()?;
                insert.execute(rusqlite::params![
                    sample.container.container_id,
                    sample.container.job_id,
                    sample.ts_ms,
                    sample.cpu_usage,
                    memory,
                    final_cpu,
                    sample.job_name,
                    sample.source_project,
                    sample.kind,
                    sample.host,
                    sample.service,
                    sample.cpu_throttled_usec.map(i64::try_from).transpose()?,
                    sample.memory_peak.map(i64::try_from).transpose()?,
                    sample.final_sample,
                    sample.interval_ms.map(i64::try_from).transpose()?,
                    sample.cpu_max,
                    sample.memory_max.map(i64::try_from).transpose()?,
                    sample.reading_count.map(i64::try_from).transpose()?,
                    sample.cpu_pressure_usec.map(i64::try_from).transpose()?,
                    (!sample.host_cpu_pressure.is_empty())
                        .then(|| serde_json::to_string(&sample.host_cpu_pressure))
                        .transpose()?,
                    sample.pool,
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    fn read(&self, id: &ContainerId, from: i64, to: i64) -> Result<Vec<Sample>, StoreError> {
        let mut statement = self.0.prepare_cached(
            "SELECT ts_ms, cpu_usage, memory_usage, final_cpu_usec, job_name, source_project, kind, host, service, cpu_throttled_usec, memory_peak, final_sample, interval_ms, cpu_max, memory_max, reading_count, cpu_pressure_usec, host_cpu_pressure, pool FROM samples
             WHERE job_id = ?1 AND container_id = ?2 AND ts_ms >= ?3 AND ts_ms <= ?4 ORDER BY ts_ms",
        )?;
        let samples = statement
            .query_map(
                rusqlite::params![id.job_id, id.container_id, from, to],
                |row| {
                    let memory: i64 = row.get(2)?;
                    let final_cpu: Option<i64> = row.get(3)?;
                    let unsigned = |value: i64, index| {
                        u64::try_from(value).map_err(|_error| {
                            rusqlite::Error::IntegralValueOutOfRange(index, value)
                        })
                    };
                    Ok(Sample {
                        container: id.clone(),
                        ts_ms: row.get(0)?,
                        cpu_usage: row.get(1)?,
                        memory_usage: unsigned(memory, 2)?,
                        final_cpu_usec: final_cpu.map(|v| unsigned(v, 3)).transpose()?,
                        job_name: row.get(4)?,
                        source_project: row.get(5)?,
                        kind: row.get(6)?,
                        host: row.get(7)?,
                        pool: row.get(18)?,
                        service: row.get(8)?,
                        cpu_throttled_usec: row
                            .get::<_, Option<i64>>(9)?
                            .map(|v| unsigned(v, 9))
                            .transpose()?,
                        memory_peak: row
                            .get::<_, Option<i64>>(10)?
                            .map(|v| unsigned(v, 10))
                            .transpose()?,
                        final_sample: row.get(11)?,
                        interval_ms: row
                            .get::<_, Option<i64>>(12)?
                            .map(|v| unsigned(v, 12))
                            .transpose()?,
                        cpu_max: row.get(13)?,
                        reading_count: row
                            .get::<_, Option<i64>>(15)?
                            .map(|v| unsigned(v, 15))
                            .transpose()?,
                        memory_max: row
                            .get::<_, Option<i64>>(14)?
                            .map(|v| unsigned(v, 14))
                            .transpose()?,
                        cpu_pressure_usec: row
                            .get::<_, Option<i64>>(16)?
                            .map(|v| unsigned(v, 16))
                            .transpose()?,
                        host_cpu_pressure: row
                            .get::<_, Option<String>>(17)?
                            .map(|json| {
                                serde_json::from_str(&json).map_err(|error| {
                                    rusqlite::Error::FromSqlConversionFailure(
                                        17,
                                        rusqlite::types::Type::Text,
                                        Box::new(error),
                                    )
                                })
                            })
                            .transpose()?
                            .unwrap_or_default(),
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        #[cfg(test)]
        count_sample_steps(&statement);
        Ok(samples)
    }
}

#[cfg(test)]
fn count_sample_steps(statement: &rusqlite::Statement<'_>) {
    SAMPLE_LOOKUP_STEPS
        .set(SAMPLE_LOOKUP_STEPS.get() + statement.reset_status(rusqlite::StatementStatus::VmStep));
}

#[cfg(test)]
mod tests {
    use super::{ContainerId, Sample, SampleStore, SqliteSampleStore};
    use crate::allocation_snapshot::{AllocationFigures, AllocationSnapshot};

    #[test]
    fn stored_profiles_select_recent_eligible_attempts_and_percentiles() {
        use crate::run_figures::FiguresKey;
        use wrq_core::CpuPercentile;
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let key = FiguresKey::Container {
            project: "p".into(),
            job: "test".into(),
        };
        let figures = crate::run_figures::figures(&[sample("c", None)]).unwrap();
        for (job, end, outcome, profile) in [
            ("a", 1, "passed", vec![Some(1.0), Some(8.0)]),
            ("b", 2, "failed", vec![Some(3.0)]),
            ("c", 3, "oom", vec![Some(2.0), Some(2.0)]),
            ("d", 4, "cancelled", vec![Some(9.0)]),
        ] {
            store
                .save_figures(job, 0, Some(&key), outcome, end, &figures)
                .unwrap();
            store.store_profile(job, 0, &profile).unwrap();
        }
        assert_eq!(
            store
                .last_profile(&key, 3, 3, CpuPercentile::Median, 4.0)
                .unwrap(),
            // Median of 8 and 2 is 5, then capped at 4 (not median of 4 and 2).
            Some(vec![Some(2.0), Some(4.0)])
        );
        assert_eq!(
            store
                .last_profile(&key, 2, 3, CpuPercentile::Median, 4.0)
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .last_profile(&key, 3, 3, CpuPercentile::Peak, 4.0)
                .unwrap(),
            Some(vec![Some(3.0), Some(4.0)])
        );
    }

    #[test]
    fn stored_profiles_handle_missing_attempts_gaps_and_errors() {
        use crate::run_figures::FiguresKey;
        use wrq_core::CpuPercentile;
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let key = FiguresKey::Container {
            project: "p".into(),
            job: "test".into(),
        };
        let figures = crate::run_figures::figures(&[sample("c", None)]).unwrap();
        store
            .save_figures("old", 0, Some(&key), "passed", 1, &figures)
            .unwrap();
        store
            .save_figures("new", 0, Some(&key), "passed", 2, &figures)
            .unwrap();
        store.store_profile("new", 0, &[None, Some(2.0)]).unwrap();
        store.store_profile("new", 0, &[Some(9.0)]).unwrap();
        assert_eq!(
            store
                .last_profile(&key, 2, 2, CpuPercentile::P90, 4.0)
                .unwrap(),
            None
        );
        assert_eq!(
            store
                .last_profile(&key, 2, 1, CpuPercentile::P90, 4.0)
                .unwrap(),
            Some(vec![None, Some(2.0)])
        );
        assert_eq!(
            store
                .last_profile(&key, 0, 0, CpuPercentile::P90, 4.0)
                .unwrap(),
            None
        );
        store
            .0
            .execute("UPDATE attempt_profiles SET buckets = 'bad'", [])
            .unwrap();
        assert!(store
            .last_profile(&key, 2, 1, CpuPercentile::Median, 4.0)
            .is_err());
        assert!(store.store_profile("x", u64::MAX, &[]).is_err());
        store.0.execute("DROP TABLE attempt_profiles", []).unwrap();
        assert!(store
            .last_profile(&key, 2, 1, CpuPercentile::Median, 4.0)
            .is_err());
        assert!(store.store_profile("x", 0, &[]).is_err());
    }

    #[test]
    fn allocation_write_is_atomic_and_rejects_invalid_values() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut snapshot = AllocationSnapshot {
            ts_ms: 1,
            host_name: "host".into(),
            host: AllocationFigures::default(),
            pool: Some(AllocationFigures {
                used_memory: u64::MAX,
                ..Default::default()
            }),
            cpu_waiting: 0,
            memory_waiting: 0,
        };
        store.record_allocation(&snapshot).unwrap_err();
        assert_eq!(store.read_allocations(0, 2).unwrap(), []);
        snapshot.pool = None;
        store.record_allocation(&snapshot).unwrap();
        store.record_allocation(&snapshot).unwrap_err();
        for column in [
            "ts_ms",
            "declared_cpus",
            "declared_memory_mib",
            "cpu_waiting",
        ] {
            store
                .0
                .execute(&format!("UPDATE allocation_samples SET {column} = -1"), [])
                .unwrap();
            store.read_allocations(-1, 2).unwrap_err();
            store
                .0
                .execute(&format!("UPDATE allocation_samples SET {column} = 0"), [])
                .unwrap();
        }
    }

    #[test]
    fn allocation_retention_uses_the_raw_window() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut snapshot = AllocationSnapshot {
            ts_ms: 59_999,
            host_name: "host".into(),
            host: AllocationFigures::default(),
            pool: Some(AllocationFigures::default()),
            cpu_waiting: 2,
            memory_waiting: 1,
        };
        for timestamp in [59_999, 60_000, 180_000] {
            snapshot.ts_ms = timestamp;
            store.record_allocation(&snapshot).unwrap();
        }
        // The raw window begins at 120 seconds, independent of rollup retention.
        store.retain(180_000, 60_000, 120_000).unwrap();
        let records = store.read_allocations(0, 180_000).unwrap();
        assert_eq!(records.len(), 2);
        assert!(records.iter().all(|record| record.ts_ms >= 120_000));
        assert_eq!(store.read_allocations(60_000, 60_000).unwrap().len(), 0);
        assert_eq!(store.read_allocations(60_001, 179_999).unwrap().len(), 0);
        store.retain(180_000, 60_000, 120_000).unwrap();
        assert_eq!(store.read_allocations(0, 180_000).unwrap(), records);
    }

    #[test]
    fn allocation_pool_load_migration_preserves_old_rows() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let path = dir.path().join("metrics.sqlite");
        let store = SqliteSampleStore::open(&path).unwrap();
        store.0.execute_batch("ALTER TABLE allocation_samples DROP COLUMN pool_loads;
            INSERT INTO allocation_samples (ts_ms, host_name, scope, declared_cpus, declared_memory_mib,
                used_cpu_millis, used_memory, frozen_usec, reclaims, freezes)
            VALUES (42, 'host', 'host', 3, 0, 0, 0, 0, 0, 0);").unwrap();
        drop(store);
        let store = SqliteSampleStore::open(&path).unwrap();
        let rows = store.read_allocations(0, 42).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].figures.declared_cpus, 3);
        assert_eq!(rows[0].figures.pool_loads, None);
    }

    #[test]
    fn allocation_read_rejects_malformed_pool_load() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        store.0.execute_batch("INSERT INTO allocation_samples (ts_ms, host_name, scope, declared_cpus,
            declared_memory_mib, used_cpu_millis, used_memory, frozen_usec, reclaims, freezes, pool_loads)
            VALUES (42, 'host', 'host', 3, 0, 0, 0, 0, 0, 0, 'not JSON');").unwrap();
        let error = store.read_allocations(0, 42).unwrap_err();
        let Some(rusqlite::Error::FromSqlConversionFailure(column, kind, cause)) =
            error.downcast_ref::<rusqlite::Error>()
        else {
            panic!("expected a pool load conversion error, got {error:#}");
        };
        assert_eq!((*column, *kind), (18, rusqlite::types::Type::Text));
        assert_eq!(
            cause
                .downcast_ref::<serde_json::Error>()
                .unwrap()
                .classify(),
            serde_json::error::Category::Syntax
        );
    }

    #[test]
    fn allocation_records_round_trip_and_filter() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let has_throttled: bool = store.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('allocation_samples') WHERE name = 'throttled_usec')",
            [], |row| row.get(0),
        ).unwrap();
        assert!(!has_throttled);
        let figures = AllocationFigures {
            declared_cpus: 3,
            declared_memory_mib: 512,
            used_cpu_millis: 750,
            used_memory: 12345,
            ratio: Some(1.5),
            frozen_usec: 4,
            reclaims: 5,
            failed_reclaims: 2,
            freezes: 6,
            brake_held_ms: 1900,
            brake_held_admissions: 2,
            overbooked_ms: 2400,
            overbooked_admissions: 3,
            pool_loads: Some(crate::allocation_snapshot::PoolLoads {
                members: Default::default(),
                tests: Some(wrq_core::PoolLoad {
                    avg10: 20.0,
                    avg60: 30.0,
                    max_cpu_avg10: 45.0,
                }),
                lent: Some(wrq_core::PoolLoad {
                    avg10: 50.0,
                    avg60: 55.0,
                    max_cpu_avg10: 80.0,
                }),
            }),
        };
        let snapshot = AllocationSnapshot {
            ts_ms: 100,
            host_name: "host".into(),
            host: figures.clone(),
            pool: Some(AllocationFigures {
                ratio: Some(0.75),
                ..figures.clone()
            }),
            cpu_waiting: 2,
            memory_waiting: 1,
        };
        store.record_allocation(&snapshot).unwrap();
        let mut later = snapshot.clone();
        later.ts_ms = 200;
        later.pool = None;
        store.record_allocation(&later).unwrap();
        let records = store.read_allocations(100, 100).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].figures, figures);
        assert_eq!(
            (records[0].cpu_waiting, records[0].memory_waiting),
            (Some(2), Some(1))
        );
        assert_eq!(records[1].figures.ratio, Some(0.75));
        assert_eq!(
            (records[1].cpu_waiting, records[1].memory_waiting),
            (None, None)
        );
        let records = store.read_allocations(101, 200).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].figures.ratio, Some(1.5));
        assert_eq!(store.read_allocations(201, 300).unwrap(), []);
    }

    fn sample(container: &str, total: Option<u64>) -> Sample {
        Sample {
            container: ContainerId {
                container_id: container.into(),
                job_id: "job".into(),
            },
            ts_ms: 100,
            cpu_usage: 1.25,
            memory_usage: 42,
            interval_ms: None,
            reading_count: None,
            cpu_max: None,
            memory_max: None,
            job_name: None,
            source_project: None,
            kind: None,
            host: None,
            pool: None,
            service: None,
            cpu_throttled_usec: None,
            cpu_pressure_usec: None,
            host_cpu_pressure: Vec::new(),
            memory_peak: None,
            final_cpu_usec: total,
            final_sample: false,
        }
    }

    #[test]
    fn stats_snapshot_keeps_pool_and_host_totals_consistent_across_a_writer_commit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("samples.sqlite");
        let reader = SqliteSampleStore::open(&path).unwrap();
        let writer = SqliteSampleStore::open(&path).unwrap();
        let mut entry = sample("ci", None);
        entry.host = Some("pve".into());
        entry.pool = Some("tests".into());
        entry.ts_ms = 1;
        writer.write(&entry).unwrap();
        let (host, pool) = reader
            .read_snapshot(|store| {
                let host = store.window_totals(1, 2)?;
                entry.ts_ms = 2;
                writer.write(&entry)?;
                Ok((host, store.grouped_window_totals(1, 2, true)?))
            })
            .unwrap();
        assert!((host[0].cpu_hours - pool[0].cpu_hours).abs() < 1e-9);
        assert!(reader.window_totals(1, 2).unwrap()[0].cpu_hours > host[0].cpu_hours);
    }

    #[test]
    fn pool_window_totals_keep_lent_tests_and_unattributed_use_separate() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let values = [
            ("pve", Some("lent"), 1_u32, 1),
            ("pve", Some("tests"), 2, 3),
            ("pve", None, 4, 7),
            ("remote", Some("tests"), 8, 1),
        ];
        for (index, (host, pool, usage, counter)) in values.into_iter().enumerate() {
            let mut entry = sample(if host == "pve" { "same" } else { "remote" }, None);
            entry.ts_ms = 60_000 + i64::try_from(index).unwrap() * 5_000;
            entry.host = Some(host.into());
            entry.pool = pool.map(str::to_owned);
            entry.cpu_usage = f64::from(usage);
            entry.memory_usage = u64::from(usage) << 30;
            entry.cpu_throttled_usec = Some(counter * 1_000_000);
            store.write(&entry).unwrap();
            assert_eq!(
                store
                    .read(&entry.container, entry.ts_ms, entry.ts_ms)
                    .unwrap(),
                [entry]
            );
        }
        let raw = store.grouped_window_totals(60_000, 119_999, true).unwrap();
        assert_eq!(raw.len(), 3);
        for (total, (host, pool, usage, seconds)) in raw.iter().zip([
            ("pve", "lent", 1, 1.0),
            ("pve", "tests", 2, 2.0),
            ("remote", "tests", 8, 1.0),
        ]) {
            assert_eq!(total.host.as_deref(), Some(host));
            assert_eq!(total.pool.as_deref(), Some(pool));
            assert!((total.cpu_hours * 720.0 - f64::from(usage)).abs() < 1e-9);
            assert!((total.memory_gib_hours * 720.0 - f64::from(usage)).abs() < 1e-9);
            assert!((total.throttled_seconds - seconds).abs() < 1e-9);
            assert!(!total.throttled_incomplete);
        }
        let host = store.window_totals(60_000, 119_999).unwrap();
        assert_eq!(host.len(), 2);
        assert!((host[0].cpu_hours * 720.0 - 7.0).abs() < 1e-9);
        assert!((host[0].throttled_seconds - 7.0).abs() < 1e-9);
        store.retain(180_000, 60_000, 180_000).unwrap();
        let rolled = store.grouped_window_totals(60_000, 119_999, true).unwrap();
        assert_eq!(rolled.len(), raw.len());
        for (total, raw) in rolled.iter().zip(raw) {
            assert_eq!(total.host, raw.host);
            assert_eq!(total.pool, raw.pool);
            assert!((total.cpu_hours - raw.cpu_hours).abs() < 1e-9);
            assert!((total.memory_gib_hours - raw.memory_gib_hours).abs() < 1e-9);
            assert!(total.throttled_incomplete);
        }
    }

    #[test]
    fn pool_throttling_does_not_bridge_missing_boundary_counter() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        for (ts, pool, counter) in [
            (1, Some("lent"), Some(0)),
            (2, None, None),
            (3, Some("tests"), Some(3_000_000)),
            (4, Some("tests"), Some(4_000_000)),
        ] {
            let mut entry = sample("ci", None);
            entry.ts_ms = ts;
            entry.host = Some("pve".into());
            entry.pool = pool.map(str::to_owned);
            entry.cpu_throttled_usec = counter;
            store.write(&entry).unwrap();
        }
        let host = store.window_totals(1, 4).unwrap();
        assert!((host[0].throttled_seconds - 4.0).abs() < 1e-9);
        for from in [1, 3] {
            let pool = store.grouped_window_totals(from, 4, true).unwrap();
            let tests = pool
                .iter()
                .find(|row| row.pool.as_deref() == Some("tests"))
                .unwrap();
            assert!((tests.throttled_seconds - 1.0).abs() < 1e-9);
            assert!(tests.throttled_incomplete);
        }
    }

    #[test]
    fn mixed_sample_intervals_weight_window_totals_and_rollups() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut first = sample("c", None);
        first.ts_ms = 60_000;
        first.cpu_usage = 1.0;
        first.memory_usage = 1 << 30;
        let mut second = first.clone();
        second.ts_ms = 70_000;
        second.cpu_usage = 3.0;
        second.memory_usage = 3 << 30;
        second.cpu_max = Some(8.0);
        second.memory_max = Some(8 << 30);
        second.interval_ms = Some(10_000);
        store.write_batch(&[first.clone(), second.clone()]).unwrap();
        assert_eq!(
            store.read(&first.container, 0, 100_000).unwrap(),
            vec![first.clone(), second]
        );
        let expected = 35.0 / 3600.0;
        assert!(
            (store.window_totals(60_000, 70_000).unwrap()[0].cpu_hours - expected).abs() < 1e-9
        );
        assert!(
            (store.window_totals(60_000, 70_000).unwrap()[0].memory_gib_hours - expected).abs()
                < 1e-9
        );
        store.retain(180_000, 60_000, 240_000).unwrap();
        assert!(
            (store.window_totals(60_000, 70_000).unwrap()[0].cpu_hours - expected).abs() < 1e-9
        );
        let rollup = store
            .read_rollups(&first.container, 60_000, 70_000)
            .unwrap()
            .remove(0);
        assert!((rollup.cpu_mean - 7.0 / 3.0).abs() < 1e-9);
        assert_eq!((rollup.cpu_max, rollup.memory_max), (8.0, 8 << 30));
    }

    #[test]
    fn sample_host_starts_include_overlapping_rollups_and_unknown_hosts() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut old = sample("old", None);
        old.ts_ms = 60_001;
        old.host = Some("first".into());
        let mut recent = sample("recent", None);
        recent.ts_ms = 180_000;
        store.write_batch(&[old, recent]).unwrap();
        store.retain(180_000, 60_000, 240_000).unwrap();
        assert_eq!(
            store.sample_host_starts(90_000, 180_000).unwrap(),
            vec![(None, 180_000), (Some("first".into()), 60_000)]
        );
        assert_eq!(
            store.sample_host_starts(120_000, 180_000).unwrap(),
            vec![(None, 180_000)]
        );
    }

    #[test]
    fn window_throttling_groups_container_job_and_host_and_ignores_nulls() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut rows = Vec::new();
        for (job, container, host, time, throttle) in [
            ("a", "same", "one", 100, Some(1_000_000)),
            ("a", "same", "one", 200, Some(4_000_000)),
            ("a", "same", "one", 150, None),
            ("b", "same", "one", 100, Some(2_000_000)),
            ("b", "same", "one", 200, Some(3_000_000)),
            ("c", "other", "two", 100, Some(8_000_000)),
            ("c", "other", "two", 200, None),
            ("d", "other", "two", 200, None),
        ] {
            let mut row = sample(container, None);
            row.container.job_id = job.into();
            row.host = Some(host.into());
            row.ts_ms = time;
            row.cpu_throttled_usec = throttle;
            rows.push(row);
        }
        store.write_batch(&rows).unwrap();
        let totals = store.window_totals(100, 200).unwrap();
        assert_eq!(totals[0].throttled_seconds, 7.0);
        assert_eq!(totals[1].throttled_seconds, 8.0);
        assert_eq!(store.window_totals(201, 300).unwrap(), []);
        assert_eq!(
            store.window_totals(150, 200).unwrap()[0].throttled_seconds,
            4.0
        );
    }

    #[test]
    fn window_throttling_does_not_duplicate_baseline_when_host_changes() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut old = sample("container", None);
        old.ts_ms = 100;
        old.cpu_throttled_usec = Some(20_000_000);
        let mut new = old.clone();
        new.ts_ms = 200;
        new.host = Some("pve".into());
        new.cpu_throttled_usec = Some(30_000_000);
        store.write_batch(&[old, new]).unwrap();
        let totals = store.window_totals(100, 200).unwrap();
        assert_eq!(totals.len(), 2);
        assert_eq!(totals[0].throttled_seconds, 20.0);
        assert_eq!(totals[1].throttled_seconds, 10.0);
        assert_eq!(
            totals.iter().map(|row| row.throttled_seconds).sum::<f64>(),
            30.0
        );
        let mut previous = sample("container", None);
        previous.ts_ms = 90;
        previous.cpu_throttled_usec = Some(5_000_000);
        let mut last = previous.clone();
        last.ts_ms = 250;
        last.cpu_throttled_usec = Some(40_000_000);
        store.write_batch(&[previous, last]).unwrap();
        let totals = store.window_totals(100, 250).unwrap();
        assert_eq!(totals[0].throttled_seconds, 25.0);
        assert_eq!(totals[1].throttled_seconds, 10.0);
    }

    #[test]
    fn throttling_uses_previous_counter_or_earlier_trace_baseline() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        // An earlier trace kept only as a rollup; with no watermark yet it adds no use.
        store
            .0
            .execute_batch(
                "INSERT INTO sample_rollups (job_id, container_id, minute_ms, host, host_known, cpu_mean, cpu_max, cpu_count, memory_mean, memory_max, memory_count) VALUES ('job', 'pruned', 0, 'c', 1, 0, 0, 0, 0, 0, 0);",
            )
            .unwrap();
        let mut batch = Vec::new();
        for (container, host, ts_ms, counter) in [
            ("short", "a", 150, Some(3_000_000)),
            ("long", "b", 90, Some(2_000_000)),
            ("long", "b", 99, Some(4_000_000)),
            ("long", "b", 150, Some(7_000_000)),
            ("pruned", "c", 110, Some(5_000_000)),
            ("pruned", "c", 150, Some(9_000_000)),
            ("null", "d", 90, None),
            ("null", "d", 110, Some(4_000_000)),
            ("null", "d", 150, Some(6_000_000)),
        ] {
            let mut row = sample(container, None);
            row.host = Some(host.into());
            row.ts_ms = ts_ms;
            row.cpu_throttled_usec = counter;
            batch.push(row);
        }
        store.write_batch(&batch).unwrap();
        let totals = store.window_totals(100, 200).unwrap();
        assert_eq!(
            totals
                .iter()
                .map(|total| total.throttled_seconds)
                .collect::<Vec<_>>(),
            vec![3.0, 3.0, 4.0, 2.0]
        );
    }

    #[test]
    fn retention_rolls_complete_minutes_atomically_and_reads_mixed_ranges() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut first = sample("one", None);
        first.ts_ms = 60_000;
        first.cpu_usage = 1.0;
        first.memory_usage = 10;
        let mut second = first.clone();
        second.ts_ms = 90_000;
        second.cpu_usage = 3.0;
        second.memory_usage = 30;
        let mut recent = first.clone();
        recent.ts_ms = 120_000;
        store
            .write_batch(&[first.clone(), second, recent.clone()])
            .unwrap();
        store.0.execute_batch("CREATE TRIGGER interrupt BEFORE DELETE ON samples BEGIN SELECT RAISE(ABORT, 'interrupted'); END;").unwrap();
        assert!(store.retain(180_000, 60_000, 300_000).is_err());
        assert_eq!(
            store
                .read_rollups(&first.container, 60_000, 119_999)
                .unwrap(),
            []
        );
        assert_eq!(store.read(&first.container, 0, 200_000).unwrap().len(), 3);
        store.0.execute_batch("DROP TRIGGER interrupt;").unwrap();
        store.retain(180_000, 60_000, 300_000).unwrap();
        let rollups = store
            .read_rollups(&first.container, 119_999, 120_000)
            .unwrap();
        assert_eq!(rollups.len(), 1);
        assert_eq!(
            (
                rollups[0].minute_start_ms,
                rollups[0].cpu_mean,
                rollups[0].cpu_max,
                rollups[0].cpu_count
            ),
            (60_000, 2.0, 3.0, 2)
        );
        assert_eq!(
            (
                rollups[0].memory_mean,
                rollups[0].memory_max,
                rollups[0].memory_count
            ),
            (20.0, 30, 2)
        );
        assert_eq!(
            store.read(&first.container, 120_000, 200_000).unwrap(),
            vec![recent]
        );
        store.retain(180_000, 60_000, 300_000).unwrap();
        assert_eq!(
            store
                .read_rollups(&first.container, 0, 119_999)
                .unwrap()
                .len(),
            1
        );
        store.retain(420_000, 60_000, 300_000).unwrap();
        assert_eq!(
            store.read_rollups(&first.container, 0, 119_999).unwrap(),
            []
        );
    }

    #[test]
    fn a_retention_pass_committed_between_the_two_reads_of_a_snapshot_loses_no_minute() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let path = dir.path().join("samples.sqlite");
        let reader = SqliteSampleStore::open(&path).unwrap();
        let maintainer = SqliteSampleStore::open(&path).unwrap();
        let mut value = sample("one", None);
        value.ts_ms = 60_000;
        let mut later = value.clone();
        later.ts_ms = 90_000;
        reader.write_batch(&[value.clone(), later]).unwrap();
        let (samples, rollups) = reader
            .snapshot(&value.container, 0, 200_000, || {
                maintainer.retain(180_000, 60_000, 300_000)
            })
            .unwrap();
        assert_eq!((samples.len(), rollups.len()), (2, 0), "the minute, once");
        assert_eq!(
            reader.read(&value.container, 0, 200_000).unwrap(),
            [],
            "the pass did commit: a read on its own after it finds no raw rows"
        );
        let (samples, rollups) = reader
            .read_with_rollups(&value.container, 0, 200_000)
            .unwrap();
        assert_eq!((samples.len(), rollups.len()), (0, 1));
        assert_eq!(rollups[0].cpu_count, 2);
    }

    #[test]
    fn late_samples_merge_into_persisted_rollups_and_pruning_uses_indexes() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let path = dir.path().join("samples.sqlite");
        let mut value = sample("one", None);
        value.ts_ms = 60_000;
        value.cpu_usage = 1.0;
        let store = SqliteSampleStore::open(&path).unwrap();
        store.write(&value).unwrap();
        store.retain(180_000, 60_000, 300_000).unwrap();
        drop(store);
        let store = SqliteSampleStore::open(&path).unwrap();
        value.cpu_usage = 3.0;
        store.write(&value).unwrap();
        store.retain(180_000, 60_000, 300_000).unwrap();
        let rows = store
            .read_rollups(&value.container, 60_000, 60_000)
            .unwrap();
        assert_eq!(
            (rows[0].cpu_mean, rows[0].cpu_max, rows[0].cpu_count),
            (2.0, 3.0, 2)
        );
        assert_eq!(
            store
                .read_rollups(&value.container, 120_000, 180_000)
                .unwrap(),
            []
        );
        assert_eq!(store.read_rollups(&value.container, 2, 1).unwrap(), []);
        for table in ["samples", "sample_rollups"] {
            let column = if table == "samples" {
                "ts_ms"
            } else {
                "minute_ms"
            };
            let plan: String = store
                .0
                .query_row(
                    &format!("EXPLAIN QUERY PLAN DELETE FROM {table} WHERE {column} < 100"),
                    [],
                    |row| row.get(3),
                )
                .unwrap();
            assert!(plan.contains("INDEX"), "{plan}");
        }
    }

    #[test]
    fn retention_is_scheduled_without_waiting_for_a_database_writer() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let path = dir.path().join(super::FILE);
        let store = SqliteSampleStore::open(&path).unwrap();
        store.0.execute_batch("BEGIN IMMEDIATE").unwrap();
        let mut task = None;
        let mut last = 0;
        super::maintenance_tick(dir.path(), 120_000, 0, 1, &mut last, &mut task);
        assert!(task.is_some());
        store.0.execute_batch("ROLLBACK").unwrap();
        task.take().unwrap().join().unwrap();
    }

    #[test]
    fn window_totals_cover_lagged_rollups_and_late_samples_by_host() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut old = sample("old", None);
        old.ts_ms = 60_000;
        old.host = Some("a".into());
        old.cpu_usage = 2.0;
        let now = 20 * 86_400_000;
        let mut recent = sample("new", None);
        recent.ts_ms = now - 60_000;
        recent.host = Some("b".into());
        recent.cpu_usage = 4.0;
        store.write_batch(&[old.clone(), recent.clone()]).unwrap();
        let totals = store.window_totals(0, now).unwrap();
        assert_eq!(totals.len(), 2);
        assert_eq!(totals[0].cpu_hours, 2.0 * 5.0 / 3600.0);
        store.0.execute_batch("CREATE TRIGGER interrupt_rollup BEFORE INSERT ON sample_rollups BEGIN SELECT RAISE(ABORT, 'failed'); END;").unwrap();
        assert!(store
            .retain(now, 14 * 86_400_000, 365 * 86_400_000)
            .is_err());
        assert_eq!(store.window_totals(0, now).unwrap(), totals);
        store
            .0
            .execute_batch("DROP TRIGGER interrupt_rollup;")
            .unwrap();
        store
            .retain(now, 14 * 86_400_000, 365 * 86_400_000)
            .unwrap();
        let mut retained = totals.clone();
        retained[0].throttled_incomplete = true;
        assert_eq!(store.window_totals(0, now).unwrap(), retained);
        assert_eq!(
            store.window_totals(60_000, 119_999).unwrap(),
            vec![retained[0].clone()]
        );
        assert_eq!(
            store.window_totals(now - 60_000, now).unwrap(),
            vec![totals[1].clone()]
        );
        store.write(&old).unwrap();
        let late = store.window_totals(0, now).unwrap();
        assert_eq!(late[0].cpu_hours, 4.0 * 5.0 / 3600.0);
        store
            .retain(now, 14 * 86_400_000, 365 * 86_400_000)
            .unwrap();
        assert_eq!(store.window_totals(0, now).unwrap(), late);
    }

    #[test]
    fn retention_reports_an_unavailable_store() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut task = None;
        let mut last = 0;
        super::maintenance_tick(
            &dir.path().join("missing"),
            120_000,
            14,
            365,
            &mut last,
            &mut task,
        );
        task.take().unwrap().join().unwrap();
        assert_eq!(last, 120_000);
    }

    #[test]
    fn scheduled_retention_uses_current_host_policy() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[metrics]\nraw_days=0\nrollup_days=1").unwrap();
        let coordinator = crate::Coordinator::open(
            crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
            dir.path().into(),
            config,
            1000,
        )
        .unwrap();
        let value = sample("one", None);
        coordinator
            .samples
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .write(&value)
            .unwrap();
        let mut last = 0;
        let mut task = None;
        super::maintain(&coordinator, 59_999, &mut last, &mut task);
        assert_eq!(last, 0);
        super::maintain(&coordinator, 120_000, &mut last, &mut task);
        task.take().unwrap().join().unwrap();
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        assert_eq!(store.read(&value.container, 0, 1000).unwrap(), []);
        assert_eq!(
            store.read_rollups(&value.container, 0, 1000).unwrap().len(),
            1
        );
        drop(store);
        super::maintain(&coordinator, 120_001, &mut last, &mut task);
        assert_eq!(last, 120_000);
    }

    #[test]
    fn attributes_and_optional_counters_round_trip() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut value = sample("sidecar", None);
        value.job_name = Some("test".into());
        value.source_project = Some("project".into());
        value.kind = Some("container".into());
        value.host = Some("host".into());
        value.service = Some("db".into());
        value.cpu_throttled_usec = Some(123);
        value.cpu_pressure_usec = Some(500);
        value.host_cpu_pressure = vec![
            wrq_runner::HostPressureSegment {
                start_ms: 10,
                end_ms: 20,
                share_ppm: 31_000,
            },
            wrq_runner::HostPressureSegment {
                start_ms: 30,
                end_ms: 40,
                share_ppm: 50_000,
            },
        ];
        value.memory_peak = Some(7 << 30);
        value.final_sample = true;
        store.write(&value).unwrap();
        assert_eq!(
            store.read(&value.container, 0, 200).unwrap(),
            vec![value.clone()]
        );
        store
            .0
            .execute("UPDATE samples SET host_cpu_pressure = 'invalid json'", [])
            .unwrap();
        store.read(&value.container, 0, 200).unwrap_err();
    }

    fn finish_test(
        store: Option<&std::sync::Mutex<SqliteSampleStore>>,
        job: &crate::Job,
        attempt: &wrq_runner::Attempt,
    ) -> Result<(), super::StoreError> {
        super::finish(store, job, attempt, &wrq_core::AdmitByHistory::default())
    }

    fn job() -> crate::Job {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::Coordinator::open(
            crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
            dir.path().into(),
            wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap(),
            1000,
        )
        .unwrap();
        let submission = crate::coordinator_tests::tla_submission();
        coordinator.submit(&submission, 1).unwrap();
        let mut job = coordinator.state.jobs[&submission.id].clone();
        job.host = Some("pve".into());
        job
    }

    fn wire(final_sample: bool) -> wrq_runner::WireSample {
        wrq_runner::WireSample {
            container_id: "c1".into(),
            job_id: "label".into(),
            service: Some("db".into()),
            kind: Some("container".into()),
            ts_ms: 5000,
            cpu_usage: 1500,
            memory_usage: 1 << 20,
            usage_usec: Some(9_000_000),
            throttled_usec: Some(40),
            cpu_pressure_usec: Some(500),
            host_cpu_pressure: vec![wrq_runner::HostPressureSegment {
                start_ms: 1000,
                end_ms: 5000,
                share_ppm: 100_000,
            }],
            memory_peak: Some(2 << 20),
            final_sample,
            ..Default::default()
        }
    }

    #[test]
    fn a_wire_sample_is_stored_with_its_jobs_attributes() {
        let job = job();
        let stored = super::stored(&wire(false), &job);
        assert_eq!(stored.cpu_pressure_usec, Some(500));
        assert_eq!(stored.host_cpu_pressure, wire(false).host_cpu_pressure);
        assert_eq!(
            (
                stored.container.job_id.as_str(),
                stored.cpu_usage,
                stored.job_name.as_deref(),
                stored.source_project.as_deref(),
                stored.host.as_deref(),
                stored.service.as_deref(),
                stored.memory_peak,
                stored.cpu_throttled_usec,
            ),
            (
                job.id.as_str(),
                1.5,
                Some(job.name.as_str()),
                Some(job.source.project.as_str()),
                Some("pve"),
                Some("db"),
                Some(2 << 20),
                Some(40),
            )
        );
        assert_eq!(
            stored.final_cpu_usec, None,
            "only a final sample carries its total"
        );
        assert_eq!(
            super::stored(&wire(true), &job).final_cpu_usec,
            Some(9_000_000)
        );
        let mut without_cpu = wire(true);
        without_cpu.usage_usec = None;
        let value = super::stored(&without_cpu, &job);
        assert!(value.final_sample);
        assert_eq!(value.final_cpu_usec, None);
    }

    #[test]
    fn kept_samples_are_written_and_a_failed_write_loses_only_that_batch() {
        let job = job();
        let store = std::sync::Mutex::new(
            SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap(),
        );
        super::keep(Some(&store), &job, None, &[]);
        super::keep(None, &job, None, &[wire(false)]);
        super::keep(Some(&store), &job, None, &[wire(false), wire(true)]);
        let id = ContainerId {
            container_id: "c1".into(),
            job_id: job.id.clone(),
        };
        assert_eq!(store.lock().unwrap().read(&id, 0, 10_000).unwrap().len(), 2);
        store
            .lock()
            .unwrap()
            .0
            .execute("DROP TABLE samples", [])
            .unwrap();
        super::keep(Some(&store), &job, None, &[wire(false)]);
    }

    #[test]
    fn a_store_that_cannot_open_is_none() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        assert!(super::open_beside(&dir.path().join("missing")).is_none());
        assert!(super::open_beside(dir.path()).is_some());
    }

    #[test]
    fn opens_existing_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("samples.sqlite");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE samples (container_id TEXT NOT NULL, job_id TEXT NOT NULL, ts_ms INTEGER NOT NULL, cpu_usage REAL NOT NULL, memory_usage INTEGER NOT NULL, final_cpu_usec INTEGER); INSERT INTO samples VALUES ('one', 'job', 100, 1.25, 42, NULL);").unwrap();
        drop(db);
        let store = SqliteSampleStore::open(&path).unwrap();
        let mut new = sample("one", None);
        new.ts_ms = 101;
        new.service = Some("db".into());
        store.write(&new).unwrap();
        assert_eq!(
            store.read(&new.container, 0, 200).unwrap(),
            vec![sample("one", None), new]
        );
    }

    #[test]
    fn write_and_read() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let value = sample("one", None);
        store.write(&value).unwrap();
        assert_eq!(store.read(&value.container, 0, 200).unwrap(), vec![value]);
    }

    #[test]
    fn reopen_preserves_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("samples.sqlite");
        let value = sample("one", None);
        SqliteSampleStore::open(&path)
            .unwrap()
            .write(&value)
            .unwrap();
        let store = SqliteSampleStore::open(&path).unwrap();
        assert_eq!(store.read(&value.container, 0, 200).unwrap(), vec![value]);
    }

    #[test]
    fn window_totals_aggregate_one_job_and_empty_ranges() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut value = sample("one", None);
        value.host = Some("pve".into());
        value.cpu_usage = 2.0;
        value.memory_usage = 1 << 30;
        store.write(&value).unwrap();
        let totals = store.window_totals(100, 100).unwrap();
        assert_eq!(totals.len(), 1);
        assert_eq!(totals[0].host.as_deref(), Some("pve"));
        assert!((totals[0].cpu_hours - 10.0 / 3600.0).abs() < 1e-9);
        assert!((totals[0].memory_gib_hours - 5.0 / 3600.0).abs() < 1e-9);
        assert_eq!(store.window_totals(101, 200).unwrap(), []);
        let mut other = value.clone();
        other.host = None;
        store.write(&other).unwrap();
        assert_eq!(store.window_totals(100, 100).unwrap().len(), 2);
    }

    #[test]
    fn window_totals_include_samples_from_more_than_500_jobs() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let samples: Vec<_> = (0..501)
            .map(|n| {
                let mut value = sample(&format!("container-{n}"), None);
                value.container.job_id = format!("job-{n}");
                value.host = Some("pve".into());
                value.cpu_usage = 1.0;
                value.memory_usage = 1 << 30;
                value
            })
            .collect();
        store.write_batch(&samples).unwrap();
        let totals = store.window_totals(0, 200).unwrap();
        assert_eq!(totals.len(), 1);
        assert!((totals[0].cpu_hours - 501.0 * 5.0 / 3600.0).abs() < 1e-9);
        assert!((totals[0].memory_gib_hours - 501.0 * 5.0 / 3600.0).abs() < 1e-9);
        assert_eq!(store.window_totals(101, 200).unwrap(), []);
    }

    #[test]
    fn settlement_stores_profile_and_retry_is_idempotent() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let coordinator = crate::fixtures::basic(dir.path()).unwrap();
        let job = &coordinator.state.jobs["job-1"];
        let store = std::sync::Mutex::new(
            SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap(),
        );
        let mut reading = sample("main", None);
        reading.container.job_id.clone_from(&job.id);
        reading.ts_ms = 11_000;
        reading.interval_ms = Some(10_000);
        reading.reading_count = Some(10);
        reading.cpu_usage = 0.5;
        store.lock().unwrap().write(&reading).unwrap();
        let mut short = reading.clone();
        short.ts_ms = 21_000;
        short.reading_count = Some(4);
        store.lock().unwrap().write(&short).unwrap();
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.started_ms = 1000;
        attempt.ended_ms = Some(21_000);
        attempt.phase = wrq_runner::Phase::Ended;
        attempt.cleaned = true;
        attempt.outcome = Some(wrq_runner::Outcome::Passed);
        store.lock().unwrap().0.execute_batch("CREATE TRIGGER fail_figures BEFORE INSERT ON run_figures BEGIN SELECT RAISE(ABORT, 'retry'); END;").unwrap();
        finish_test(Some(&store), job, &attempt).unwrap_err();
        store
            .lock()
            .unwrap()
            .0
            .execute_batch("DROP TRIGGER fail_figures")
            .unwrap();
        finish_test(Some(&store), job, &attempt).unwrap();
        finish_test(Some(&store), job, &attempt).unwrap();
        let profile = store
            .lock()
            .unwrap()
            .last_profile(
                &job.figures_key().unwrap(),
                1,
                1,
                wrq_core::CpuPercentile::Median,
                8.0,
            )
            .unwrap();
        assert_eq!(profile, Some(vec![Some(0.5)]));
    }

    #[test]
    fn settlement_preserves_usage_above_old_quota_for_later_jobs() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let coordinator = crate::fixtures::basic(dir.path()).unwrap();
        let mut job = coordinator.state.jobs["job-1"].clone();
        job.job_file = format!("[jobs.{}]\nkind='container'\ncpus=4\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n", job.name);
        let store = std::sync::Mutex::new(
            SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap(),
        );
        for container in ["main", "sidecar"] {
            let mut reading = sample(container, None);
            reading.container.job_id.clone_from(&job.id);
            reading.ts_ms = 11_000;
            reading.interval_ms = Some(10_000);
            reading.reading_count = Some(10);
            reading.cpu_usage = 3.0;
            store.lock().unwrap().write(&reading).unwrap();
        }
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.started_ms = 1000;
        attempt.ended_ms = Some(11_000);
        attempt.phase = wrq_runner::Phase::Ended;
        attempt.cleaned = true;
        attempt.outcome = Some(wrq_runner::Outcome::Passed);
        finish_test(Some(&store), &job, &attempt).unwrap();
        let store = store.lock().unwrap();
        let key = job.figures_key().unwrap();
        assert_eq!(
            store
                .last_profile(&key, 1, 1, wrq_core::CpuPercentile::Median, 8.0)
                .unwrap(),
            Some(vec![Some(6.0)])
        );
        assert_eq!(
            store
                .last_profile(&key, 1, 1, wrq_core::CpuPercentile::Median, 4.0)
                .unwrap(),
            Some(vec![Some(4.0)])
        );
    }

    #[test]
    fn settlement_does_not_invent_figures_without_samples_and_reports_store_errors() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let coordinator = crate::fixtures::basic(dir.path()).unwrap();
        let job = &coordinator.state.jobs["job-1"];
        let store = std::sync::Mutex::new(
            SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap(),
        );
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.phase = wrq_runner::Phase::Ended;
        attempt.cleaned = true;
        attempt.started_ms = 1000;
        attempt.ended_ms = Some(2000);
        finish_test(Some(&store), job, &attempt).unwrap();
        assert!(store
            .lock()
            .unwrap()
            .attempt_figures(&job.id, 0)
            .unwrap()
            .is_none());
        store
            .lock()
            .unwrap()
            .0
            .execute("DROP TABLE run_figures", [])
            .unwrap();
        finish_test(Some(&store), job, &attempt).unwrap_err();
    }

    #[test]
    fn settlement_keeps_key_outcome_and_ignores_unfinished_attempts() {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let coordinator = crate::fixtures::basic(dir.path()).unwrap();
        let mut job = coordinator.state.jobs["job-1"].clone();
        let store = std::sync::Mutex::new(
            SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap(),
        );
        let mut value = sample("main", None);
        value.container.job_id.clone_from(&job.id);
        value.ts_ms = 5000;
        store.lock().unwrap().write(&value).unwrap();
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.started_ms = 1000;
        attempt.ended_ms = Some(10_000);
        finish_test(None, &job, &attempt).unwrap();
        finish_test(Some(&store), &job, &attempt).unwrap();
        assert_eq!(
            store.lock().unwrap().attempt_figures(&job.id, 0).unwrap(),
            None
        );
        attempt.phase = wrq_runner::Phase::Ended;
        attempt.cleaned = false;
        finish_test(Some(&store), &job, &attempt).unwrap();
        assert_eq!(
            store.lock().unwrap().attempt_figures(&job.id, 0).unwrap(),
            None
        );
        attempt.cleaned = true;
        for (number, outcome, expected) in [
            (0, wrq_runner::Outcome::Passed, "passed"),
            (1, wrq_runner::Outcome::Failed(1), "failed"),
            (2, wrq_runner::Outcome::Oom, "oom"),
            (3, wrq_runner::Outcome::Cancelled, "other"),
        ] {
            job.attempt_number = number;
            attempt.outcome = Some(outcome);
            finish_test(Some(&store), &job, &attempt).unwrap();
            let db = store.lock().unwrap();
            let (key, stored): (String, String) =
                db.0.query_row(
                    "SELECT grouping_key, outcome FROM run_figures WHERE job_id=?1 AND attempt=?2",
                    rusqlite::params![job.id, i64::try_from(number).unwrap()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(stored, expected);
            assert_eq!(
                serde_json::from_str::<crate::run_figures::FiguresKey>(&key).unwrap(),
                crate::run_figures::FiguresKey::Container {
                    project: job.source.project.clone(),
                    job: job.name.clone()
                }
            );
        }
        let config = wrq_core::HostConfig::parse("[cpus]\ngeneral=[0]\ntla=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://forgejo/api/v1'\nrepositories=['o/r']\ntoken_file='/t'\n").unwrap().only_forgejo().unwrap().clone();
        job.ci = Some(
            crate::forgejo_job::ci_job_request(
                "handle",
                "o/r",
                crate::forgejo_job::CiProfile::DEFAULT,
                &config,
            )
            .unwrap(),
        );
        job.attempt_number = 4;
        finish_test(Some(&store), &job, &attempt).unwrap();
        let db = store.lock().unwrap();
        let key: Option<String> =
            db.0.query_row(
                "SELECT grouping_key FROM run_figures WHERE job_id=?1 AND attempt=4",
                [&job.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(key, None);
        drop(db);
        job.forgejo = Some(crate::http_tests::forgejo_source());
        job.ci.as_mut().unwrap().workflow_id = Some("checks.yml".into());
        job.attempt_number = 5;
        finish_test(Some(&store), &job, &attempt).unwrap();
        let db = store.lock().unwrap();
        let key: String =
            db.0.query_row(
                "SELECT grouping_key FROM run_figures WHERE job_id=?1 AND attempt=5",
                [&job.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<crate::run_figures::FiguresKey>(&key).unwrap(),
            job.figures_key().unwrap()
        );
    }

    #[test]
    fn last_figures_filter_and_order_eligible_attempts() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let key = crate::run_figures::FiguresKey::Container {
            project: "p".into(),
            job: "j".into(),
        };
        let other = crate::run_figures::FiguresKey::Container {
            project: "p".into(),
            job: "other".into(),
        };
        let mut figures = crate::run_figures::figures(&[sample("one", None)]).unwrap();
        for (n, outcome) in [
            (1_u32, "passed"),
            (2, "cancelled"),
            (3, "failed"),
            (4, "oom"),
            (5, "timeout"),
            (6, "error"),
        ] {
            figures.cpu_p90 = f64::from(n);
            store
                .save_figures(
                    "job",
                    u64::from(n),
                    Some(&key),
                    outcome,
                    u64::from(n),
                    &figures,
                )
                .unwrap();
        }
        store
            .save_figures("other", 0, Some(&other), "passed", 100, &figures)
            .unwrap();
        let result = store.last_figures(&key, 2).unwrap();
        assert_eq!(
            result.iter().map(|f| f.cpu_p90).collect::<Vec<_>>(),
            vec![4.0, 3.0]
        );
        let all = store.last_figures(&key, 10).unwrap();
        assert_eq!(
            all.iter().map(|f| f.cpu_p90).collect::<Vec<_>>(),
            vec![4.0, 3.0, 1.0]
        );
        assert_eq!(store.last_figures(&key, 0).unwrap(), []);
        assert_eq!(
            store
                .last_figures(
                    &crate::run_figures::FiguresKey::Container {
                        project: "missing".into(),
                        job: "j".into()
                    },
                    10
                )
                .unwrap(),
            []
        );
        let index: String = store
            .0
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='index' AND name='run_figures_key_end'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(index.contains("run_figures(grouping_key, ended_ms DESC)"));
        store
            .0
            .execute(
                "UPDATE run_figures SET figures = 'invalid' WHERE job_id = 'job' AND attempt = 4",
                [],
            )
            .unwrap();
        store.last_figures(&key, 1).unwrap_err();
        store.0.execute("DROP TABLE run_figures", []).unwrap();
        store.last_figures(&key, 1).unwrap_err();
    }

    #[test]
    fn last_attempts_returns_eligible_identities_in_order() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let key = crate::run_figures::FiguresKey::Container {
            project: "p".into(),
            job: "j".into(),
        };
        let other = crate::run_figures::FiguresKey::Container {
            project: "p".into(),
            job: "other".into(),
        };
        let figures = crate::run_figures::figures(&[sample("one", None)]).unwrap();
        for (number, outcome) in [
            (1, "passed"),
            (2, "cancelled"),
            (3, "failed"),
            (4, "oom"),
            (5, "timeout"),
            (6, "error"),
        ] {
            store
                .save_figures("job", number, Some(&key), outcome, number * 100, &figures)
                .unwrap();
        }
        store
            .save_figures("other", 0, Some(&other), "passed", 900, &figures)
            .unwrap();
        let attempts = store.last_attempts(&key, 2).unwrap();
        assert_eq!(
            attempts
                .iter()
                .map(|a| (a.job.as_str(), a.attempt, a.ended_ms))
                .collect::<Vec<_>>(),
            vec![("job", 4, 400), ("job", 3, 300)]
        );
        assert_eq!(
            store
                .last_attempts(&key, 10)
                .unwrap()
                .iter()
                .map(|a| a.attempt)
                .collect::<Vec<_>>(),
            vec![4, 3, 1]
        );
        assert!(store.last_attempts(&key, 0).unwrap().is_empty());
        let missing = crate::run_figures::FiguresKey::Container {
            project: "missing".into(),
            job: "j".into(),
        };
        assert!(store.last_attempts(&missing, 10).unwrap().is_empty());
        let reading = sample("one", None);
        store.write(&reading).unwrap();
        let id = store.containers(&attempts[0].job).unwrap();
        assert_eq!(store.read(&id[0], 0, 200).unwrap(), vec![reading]);
        store.0.execute("DROP TABLE run_figures", []).unwrap();
        assert!(store.last_attempts(&key, 10).is_err());
    }

    #[test]
    fn stored_attempt_figures_are_keyed_by_attempt() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let figures = crate::run_figures::figures(&[sample("one", None)]).unwrap();
        let key = crate::run_figures::FiguresKey::Container {
            project: "p".into(),
            job: "j".into(),
        };
        store
            .save_figures("job", 0, Some(&key), "passed", 100, &figures)
            .unwrap();
        assert_eq!(
            store.attempt_figures("job", 0).unwrap(),
            Some(figures.clone())
        );
        assert_eq!(store.attempt_figures("job", 1).unwrap(), None);
        store
            .save_figures("job", 1, None, "cancelled", 200, &figures)
            .unwrap();
        assert_eq!(store.attempt_figures("job", 1).unwrap(), Some(figures));
    }

    #[test]
    fn containers_of_one_job_are_separate() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let first = sample("one", None);
        let second = sample("two", None);
        store.write(&first).unwrap();
        store.write(&second).unwrap();
        assert_eq!(store.read(&first.container, 0, 200).unwrap(), vec![first]);
        assert_eq!(store.read(&second.container, 0, 200).unwrap(), vec![second]);
    }

    #[test]
    fn batch_is_durable_and_atomic_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("samples.sqlite");
        let first = sample("one", None);
        let second = sample("two", Some(42));
        {
            let store = SqliteSampleStore::open(&path).unwrap();
            store.write_batch(&[first.clone(), second.clone()]).unwrap();
        }
        let store = SqliteSampleStore::open(&path).unwrap();
        assert_eq!(
            store.read(&first.container, 0, 200).unwrap(),
            vec![first.clone()]
        );
        assert_eq!(store.read(&second.container, 0, 200).unwrap(), vec![second]);
        let mut invalid = first.clone();
        invalid.memory_usage = u64::MAX;
        let mut extra = first.clone();
        extra.ts_ms = 101;
        assert!(store.write_batch(&[extra.clone(), invalid]).is_err());
        store.0.execute_batch("CREATE TRIGGER reject_second BEFORE INSERT ON samples WHEN NEW.ts_ms = 102 BEGIN SELECT RAISE(ABORT, 'rejected'); END;").unwrap();
        let mut rejected = first.clone();
        rejected.ts_ms = 102;
        assert!(store.write_batch(&[extra, rejected]).is_err());
        drop(store);
        let reopened = SqliteSampleStore::open(&path).unwrap();
        assert_eq!(
            reopened.read(&first.container, 0, 200).unwrap(),
            vec![first]
        );
    }

    #[test]
    fn missing_table_fails_reads_and_writes() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        store.0.execute("DROP TABLE samples", []).unwrap();
        let value = sample("one", None);
        assert!(store.write(&value).is_err());
        assert!(store.read(&value.container, 0, 200).is_err());
        store.window_totals(0, 200).unwrap_err();
    }

    #[test]
    fn negative_counter_is_rejected_on_read() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let value = sample("one", None);
        store.write(&value).unwrap();
        store
            .0
            .execute("UPDATE samples SET memory_usage = -1", [])
            .unwrap();
        assert!(store.read(&value.container, 0, 200).is_err());
    }

    #[test]
    fn out_of_range_counters_are_rejected_on_write() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let mut value = sample("one", None);
        value.memory_usage = u64::MAX;
        assert!(store.write(&value).is_err());
        value.memory_usage = 0;
        value.final_cpu_usec = Some(u64::MAX);
        assert!(store.write(&value).is_err());
    }

    #[test]
    fn nullable_final_total_round_trips() {
        let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
        let first = sample("one", None);
        let mut second = sample("one", Some(123));
        second.ts_ms = 101;
        store.write(&first).unwrap();
        store.write(&second).unwrap();
        assert_eq!(
            store.read(&first.container, 0, 200).unwrap(),
            vec![first, second]
        );
    }
}

//! Implements SQLite sample, rollup, profile and run-figure storage.
//! Retention and writes use transactions; allocation operations delegate to their own module.
use super::sqlite::{read_integer, read_optional_integer};
use super::{
    AllocationRecord, ContainerId, RecentAttempt, Rollup, Sample, SampleStore, SqliteSampleStore,
    StoreError, WindowTotal,
};
use crate::run_figures::{FiguresKey, RunFigures};
use crate::runner_usage::UsageMinute;
use rusqlite::{params, OptionalExtension, Row};
use std::time::Duration;
use wrq_core::UnixMillis;

const MINUTE_MS: i64 = super::MINUTE.as_secs().cast_signed() * 1000;
const HOUR_MS: i64 = Duration::from_hours(1).as_secs().cast_signed() * 1000;

macro_rules! figures_columns {
    () => {
        "cpu_mean, cpu_median, cpu_p90, cpu_peak, memory_peak,
         throttled_usec, frozen_usec, contended_share, memory_summed"
    };
}

const ATTEMPT_FIGURES: &str = concat!(
    "SELECT ",
    figures_columns!(),
    " FROM run_figures WHERE job_id = ?1 AND attempt = ?2"
);

macro_rules! recent_figures {
    ($columns:expr, $filters:literal) => {
        concat!(
            "SELECT ",
            $columns,
            " FROM run_figures
             WHERE key_kind = ?1 AND key_project IS ?2 AND key_forge IS ?3
               AND key_repo IS ?4 AND key_workflow IS ?5 AND key_job = ?6
               AND outcome IN ('passed', 'failed', 'oom') ",
            $filters,
            " ORDER BY ended_ms DESC, job_id DESC, attempt DESC LIMIT ?7",
        )
    };
}

#[derive(Default)]
struct KeyColumns<'a> {
    kind: Option<&'static str>,
    project: Option<&'a str>,
    forge: Option<&'a str>,
    repo: Option<i64>,
    workflow: Option<&'a str>,
    job: Option<&'a str>,
}

impl<'a> From<&'a FiguresKey> for KeyColumns<'a> {
    fn from(key: &'a FiguresKey) -> Self {
        match key {
            FiguresKey::Container { project, job } => Self {
                kind: Some("container"),
                project: Some(project),
                job: Some(job),
                ..Self::default()
            },
            FiguresKey::Ci {
                repo_id,
                workflow,
                job,
            } => Self {
                kind: Some("ci"),
                repo: Some(repo_id.cast_signed()),
                workflow: Some(workflow),
                job: Some(job),
                ..Self::default()
            },
            FiguresKey::NamedCi {
                forge_name,
                repo_id,
                workflow,
                job,
            } => Self {
                kind: Some("named_ci"),
                forge: Some(forge_name),
                repo: Some(repo_id.cast_signed()),
                workflow: Some(workflow),
                job: Some(job),
                ..Self::default()
            },
        }
    }
}

impl<'a> KeyColumns<'a> {
    fn query(&self, limit: u32, max_share: Option<f64>) -> impl rusqlite::Params + use<'a> {
        (
            self.kind,
            self.project,
            self.forge,
            self.repo,
            self.workflow,
            self.job,
            limit,
            max_share,
        )
    }
}

// SQLite INTEGER is signed. Bit-preserving casts keep the full range of unsigned
// values previously stored as JSON numbers; SQL does not do arithmetic on them.
fn read_figures(row: &Row<'_>) -> rusqlite::Result<RunFigures> {
    Ok(RunFigures {
        cpu_mean: row.get(0)?,
        cpu_median: row.get(1)?,
        cpu_p90: row.get(2)?,
        cpu_peak: row.get(3)?,
        memory_peak: row.get::<_, i64>(4)?.cast_unsigned(),
        throttled_usec: row.get::<_, i64>(5)?.cast_unsigned(),
        frozen_usec: row.get::<_, i64>(6)?.cast_unsigned(),
        contended_share: row.get(7)?,
        memory_summed: row.get(8)?,
    })
}

// Keep signed cutoffs: an age may extend before the Unix epoch.
fn bucket_start(time: i64, bucket_ms: i64) -> i64 {
    time.saturating_sub(time.rem_euclid(bucket_ms))
}

impl SqliteSampleStore {
    pub(super) fn retain_ages(
        &self,
        now: UnixMillis,
        raw_age: Duration,
        rollup_age: Duration,
    ) -> Result<(), StoreError> {
        self.retain(
            super::sqlite_millis(now),
            i64::try_from(raw_age.as_millis())?,
            i64::try_from(rollup_age.as_millis())?,
        )
    }
}

impl SampleStore for SqliteSampleStore {
    fn write_runner_usage(&self, minute: &UsageMinute<'_>) -> Result<(), StoreError> {
        self.write_runner_usage_rows(minute)
    }

    fn record_allocation(
        &self,
        snapshots: &[crate::allocation_snapshot::AllocationSnapshot],
    ) -> Result<(), StoreError> {
        self.record_allocation_rows(snapshots)
    }

    fn pool_contention(
        &self,
        job: &crate::Job,
        attempt: &wrq_runner::Attempt,
        from: i64,
        to: i64,
        pct: u32,
    ) -> Result<Vec<(i64, i64, bool)>, StoreError> {
        self.pool_contention_rows(job, attempt, from, to, pct)
    }

    fn read_allocations(&self, from: i64, to: i64) -> Result<Vec<AllocationRecord>, StoreError> {
        self.read_allocations_rows(from, to)
    }

    fn grouped_window_totals(
        &self,
        from: i64,
        to: i64,
        by_pool: bool,
    ) -> Result<Vec<WindowTotal>, StoreError> {
        self.grouped_window_totals_rows(from, to, by_pool)
    }

    fn save_figures(
        &self,
        job: &str,
        attempt: u64,
        key: Option<&FiguresKey>,
        outcome: &str,
        ended: u64,
        figures: &RunFigures,
    ) -> Result<(), StoreError> {
        let key = key.map(KeyColumns::from).unwrap_or_default();
        self.0.execute(
            "INSERT INTO run_figures (
                job_id, attempt, key_kind, key_project, key_forge, key_repo, key_workflow, key_job,
                outcome, ended_ms, cpu_mean, cpu_median, cpu_p90, cpu_peak, memory_peak,
                throttled_usec, frozen_usec, contended_share, memory_summed
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19
             ) ON CONFLICT(job_id, attempt) DO NOTHING",
            params![
                job,
                i64::try_from(attempt)?,
                key.kind,
                key.project,
                key.forge,
                key.repo,
                key.workflow,
                key.job,
                outcome,
                i64::try_from(ended)?,
                figures.cpu_mean,
                figures.cpu_median,
                figures.cpu_p90,
                figures.cpu_peak,
                figures.memory_peak.cast_signed(),
                figures.throttled_usec.cast_signed(),
                figures.frozen_usec.cast_signed(),
                figures.contended_share,
                figures.memory_summed,
            ],
        )?;
        Ok(())
    }

    fn figures_below_contention(
        &self,
        key: &FiguresKey,
        limit: u32,
        max_share: Option<f64>,
    ) -> Result<Vec<RunFigures>, StoreError> {
        let mut statement = self.0.prepare_cached(recent_figures!(
            figures_columns!(),
            "AND (?8 IS NULL OR contended_share < ?8)"
        ))?;
        let rows =
            statement.query_map(KeyColumns::from(key).query(limit, max_share), read_figures)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn last_attempts(
        &self,
        key: &FiguresKey,
        limit: u32,
    ) -> Result<Vec<RecentAttempt>, StoreError> {
        let mut statement = self
            .0
            .prepare_cached(recent_figures!("job_id, attempt, ended_ms", ""))?;
        let key = KeyColumns::from(key);
        let rows = statement.query_map(
            params![
                key.kind,
                key.project,
                key.forge,
                key.repo,
                key.workflow,
                key.job,
                limit
            ],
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
        let attempt = i64::try_from(attempt)?;
        let tx = self.0.unchecked_transaction()?;
        if tx.execute(
            "INSERT INTO attempt_profiles VALUES (?1, ?2)
             ON CONFLICT(job_id, attempt) DO NOTHING",
            params![job, attempt],
        )? != 0
            && !profile.is_empty()
        {
            let mut insert =
                tx.prepare_cached("INSERT INTO attempt_profile_buckets VALUES (?1, ?2, ?3, ?4)")?;
            for (index, cpus) in profile.iter().enumerate() {
                insert.execute(params![job, attempt, i64::try_from(index)?, cpus])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn profile_below_contention(
        &self,
        key: &FiguresKey,
        limit: u32,
        minimum: u32,
        percentile: wrq_core::CpuPercentile,
        declared_cpus: f64,
        max_share: Option<f64>,
    ) -> Result<Option<Vec<Option<f64>>>, StoreError> {
        let mut statement = self.0.prepare_cached(concat!(
            "WITH recent AS (",
            recent_figures!(
                "job_id, attempt",
                "AND (?8 IS NULL OR contended_share < ?8)"
            ),
            ") SELECT b.ordinal, b.cpus FROM recent
               JOIN attempt_profiles p USING (job_id, attempt)
               LEFT JOIN attempt_profile_buckets b USING (job_id, attempt)"
        ))?;
        let key = KeyColumns::from(key);
        let mut rows = statement.query(key.query(limit, max_share))?;
        let mut count = 0;
        let mut buckets: Vec<Vec<f64>> = Vec::new();
        while let Some(row) = rows.next()? {
            let ordinal: Option<i64> = row.get(0)?;
            if ordinal.is_none_or(|index| index == 0) {
                count += 1;
            }
            if let Some(index) = ordinal {
                let index = usize::try_from(index)?;
                if buckets.len() <= index {
                    buckets.resize_with(index + 1, Vec::new);
                }
                if let Some(cpus) = row.get(1)? {
                    buckets[index].push(cpus);
                }
            }
        }
        if count < minimum || count == 0 {
            return Ok(None);
        }
        let percentile = match percentile {
            wrq_core::CpuPercentile::Median => 50,
            wrq_core::CpuPercentile::P90 => 90,
            wrq_core::CpuPercentile::Peak => 100,
        };
        Ok(Some(
            buckets
                .into_iter()
                .map(|mut values| {
                    (!values.is_empty()).then(|| {
                        values.sort_by(f64::total_cmp);
                        crate::stats::percentile(&values, percentile).min(declared_cpus)
                    })
                })
                .collect(),
        ))
    }

    fn attempt_figures(&self, job: &str, attempt: u64) -> Result<Option<RunFigures>, StoreError> {
        let attempt = i64::try_from(attempt)?;
        let mut statement = self.0.prepare_cached(ATTEMPT_FIGURES)?;
        Ok(statement
            .query_row(params![job, attempt], read_figures)
            .optional()?)
    }

    fn containers(&self, job_id: &str) -> Result<Vec<ContainerId>, StoreError> {
        self.container_ids(
            "SELECT DISTINCT container_id FROM samples WHERE job_id = ?1",
            [job_id],
            job_id,
        )
    }

    fn retain(&self, now: i64, raw_ms: i64, rollup_ms: i64) -> Result<(), StoreError> {
        let cutoff = bucket_start(now.saturating_sub(raw_ms), MINUTE_MS);
        let oldest = bucket_start(now.saturating_sub(rollup_ms), MINUTE_MS);
        let tx = self.0.unchecked_transaction()?;
        let rolled = tx.execute(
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
        let watermark = cutoff.saturating_sub(MINUTE_MS);
        // An advancing clock alone must not dirty either watermark page.
        if rolled > 0 {
            tx.execute("INSERT INTO sample_retention SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM sample_retention)", [watermark])?;
            tx.execute(
                "UPDATE sample_retention SET watermark_ms = ?1 WHERE watermark_ms < ?1",
                [watermark],
            )?;
        }
        // Preserve the exact last-day Stats window even if job samples expire sooner.
        let runner_watermark = cutoff
            .min(bucket_start(now, MINUTE_MS).saturating_sub(crate::runner_usage::DAY_MS))
            .saturating_sub(MINUTE_MS);
        tx.execute(
            "INSERT INTO runner_usage_retention SELECT 1, ?1
             WHERE EXISTS(SELECT 1 FROM runner_usage WHERE ts_ms <= ?1)
             ON CONFLICT(id) DO UPDATE SET watermark_ms = excluded.watermark_ms
             WHERE watermark_ms < excluded.watermark_ms",
            [runner_watermark],
        )?;
        tx.execute_batch(include_str!("../runner_usage_retain.sql"))?;
        let oldest_hour = bucket_start(oldest, HOUR_MS);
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
        let first = bucket_start(from, MINUTE_MS);
        let mut query = self.0.prepare("SELECT minute_ms, cpu_mean, cpu_max, cpu_count, memory_mean, memory_max, memory_count, CASE WHEN host_known THEN host END FROM sample_rollups WHERE job_id = ?1 AND container_id = ?2 AND minute_ms >= ?3 AND minute_ms <= ?4 ORDER BY minute_ms")?;
        let rows = query
            .query_map(
                rusqlite::params![id.job_id, id.container_id, first, to],
                |row| {
                    Ok(Rollup {
                        container: id.clone(),
                        host: row.get(7)?,
                        minute_start_ms: row.get(0)?,
                        cpu_mean: row.get(1)?,
                        cpu_max: row.get(2)?,
                        cpu_count: read_integer(row, 3)?,
                        memory_mean: row.get(4)?,
                        memory_max: read_integer(row, 5)?,
                        memory_count: read_integer(row, 6)?,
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
                transaction.prepare_cached("INSERT INTO samples (container_id, job_id, ts_ms, cpu_usage, memory_usage, final_cpu_usec, job_name, source_project, kind, host, service, cpu_throttled_usec, memory_peak, final_sample, interval_ms, cpu_max, memory_max, reading_count, cpu_pressure_usec, pool) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)")?;
            let mut pressure = transaction
                .prepare_cached("INSERT INTO sample_host_pressure VALUES (?1, ?2, ?3, ?4, ?5)")?;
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
                    sample.pool,
                ])?;
                let sample_id = transaction.last_insert_rowid();
                for (ordinal, segment) in sample.host_cpu_pressure.iter().enumerate() {
                    pressure.execute(params![
                        sample_id,
                        i64::try_from(ordinal)?,
                        segment.start_ms.cast_signed(),
                        segment.end_ms.cast_signed(),
                        segment.share_ppm,
                    ])?;
                }
            }
        }
        transaction.commit()?;
        Ok(())
    }

    fn read(&self, id: &ContainerId, from: i64, to: i64) -> Result<Vec<Sample>, StoreError> {
        let mut statement = self.0.prepare_cached(
            "SELECT ts_ms, cpu_usage, memory_usage, final_cpu_usec, job_name, source_project, kind, host, service, cpu_throttled_usec, memory_peak, final_sample, interval_ms, cpu_max, memory_max, reading_count, cpu_pressure_usec, pool,
                    s.sample_id, p.start_ms, p.end_ms, p.share_ppm
             FROM samples s LEFT JOIN sample_host_pressure p USING (sample_id)
             WHERE job_id = ?1 AND container_id = ?2 AND ts_ms >= ?3 AND ts_ms <= ?4
             ORDER BY ts_ms, s.sample_id, p.ordinal",
        )?;
        let mut rows = statement.query(params![id.job_id, id.container_id, from, to])?;
        let mut samples = Vec::new();
        let mut last_id = None;
        while let Some(row) = rows.next()? {
            let sample_id: i64 = row.get(18)?;
            if last_id != Some(sample_id) {
                last_id = Some(sample_id);
                samples.push(Sample {
                    container: id.clone(),
                    ts_ms: row.get(0)?,
                    cpu_usage: row.get(1)?,
                    memory_usage: read_integer(row, 2)?,
                    final_cpu_usec: read_optional_integer(row, 3)?,
                    job_name: row.get(4)?,
                    source_project: row.get(5)?,
                    kind: row.get(6)?,
                    host: row.get(7)?,
                    pool: row.get(17)?,
                    service: row.get(8)?,
                    cpu_throttled_usec: read_optional_integer(row, 9)?,
                    memory_peak: read_optional_integer(row, 10)?,
                    final_sample: row.get(11)?,
                    interval_ms: read_optional_integer(row, 12)?,
                    cpu_max: row.get(13)?,
                    memory_max: read_optional_integer(row, 14)?,
                    reading_count: read_optional_integer(row, 15)?,
                    cpu_pressure_usec: read_optional_integer(row, 16)?,
                    host_cpu_pressure: Vec::new(),
                });
            }
            if let Some(start_ms) = row.get::<_, Option<i64>>(19)? {
                samples
                    .last_mut()
                    .expect("current sample")
                    .host_cpu_pressure
                    .push(wrq_runner::HostPressureSegment {
                        start_ms: start_ms.cast_unsigned(),
                        end_ms: row.get::<_, i64>(20)?.cast_unsigned(),
                        share_ppm: row.get(21)?,
                    });
            }
        }
        drop(rows);
        #[cfg(test)]
        super::count_sample_steps(&statement);
        Ok(samples)
    }
}

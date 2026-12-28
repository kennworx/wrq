//! Implements SQLite sample, rollup, profile and run-figure storage.
//! Retention and writes use transactions; allocation operations delegate to their own module.
use super::{
    AllocationRecord, ContainerId, RecentAttempt, Rollup, Sample, SampleStore, SqliteSampleStore,
    StoreError, WindowTotal,
};
use crate::runner_usage::UsageMinute;

impl SampleStore for SqliteSampleStore {
    fn write_runner_usage(&self, minute: &UsageMinute<'_>) -> Result<(), StoreError> {
        self.write_runner_usage_rows(minute)
    }

    fn record_allocation(
        &self,
        snapshot: &crate::allocation_snapshot::AllocationSnapshot,
    ) -> Result<(), StoreError> {
        self.record_allocation_rows(snapshot)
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
        tx.execute_batch(include_str!("../runner_usage_retain.sql"))?;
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
        super::count_sample_steps(&statement);
        Ok(samples)
    }
}

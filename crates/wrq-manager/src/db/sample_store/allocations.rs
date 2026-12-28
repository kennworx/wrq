//! Persists runner minutes and host/pool allocation observations.
//! Aggregates attributed sample use and contention over requested time windows.
use super::{AllocationRecord, SqliteSampleStore, StoreError, WindowTotal};
use crate::runner_usage::UsageMinute;

impl SqliteSampleStore {
    pub(super) fn write_runner_usage_rows(
        &self,
        minute: &UsageMinute<'_>,
    ) -> Result<(), StoreError> {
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

    pub(super) fn record_allocation_rows(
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

    pub(super) fn pool_contention_rows(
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

    pub(super) fn read_allocations_rows(
        &self,
        from: i64,
        to: i64,
    ) -> Result<Vec<AllocationRecord>, StoreError> {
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

    pub(super) fn grouped_window_totals_rows(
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
}

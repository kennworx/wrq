//! Persists runner minutes and host/pool allocation observations.
//! Aggregates attributed sample use and contention over requested time windows.
use super::sqlite::{read_integer, read_optional_integer};
use super::{AllocationRecord, SqliteSampleStore, StoreError, WindowTotal};
use crate::allocation_snapshot::{AllocationFigures, PoolLoads, PoolMember};
use crate::runner_usage::UsageMinute;
use rusqlite::{params, Row};
use wrq_core::PoolLoad;

fn pool_load(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<PoolLoad>> {
    row.get::<_, Option<f64>>(index)?
        .map(|avg10| {
            Ok(PoolLoad {
                avg10,
                avg60: row.get(index + 1)?,
                max_cpu_avg10: row.get(index + 2)?,
            })
        })
        .transpose()
}

fn allocation_record(row: &Row<'_>) -> rusqlite::Result<AllocationRecord> {
    Ok(AllocationRecord {
        ts_ms: read_integer(row, 0)?,
        host_name: row.get(1)?,
        scope: row.get(2)?,
        figures: AllocationFigures {
            declared_cpus: read_integer(row, 3)?,
            declared_memory_mib: read_integer(row, 4)?,
            used_cpu_millis: read_integer(row, 5)?,
            used_memory: read_integer(row, 6)?,
            ratio: row.get(7)?,
            frozen_usec: read_integer(row, 8)?,
            reclaims: read_integer(row, 9)?,
            freezes: read_integer(row, 10)?,
            failed_reclaims: read_integer(row, 13)?,
            brake_held_ms: read_integer(row, 14)?,
            brake_held_admissions: read_integer(row, 15)?,
            overbooked_ms: read_integer(row, 16)?,
            overbooked_admissions: read_integer(row, 17)?,
            pool_loads: if row.get(18)? {
                Some(PoolLoads {
                    tests: pool_load(row, 19)?,
                    lent: pool_load(row, 22)?,
                    members: Default::default(),
                })
            } else {
                None
            },
        },
        cpu_waiting: read_optional_integer(row, 11)?,
        memory_waiting: read_optional_integer(row, 12)?,
    })
}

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
        snapshots: &[crate::allocation_snapshot::AllocationSnapshot],
    ) -> Result<(), StoreError> {
        let transaction = self.0.unchecked_transaction()?;
        {
            let mut insert = transaction.prepare_cached(
                "INSERT INTO allocation_samples (
                    ts_ms, host_name, scope, declared_cpus, declared_memory_mib,
                    used_cpu_millis, used_memory, ratio, frozen_usec, reclaims, freezes,
                    cpu_waiting, memory_waiting, failed_reclaims, brake_held_ms,
                    brake_held_admissions, overbooked_ms, overbooked_admissions, has_pool_loads,
                    tests_avg10, tests_avg60, tests_max_cpu_avg10,
                    lent_avg10, lent_avg60, lent_max_cpu_avg10
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25
                 )",
            )?;
            let mut insert_member = transaction.prepare_cached(
                "INSERT INTO allocation_pool_members VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for snapshot in snapshots {
                let timestamp = i64::try_from(snapshot.ts_ms)?;
                for (scope, figures, waiting) in std::iter::once((
                    "host",
                    &snapshot.host,
                    Some((snapshot.cpu_waiting, snapshot.memory_waiting)),
                ))
                .chain(snapshot.pool.iter().map(|pool| ("pool", pool, None)))
                {
                    let loads = figures.pool_loads.as_ref();
                    let tests = loads.and_then(|loads| loads.tests);
                    let lent = loads.and_then(|loads| loads.lent);
                    insert.execute(params![
                        timestamp,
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
                        loads.is_some(),
                        tests.map(|load| load.avg10),
                        tests.map(|load| load.avg60),
                        tests.map(|load| load.max_cpu_avg10),
                        lent.map(|load| load.avg10),
                        lent.map(|load| load.avg60),
                        lent.map(|load| load.max_cpu_avg10),
                    ])?;
                    if let Some(loads) = loads {
                        for (id, member) in &loads.members {
                            insert_member.execute(params![
                                snapshot.host_name,
                                scope,
                                timestamp,
                                id,
                                member.lent,
                                member.since_ms.cast_signed(),
                            ])?;
                        }
                    }
                }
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
        let mut statement = self.0.prepare_cached(
            "SELECT a.ts_ms, m.since_ms, CASE WHEN m.lent THEN a.lent_avg10 ELSE a.tests_avg10 END
             FROM allocation_samples a LEFT JOIN allocation_pool_members m
               ON a.ts_ms = m.ts_ms AND a.host_name = m.host_name AND a.scope = m.scope AND m.attempt_id = ?4
             WHERE a.ts_ms > ?1 AND a.ts_ms <= ?2 AND a.host_name = ?3 AND a.scope = 'host'
                AND a.has_pool_loads ORDER BY a.ts_ms",
        )?;
        let mut rows = statement.query(params![from, to, host, job.attempt_id()])?;
        let mut intervals = Vec::new();
        let mut previous = from;
        while let Some(row) = rows.next()? {
            let end: i64 = row.get(0)?;
            if let (Some(since), Some(avg10)) =
                (row.get::<_, Option<i64>>(1)?, row.get::<_, Option<f64>>(2)?)
            {
                // Do not extrapolate across gaps in the allocation recorder.
                let start = end
                    .saturating_sub(crate::allocation_recorder::INTERVAL_MS)
                    .max(previous)
                    .max(i64::try_from(since.cast_unsigned())?);
                intervals.push((start, end, avg10 >= f64::from(pct)));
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
        let mut statement = self.0.prepare_cached(
            "SELECT a.ts_ms, a.host_name, a.scope, a.declared_cpus, a.declared_memory_mib,
                    a.used_cpu_millis, a.used_memory, a.ratio, a.frozen_usec, a.reclaims, a.freezes,
                    a.cpu_waiting, a.memory_waiting, a.failed_reclaims, a.brake_held_ms,
                    a.brake_held_admissions, a.overbooked_ms, a.overbooked_admissions, a.has_pool_loads,
                    a.tests_avg10, a.tests_avg60, a.tests_max_cpu_avg10,
                    a.lent_avg10, a.lent_avg60, a.lent_max_cpu_avg10,
                    a.rowid, m.attempt_id, m.lent, m.since_ms
             FROM allocation_samples a LEFT JOIN allocation_pool_members m USING (host_name, scope, ts_ms)
             WHERE a.ts_ms >= ?1 AND a.ts_ms <= ?2 ORDER BY a.ts_ms, a.host_name, a.scope",
        )?;
        let mut rows = statement.query([from, to])?;
        let mut records = Vec::new();
        let mut last_id = None;
        while let Some(row) = rows.next()? {
            let rowid: i64 = row.get(25)?;
            if last_id != Some(rowid) {
                last_id = Some(rowid);
                records.push(allocation_record(row)?);
            }
            if let Some(id) = row.get::<_, Option<String>>(26)? {
                records
                    .last_mut()
                    .expect("current allocation")
                    .figures
                    .pool_loads
                    .as_mut()
                    .expect("pool members belong to a load observation")
                    .members
                    .insert(
                        id,
                        PoolMember {
                            lent: row.get(27)?,
                            since_ms: row.get::<_, i64>(28)?.cast_unsigned(),
                        },
                    );
            }
        }
        Ok(records)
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
                SELECT *, NULL AS scope
                FROM samples WHERE NOT ?3 AND ts_ms BETWEEN ?1 AND ?2
                UNION ALL
                SELECT s.*, s.pool AS scope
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
                       AND (s.ts_ms < c.start_ms OR (s.ts_ms = c.start_ms AND s.sample_id < c.start_id))
                       AND (?3 OR s.cpu_throttled_usec IS NOT NULL)
                     ORDER BY s.ts_ms DESC, s.sample_id DESC LIMIT 1) AS baseline,
                    (EXISTS(SELECT 1 FROM samples s WHERE s.job_id = c.job_id
                            AND s.container_id = c.container_id
                            AND (s.ts_ms < c.start_ms OR (s.ts_ms = c.start_ms AND s.sample_id < c.start_id)))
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

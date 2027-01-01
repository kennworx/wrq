//! Read coordinator CPU from the metric store, independently of job filters.
use crate::sample_store::{SqliteSampleStore, StoreError};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row};
use std::path::Path;
use wrq_api::types::{
    HttpRouteCost, RunnerPathCpu, RunnerThreadCpu, RunnerThreadMinute, RunnerUsageMinute,
    RunnerUsageWindow, StatsRunnerUsage,
};

pub(crate) fn stats(
    db: &Connection,
    now: u64,
    idle: &crate::telemetry::idle::History,
) -> rusqlite::Result<Option<StatsRunnerUsage>> {
    let tx = db.unchecked_transaction()?;
    let end = i64::try_from(now / 60_000 * 60_000).unwrap_or(i64::MAX);
    let day = window(&tx, end - crate::runner_usage::DAY_MS, end, idle)?;
    let usage = if day.minutes == 0 {
        None
    } else {
        Some(StatsRunnerUsage {
            hour: window(&tx, end - 3_600_000, end, idle)?,
            day,
        })
    };
    tx.commit()?;
    Ok(usage)
}

fn unsigned(row: &Row<'_>, i: usize) -> rusqlite::Result<u64> {
    unsigned_value(i, row.get(i)?)
}

fn gauge(row: &Row<'_>, i: usize) -> rusqlite::Result<Option<u64>> {
    row.get::<_, Option<i64>>(i)?
        .map(|value| unsigned_value(i, value))
        .transpose()
}

fn unsigned_value(i: usize, value: i64) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|_error| rusqlite::Error::IntegralValueOutOfRange(i, value))
}

fn window(
    db: &Connection,
    start: i64,
    end: i64,
    idle: &crate::telemetry::idle::History,
) -> rusqlite::Result<RunnerUsageWindow> {
    // Skip pre-upgrade rollups that cross the start; their minute totals cannot be split.
    let (mut minutes, mut process_cpu_ms) = db.query_row(
        "SELECT coalesce(sum(minutes), 0), coalesce(sum(cpu), 0) FROM (
            SELECT 1 AS minutes, process_cpu_ms AS cpu FROM runner_usage WHERE ts_ms >= ?1 AND ts_ms < ?2
            UNION ALL
            SELECT minutes, process_cpu_ms FROM runner_usage_rollups WHERE hour_ms >= ?1 AND hour_ms < ?2
        )", [start, end], |row| Ok((unsigned(row, 0)?, unsigned(row, 1)?)),
    )?;
    let mut threads = db.prepare_cached(
        "SELECT thread, sum(cpu_ms) AS cpu FROM (
            SELECT thread, cpu_ms FROM runner_thread_usage WHERE ts_ms >= ?1 AND ts_ms < ?2
            UNION ALL
            SELECT thread, cpu_ms FROM runner_thread_usage_rollups WHERE hour_ms >= ?1 AND hour_ms < ?2
        ) GROUP BY thread",
    )?;
    let mut groups = threads
        .query_map([start, end], |row| {
            Ok((row.get::<_, String>(0)?, unsigned(row, 1)?))
        })?
        .collect::<rusqlite::Result<std::collections::BTreeMap<_, _>>>()?;
    let mut paths = db.prepare_cached(
        "SELECT path, sum(cpu_us) AS cpu FROM (
            SELECT path, cpu_us FROM runner_path_usage WHERE ts_ms >= ?1 AND ts_ms < ?2
            UNION ALL
            SELECT path, cpu_us FROM runner_path_usage_rollups WHERE hour_ms >= ?1 AND hour_ms < ?2
        ) GROUP BY path",
    )?;
    let mut routes = paths
        .query_map([start, end], |row| {
            Ok((row.get::<_, String>(0)?, unsigned(row, 1)?))
        })?
        .collect::<rusqlite::Result<std::collections::BTreeMap<_, _>>>()?;
    // Rank after combining both sources: a sixth-place route can lead the combined window.
    for minute in idle.minutes(start, end) {
        minutes += 1;
        process_cpu_ms += minute.process_cpu_ms;
        for row in &minute.thread_groups {
            *groups.entry(row.thread.clone()).or_default() += row.cpu_ms;
        }
        for row in &minute.paths {
            *routes.entry(row.route.clone()).or_default() += row.cpu_us;
        }
    }
    let exited_cpu_ms = groups.get("exited").copied().unwrap_or_default();
    let mut thread_groups: Vec<_> = groups
        .into_iter()
        .map(|(thread, cpu_ms)| RunnerThreadCpu { thread, cpu_ms })
        .collect();
    thread_groups.sort_by_key(|row| std::cmp::Reverse(row.cpu_ms));
    let mut top_paths: Vec<_> = routes
        .into_iter()
        .map(|(path, cpu_us)| RunnerPathCpu { path, cpu_us })
        .collect();
    top_paths.sort_by_key(|row| std::cmp::Reverse(row.cpu_us));
    top_paths.truncate(5);
    Ok(RunnerUsageWindow {
        minutes,
        process_cpu_ms,
        exited_cpu_ms,
        thread_groups,
        top_paths,
    })
}

pub(crate) fn latest(root: &Path) -> Result<Option<RunnerUsageMinute>, StoreError> {
    let db = Connection::open_with_flags(
        root.join(crate::sample_store::FILE),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let tx = db.unchecked_transaction()?;
    SqliteSampleStore::require_schema(&tx)?;
    let Some((ts, mut minute)) = tx.query_row(
        "SELECT ts_ms, build, process_cpu_ms, rss_mib, threads, open_connections, queue_waiting, queue_running
         FROM runner_usage ORDER BY ts_ms DESC LIMIT 1", [], |row| {
            let ts = row.get(0)?;
            let sampled_at = wrq_core::UnixMillis::from_millis(unsigned_value(0, ts)?)
                .to_utc_text()
                .ok_or(rusqlite::Error::IntegralValueOutOfRange(0, ts))?;
            Ok((ts, RunnerUsageMinute {
                sampled_at, build: row.get(1)?, process_cpu_ms: unsigned(row, 2)?, rss_mib: gauge(row, 3)?,
                threads: unsigned(row, 4)?, open_connections: gauge(row, 5)?, queue_waiting: gauge(row, 6)?, queue_running: gauge(row, 7)?,
                thread_groups: Vec::new(), paths: Vec::new(),
            }))
        },
    ).optional()? else {
        return Ok(None);
    };
    minute.thread_groups = tx.prepare(
        "SELECT thread, cpu_ms, threads FROM runner_thread_usage WHERE ts_ms = ?1 ORDER BY cpu_ms DESC, thread",
    )?.query_map([ts], |row| Ok(RunnerThreadMinute {
        thread: row.get(0)?, cpu_ms: unsigned(row, 1)?, threads: unsigned(row, 2)?,
    }))?.collect::<rusqlite::Result<_>>()?;
    minute.paths = tx
        .prepare(
            "SELECT path, status, requests, cpu_us, bytes, p50_us, p99_us FROM runner_path_usage
         WHERE ts_ms = ?1 ORDER BY cpu_us DESC, path, status",
        )?
        .query_map([ts], |row| {
            Ok(HttpRouteCost {
                route: row.get(0)?,
                status_class: row.get(1)?,
                requests: unsigned(row, 2)?,
                cpu_us: unsigned(row, 3)?,
                response_bytes: unsigned(row, 4)?,
                p50_us: unsigned(row, 5)?,
                p99_us: unsigned(row, 6)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    tx.commit()?;
    Ok(Some(minute))
}

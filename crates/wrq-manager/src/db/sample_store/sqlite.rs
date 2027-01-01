//! Opens the SQLite metric store and provides consistent read snapshots.
//! Container lookup uses indexed windows; related reads share one WAL snapshot.
use super::{ContainerId, Rollup, Sample, SampleStore, SqliteSampleStore, StoreError};
use rusqlite::{config::DbConfig, Connection, OpenFlags, Row, TransactionBehavior};
use std::{io, path::Path};

const SCHEMA_VERSION: i64 = 1;
const SCHEMA: &str = concat!(
    include_str!("schema.sql"),
    "\n",
    include_str!("../runner_usage.sql")
);

pub(super) fn read_integer<T: TryFrom<i64>>(row: &Row<'_>, index: usize) -> rusqlite::Result<T> {
    let value = row.get(index)?;
    checked_integer(index, value)
}

pub(super) fn read_optional_integer<T: TryFrom<i64>>(
    row: &Row<'_>,
    index: usize,
) -> rusqlite::Result<Option<T>> {
    row.get::<_, Option<i64>>(index)?
        .map(|value| checked_integer(index, value))
        .transpose()
}

fn checked_integer<T: TryFrom<i64>>(index: usize, value: i64) -> rusqlite::Result<T> {
    T::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(index, value))
}

fn needs_schema(connection: &Connection, allow_empty: bool) -> Result<bool, StoreError> {
    let (version, empty): (i64, bool) = connection.query_row(
        "SELECT user_version,
                NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*')
         FROM pragma_user_version",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if version == SCHEMA_VERSION {
        // Other stores also use version 1. Resolve the metric tables and their
        // time and identity columns before enabling WAL or writing any data.
        connection.prepare(
            "SELECT samples.sample_id, samples.ts_ms, samples.interval_ms, samples.final_sample,
                    sample_host_pressure.start_ms, sample_host_pressure.end_ms,
                    run_figures.ended_ms, run_figures.key_kind, attempt_profiles.attempt,
                    attempt_profile_buckets.ordinal, sample_rollups.minute_ms, pool_rollups.minute_ms,
                    sample_retention.watermark_ms, allocation_samples.ts_ms, allocation_pool_members.since_ms,
                    runner_usage_retention.watermark_ms, runner_usage.ts_ms, runner_thread_usage.ts_ms,
                    runner_path_usage.ts_ms, runner_path_usage_rollups.hour_ms, runner_usage_rollups.hour_ms,
                    runner_thread_usage_rollups.hour_ms
             FROM samples, sample_host_pressure, run_figures, attempt_profiles, attempt_profile_buckets,
                  sample_rollups, pool_rollups, sample_retention, allocation_samples, allocation_pool_members,
                  runner_usage_retention, runner_usage, runner_thread_usage, runner_path_usage,
                  runner_path_usage_rollups, runner_usage_rollups, runner_thread_usage_rollups
             LIMIT 0",
        ).map_err(|error| anyhow::anyhow!("invalid metric store schema: {error}; use a fresh samples.sqlite database"))?;
        return Ok(false);
    }
    anyhow::ensure!(
        allow_empty && version == 0 && empty,
        "unsupported metric store schema (version {version}); use a fresh samples.sqlite database"
    );
    Ok(true)
}

// A second opener can initialize the file between the read-only check and
// acquiring the write lock. Recheck under the lock before creating tables.
pub(super) fn initialize(connection: &mut Connection) -> Result<(), StoreError> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if needs_schema(&tx, true)? {
        tx.execute_batch(SCHEMA)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    tx.commit()?;
    Ok(())
}

impl SqliteSampleStore {
    pub(crate) fn check_existing_schema(path: &Path) -> Result<(), StoreError> {
        match path.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        needs_schema(&db, true)?;
        Ok(())
    }

    pub(crate) fn require_schema(db: &Connection) -> Result<(), StoreError> {
        needs_schema(db, false)?;
        Ok(())
    }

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
        let mut connection = Connection::open(path)?;
        // Closing a rejected writable connection must not checkpoint a legacy WAL.
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        if needs_schema(&connection, true)? {
            initialize(&mut connection)?;
        }
        connection.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON;",
        )?;
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)?;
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

    pub(super) fn container_ids(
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
        super::count_sample_steps(&statement);
        Ok(containers)
    }

    /// Rollups, then `between`, then raw samples, in one read transaction: in WAL mode its
    /// snapshot is taken at the first read and held to the end. `between` lets a test commit a
    /// retention pass from another connection where it would otherwise lose a minute.
    pub(super) fn snapshot(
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
        idle: &crate::telemetry::idle::History,
    ) -> rusqlite::Result<Option<wrq_api::types::StatsRunnerUsage>> {
        crate::runner_usage_read::stats(&self.0, now, idle)
    }
}

//! Opens and migrates the SQLite metric store and provides consistent read snapshots.
//! Container lookup uses indexed windows; related reads share one WAL snapshot.
use super::{ContainerId, Rollup, Sample, SampleStore, SqliteSampleStore, StoreError};
use std::path::Path;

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
        connection.execute_batch(include_str!("../runner_usage.sql"))?;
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
    ) -> rusqlite::Result<Option<wrq_api::types::StatsRunnerUsage>> {
        crate::runner_usage_read::stats(&self.0, now)
    }
}

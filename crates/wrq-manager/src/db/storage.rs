//! Storage read boundaries for coordinator HTTP and stats queries.
//!
//! Keeps HTTP handlers independent of SQLite so historical ended jobs can migrate to PostgreSQL
//! and telemetry/samples to ClickHouse behind these traits.

use crate::{
    ended_client_list, ended_list, ended_read,
    http_views::{ended_page_list, CommonListRecord},
    jobs::ListSnapshot,
    runner_usage_read,
    stats::{StatsChoices, StatsInput, Window},
    Request,
};
use anyhow::Result;
use std::path::PathBuf;
use wrq_api::types::{ClientJobSummary, RunnerUsageMinute};

/// A consistent read-only snapshot over historical ended jobs.
pub(crate) trait EndedJobSnapshot {
    /// List active + ended job entries matching `filter` for pagination.
    fn list_rows(
        &self,
        snapshot: &ListSnapshot,
        filter: ended_list::Filter<'_>,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Option<Vec<ended_list::Entry>>>;

    /// Read one ended job's client-list summary.
    fn read_client_job(
        &self,
        snapshot: &ListSnapshot,
        request: &Request,
        id: &str,
    ) -> Result<ClientJobSummary>;

    /// Read one ended job's compact page summary.
    fn read_page_job(
        &self,
        snapshot: &ListSnapshot,
        id: &str,
        now: u64,
    ) -> Result<CommonListRecord>;
}

/// Read-only storage boundary for historical ended jobs (SQLite today; PostgreSQL ready).
pub(crate) trait EndedJobReader: Send + Sync {
    /// Open a consistent read-only snapshot over ended jobs.
    fn open_snapshot(&self) -> Result<Box<dyn EndedJobSnapshot>>;

    /// Read ended jobs and filter choices for `/api/v1/stats`.
    fn read_stats(
        &self,
        snapshot: &ListSnapshot,
        window: Window,
        now: u64,
    ) -> Result<(StatsInput, StatsChoices)>;
}

/// SQLite implementation of [`EndedJobReader`] over `<root>/state.sqlite`.
pub(crate) struct SqliteEndedJobReader {
    root: PathBuf,
}

impl SqliteEndedJobReader {
    /// Create a reader rooted at the coordinator state directory.
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

pub(crate) struct SqliteEndedJobSnapshot {
    db: rusqlite::Connection,
}

impl SqliteEndedJobSnapshot {
    fn open(root: &std::path::Path) -> Result<Self> {
        Self::from_connection(ended_read::open(root)?)
    }

    pub(crate) fn from_connection(db: rusqlite::Connection) -> Result<Self> {
        db.execute_batch("BEGIN DEFERRED")?;
        Ok(Self { db })
    }
}

impl Drop for SqliteEndedJobSnapshot {
    fn drop(&mut self) {
        let _ = self.db.execute_batch("ROLLBACK");
    }
}

impl EndedJobSnapshot for SqliteEndedJobSnapshot {
    fn list_rows(
        &self,
        snapshot: &ListSnapshot,
        filter: ended_list::Filter<'_>,
        before: Option<&str>,
        limit: usize,
    ) -> Result<Option<Vec<ended_list::Entry>>> {
        ended_list::rows(&self.db, snapshot, filter, before, limit)
    }

    fn read_client_job(
        &self,
        snapshot: &ListSnapshot,
        request: &Request,
        id: &str,
    ) -> Result<ClientJobSummary> {
        ended_client_list::read(&self.db, snapshot, request, id)
    }

    fn read_page_job(
        &self,
        snapshot: &ListSnapshot,
        id: &str,
        now: u64,
    ) -> Result<CommonListRecord> {
        ended_page_list::read(&self.db, snapshot, id, now)
    }
}

impl EndedJobReader for SqliteEndedJobReader {
    fn open_snapshot(&self) -> Result<Box<dyn EndedJobSnapshot>> {
        Ok(Box::new(SqliteEndedJobSnapshot::open(&self.root)?))
    }

    fn read_stats(
        &self,
        snapshot: &ListSnapshot,
        window: Window,
        now: u64,
    ) -> Result<(StatsInput, StatsChoices)> {
        let db = ended_read::open(&self.root)?;
        crate::stats::read(&db, snapshot, window, now)
    }
}

/// Read-only boundary for recent runner resource usage samples (SQLite today; ClickHouse ready).
pub(crate) trait RunnerUsageReader: Send + Sync {
    /// Read the most recent 1-minute runner usage rollup, if any.
    fn latest(&self) -> Result<Option<RunnerUsageMinute>>;
}

/// SQLite implementation of [`RunnerUsageReader`] over `<root>/samples.sqlite`.
pub(crate) struct SqliteRunnerUsageReader {
    root: PathBuf,
}

impl SqliteRunnerUsageReader {
    /// Create a reader rooted at the coordinator state directory.
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

impl RunnerUsageReader for SqliteRunnerUsageReader {
    fn latest(&self) -> Result<Option<RunnerUsageMinute>> {
        Ok(runner_usage_read::latest(&self.root)?)
    }
}

//! Indexed summary queries and transactional projections for ended jobs.

use crate::{ended_projection, Job};
use anyhow::Result;
use rusqlite::{params, Connection};

/// An indexed filter on ended-job summaries.
#[derive(Debug, Clone, Copy)]
pub enum EndedJobFilter<'a> {
    /// Match the recorded source project exactly.
    Project(&'a str),
    /// Match the public outcome name exactly.
    Outcome(&'a str),
}

/// The typed list fields of an ended job, without its full record.
#[derive(Debug, PartialEq, Eq)]
pub struct EndedJobSummary {
    /// Stable job identifier.
    pub id: String,
    /// Recorded source project.
    pub project: String,
    /// Name in the job file.
    pub name: String,
    /// Job kind, or `unknown` if the saved declaration cannot identify it.
    pub kind: String,
    /// Public outcome name, if recorded.
    pub outcome: Option<String>,
    /// Unix milliseconds; falls back to submission time if the end was not recorded.
    /// Values above SQLite's signed maximum are capped in the summary.
    pub ended_ms: u64,
    /// Attempt host, or the selected host if there was no attempt.
    pub host: Option<String>,
    /// Recorded CPU grant, or the container declaration if no grant was kept.
    pub cpus: Option<u32>,
    /// Recorded memory limit, or the container declaration if no limit was kept, in bytes.
    /// Values above SQLite's signed maximum are capped in the summary.
    pub memory_bytes: Option<u64>,
    /// Source worktree branch, when recorded.
    pub branch: Option<String>,
    /// Recorded source worktree.
    pub worktree: String,
}

fn select(filter: EndedJobFilter<'_>) -> (String, &str) {
    let (column, value) = match filter {
        EndedJobFilter::Project(value) => ("project", value),
        EndedJobFilter::Outcome(value) => ("outcome", value),
    };
    (
        format!(
            "SELECT id,project,name,kind,outcome,ended_ms,host,cpus,memory_bytes,branch,worktree
                 FROM ended_jobs WHERE {column}=?1 AND ended_ms>=?2
                 ORDER BY ended_ms DESC,id LIMIT ?3"
        ),
        value,
    )
}

pub(crate) fn query(
    db: &Connection,
    filter: EndedJobFilter<'_>,
    since_ms: u64,
    limit: u32,
) -> Result<Vec<EndedJobSummary>> {
    let (sql, value) = select(filter);
    let mut statement = db.prepare_cached(&sql)?;
    let rows = statement.query_map(params![value, i64::try_from(since_ms)?, limit], |row| {
        Ok(EndedJobSummary {
            id: row.get(0)?,
            project: row.get(1)?,
            name: row.get(2)?,
            kind: row.get(3)?,
            outcome: row.get(4)?,
            ended_ms: unsigned(5, row.get(5)?)?,
            host: row.get(6)?,
            cpus: row.get(7)?,
            memory_bytes: row
                .get::<_, Option<i64>>(8)?
                .map(|value| unsigned(8, value))
                .transpose()?,
            branch: row.get(9)?,
            worktree: row.get(10)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn unsigned(column: usize, value: i64) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|_error| rusqlite::Error::IntegralValueOutOfRange(column, value))
}

pub(crate) fn create_schema(db: &Connection) -> Result<()> {
    ended_projection::create_schema(db)
}

/// Save the typed views in the same writer transaction as the full job.
pub(crate) fn project(db: &Connection, job: &Job) -> Result<()> {
    ended_projection::write(db, job)
}

#[cfg(test)]
#[path = "tests/ended_jobs_tests.rs"]
mod tests;

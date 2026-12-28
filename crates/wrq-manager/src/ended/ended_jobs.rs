//! Bounded backfill of typed facts beside the original ended-job records.

use crate::{ended_projection, Job};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::JoinHandle,
    time::Duration,
};

pub(crate) const SCHEMA: u32 = 21;
const BATCH_LIMIT: u32 = 64;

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
                 FROM ended_jobs WHERE kind IS NOT NULL AND {column}=?1 AND ended_ms>=?2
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

pub(crate) fn migrate(db: &Connection, previous: u32) -> Result<()> {
    let transaction = db.unchecked_transaction()?;
    if previous < 9 {
        transaction.execute_batch(include_str!("ended_jobs.sql"))?;
    }
    if previous < 10 {
        ended_projection::migrate(&transaction)?;
    }
    if previous < 11 {
        transaction.execute_batch(include_str!("ended_submission.sql"))?;
    }
    if previous < 12 {
        transaction.execute_batch(include_str!("ended_meter.sql"))?;
    }
    if previous < 13 {
        transaction.execute_batch(include_str!("ended_freeze.sql"))?;
    }
    if previous < 14 {
        transaction.execute_batch(include_str!("ended_steps.sql"))?;
    }
    if previous < 15 {
        transaction.execute_batch(include_str!("ended_series_memory.sql"))?;
    }
    if previous < 16 {
        transaction.execute_batch(include_str!("ended_series_containers.sql"))?;
    }
    if previous < 17 {
        transaction.execute_batch(include_str!("ended_attempt_status.sql"))?;
    }
    if previous < 18 {
        transaction.execute_batch(include_str!("ended_run.sql"))?;
    }
    if previous < 19 {
        transaction.execute_batch(include_str!("ended_checkpoint.sql"))?;
    }
    if previous < 20 {
        transaction.execute_batch(include_str!("ended_resume.sql"))?;
    }
    transaction.execute_batch(include_str!("ended_source_receipt.sql"))?;
    transaction.pragma_update(None, "user_version", SCHEMA)?;
    transaction.commit()?;
    Ok(())
}

impl EndedJobSummary {
    pub(crate) fn from_job(job: &Job, file: Option<&wrq_core::JobFile>) -> Self {
        let kind = file.and_then(|file| file.kind(&job.name).ok());
        let resources = file
            .and_then(|file| file.job(&job.name).ok())
            .map(|job| &job.resources);
        let attempt = job.attempt.as_ref();
        let admitted = job.admitted.as_ref();
        Self {
            id: job.id.clone(),
            project: job.source.project.clone(),
            name: job.name.clone(),
            kind: kind.map_or("unknown", wrq_core::Kind::as_str).to_owned(),
            outcome: job
                .outcome
                .as_ref()
                .map(crate::http_views::outcome)
                .map(str::to_owned),
            ended_ms: job
                .ended_ms
                .or_else(|| attempt.and_then(|attempt| attempt.ended_ms))
                .unwrap_or(job.submitted_ms),
            host: attempt.map_or_else(|| job.host.clone(), |a| Some(a.host.clone())),
            cpus: admitted
                .map(|grant| grant.cpus)
                .or_else(|| {
                    u32::try_from(job.cpu_ids.len())
                        .ok()
                        .filter(|&count| count > 0)
                })
                .or_else(|| resources.map(|resources| resources.cpus)),
            memory_bytes: admitted
                .map(|grant| grant.memory_mib.saturating_mul(1 << 20))
                .or_else(|| {
                    attempt
                        .map(|attempt| attempt.memory_limit)
                        .filter(|&limit| limit > 0)
                })
                .or_else(|| resources.map(|resources| resources.memory.bytes())),
            branch: job.source.branch.clone(),
            worktree: job.source.worktree.clone(),
        }
    }
}

struct Pending {
    job: Job,
    file: Option<wrq_core::JobFile>,
    json: String,
    sha: [u8; 32],
    scanned: bool,
    run_present: bool,
}

fn pending(db: &Connection) -> Result<Vec<Pending>> {
    let mut statement = db.prepare_cached(
        "WITH dirty AS MATERIALIZED (
             SELECT job_id FROM ended_job_keys WHERE cursor_ms IS NULL ORDER BY job_id LIMIT ?1
         ), scan AS MATERIALIZED (
             SELECT id FROM ended_jobs WHERE id >= coalesce((SELECT after_id FROM ended_job_scan),'')
             AND id IS NOT (SELECT after_id FROM ended_job_scan)
             AND id <= (SELECT last_id FROM ended_job_scan)
             AND id NOT IN (SELECT job_id FROM dirty) ORDER BY id
             LIMIT (?1 - (SELECT count(*) FROM dirty))
         )
         SELECT id,json,scanned,EXISTS(SELECT 1 FROM json_each(batch.json) WHERE key='run')
         FROM (
             SELECT e.id,e.json,0 AS scanned FROM dirty CROSS JOIN ended_jobs e ON e.id=dirty.job_id
             UNION ALL
             SELECT e.id,e.json,1 FROM scan CROSS JOIN ended_jobs e USING(id)
         ) AS batch",
    )?;
    let rows = statement.query_map([BATCH_LIMIT], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get(2)?,
            row.get(3)?,
        ))
    })?;
    rows.map(|row| {
        let (id, json, scanned, run_present) = row?;
        let job: Job =
            serde_json::from_str(&json).with_context(|| format!("decode ended job {id}"))?;
        ensure!(
            job.id == id && job.phase == wrq_runner::Phase::Ended,
            "invalid ended job {id}"
        );
        let file = wrq_core::JobFile::parse_saved(&job.job_file).ok();
        let sha = Sha256::digest(json.as_bytes()).into();
        Ok(Pending {
            job,
            file,
            json,
            sha,
            scanned,
            run_present,
        })
    })
    .collect()
}

pub(crate) fn backfill_batch(db: &mut Connection) -> Result<usize> {
    let rows = pending(db)?;
    if rows.is_empty() {
        return Ok(0);
    }
    write_batch(db, &rows)
}

fn write_batch(db: &mut Connection, rows: &[Pending]) -> Result<usize> {
    // Parse before taking the writer lock; compare the payload to avoid publishing stale fields.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut written = 0;
    for row in rows {
        let file = row.file.as_ref();
        let summary = EndedJobSummary::from_job(&row.job, file);
        written += usize::from(ended_projection::write(
            &tx,
            &row.job,
            file,
            &summary,
            &row.json,
            &row.sha,
            row.run_present.then_some(&row.job.run),
        )?);
    }
    // Explicit edits queue their id, even if the payload compare skipped this scanned row.
    if let Some(last) = rows
        .iter()
        .filter(|row| row.scanned)
        .map(|row| &row.job.id)
        .max()
    {
        tx.execute(
            "UPDATE ended_job_scan SET after_id=?1 WHERE after_id IS NULL OR after_id<?1",
            [last],
        )?;
    }
    tx.commit()?;
    Ok(written)
}

/// Runs after opening the published service ledger; dropping it stops after at most one batch.
pub(crate) struct Backfill {
    stop: Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl Backfill {
    pub(crate) fn start(root: &Path) -> Self {
        let (stop, receive) = mpsc::channel();
        let path = root.join("state.sqlite");
        let thread = wrq_runner::spawn_named("ended-backfill", move || {
            if let Err(error) = run(&path, &receive) {
                eprintln!("wrq: cannot open ended-job backfill: {error:#}");
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Backfill {
    fn drop(&mut self) {
        let _sent = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _finished = thread.join();
        }
    }
}

fn run(path: &Path, stop: &Receiver<()>) -> Result<()> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::ZERO)?;
    let mut delay = Duration::ZERO;
    while let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(delay) {
        delay = next_batch(&mut db);
    }
    Ok(())
}

fn next_batch(db: &mut Connection) -> Duration {
    match backfill_batch(db) {
        Ok(0) => Duration::from_secs(1),
        Ok(_) => Duration::from_millis(100),
        Err(error) => {
            eprintln!("wrq: ended-job backfill batch failed: {error:#}");
            Duration::from_secs(1)
        }
    }
}

#[cfg(test)]
#[path = "tests/ended_jobs_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/ended_submission_tests.rs"]
mod submission_tests;

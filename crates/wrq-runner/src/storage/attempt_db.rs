//! Durable attempt facts and ordered log rows share a transaction in `attempts.sqlite`.
//! Normal saves append new rows unless retention compacted the log. Explicit replacement
//! rewrites the entire stream even when the sequence numbers have not changed.

use crate::{
    logs::{LogLine, Stream},
    model::Attempt,
    runner::Result,
};
use rusqlite::{
    config::DbConfig, params, Connection, OpenFlags, OptionalExtension, TransactionBehavior,
};
use std::{io, path::Path, sync::Mutex, time::Duration};

#[path = "expired.rs"]
pub mod expired;
#[path = "retention_rows.rs"]
mod retention;
#[path = "attempt_rows.rs"]
mod rows;

const FILE: &str = "attempts.sqlite";
// Earlier stores rely on JSON receipts alongside the database for safe start and recovery.
const SCHEMA_VERSION: i64 = 3;

/// Summary metadata for one attempt's log stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptLogMeta {
    /// Whether the attempt has reached [`crate::Phase::Ended`].
    pub ended: bool,
    /// Durable sequence counter (including omitted records).
    pub next_log_sequence: u64,
    /// Number of omitted log records.
    pub omitted: u64,
}

/// Transactional storage for runner attempts and their retained logs.
pub trait AttemptStore: AttemptLogStore + crate::RetentionStore {
    /// Commit attempt facts, replay positions and incremental log changes atomically.
    fn save_attempt_with_logs(&self, attempt: &Attempt, updated_ms: u64) -> Result<()>;
    /// Read the attempt and its retained output from one snapshot, or `None` if absent.
    fn load_attempt_with_logs(&self, id: &str) -> Result<Option<Attempt>>;
    /// Persist one attempt's state atomically (without embedding its log stream).
    fn save_attempt(&self, attempt: &Attempt, updated_ms: u64) -> Result<()>;
    /// Load one attempt's state (without its log stream), or `None` if absent.
    fn load_attempt(&self, id: &str) -> Result<Option<Attempt>>;
    /// Whether `id` exists in the store.
    fn attempt_exists(&self, id: &str) -> Result<bool>;
    /// List all stored attempt identifiers.
    fn list_attempt_ids(&self) -> Result<Vec<String>>;
    /// Attempts that still require observation or cleanup.
    fn poll_ids(&self) -> Result<Vec<String>>;
    /// Attempts that can still protect an input or a checkpoint.
    fn archive_ids(&self) -> Result<Vec<String>>;
    /// Remove `id` from relational storage.
    fn delete_attempt(&self, id: &str) -> Result<()>;
}

/// Direct access to retained attempt logs and their replay metadata.
pub trait AttemptLogStore: Send + Sync {
    /// Persist incremental log lines (or replace on head/tail compaction) for `id`.
    fn save_logs(&self, id: &str, meta: AttemptLogMeta, lines: &[LogLine]) -> Result<()>;
    /// Read all retained log records for `id` in order, or `None` if `id` has no log stream.
    fn read_logs(&self, id: &str) -> Result<Option<Vec<LogLine>>>;
    /// Read retained log records for `id` with `sequence > after` plus stream metadata.
    fn read_logs_after(
        &self,
        id: &str,
        after: u64,
    ) -> Result<Option<(AttemptLogMeta, Vec<LogLine>)>>;
    /// Remove all stored log records for `id`.
    fn delete_logs(&self, id: &str) -> Result<()>;
}

/// Default SQLite implementation of both [`AttemptStore`] and [`AttemptLogStore`].
pub struct SqliteAttemptDb(Mutex<Connection>);

impl SqliteAttemptDb {
    /// Open or create `attempts.sqlite` under `root`.
    pub fn open(root: &Path) -> Result<Self> {
        let path = root.join(FILE);
        let mut db =
            Connection::open(&path).map_err(|error| db_error("open attempt db", &path, &error))?;
        // Closing a rejected writable connection must not checkpoint a legacy WAL.
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .map_err(|error| db_error("configure attempt db", &path, &error))?;
        db.busy_timeout(Duration::from_secs(5))
            .map_err(|error| db_error("configure attempt db timeout", &path, &error))?;
        if fresh_schema(&db, &path, true)? {
            let tx = db
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|error| db_error("begin attempt schema setup", &path, &error))?;
            if fresh_schema(&tx, &path, true)? {
                create_schema(&tx)
                    .map_err(|error| db_error("init attempt db schema", &path, &error))?;
            }
            tx.commit()
                .map_err(|error| db_error("commit attempt db schema", &path, &error))?;
        }
        db.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;
             CREATE INDEX IF NOT EXISTS attempts_pending ON attempts(id)
                 WHERE phase != 'Ended' OR cleaned != 1;
             CREATE INDEX IF NOT EXISTS attempts_with_checkpoint ON attempt_facts(attempt_id)
                 WHERE checkpoint_attempt IS NOT NULL;",
        )
        .map_err(|error| db_error("configure attempt db", &path, &error))?;
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)
            .map_err(|error| db_error("configure attempt db", &path, &error))?;
        // Reading one attempt spans up to 27 fact tables. Keep their reads and writes
        // together so a maintenance scan doesn't evict its own statements on every row.
        db.set_prepared_statement_cache_capacity(64);
        Ok(Self(Mutex::new(db)))
    }

    fn ids(&self, query: &str) -> Result<Vec<String>> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stmt = db.prepare_cached(query)?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn create_schema(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE attempts (
                 id TEXT PRIMARY KEY,
                 phase TEXT NOT NULL,
                 cleaned INTEGER NOT NULL,
                 next_log_sequence BIGINT NOT NULL,
                 omitted BIGINT NOT NULL,
                 log_count BIGINT NOT NULL DEFAULT 0,
                 last_sequence BIGINT NOT NULL DEFAULT 0,
                 updated_ms BIGINT NOT NULL
             );
             CREATE TABLE attempt_logs (
                 attempt_id TEXT NOT NULL,
                 idx BIGINT NOT NULL,
                 sequence BIGINT NOT NULL,
                 newline INTEGER NOT NULL,
                 timestamp_ms BIGINT NOT NULL,
                 service TEXT NOT NULL,
                 stream INTEGER NOT NULL,
                 text TEXT NOT NULL,
                 PRIMARY KEY (attempt_id, idx)
             );
             CREATE INDEX attempt_logs_seq ON attempt_logs (attempt_id, sequence, idx);",
    )?;
    rows::create(db)?;
    retention::create(db)?;
    db.pragma_update(None, "user_version", SCHEMA_VERSION)
}

/// Reject an incompatible existing database before runner startup mutates other stores.
pub(crate) fn check_existing_schema(root: &Path) -> Result<()> {
    let path = root.join(FILE);
    if !path.try_exists()? {
        return Ok(());
    }
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| db_error("open attempt db readonly", &path, &error))?;
    db.busy_timeout(Duration::from_secs(5))
        .map_err(|error| db_error("configure attempt db timeout", &path, &error))?;
    fresh_schema(&db, &path, true)?;
    Ok(())
}

fn fresh_schema(db: &Connection, path: &Path, allow_empty: bool) -> io::Result<bool> {
    let (version, has_schema): (i64, bool) = db
        .query_row(
            "SELECT user_version, EXISTS(SELECT 1 FROM sqlite_schema)
         FROM pragma_user_version",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|error| {
            io::Error::other(format!(
                "inspect attempt db schema {}: {error}",
                path.display()
            ))
        })?;
    match (version, has_schema) {
        (SCHEMA_VERSION, true) => Ok(false),
        (0, false) if allow_empty => Ok(true),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, format!(
            "unsupported attempt database schema (version {version}) at {}; use a fresh attempt database",
            path.display()
        ))),
    }
}

#[derive(Clone, Copy)]
enum LogWrite<'a> {
    Incremental(&'a [LogLine]),
    Replace(&'a [LogLine]),
}

impl SqliteAttemptDb {
    fn save(&self, attempt: &Attempt, updated_ms: u64, logs: Option<LogWrite<'_>>) -> Result<()> {
        let mut db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = db.transaction()?;
        write_attempt(&tx, attempt, updated_ms)?;
        if let Some(logs) = logs {
            let meta = AttemptLogMeta {
                ended: attempt.phase == crate::Phase::Ended,
                next_log_sequence: attempt.next_log_sequence,
                omitted: attempt.omitted,
            };
            write_logs(&tx, &attempt.id, meta, logs)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn load(&self, id: &str, include_logs: bool) -> Result<Option<Attempt>> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = db.unchecked_transaction()?;
        let Some(mut attempt) = rows::read(&tx, id, false)? else {
            return Ok(None);
        };
        if include_logs {
            attempt.log = read_logs_from(&tx, id, None)?;
        }
        Ok(Some(attempt))
    }
}

impl AttemptStore for SqliteAttemptDb {
    fn save_attempt_with_logs(&self, attempt: &Attempt, updated_ms: u64) -> Result<()> {
        self.save(
            attempt,
            updated_ms,
            Some(LogWrite::Incremental(&attempt.log)),
        )
    }

    fn load_attempt_with_logs(&self, id: &str) -> Result<Option<Attempt>> {
        self.load(id, true)
    }

    fn save_attempt(&self, attempt: &Attempt, updated_ms: u64) -> Result<()> {
        self.save(attempt, updated_ms, None)
    }

    fn load_attempt(&self, id: &str) -> Result<Option<Attempt>> {
        self.load(id, false)
    }

    fn attempt_exists(&self, id: &str) -> Result<bool> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE id = ?1)",
                [id],
                |row| row.get(0),
            )
            .map_err(|error| io::Error::other(format!("check attempt exists: {error}")))?;
        Ok(exists)
    }

    fn list_attempt_ids(&self) -> Result<Vec<String>> {
        self.ids("SELECT id FROM attempts ORDER BY id")
    }

    fn poll_ids(&self) -> Result<Vec<String>> {
        self.ids("SELECT id FROM attempts WHERE phase != 'Ended' OR cleaned != 1 ORDER BY id")
    }

    fn archive_ids(&self) -> Result<Vec<String>> {
        // Missing facts must still fail the subsequent lookup, not authorize deletion.
        self.ids(
            "SELECT id FROM attempts
             WHERE phase != 'Ended' OR id NOT IN (SELECT attempt_id FROM attempt_facts)
             UNION SELECT attempt_id FROM attempt_facts WHERE checkpoint_attempt IS NOT NULL",
        )
    }

    fn delete_attempt(&self, id: &str) -> Result<()> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        db.execute("DELETE FROM attempts WHERE id = ?1", [id])
            .map_err(|error| io::Error::other(format!("delete attempt meta: {error}")))?;
        Ok(())
    }
}

impl AttemptLogStore for SqliteAttemptDb {
    fn save_logs(&self, id: &str, meta: AttemptLogMeta, lines: &[LogLine]) -> Result<()> {
        let mut db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = db
            .transaction()
            .map_err(|error| io::Error::other(format!("begin attempt log tx: {error}")))?;
        write_logs(&tx, id, meta, LogWrite::Incremental(lines))?;
        tx.commit()
            .map_err(|error| io::Error::other(format!("commit attempt log tx: {error}")))?;
        Ok(())
    }

    fn read_logs(&self, id: &str) -> Result<Option<Vec<LogLine>>> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = db.unchecked_transaction()?;
        if read_meta_from(&tx, id)?.is_none() {
            return Ok(None);
        }
        read_logs_from(&tx, id, None).map(Some)
    }

    fn read_logs_after(
        &self,
        id: &str,
        after: u64,
    ) -> Result<Option<(AttemptLogMeta, Vec<LogLine>)>> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = db.unchecked_transaction()?;
        let Some(meta) = read_meta_from(&tx, id)? else {
            return Ok(None);
        };
        let lines = read_logs_from(&tx, id, Some(after))?;
        Ok(Some((meta, lines)))
    }

    fn delete_logs(&self, id: &str) -> Result<()> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        db.execute("DELETE FROM attempt_logs WHERE attempt_id = ?1", [id])
            .map_err(|error| io::Error::other(format!("delete attempt logs: {error}")))?;
        Ok(())
    }
}

/// Save an attempt and its log records into `attempts.sqlite` under `attempts_root`.
pub fn save_attempt_to_db(attempts_root: &Path, attempt: &Attempt) -> Result<()> {
    save_attempt_with_logs_to_db(attempts_root, attempt, &attempt.log)
}

/// Save an attempt and explicit log records atomically into `attempts.sqlite` under `attempts_root`.
pub fn save_attempt_with_logs_to_db(
    attempts_root: &Path,
    attempt: &Attempt,
    lines: &[LogLine],
) -> Result<()> {
    std::fs::create_dir_all(attempts_root)?;
    let db = SqliteAttemptDb::open(attempts_root)?;
    let updated_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis()),
    )
    .unwrap_or(u64::MAX);
    db.save(attempt, updated_ms, Some(LogWrite::Replace(lines)))
}

// A changed omission count invalidates the stored prefix even when the retained log grew.
fn append_at(db: &Connection, id: &str, omitted: i64, lines: &[LogLine]) -> Result<Option<usize>> {
    let previous: Option<(i64, i64, i64)> = db
        .query_row(
            "SELECT omitted, log_count, last_sequence FROM attempts WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|error| ro_io("read attempt log meta", error))?;
    let Some((old_omitted, count, last)) = previous else {
        return Ok(Some(0));
    };
    let count = usize::try_from(count)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if old_omitted != omitted || count > lines.len() || lines.iter().any(|line| line.sequence == 0)
    {
        return Ok(None);
    }
    let tail = lines[..count].last().map_or(0, |line| line.sequence);
    Ok((i64::try_from(tail).unwrap_or(i64::MAX) == last).then_some(count))
}

fn write_logs(db: &Connection, id: &str, meta: AttemptLogMeta, logs: LogWrite<'_>) -> Result<()> {
    let omitted = i64::try_from(meta.omitted).unwrap_or(i64::MAX);
    let (lines, start) = match logs {
        LogWrite::Incremental(lines) => (lines, append_at(db, id, omitted, lines)?),
        LogWrite::Replace(lines) => (lines, None),
    };
    if start.is_none() {
        db.execute("DELETE FROM attempt_logs WHERE attempt_id = ?1", [id])
            .map_err(|error| ro_io("clear attempt logs", error))?;
    }
    let start = start.unwrap_or(0);
    if start < lines.len() {
        let mut insert = db
            .prepare_cached(
                "INSERT INTO attempt_logs
                 (attempt_id, idx, sequence, newline, timestamp_ms, service, stream, text)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .map_err(|error| ro_io("prepare log insert", error))?;
        for (idx, line) in lines.iter().enumerate().skip(start) {
            insert
                .execute(params![
                    id,
                    i64::try_from(idx).unwrap_or(i64::MAX),
                    i64::try_from(line.sequence).unwrap_or(i64::MAX),
                    i64::from(line.newline),
                    i64::try_from(line.timestamp_ms).unwrap_or(i64::MAX),
                    &line.service,
                    stream_code(line.stream),
                    &line.text,
                ])
                .map_err(|error| ro_io("insert attempt log", error))?;
        }
    }
    let last = lines.last().map_or(0, |line| line.sequence);
    db.execute(
        "INSERT INTO attempts
         (id, phase, cleaned, next_log_sequence, omitted, log_count, last_sequence, updated_ms)
         VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, 0)
         ON CONFLICT(id) DO UPDATE SET
             next_log_sequence = excluded.next_log_sequence,
             omitted = excluded.omitted,
             log_count = excluded.log_count,
             last_sequence = excluded.last_sequence",
        params![
            id,
            if meta.ended { "Ended" } else { "Running" },
            i64::try_from(meta.next_log_sequence).unwrap_or(i64::MAX),
            omitted,
            i64::try_from(lines.len()).unwrap_or(i64::MAX),
            i64::try_from(last).unwrap_or(i64::MAX),
        ],
    )
    .map_err(|error| ro_io("update attempt log counters", error))?;
    Ok(())
}

/// Remove an attempt and its log records from `attempts.sqlite` under `attempts_root`, if present.
pub fn delete_attempt_from_db(attempts_root: &Path, id: &str) -> Result<()> {
    if !attempts_root.join(FILE).is_file() {
        return Ok(());
    }
    let db = SqliteAttemptDb::open(attempts_root)?;
    db.delete_logs(id)?;
    db.delete_attempt(id)?;
    Ok(())
}

/// Read-only lookup of a saved attempt from `attempts.sqlite`.
pub fn read_attempt_readonly(attempts_root: &Path, id: &str) -> Result<Option<Attempt>> {
    let path = attempts_root.join(FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| db_error("open attempt db readonly", &path, &error))?;
    db.busy_timeout(Duration::from_millis(500))
        .map_err(|error| db_error("configure readonly attempt db timeout", &path, &error))?;
    fresh_schema(&db, &path, false)?;
    let tx = db.unchecked_transaction()?;
    rows::read(&tx, id, true).map_err(|error| db_error("read attempt readonly", &path, &error))
}

fn version_reader(attempts_root: &Path) -> Result<Option<Connection>> {
    let path = attempts_root.join(FILE);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(meta) if !meta.is_file() => {
            return Err(
                io::Error::other(format!("not an attempt database: {}", path.display())).into(),
            );
        }
        Ok(_) => {}
    }
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| db_error("open attempt db readonly", &path, &error))?;
    db.busy_timeout(Duration::from_millis(500))
        .map_err(|error| db_error("configure readonly attempt db timeout", &path, &error))?;
    fresh_schema(&db, &path, false)?;
    Ok(Some(db))
}

const VERSION_QUERY: &str = "SELECT updated_ms, log_count FROM attempts WHERE id = ?1";

fn read_version(query: &mut rusqlite::Statement<'_>, id: &str) -> Result<Option<(u64, u64)>> {
    let row: Option<(i64, i64)> = query
        .query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()
        .map_err(|error| ro_io("read attempt version readonly", error))?;
    Ok(row.map(|(updated, count)| {
        (
            u64::try_from(updated).unwrap_or(0),
            u64::try_from(count).unwrap_or(0),
        )
    }))
}

/// Read-only existence + version stamp check for `id` in `attempts.sqlite`, surfacing DB errors.
pub fn try_attempt_version_readonly(attempts_root: &Path, id: &str) -> Result<Option<(u64, u64)>> {
    let Some(db) = version_reader(attempts_root)? else {
        return Ok(None);
    };
    let mut query = db
        .prepare(VERSION_QUERY)
        .map_err(|e| ro_io("prepare version", e))?;
    read_version(&mut query, id)
}

/// Check cached stamps in one read transaction. `None` expects a missing row.
/// Expiry invalidates either observation, even without an attempt database.
pub fn changed_attempts<'a>(
    attempts_root: &Path,
    versions: impl Iterator<Item = (&'a str, Option<(u64, u64)>)>,
) -> Result<Vec<String>> {
    let db = version_reader(attempts_root)?;
    let tx = db
        .as_ref()
        .map(Connection::unchecked_transaction)
        .transpose()?;
    let mut query = tx
        .as_ref()
        .map(|tx| tx.prepare(VERSION_QUERY))
        .transpose()?;
    let expired = expired::reader(attempts_root)?;
    let mut changed = Vec::new();
    for (id, version) in versions {
        crate::runner::valid_id(id)?;
        let current = match &mut query {
            Some(query) => read_version(query, id)?,
            None => None,
        };
        if current != version
            || expired
                .as_ref()
                .map(|db| expired::recorded(db, id))
                .transpose()?
                .unwrap_or(false)
        {
            changed.push(id.to_owned());
        }
    }
    Ok(changed)
}

/// Read-only existence + version stamp check for `id` in `attempts.sqlite`.
/// Returns `Some((updated_ms, log_count))` if the attempt exists in the DB.
pub fn attempt_version_readonly(attempts_root: &Path, id: &str) -> Option<(u64, u64)> {
    try_attempt_version_readonly(attempts_root, id)
        .ok()
        .flatten()
}

pub(crate) fn ro_io(ctx: &'static str, error: rusqlite::Error) -> io::Error {
    io::Error::other(format!("{ctx}: {error}"))
}

/// Read-only lookup of an attempt's log metadata and rows from `attempts.sqlite`, for external
/// readers such as the coordinator's HTTP log viewer. Returns `Ok(None)` when the DB or attempt
/// row does not exist.
pub fn visit_logs_readonly<E>(
    attempts_root: &Path,
    id: &str,
    mut visit: impl FnMut(&LogLine) -> std::result::Result<(), E>,
) -> std::result::Result<Option<AttemptLogMeta>, E>
where
    E: From<io::Error>,
{
    let path = attempts_root.join(FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| ro_io("open attempt db readonly", e).into())?;
    db.busy_timeout(Duration::from_millis(500))
        .map_err(|e| ro_io("set readonly attempt db timeout", e).into())?;
    fresh_schema(&db, &path, false)?;
    let tx = db
        .unchecked_transaction()
        .map_err(|error| ro_io("begin readonly log scan", error))?;
    let meta =
        read_meta_from(&tx, id).map_err(|error| E::from(io::Error::other(error.to_string())))?;
    let Some(meta) = meta else {
        return Ok(None);
    };
    let mut stmt = tx
        .prepare(
            "SELECT sequence, newline, timestamp_ms, service, stream, text
             FROM attempt_logs WHERE attempt_id = ?1 ORDER BY idx",
        )
        .map_err(|e| ro_io("prepare readonly log scan", e).into())?;
    let mut rows = stmt
        .query([id])
        .map_err(|e| ro_io("query readonly logs", e).into())?;
    while let Some(row) = rows
        .next()
        .map_err(|e| ro_io("step readonly logs", e).into())?
    {
        let line = row_to_log_line(row)
            .map_err(|error| E::from(io::Error::other(format!("decode readonly log: {error}"))))?;
        visit(&line)?;
    }
    Ok(Some(meta))
}

fn read_meta_from(db: &Connection, id: &str) -> Result<Option<AttemptLogMeta>> {
    let row: Option<(String, i64, i64)> = db
        .query_row(
            "SELECT phase, next_log_sequence, omitted FROM attempts WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|error| io::Error::other(format!("read attempt meta: {error}")))?;
    Ok(row.map(|(phase, next_seq, omitted)| AttemptLogMeta {
        ended: phase == "Ended",
        next_log_sequence: u64::try_from(next_seq).unwrap_or(0),
        omitted: u64::try_from(omitted).unwrap_or(0),
    }))
}

fn read_logs_from(db: &Connection, id: &str, after: Option<u64>) -> Result<Vec<LogLine>> {
    let mut lines = Vec::new();
    if let Some(after) = after {
        let mut stmt = db
            .prepare_cached(
                "SELECT sequence, newline, timestamp_ms, service, stream, text
                 FROM attempt_logs WHERE attempt_id = ?1 AND sequence > ?2 ORDER BY idx",
            )
            .map_err(|error| io::Error::other(format!("prepare logs_after: {error}")))?;
        let rows = stmt
            .query_map(
                params![id, i64::try_from(after).unwrap_or(i64::MAX)],
                row_to_log_line,
            )
            .map_err(|error| io::Error::other(format!("query logs_after: {error}")))?;
        for row in rows {
            lines.push(row.map_err(|error| io::Error::other(format!("decode log: {error}")))?);
        }
    } else {
        let mut stmt = db
            .prepare_cached(
                "SELECT sequence, newline, timestamp_ms, service, stream, text
                 FROM attempt_logs WHERE attempt_id = ?1 ORDER BY idx",
            )
            .map_err(|error| io::Error::other(format!("prepare logs: {error}")))?;
        let rows = stmt
            .query_map([id], row_to_log_line)
            .map_err(|error| io::Error::other(format!("query logs: {error}")))?;
        for row in rows {
            lines.push(row.map_err(|error| io::Error::other(format!("decode log: {error}")))?);
        }
    }
    Ok(lines)
}

fn row_to_log_line(row: &rusqlite::Row<'_>) -> rusqlite::Result<LogLine> {
    Ok(LogLine {
        sequence: u64::try_from(row.get::<_, i64>(0)?).unwrap_or(0),
        newline: row.get::<_, i64>(1)? != 0,
        timestamp_ms: u64::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
        service: row.get(3)?,
        stream: decode_stream(row.get::<_, i64>(4)?),
        text: row.get(5)?,
    })
}

fn stream_code(stream: Stream) -> i64 {
    match stream {
        Stream::Stdout => 1,
        Stream::Stderr => 2,
        Stream::Marker => 3,
    }
}

fn decode_stream(code: i64) -> Stream {
    match code {
        1 => Stream::Stdout,
        2 => Stream::Stderr,
        _ => Stream::Marker,
    }
}

fn write_attempt(db: &Connection, attempt: &Attempt, updated_ms: u64) -> Result<()> {
    // Only write_logs advances an existing stream's counters, after comparing the old prefix.
    // Two saves in one millisecond must still invalidate a cached snapshot.
    db.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET phase = excluded.phase, cleaned = excluded.cleaned,
             updated_ms = MAX(attempts.updated_ms + 1, excluded.updated_ms)",
        params![
            &attempt.id,
            rows::phase_name(attempt.phase),
            i64::from(attempt.cleaned),
            i64::try_from(attempt.next_log_sequence).unwrap_or(i64::MAX),
            i64::try_from(attempt.omitted).unwrap_or(i64::MAX),
            i64::try_from(updated_ms).unwrap_or(i64::MAX),
        ],
    )
    .map_err(|error| ro_io("upsert attempt metadata", error))?;
    rows::write(db, attempt, true).map_err(|error| ro_io("write attempt facts", error))?;
    Ok(())
}

fn db_error(action: &str, path: &Path, error: &rusqlite::Error) -> crate::runner::Error {
    io::Error::other(format!("{action} {}: {error}", path.display())).into()
}

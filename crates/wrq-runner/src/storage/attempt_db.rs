//! Storage boundaries separating runner logic from database backends.
//!
//! - [`AttemptStore`]: relational attempt state (SQLite by default; PostgreSQL-ready).
//! - [`AttemptLogStore`]: append-only attempt logs/traces (SQLite by default; ClickHouse-ready).
//!
//! [`SqliteAttemptDb`] implements both traits over `attempts.sqlite` using WAL mode and
//! standard SQL types.

use crate::{
    logs::{LogLine, Stream},
    model::{Attempt, Phase},
    runner::Result,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::{io, path::Path, sync::Mutex, time::Duration};

const FILE: &str = "attempts.sqlite";

/// Summary metadata for one attempt's log stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptLogMeta {
    /// Whether the attempt has reached [`Phase::Ended`].
    pub ended: bool,
    /// Durable sequence counter (including omitted records).
    pub next_log_sequence: u64,
    /// Number of omitted log records.
    pub omitted: u64,
}

/// Relational storage boundary for attempt state (SQLite / PostgreSQL).
pub trait AttemptStore: Send + Sync {
    /// Persist one attempt's state atomically (without embedding its log stream).
    fn save_attempt(&self, attempt: &Attempt, updated_ms: u64) -> Result<()>;
    /// Load one attempt's state (without its log stream), or `None` if absent.
    fn load_attempt(&self, id: &str) -> Result<Option<Attempt>>;
    /// Whether `id` exists in the store.
    fn attempt_exists(&self, id: &str) -> Result<bool>;
    /// Fast indexed check whether `id` is already ended and cleaned.
    fn is_ended_and_cleaned(&self, id: &str) -> bool;
    /// List all stored attempt identifiers.
    fn list_attempt_ids(&self) -> Result<Vec<String>>;
    /// Remove `id` from relational storage.
    fn delete_attempt(&self, id: &str) -> Result<()>;
}

/// Append-only storage boundary for attempt logs/traces (`SQLite` / `ClickHouse`).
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
        let db =
            Connection::open(&path).map_err(|error| db_error("open attempt db", &path, &error))?;
        db.busy_timeout(Duration::from_secs(5))
            .map_err(|error| db_error("configure attempt db timeout", &path, &error))?;
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS attempts (
                 id TEXT PRIMARY KEY,
                 phase TEXT NOT NULL,
                 cleaned INTEGER NOT NULL,
                 next_log_sequence BIGINT NOT NULL,
                 omitted BIGINT NOT NULL,
                 log_count BIGINT NOT NULL DEFAULT 0,
                 last_sequence BIGINT NOT NULL DEFAULT 0,
                 updated_ms BIGINT NOT NULL,
                 record TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS attempt_logs (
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
             CREATE INDEX IF NOT EXISTS attempt_logs_seq
                 ON attempt_logs (attempt_id, sequence, idx);",
        )
        .map_err(|error| db_error("init attempt db schema", &path, &error))?;
        ensure_record_column(&db, &path)?;
        Ok(Self(Mutex::new(db)))
    }
}

fn ensure_record_column(db: &Connection, path: &Path) -> Result<()> {
    let has_record: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('attempts') WHERE name = 'record')",
            [],
            |row| row.get(0),
        )
        .map_err(|error| db_error("inspect attempts schema", path, &error))?;
    if !has_record {
        db.execute(
            "ALTER TABLE attempts ADD COLUMN record TEXT NOT NULL DEFAULT ''",
            [],
        )
        .map_err(|error| db_error("migrate attempts record column", path, &error))?;
    }
    Ok(())
}

impl AttemptStore for SqliteAttemptDb {
    fn save_attempt(&self, attempt: &Attempt, updated_ms: u64) -> Result<()> {
        let mut compact = attempt.clone();
        compact.log.clear();
        let record = serde_json::to_string(&compact)?;
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        db.execute(
            "INSERT INTO attempts
             (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 phase = excluded.phase,
                 cleaned = excluded.cleaned,
                 next_log_sequence = excluded.next_log_sequence,
                 omitted = excluded.omitted,
                 updated_ms = excluded.updated_ms,
                 record = excluded.record",
            params![
                &attempt.id,
                phase_name(attempt.phase),
                i64::from(attempt.cleaned),
                i64::try_from(attempt.next_log_sequence).unwrap_or(i64::MAX),
                i64::try_from(attempt.omitted).unwrap_or(i64::MAX),
                i64::try_from(updated_ms).unwrap_or(i64::MAX),
                record,
            ],
        )
        .map_err(|error| io::Error::other(format!("upsert attempt record: {error}")))?;
        Ok(())
    }

    fn load_attempt(&self, id: &str) -> Result<Option<Attempt>> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let record: Option<String> = db
            .query_row("SELECT record FROM attempts WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|error| io::Error::other(format!("load attempt record: {error}")))?;
        let Some(record) = record.filter(|r| !r.is_empty()) else {
            return Ok(None);
        };
        let mut attempt: Attempt = serde_json::from_str(&record)?;
        attempt.usage.running_container_ids = None;
        Ok(Some(attempt))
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

    fn is_ended_and_cleaned(&self, id: &str) -> bool {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        db.query_row(
            "SELECT phase = 'Ended' AND cleaned = 1 FROM attempts WHERE id = ?1",
            [id],
            |row| row.get::<_, bool>(0),
        )
        .ok()
        .unwrap_or(false)
    }

    fn list_attempt_ids(&self) -> Result<Vec<String>> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stmt = db
            .prepare_cached("SELECT id FROM attempts ORDER BY id")
            .map_err(|error| io::Error::other(format!("prepare list attempts: {error}")))?;
        let rows = stmt
            .query_map([], |row| row.get(0))
            .map_err(|error| io::Error::other(format!("query list attempts: {error}")))?;
        rows.collect::<rusqlite::Result<Vec<String>>>()
            .map_err(|error| io::Error::other(format!("collect list attempts: {error}")).into())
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
        let existing: Option<(i64, i64, i64)> = tx
            .query_row(
                "SELECT omitted, log_count, last_sequence FROM attempts WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|error| io::Error::other(format!("read attempt log meta: {error}")))?;
        let current_len = i64::try_from(lines.len()).unwrap_or(i64::MAX);
        let current_last = lines.last().map_or(0, |line| line.sequence);
        let current_omitted = i64::try_from(meta.omitted).unwrap_or(i64::MAX);
        let has_unsequenced = lines.iter().any(|line| line.sequence == 0);
        let prev_len = existing.map_or(0, |(_, len, _)| usize::try_from(len).unwrap_or(0));
        let needs_replace = has_unsequenced
            || match existing {
                Some((prev_omitted, prev_len_i64, prev_last)) => {
                    prev_omitted != current_omitted
                        || current_len < prev_len_i64
                        || (current_len == prev_len_i64
                            && i64::try_from(current_last).unwrap_or(i64::MAX) != prev_last)
                }
                None => false,
            };
        let start_idx = if needs_replace {
            tx.execute("DELETE FROM attempt_logs WHERE attempt_id = ?1", [id])
                .map_err(|error| {
                    io::Error::other(format!("clear compacted attempt logs: {error}"))
                })?;
            0
        } else {
            prev_len
        };
        {
            let mut insert = tx
                .prepare_cached(
                    "INSERT OR REPLACE INTO attempt_logs
                     (attempt_id, idx, sequence, newline, timestamp_ms, service, stream, text)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )
                .map_err(|error| io::Error::other(format!("prepare log insert: {error}")))?;
            for (idx, line) in lines.iter().enumerate().skip(start_idx) {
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
                    .map_err(|error| io::Error::other(format!("insert attempt log: {error}")))?;
            }
        }
        tx.execute(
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
                current_omitted,
                current_len,
                i64::try_from(current_last).unwrap_or(i64::MAX),
            ],
        )
        .map_err(|error| io::Error::other(format!("update attempt log counters: {error}")))?;
        tx.commit()
            .map_err(|error| io::Error::other(format!("commit attempt log tx: {error}")))?;
        Ok(())
    }

    fn read_logs(&self, id: &str) -> Result<Option<Vec<LogLine>>> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        read_logs_from(&db, id, None)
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
        let Some(meta) = read_meta_from(&db, id)? else {
            return Ok(None);
        };
        let lines = read_logs_from(&db, id, Some(after))?.unwrap_or_default();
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
    db.replace_attempt_with_logs(attempt, updated_ms, lines)
}

impl SqliteAttemptDb {
    fn replace_attempt_with_logs(
        &self,
        attempt: &Attempt,
        updated_ms: u64,
        lines: &[LogLine],
    ) -> Result<()> {
        let mut compact = attempt.clone();
        compact.log.clear();
        let record = serde_json::to_string(&compact)?;
        let log_count = i64::try_from(lines.len()).unwrap_or(i64::MAX);
        let last_sequence =
            i64::try_from(lines.last().map_or(0, |line| line.sequence)).unwrap_or(i64::MAX);
        let mut db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = db
            .transaction()
            .map_err(|error| io::Error::other(format!("begin replace attempt tx: {error}")))?;
        tx.execute(
            "INSERT INTO attempts
             (id, phase, cleaned, next_log_sequence, omitted, updated_ms, log_count, last_sequence, record)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 phase = excluded.phase,
                 cleaned = excluded.cleaned,
                 next_log_sequence = excluded.next_log_sequence,
                 omitted = excluded.omitted,
                 updated_ms = excluded.updated_ms,
                 log_count = excluded.log_count,
                 last_sequence = excluded.last_sequence,
                 record = excluded.record",
            params![
                &attempt.id,
                phase_name(attempt.phase),
                i64::from(attempt.cleaned),
                i64::try_from(attempt.next_log_sequence).unwrap_or(i64::MAX),
                i64::try_from(attempt.omitted).unwrap_or(i64::MAX),
                i64::try_from(updated_ms).unwrap_or(i64::MAX),
                log_count,
                last_sequence,
                record,
            ],
        )
        .map_err(|error| io::Error::other(format!("replace attempt record: {error}")))?;
        tx.execute(
            "DELETE FROM attempt_logs WHERE attempt_id = ?1",
            [&attempt.id],
        )
        .map_err(|error| io::Error::other(format!("clear replaced attempt logs: {error}")))?;
        {
            let mut insert = tx
                .prepare_cached(
                    "INSERT INTO attempt_logs
                     (attempt_id, idx, sequence, newline, timestamp_ms, service, stream, text)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                )
                .map_err(|error| {
                    io::Error::other(format!("prepare replaced log insert: {error}"))
                })?;
            for (idx, line) in lines.iter().enumerate() {
                insert
                    .execute(params![
                        &attempt.id,
                        i64::try_from(idx).unwrap_or(i64::MAX),
                        i64::try_from(line.sequence).unwrap_or(i64::MAX),
                        i64::from(line.newline),
                        i64::try_from(line.timestamp_ms).unwrap_or(i64::MAX),
                        &line.service,
                        stream_code(line.stream),
                        &line.text,
                    ])
                    .map_err(|error| io::Error::other(format!("insert replaced log: {error}")))?;
            }
        }
        tx.commit()
            .map_err(|error| io::Error::other(format!("commit replace attempt tx: {error}")))?;
        Ok(())
    }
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
    let record: Option<String> = db
        .query_row("SELECT record FROM attempts WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()
        .map_err(|error| db_error("read attempt readonly", &path, &error))?;
    record
        .map(|json| serde_json::from_str(&json).map_err(Into::into))
        .transpose()
}

/// Read-only existence + version stamp check for `id` in `attempts.sqlite`, surfacing DB errors.
pub fn try_attempt_version_readonly(attempts_root: &Path, id: &str) -> Result<Option<(u64, u64)>> {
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
    let row: Option<(i64, i64)> = db
        .query_row(
            "SELECT updated_ms, log_count FROM attempts WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|error| db_error("read attempt version readonly", &path, &error))?;
    Ok(row.map(|(updated, count)| {
        (
            u64::try_from(updated).unwrap_or(0),
            u64::try_from(count).unwrap_or(0),
        )
    }))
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
    let meta =
        read_meta_from(&db, id).map_err(|error| E::from(io::Error::other(error.to_string())))?;
    let Some(meta) = meta else {
        return Ok(None);
    };
    let mut stmt = db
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

fn read_logs_from(db: &Connection, id: &str, after: Option<u64>) -> Result<Option<Vec<LogLine>>> {
    let exists: Option<i64> = db
        .query_row("SELECT 1 FROM attempts WHERE id = ?1", [id], |row| {
            row.get(0)
        })
        .optional()
        .map_err(|error| io::Error::other(format!("check attempt exists: {error}")))?;
    if exists.is_none() {
        return Ok(None);
    }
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
    Ok(Some(lines))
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

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Queued => "Queued",
        Phase::Running => "Running",
        Phase::Paused => "Paused",
        Phase::Stopping => "Stopping",
        Phase::Ended => "Ended",
    }
}

fn db_error(action: &str, path: &Path, error: &rusqlite::Error) -> crate::runner::Error {
    io::Error::other(format!("{action} {}: {error}", path.display())).into()
}

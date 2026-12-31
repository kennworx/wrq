//! Runner-local SQLite event ring buffer for push-based QUIC telemetry and cursor replay on
//! reconnect. Runners record telemetry and attempt updates locally so no data is lost while the
//! manager is offline, then replay events with `seq > welcome.ack_event_seq` upon reconnecting.

use anyhow::{Context, Result};
use rusqlite::{config::DbConfig, params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Maximum buffered telemetry events kept in a runner's local SQLite ring buffer.
pub const MAX_BUFFERED_EVENTS: usize = 10_000;

/// Frozen V1 telemetry payload pushed from runner to manager over QUIC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TelemetryPayloadV1 {
    /// Periodic host liveness and pool CPU load summary (tenths of a percent, e.g. 850 = 85.0%).
    Heartbeat {
        /// Number of active attempts currently running on this runner.
        active_attempts: u32,
        /// General-pool CPU load in tenths of a percent.
        load_general_tenths: u16,
        /// Lent-pool CPU load in tenths of a percent.
        load_lent_tenths: u16,
    },
    /// Attempt phase transition observed locally by the runner.
    AttemptState {
        /// Job / attempt identifier.
        job_id: String,
        /// Phase name (e.g. `"Running"`, `"Ended"`).
        phase: String,
    },
    /// Incremental log lines captured for an attempt.
    LogChunk {
        /// Job / attempt identifier.
        job_id: String,
        /// Log cursor after the last line in `lines`.
        cursor: u64,
        /// Captured log lines.
        lines: Vec<String>,
    },
}

/// One monotonically sequenced telemetry event stored locally and pushed to the manager.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequencedTelemetryV1 {
    /// Monotonic per-runner sequence number (`>= 1`).
    pub seq: u64,
    /// UTC timestamp when the event was recorded.
    #[serde(with = "wrq_core::utc_text")]
    pub recorded_at: wrq_core::UnixMillis,
    /// Event payload.
    pub payload: TelemetryPayloadV1,
}

/// Runner → manager telemetry push batch sent on a runner-initiated QUIC bi-di stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerTelemetryBatchV1 {
    /// Ordered events with strictly increasing `seq`.
    pub events: Vec<SequencedTelemetryV1>,
}

/// Manager → runner acknowledgement for a [`RunnerTelemetryBatchV1`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagerTelemetryAckV1 {
    /// Highest event sequence durably accepted by the manager for this runner.
    pub ack_seq: u64,
}

/// Runner-local SQLite ring buffer for sequenced telemetry events.
pub struct RunnerEventLog {
    db: Connection,
    cap: usize,
}

impl RunnerEventLog {
    /// Open or create `<root>/runner-events.sqlite` with the default ring buffer cap.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_cap(path, MAX_BUFFERED_EVENTS)
    }

    /// Open or create a runner event log at `path` with an explicit maximum row cap.
    pub fn open_with_cap(path: &Path, cap: usize) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Connection::open(path)
            .with_context(|| format!("open runner event log {}", path.display()))?;
        // Closing a rejected legacy log must not checkpoint its WAL into the database.
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        let (schema, has_tables): (u32, bool) = db.query_row(
            "SELECT user_version, EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table')
             FROM pragma_user_version",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        anyhow::ensure!(
            schema == 1 || (schema == 0 && !has_tables),
            "unsupported runner event log schema at {}; use a fresh database (nothing was changed)",
            path.display()
        );
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;",
        )?;
        if schema == 0 {
            let tx = db.unchecked_transaction()?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS runner_events (
                    seq INTEGER PRIMARY KEY AUTOINCREMENT,
                    ts_ms INTEGER NOT NULL,
                    kind TEXT NOT NULL CHECK (kind IN ('heartbeat', 'attempt_state', 'log_chunk')),
                    active_attempts INTEGER,
                    load_general_tenths INTEGER,
                    load_lent_tenths INTEGER,
                    job_id TEXT,
                    phase TEXT,
                    cursor INTEGER
                 ) STRICT;
                 CREATE TABLE IF NOT EXISTS runner_event_log_lines (
                    seq INTEGER NOT NULL REFERENCES runner_events(seq) ON DELETE CASCADE,
                    position INTEGER NOT NULL,
                    line TEXT NOT NULL,
                    PRIMARY KEY (seq, position)
                 ) STRICT, WITHOUT ROWID;
                 PRAGMA user_version=1;",
            )?;
            tx.commit()?;
        }
        Ok(Self {
            db,
            cap: cap.max(1),
        })
    }

    /// Append one telemetry event and return its assigned monotonic `seq`, evicting oldest rows
    /// if the ring buffer exceeds its cap.
    pub fn append(&mut self, ts_ms: u64, payload: &TelemetryPayloadV1) -> Result<u64> {
        let ts_i64 = i64::try_from(ts_ms).unwrap_or(i64::MAX);
        let tx = self.db.transaction()?;
        match payload {
            TelemetryPayloadV1::Heartbeat {
                active_attempts,
                load_general_tenths,
                load_lent_tenths,
            } => {
                tx.execute(
                    "INSERT INTO runner_events
                     (ts_ms, kind, active_attempts, load_general_tenths, load_lent_tenths)
                     VALUES (?1, 'heartbeat', ?2, ?3, ?4)",
                    params![
                        ts_i64,
                        active_attempts,
                        load_general_tenths,
                        load_lent_tenths
                    ],
                )?;
            }
            TelemetryPayloadV1::AttemptState { job_id, phase } => {
                tx.execute(
                    "INSERT INTO runner_events (ts_ms, kind, job_id, phase)
                     VALUES (?1, 'attempt_state', ?2, ?3)",
                    params![ts_i64, job_id, phase],
                )?;
            }
            TelemetryPayloadV1::LogChunk {
                job_id,
                cursor,
                lines,
            } => {
                // SQLite INTEGER is signed; reinterpret all 64 bits of the unsigned cursor.
                tx.execute(
                    "INSERT INTO runner_events (ts_ms, kind, job_id, cursor)
                     VALUES (?1, 'log_chunk', ?2, ?3)",
                    params![ts_i64, job_id, *cursor as i64],
                )?;
                let seq = tx.last_insert_rowid();
                let mut insert_line = tx.prepare_cached(
                    "INSERT INTO runner_event_log_lines (seq, position, line) VALUES (?1, ?2, ?3)",
                )?;
                for (position, line) in lines.iter().enumerate() {
                    insert_line.execute(params![seq, position as i64, line])?;
                }
            }
        }
        let seq = u64::try_from(tx.last_insert_rowid()).unwrap_or(0);
        let cap_i64 = i64::try_from(self.cap).unwrap_or(i64::MAX);
        let prune_sql = "DELETE FROM runner_events WHERE seq <= (
            SELECT seq FROM runner_events ORDER BY seq DESC LIMIT 1 OFFSET ?1
        )";
        tx.execute(prune_sql, params![cap_i64])?;
        tx.commit()?;
        Ok(seq)
    }

    /// Read up to `limit` buffered events with `seq > after_seq`, in ascending sequence order.
    pub fn after(&self, after_seq: u64, limit: usize) -> Result<Vec<SequencedTelemetryV1>> {
        let after_i64 = i64::try_from(after_seq).unwrap_or(i64::MAX);
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.db.prepare_cached(
            "SELECT seq, ts_ms, kind, active_attempts, load_general_tenths, load_lent_tenths,
                    job_id, phase, cursor
             FROM runner_events WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        )?;
        let mut rows = stmt.query(params![after_i64, limit_i64])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let seq: i64 = row.get(0)?;
            let ts_ms: i64 = row.get(1)?;
            let payload = match row.get_ref(2)?.as_str()? {
                "heartbeat" => TelemetryPayloadV1::Heartbeat {
                    active_attempts: row.get(3)?,
                    load_general_tenths: row.get(4)?,
                    load_lent_tenths: row.get(5)?,
                },
                "attempt_state" => TelemetryPayloadV1::AttemptState {
                    job_id: row.get(6)?,
                    phase: row.get(7)?,
                },
                "log_chunk" => {
                    let mut lines = self.db.prepare_cached(
                        "SELECT line FROM runner_event_log_lines WHERE seq = ?1 ORDER BY position",
                    )?;
                    let lines = lines
                        .query_map([seq], |row| row.get(0))?
                        .collect::<rusqlite::Result<_>>()?;
                    TelemetryPayloadV1::LogChunk {
                        job_id: row.get(6)?,
                        cursor: row.get::<_, i64>(8)? as u64,
                        lines,
                    }
                }
                kind => anyhow::bail!("unknown runner event kind {kind}"),
            };
            out.push(SequencedTelemetryV1 {
                seq: u64::try_from(seq).unwrap_or(0),
                recorded_at: wrq_core::UnixMillis::from_millis(u64::try_from(ts_ms).unwrap_or(0)),
                payload,
            });
        }
        Ok(out)
    }

    /// Delete all buffered events with `seq <= ack_seq`, returning how many rows were pruned.
    pub fn acknowledge(&mut self, ack_seq: u64) -> Result<usize> {
        let ack_i64 = i64::try_from(ack_seq).unwrap_or(i64::MAX);
        let sql = "DELETE FROM runner_events WHERE seq <= ?1";
        Ok(self.db.execute(sql, params![ack_i64])?)
    }
}

#[cfg(test)]
#[path = "tests/runner_events_tests.rs"]
mod tests;

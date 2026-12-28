//! Runner-local SQLite event ring buffer for push-based QUIC telemetry and cursor replay on
//! reconnect. Runners record telemetry and attempt updates locally so no data is lost while the
//! manager is offline, then replay events with `seq > welcome.ack_event_seq` upon reconnecting.

use anyhow::{Context, Result};
use rusqlite::{params, Connection};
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
    /// Unix timestamp in milliseconds when the event was recorded.
    pub ts_ms: u64,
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
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS runner_events (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 ts_ms INTEGER NOT NULL,
                 payload BLOB NOT NULL
             );",
        )?;
        Ok(Self {
            db,
            cap: cap.max(1),
        })
    }

    /// Append one telemetry event and return its assigned monotonic `seq`, evicting oldest rows
    /// if the ring buffer exceeds its cap.
    pub fn append(&mut self, ts_ms: u64, payload: &TelemetryPayloadV1) -> Result<u64> {
        let encoded = postcard::to_allocvec(payload).context("encode telemetry payload")?;
        let ts_i64 = i64::try_from(ts_ms).unwrap_or(i64::MAX);
        let insert_sql = "INSERT INTO runner_events(ts_ms, payload) VALUES (?1, ?2)";
        self.db.execute(insert_sql, params![ts_i64, encoded])?;
        let seq = u64::try_from(self.db.last_insert_rowid()).unwrap_or(0);
        let cap_i64 = i64::try_from(self.cap).unwrap_or(i64::MAX);
        let prune_sql = "DELETE FROM runner_events WHERE seq <= (
            SELECT seq FROM runner_events ORDER BY seq DESC LIMIT 1 OFFSET ?1
        )";
        self.db.execute(prune_sql, params![cap_i64])?;
        Ok(seq)
    }

    /// Read up to `limit` buffered events with `seq > after_seq`, in ascending sequence order.
    pub fn after(&self, after_seq: u64, limit: usize) -> Result<Vec<SequencedTelemetryV1>> {
        let after_i64 = i64::try_from(after_seq).unwrap_or(i64::MAX);
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.db.prepare(
            "SELECT seq, ts_ms, payload FROM runner_events
             WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![after_i64, limit_i64], |row| {
            let seq: i64 = row.get(0)?;
            let ts_ms: i64 = row.get(1)?;
            let blob: Vec<u8> = row.get(2)?;
            Ok((seq, ts_ms, blob))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (seq, ts_ms, blob) = row?;
            let payload: TelemetryPayloadV1 =
                postcard::from_bytes(&blob).context("decode buffered telemetry payload")?;
            out.push(SequencedTelemetryV1 {
                seq: u64::try_from(seq).unwrap_or(0),
                ts_ms: u64::try_from(ts_ms).unwrap_or(0),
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

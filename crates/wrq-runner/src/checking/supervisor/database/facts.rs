//! The final supervisor report has the same schema inside a retained checkpoint.
use super::{flag, invalid, optional_unsigned, path_text, read_list, unsigned, write_list};
use crate::{snapshot_db, Counts, ExecFacts, PauseKind, Probe, TlaFacts};
use rusqlite::{params, Connection, Result, Row};
use std::{io, path::Path};

const SCHEMA: &str = "
CREATE TABLE facts (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    output_truncated INTEGER NOT NULL CHECK(output_truncated IN (0,1)),
    exit_status INTEGER, signal INTEGER, elapsed_ms INTEGER NOT NULL,
    cap_exhausted INTEGER NOT NULL CHECK(cap_exhausted IN (0,1)),
    cap_reason TEXT, pause_kind TEXT CHECK(pause_kind IN ('requested','cap','interrupted','resume_failed')),
    simulate_capped INTEGER NOT NULL CHECK(simulate_capped IN (0,1)),
    out_of_memory INTEGER NOT NULL CHECK(out_of_memory IN (0,1)),
    checkpoint TEXT, error_count INTEGER NOT NULL,
    queue_percent INTEGER, growth_percent INTEGER, expanding INTEGER CHECK(expanding IN (0,1)),
    depth INTEGER, generated INTEGER, distinct_states INTEGER, queue INTEGER,
    CHECK((queue_percent IS NULL AND growth_percent IS NULL AND expanding IS NULL)
        OR (queue_percent IS NOT NULL AND expanding IS NOT NULL)),
    CHECK((depth IS NULL AND generated IS NULL AND distinct_states IS NULL AND queue IS NULL)
        OR (depth IS NOT NULL AND generated IS NOT NULL AND distinct_states IS NOT NULL AND queue IS NOT NULL))
) STRICT;
CREATE TABLE errors (position INTEGER PRIMARY KEY, message TEXT NOT NULL) STRICT;";

impl ExecFacts {
    /// Atomically publish the final report after the checker has stopped.
    pub fn publish(&self, path: &Path) -> io::Result<()> {
        snapshot_db::publish(path, |db| self.write_rows(db))
    }

    /// Read one complete report without creating a file for a missing supervisor.
    pub fn load(path: &Path) -> io::Result<Self> {
        snapshot_db::load(path, Self::read_rows)
    }

    pub(crate) fn write_rows(&self, db: &Connection) -> Result<()> {
        db.execute_batch(SCHEMA)?;
        let probe = self.tla.probe.as_ref();
        let counts = self.tla.counts;
        db.execute(
            "INSERT INTO facts VALUES (
                1, :output_truncated, :exit_status, :signal, :elapsed_ms, :cap_exhausted,
                :cap_reason, :pause_kind, :simulate_capped, :out_of_memory, :checkpoint,
                :error_count, :queue_percent, :growth_percent, :expanding, :depth, :generated,
                :distinct_states, :queue)",
            params![
                self.output_truncated,
                self.exit_status,
                self.signal,
                self.elapsed_ms.cast_signed(),
                self.cap_exhausted,
                self.cap_reason,
                self.pause_kind.map(PauseKind::name),
                self.simulate_capped,
                self.tla.out_of_memory,
                self.tla.checkpoint.as_deref().map(path_text).transpose()?,
                self.tla.errors.len(),
                probe.map(|p| p.queue_percent.cast_signed()),
                probe.and_then(|p| p.growth_percent).map(u64::cast_signed),
                probe.map(|p| p.expanding),
                counts.map(|c| c.depth.cast_signed()),
                counts.map(|c| c.generated.cast_signed()),
                counts.map(|c| c.distinct.cast_signed()),
                counts.map(|c| c.queue.cast_signed()),
            ],
        )?;
        write_list(db, "INSERT INTO errors VALUES (?, ?)", &self.tla.errors)
    }

    pub(crate) fn read_rows(db: &Connection) -> Result<Self> {
        db.query_row("SELECT * FROM facts WHERE id = 1", [], |row| {
            let pause_kind = match row.get_ref("pause_kind")?.as_str_or_null()? {
                None => None,
                Some("requested") => Some(PauseKind::Requested),
                Some("cap") => Some(PauseKind::Cap),
                Some("interrupted") => Some(PauseKind::Interrupted),
                Some("resume_failed") => Some(PauseKind::ResumeFailed),
                Some(_) => return Err(invalid("unknown pause kind")),
            };
            Ok(Self {
                output_truncated: flag(row, "output_truncated")?,
                exit_status: row.get("exit_status")?,
                signal: row.get("signal")?,
                elapsed_ms: unsigned(row, "elapsed_ms")?,
                cap_exhausted: flag(row, "cap_exhausted")?,
                cap_reason: row.get("cap_reason")?,
                pause_kind,
                simulate_capped: flag(row, "simulate_capped")?,
                tla: read_tla(db, row)?,
            })
        })
    }
}

fn read_tla(db: &Connection, row: &Row<'_>) -> Result<TlaFacts> {
    let probe = match optional_unsigned(row, "queue_percent")? {
        Some(queue_percent) => Some(Probe {
            queue_percent,
            growth_percent: optional_unsigned(row, "growth_percent")?,
            expanding: flag(row, "expanding")?,
        }),
        None => None,
    };
    let counts = match optional_unsigned(row, "depth")? {
        Some(depth) => Some(Counts {
            depth,
            generated: unsigned(row, "generated")?,
            distinct: unsigned(row, "distinct_states")?,
            queue: unsigned(row, "queue")?,
        }),
        None => None,
    };
    Ok(TlaFacts {
        probe,
        counts,
        errors: read_list(
            db,
            "SELECT position, message FROM errors ORDER BY position",
            row.get("error_count")?,
        )?,
        out_of_memory: flag(row, "out_of_memory")?,
        checkpoint: row.get::<_, Option<String>>("checkpoint")?.map(Into::into),
    })
}

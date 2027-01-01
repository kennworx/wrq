//! SQLite retention snapshots share the attempt database but outlive individual attempts.
//! Update only changed rows so repeated idle snapshots leave the WAL untouched.

use super::{Connection, OptionalExtension, Result, SqliteAttemptDb, TransactionBehavior};
use crate::{Coverage, RetentionState, RetentionStore};
use rusqlite::params;
use std::collections::BTreeSet;

pub(super) fn create(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE retention_state (
            singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
            highest INTEGER NOT NULL CHECK (highest >= 0),
            received INTEGER NOT NULL CHECK (received IN (0, 1)),
            coverage_instance TEXT,
            coverage_number INTEGER,
            CHECK ((coverage_instance IS NULL) = (coverage_number IS NULL))
         ) STRICT;
         INSERT INTO retention_state (singleton, highest, received) VALUES (1, 0, 0);
         CREATE TABLE accepted_starts (
            number INTEGER PRIMARY KEY CHECK (number > 0),
            attempt_id TEXT NOT NULL UNIQUE
         ) STRICT;
         CREATE TABLE retention_references (
            kind TEXT NOT NULL CHECK (kind IN ('checkpoint', 'live', 'retired')),
            attempt_id TEXT NOT NULL,
            PRIMARY KEY (kind, attempt_id)
         ) STRICT, WITHOUT ROWID;",
    )
}

fn references(db: &Connection, kind: &str) -> rusqlite::Result<BTreeSet<String>> {
    let mut statement =
        db.prepare_cached("SELECT attempt_id FROM retention_references WHERE kind = ?1")?;
    let rows = statement.query_map([kind], |row| row.get(0))?;
    rows.collect()
}

fn replace_references(
    db: &Connection,
    kind: &str,
    next: &BTreeSet<String>,
) -> rusqlite::Result<()> {
    let previous = references(db, kind)?;
    if previous == *next {
        return Ok(());
    }
    let mut remove =
        db.prepare_cached("DELETE FROM retention_references WHERE kind = ?1 AND attempt_id = ?2")?;
    for id in previous.difference(next) {
        remove.execute([kind, id])?;
    }
    let mut insert =
        db.prepare_cached("INSERT INTO retention_references (kind, attempt_id) VALUES (?1, ?2)")?;
    for id in next.difference(&previous) {
        insert.execute([kind, id])?;
    }
    Ok(())
}

impl RetentionStore for SqliteAttemptDb {
    fn number_start(&self, id: &str) -> Result<u64> {
        let mut db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing = tx
            .query_row(
                "SELECT number FROM accepted_starts WHERE attempt_id = ?1",
                [id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        if let Some(number) = existing {
            return Ok(number.cast_unsigned());
        }
        let number = tx.query_row(
            "UPDATE retention_state SET highest = highest + 1 WHERE singleton = 1 RETURNING highest",
            [], |row| row.get::<_, i64>(0),
        )?;
        tx.execute(
            "INSERT INTO accepted_starts (number, attempt_id) VALUES (?1, ?2)",
            params![number, id],
        )?;
        tx.commit()?;
        Ok(number.cast_unsigned())
    }

    fn accepted_start(&self, id: &str) -> Result<bool> {
        let db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM accepted_starts WHERE attempt_id = ?1)",
            [id],
            |row| row.get(0),
        )?)
    }

    fn retention_state(&self) -> Result<RetentionState> {
        let mut db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = db.transaction()?;
        let (highest, received, coverage) = tx.query_row(
            "SELECT highest, received, coverage_instance, coverage_number FROM retention_state WHERE singleton = 1",
            [], |row| {
                let coverage = match row.get::<_, Option<String>>(2)? {
                    Some(instance) => Some(Coverage { instance, number: row.get::<_, i64>(3)?.cast_unsigned() }),
                    None => None,
                };
                Ok((row.get::<_, i64>(0)?.cast_unsigned(), row.get::<_, bool>(1)?, coverage))
            },
        )?;
        let accepted = {
            let mut statement =
                tx.prepare_cached("SELECT attempt_id, number FROM accepted_starts")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get(0)?, row.get::<_, i64>(1)?.cast_unsigned()))
            })?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        let state = RetentionState {
            highest,
            accepted,
            checkpoint_refs: received
                .then(|| references(&tx, "checkpoint"))
                .transpose()?,
            live: references(&tx, "live")?,
            retired: references(&tx, "retired")?,
            coverage,
        };
        tx.commit()?;
        Ok(state)
    }

    fn save_retention(
        &self,
        checkpoint_refs: &BTreeSet<String>,
        live: &BTreeSet<String>,
        retired: &BTreeSet<String>,
        coverage: Option<&Coverage>,
    ) -> Result<u64> {
        let mut db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        replace_references(&tx, "checkpoint", checkpoint_refs)?;
        replace_references(&tx, "live", live)?;
        replace_references(&tx, "retired", retired)?;
        tx.execute(
            "UPDATE retention_state SET received = 1, coverage_instance = ?1, coverage_number = ?2
             WHERE received = 0 OR coverage_instance IS NOT ?1 OR coverage_number IS NOT ?2",
            params![
                coverage.map(|c| &c.instance),
                coverage.map(|c| c.number.cast_signed())
            ],
        )?;
        tx.execute(
            "DELETE FROM accepted_starts WHERE EXISTS (SELECT 1 FROM retention_references
             WHERE kind = 'retired' AND attempt_id = accepted_starts.attempt_id)",
            [],
        )?;
        let highest = tx.query_row(
            "SELECT highest FROM retention_state WHERE singleton = 1",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        tx.commit()?;
        Ok(highest.cast_unsigned())
    }

    fn release_starts(&self, ids: &[String]) -> Result<()> {
        let mut db = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let tx = db.transaction()?;
        {
            let mut remove =
                tx.prepare_cached("DELETE FROM accepted_starts WHERE attempt_id = ?1")?;
            for id in ids {
                remove.execute([id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

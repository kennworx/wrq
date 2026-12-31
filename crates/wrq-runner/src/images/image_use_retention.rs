//! Inputs for image retention. Recording a sample and authorizing removal are separate.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use wrq_core::UnixMillis;

use crate::{runner::Result, Runner};

const PRUNE_BATCH: u16 = 128;
const MISSING_GRACE: Duration = Duration::from_hours(24);

/// Positive facts available to retention. Neither collection is proof that another image is unused.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImageRetentionInputs {
    /// Latest advisory base observation per immutable ID, across all projects.
    pub base_last_ms: BTreeMap<String, u64>,
    /// Build-receipt IDs whose originating jobs have explicit finality evidence.
    pub finished_builds: BTreeSet<String>,
}

impl Runner {
    /// Read optional image-use facts. Supply only jobs confirmed finally ended by the coordinator,
    /// not jobs inferred to be finished from the presence or absence of a local attempt.
    pub fn image_retention_inputs(
        &self,
        finished_jobs: &BTreeSet<String>,
    ) -> Result<ImageRetentionInputs> {
        let Some(mut db) = open(&self.root, OpenFlags::SQLITE_OPEN_READ_ONLY)? else {
            return Ok(ImageRetentionInputs::default());
        };
        let tx = db.transaction()?;
        let base_last_ms = tx
            .prepare(
                "SELECT image_id, max(last_ms) FROM image_uses WHERE role='base' GROUP BY image_id",
            )?
            .query_map([], |row| {
                let ms = u64::try_from(row.get::<_, i64>(1)?).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        1,
                        rusqlite::types::Type::Integer,
                        Box::new(error),
                    )
                })?;
                Ok((row.get(0)?, ms))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut finished_builds = BTreeSet::new();
        let mut builds = tx.prepare(
            "SELECT DISTINCT image_id, job FROM image_uses WHERE role='built' AND attempt IS NULL",
        )?;
        for row in builds.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })? {
            let (id, job) = row?;
            if finished_jobs.contains(&job) {
                finished_builds.insert(id);
            }
        }
        Ok(ImageRetentionInputs {
            base_last_ms,
            finished_builds,
        })
    }

    pub(crate) fn prune_image_uses(
        &self,
        now: UnixMillis,
        stop: &AtomicBool,
        present: impl Fn(&str) -> bool,
    ) -> Result<()> {
        let Some(cutoff) = now
            .saturating_duration_since(UnixMillis::default())
            .checked_sub(MISSING_GRACE)
        else {
            return Ok(());
        };
        let Some(mut db) = open(&self.root, OpenFlags::SQLITE_OPEN_READ_WRITE)? else {
            return Ok(());
        };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS image_use_prune_cursor (
            singleton INTEGER PRIMARY KEY CHECK (singleton = 1), after_row INTEGER NOT NULL
        ) STRICT",
        )?;
        let after: i64 = tx
            .query_row("SELECT after_row FROM image_use_prune_cursor", [], |row| {
                row.get(0)
            })
            .optional()?
            .unwrap_or_default();
        let rows: Vec<(i64, String, i64)> = tx.prepare("SELECT rowid, image_id, last_ms FROM image_uses WHERE rowid > ?1 ORDER BY rowid LIMIT ?2")?
            .query_map(params![after, PRUNE_BATCH], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        // Keep SQLite's signed ordering for historical rows, including pre-epoch values.
        let cutoff = i64::try_from(cutoff.as_millis()).unwrap_or(i64::MAX);
        for (rowid, id, last) in &rows {
            if *last <= cutoff && !present(id) {
                tx.execute("DELETE FROM image_uses WHERE rowid=?1", [rowid])?;
            }
        }
        let next = rows
            .last()
            .filter(|_| rows.len() == usize::from(PRUNE_BATCH))
            .map_or(0, |row| row.0);
        tx.execute(
            "INSERT INTO image_use_prune_cursor VALUES (1, ?1)
                    ON CONFLICT(singleton) DO UPDATE SET after_row=excluded.after_row",
            params![next],
        )?;
        // Shutdown can arrive while SQLite waits for the write lock or while scanning rows.
        if stop.load(Ordering::Relaxed) {
            tx.rollback()?;
        } else {
            tx.commit()?;
        }
        Ok(())
    }
}

fn open(root: &Path, flags: OpenFlags) -> Result<Option<Connection>> {
    let path = root.join("image-uses.sqlite");
    if !path.try_exists()? {
        return Ok(None);
    }
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_millis(100))?;
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='image_uses')",
        [],
        |row| row.get(0),
    )?;
    Ok(present.then_some(db))
}

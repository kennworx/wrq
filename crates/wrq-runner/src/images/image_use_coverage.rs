//! Durable unknown image-use coverage, separate from advisory image observations.

use std::{
    path::Path,
    sync::{Mutex, MutexGuard, PoisonError},
};

use rusqlite::{Connection, OptionalExtension};

use crate::runner::{now, Error, Result};

const FILE: &str = "image-use-coverage.sqlite";
const MAX_PENDING: u32 = 1024;
const MAX_EXACT_IMAGES: u32 = 16_384;

fn clock_ms() -> i64 {
    i64::try_from(now()).unwrap_or(i64::MAX)
}

/// Durable handle for one unresolved image-use operation, scoped to its journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageUseScope(i64);

impl ImageUseScope {
    pub(crate) fn is_individual(self) -> bool {
        self.0 > 0
    }
}

/// Combined-runner storage for unknown scopes and exact Compose image use.
/// These facts alone never prove coverage or authorize deletion.
pub struct ImageUseCoverage(Mutex<Connection>);

impl ImageUseCoverage {
    fn lock(&self) -> MutexGuard<'_, Connection> {
        // SQLite rolls back an uncommitted transaction when its guard drops.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn open(root: &Path) -> Result<Self> {
        Self::open_at(root, clock_ms())
    }

    fn open_at(root: &Path, at: i64) -> Result<Self> {
        let mut db = Connection::open(root.join(FILE))?;
        db.pragma_update(None, "synchronous", "EXTRA")?;
        let tx = db.transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS coverage (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                unknown_through_ms INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE IF NOT EXISTS pending (
                scope INTEGER PRIMARY KEY AUTOINCREMENT,
                started_ms INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE IF NOT EXISTS exact_image_uses (
                image_id TEXT PRIMARY KEY,
                last_ms INTEGER NOT NULL
            ) STRICT;
            CREATE INDEX IF NOT EXISTS exact_image_use_age ON exact_image_uses(last_ms, image_id);",
        )?;
        // Previous versions (including fallback versions) did not necessarily track use.
        // Do not close a pending scope on restart: its engine operation may still be acting.
        tx.execute(
            "INSERT INTO coverage VALUES (1, ?1) ON CONFLICT(singleton) DO UPDATE
             SET unknown_through_ms = max(unknown_through_ms, excluded.unknown_through_ms)",
            [at],
        )?;
        tx.commit()?;
        Ok(Self(Mutex::new(db)))
    }

    /// Persist an unresolved scope before an operation may consume an image. A refusal is not
    /// coverage; callers must not proceed on the assumption that the operation was recorded.
    pub fn begin_unknown(&self) -> Result<ImageUseScope> {
        self.begin_at(clock_ms())
    }

    fn begin_at(&self, at: i64) -> Result<ImageUseScope> {
        Self::reserve(&self.lock(), at)?
            .ok_or_else(|| Error::Invalid("image-use coverage journal is full".into()))
    }

    fn reserve(db: &Connection, at: i64) -> Result<Option<ImageUseScope>> {
        let inserted = db.execute(
            "INSERT INTO pending(started_ms) SELECT ?1 WHERE (SELECT count(*) FROM pending) < ?2",
            (at, MAX_PENDING),
        )?;
        Ok((inserted == 1).then(|| ImageUseScope(db.last_insert_rowid())))
    }

    pub(crate) fn begin_operation(&self) -> Result<ImageUseScope> {
        let db = self.lock();
        let at = clock_ms();
        if let Some(scope) = Self::reserve(&db, at)? {
            return Ok(scope);
        }
        // Keep a permanent unresolved marker rather than imposing a job admission limit.
        db.execute("INSERT OR IGNORE INTO pending VALUES (-1, ?1)", [at])?;
        Ok(ImageUseScope(-1))
    }

    pub(crate) fn record_compose<'a>(
        &self,
        scope: ImageUseScope,
        images: impl Iterator<Item = &'a str>,
        used_ms: u64,
    ) -> Result<()> {
        self.record_compose_times(scope, images.map(|image| (image, used_ms)))
    }

    pub(crate) fn record_compose_times<'a>(
        &self,
        scope: ImageUseScope,
        images: impl Iterator<Item = (&'a str, u64)>,
    ) -> Result<()> {
        let mut images = images.peekable();
        if images.peek().is_none() {
            return Err(Error::Invalid("empty Compose image receipt".into()));
        }
        let mut db = self.lock();
        let tx = db.transaction()?;
        for (image, used_ms) in images {
            let at = i64::try_from(used_ms).unwrap_or(i64::MAX);
            tx.execute(
                "INSERT INTO exact_image_uses VALUES (?1, ?2) ON CONFLICT(image_id) DO UPDATE
                 SET last_ms=max(last_ms, excluded.last_ms)",
                (image, at),
            )?;
        }
        // If the exact table fills, discard oldest rows only by making their times unknown.
        let discard_through = tx
            .query_row(
                "SELECT last_ms FROM exact_image_uses ORDER BY last_ms DESC, image_id DESC
             LIMIT 1 OFFSET ?1",
                [MAX_EXACT_IMAGES],
                |row| row.get::<_, i64>(0),
            )
            .optional()?;
        if let Some(discard_through) = discard_through {
            advance_cutoff(&tx, discard_through)?;
            tx.execute(
                "DELETE FROM exact_image_uses WHERE last_ms<=?1",
                [discard_through],
            )?;
        }
        if scope.is_individual()
            && tx.execute("DELETE FROM pending WHERE scope=?1", [scope.0])? != 1
        {
            return Err(Error::Invalid("unknown image-use scope".into()));
        }
        tx.commit()?;
        Ok(())
    }

    /// Settle a scope that can no longer consume images but has no exact receipt. A lost or
    /// failed client reply alone does not establish settlement. Use only with the issuing journal.
    pub fn settle_unknown(&self, scope: ImageUseScope) -> Result<()> {
        self.settle_at(scope, clock_ms())
    }

    fn settle_at(&self, scope: ImageUseScope, at: i64) -> Result<()> {
        let mut db = self.lock();
        let tx = db.transaction()?;
        let started: Option<i64> = tx
            .query_row(
                "DELETE FROM pending WHERE scope=?1 AND scope>0 RETURNING started_ms",
                [scope.0],
                |row| row.get(0),
            )
            .optional()?;
        let started = started.ok_or_else(|| Error::Invalid("unknown image-use scope".into()))?;
        // A future trailing-window proof must begin strictly after the last unknown use. Older
        // settled gaps are redundant; folding them into this cutoff uses constant space.
        advance_cutoff(&tx, started.max(at))?;
        tx.commit()?;
        Ok(())
    }

    /// The inclusive cutoff for settled unknown use, or `None` while any scope is unresolved.
    /// This only describes recorded gaps. It does not establish that all consumers were tracked.
    pub fn unknown_through_ms(&self) -> Result<Option<i64>> {
        let db = self.lock();
        Ok(db.query_row(
            "SELECT CASE WHEN NOT EXISTS(SELECT 1 FROM pending) THEN unknown_through_ms END
             FROM coverage WHERE singleton=1",
            [],
            |row| row.get(0),
        )?)
    }
}

fn advance_cutoff(db: &Connection, at: i64) -> Result<()> {
    if db.execute(
        "UPDATE coverage SET unknown_through_ms=max(unknown_through_ms, ?1) WHERE singleton=1",
        [at],
    )? != 1
    {
        return Err(Error::Invalid("missing image-use coverage cutoff".into()));
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/image_use_coverage_tests.rs"]
mod tests;

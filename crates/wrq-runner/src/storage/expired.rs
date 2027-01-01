//! Expired attempts retain their final facts but no output or replay cursors.
//! Publish before deleting live state so a crash cannot turn an eviction into a missing job.

use super::{rows, Attempt, Connection, OpenFlags, Result};
use rusqlite::params;
use std::{fs, io, path::Path};

const FILE: &str = "expired.sqlite";

pub(super) fn reader(root: &Path) -> Result<Option<Connection>> {
    match crate::snapshot_db::open(&root.join(FILE)) {
        Ok(db) => Ok(Some(db)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Record the final facts even if there is no local copy of the live attempt.
pub fn save(root: &Path, attempt: &Attempt) -> Result<()> {
    crate::runner::valid_id(&attempt.id)?;
    fs::create_dir_all(root)?;
    let path = root.join(FILE);
    if !path.try_exists()? {
        let result = crate::snapshot_db::publish_noclobber(&path, |db| {
            db.execute_batch("CREATE TABLE attempts (id TEXT PRIMARY KEY, phase TEXT NOT NULL, cleaned INTEGER NOT NULL) STRICT;")?;
            rows::create(db)?;
            write(db, attempt)
        });
        match result {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            other => return Ok(other?),
        }
    }
    let mut db = writer(root)?;
    let tx = db.transaction()?;
    write(&tx, attempt)?;
    tx.commit()?;
    Ok(())
}

fn writer(root: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        root.canonicalize()?.join(FILE),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;",
    )?;
    Ok(db)
}

fn write(db: &Connection, attempt: &Attempt) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO attempts (id, phase, cleaned) VALUES (?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET phase=excluded.phase, cleaned=excluded.cleaned",
        params![attempt.id, rows::phase_name(attempt.phase), attempt.cleaned],
    )?;
    rows::write(db, attempt, false)
}

pub(crate) fn withdraw(root: &Path, id: &str) -> Result<()> {
    writer(root)?.execute("DELETE FROM attempts WHERE id=?1", [id])?;
    Ok(())
}

pub(super) fn recorded(db: &Connection, id: &str) -> rusqlite::Result<bool> {
    db.prepare_cached("SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1)")?
        .query_row([id], |row| row.get(0))
}

/// Check for explicit expiry independently of the live attempt and its logs.
pub fn contains(root: &Path, id: &str) -> Result<bool> {
    reader(root)?.map_or(Ok(false), |db| Ok(recorded(&db, id)?))
}

pub(crate) fn load(root: &Path, id: &str) -> Result<Option<Attempt>> {
    let Some(db) = reader(root)? else {
        return Ok(None);
    };
    let tx = db.unchecked_transaction()?;
    Ok(rows::read(&tx, id, false)?)
}

/// Visit selected expired attempts under one read transaction, without decoding unrelated facts.
/// The predicate receives the attempt ID and whether it has a checkpoint.
pub fn visit(
    root: &Path,
    keep: impl Fn(&str, bool) -> bool,
    mut visit: impl FnMut(Attempt),
) -> Result<()> {
    let Some(db) = reader(root)? else {
        return Ok(());
    };
    let tx = db.unchecked_transaction()?;
    let mut query = tx.prepare(
        "SELECT id, checkpoint_attempt IS NOT NULL, attempt_id IS NULL
        FROM attempts LEFT JOIN attempt_facts ON attempt_id=id",
    )?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let id = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        if !row.get::<_, bool>(2)? && !keep(id, row.get(1)?) {
            continue;
        }
        let attempt = rows::read(&tx, id, false)?
            .ok_or_else(|| crate::Error::Invalid(format!("missing expired facts for {id}")))?;
        visit(attempt);
    }
    Ok(())
}

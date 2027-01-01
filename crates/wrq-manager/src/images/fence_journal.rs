//! Mutable fence databases. Never initialize an existing file: an empty, unreadable or
//! incompatible database is not proof that a reservation or dispatch is absent.
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::{fs, io, path::Path};

fn connect(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA synchronous=EXTRA;",
    )?;
    Ok(db)
}

pub(crate) fn existing(path: &Path) -> Result<Option<Connection>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            metadata.is_file() && metadata.len() > 0,
            "invalid fence database: {}",
            path.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    Ok(Some(connect(path)?))
}

pub(crate) fn open(path: &Path, schema: &str) -> Result<Connection> {
    if let Some(db) = existing(path)? {
        return Ok(db);
    }
    // Several attempts may be the first to write. Publish a private, initialized database
    // without replacing another writer's inode or leaving a partially initialized schema.
    let dir = path.parent().context("missing fence database parent")?;
    if let Err(error) =
        wrq_runner::snapshot_db::publish_noclobber(path, |db| db.execute_batch(schema))
    {
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error.into());
        }
        fs::File::open(dir)?.sync_all()?;
    }
    connect(path)
}

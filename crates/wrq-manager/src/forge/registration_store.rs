//! Private runner registries. A per-key lock spans remote requests; SQLite transactions
//! serialize only the local changes, so unrelated registrations can proceed in parallel.

use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags};
use std::{
    fs::{self, File},
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub(super) fn lock(dir: &Path, key: &str) -> Result<File> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = dir.symlink_metadata()?;
    ensure!(
        metadata.is_dir() && metadata.permissions().mode() & 0o7777 == 0o700,
        "runner registration directory must be private"
    );
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(format!("{key}.lock")))?;
    file.lock()?;
    Ok(file)
}

/// Publish the initial schema privately, without replacing an existing registry. Never
/// initialize a truncated, malformed or wrong-schema database as an empty pool.
pub(super) fn open(dir: &Path, schema: &str) -> Result<Connection> {
    let path = dir.canonicalize()?.join("registrations.sqlite");
    if !path.try_exists()? {
        match wrq_runner::snapshot_db::publish_noclobber(&path, |db| db.execute_batch(schema)) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("initialize runner registration store"),
        }
    }
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o7777 == 0o600,
        "runner registration must be a regular file with mode 600"
    );
    ensure!(metadata.len() != 0, "empty runner registration store");
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;
                      PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;",
    )?;
    // Check table constraints too: a malformed ownership marker must never be treated
    // as a free runner or an absent registration. Do not include stored data in errors.
    ensure!(
        db.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0))
            .is_ok_and(|status| status == "ok"),
        "invalid runner registration store"
    );
    Ok(db)
}

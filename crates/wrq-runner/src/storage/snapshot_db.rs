//! Small, self-contained SQLite snapshots shared across processes or copied out of a job.
//! Publish a closed database in one rename so readers see one generation, never a partial file.

use rusqlite::{Connection, OpenFlags};
use std::{fs, io, path::Path};

/// Open an existing snapshot without creating it or following a symlink.
/// Missing snapshots remain distinguishable from invalid or inaccessible ones.
pub fn open(path: &Path) -> io::Result<Connection> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid SQLite snapshot",
        ));
    }
    let path = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .zip(path.file_name())
        .map_or_else(
            || Ok(path.to_owned()),
            |(parent, name)| parent.canonicalize().map(|dir| dir.join(name)),
        )?;
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(io::Error::other)?;
    db.pragma_update(None, "trusted_schema", false)
        .map_err(io::Error::other)?;
    Ok(db)
}

/// Read one published generation, mapping SQL failures to I/O errors at the file boundary.
pub fn load<T>(
    path: &Path,
    read: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> io::Result<T> {
    read(&open(path)?).map_err(io::Error::other)
}

/// Build a private database alongside its destination and durably publish it on success.
/// The caller supplies the schema and data; all inserts share one transaction.
pub fn publish(
    path: &Path,
    write: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) -> io::Result<()> {
    build(path, Publication::Replace, write)
}

/// Claim a previously absent name. A concurrent winner leaves its database intact and
/// the loser receives `AlreadyExists`.
pub fn publish_noclobber(
    path: &Path,
    write: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) -> io::Result<()> {
    build(path, Publication::Create, write)
}

/// Update an immutable snapshot for a single writer. Readers can copy either whole generation.
/// A missing destination starts from an empty database. Callers must serialize writers.
pub fn update(
    path: &Path,
    write: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) -> io::Result<()> {
    build(path, Publication::Update, write)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Publication {
    Replace,
    Create,
    Update,
}

fn build(
    path: &Path,
    mode: Publication,
    write: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file = tempfile::NamedTempFile::new_in(parent)?;
    if mode == Publication::Update {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {
                fs::copy(path, file.path())?;
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid SQLite snapshot",
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    {
        let mut db = Connection::open_with_flags(file.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)
            .map_err(io::Error::other)?;
        // This inode is disposable until the rename. Never publish a database with sidecars.
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA journal_mode=MEMORY; PRAGMA synchronous=OFF; PRAGMA foreign_keys=ON;")
            .map_err(io::Error::other)?;
        let tx = db.transaction().map_err(io::Error::other)?;
        write(&tx).map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)?;
    }
    file.as_file().sync_all()?;
    match mode {
        Publication::Create => file.persist_noclobber(path),
        Publication::Replace | Publication::Update => file.persist(path),
    }
    .map_err(|error| error.error)?;
    fs::File::open(parent)?.sync_all()
}

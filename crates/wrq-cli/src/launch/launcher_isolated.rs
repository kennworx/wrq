//! SQLite working ledger. The launcher will supply the startup authorization and deadline.
#[cfg(test)]
#[path = "tests/launcher_isolated_tests.rs"]
mod tests;

use super::{super::diagnostic, save};
use anyhow::{ensure, Context, Result};
use rusqlite::{
    backup::{Backup, StepResult},
    Connection, OpenFlags,
};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

const PREFIX: &str = ".schema-work-";
const OWNER: &str = ".wrq-schema-work-v1";

/// All cooperating replacements of `state.sqlite` must hold this lock through the rename.
pub(super) fn lock_path(root: &Path) -> Result<fs::File> {
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".schema-work.lock"))?;
    lock.try_lock()
        .context("another launcher owns schema publication")?;
    Ok(lock)
}

pub(super) fn reclaim(root: &Path) -> Result<fs::File> {
    let lock = lock_path(root)?;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with(PREFIX) || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let dir = entry.path();
        let Ok(version) = fs::read_to_string(dir.join(OWNER)) else {
            continue;
        };
        fs::remove_dir_all(&dir)?;
        diagnostic(format!(
            "wrq: version {version}: discarded abandoned staging {}",
            dir.display()
        ));
    }
    Ok(lock)
}

pub(in crate::launch::launcher) struct Working {
    original: PathBuf,
    observer: Option<Connection>,
    identity: (u64, u64),
    baseline: i64,
    dir: tempfile::TempDir,
    // Drop staging before releasing the lock so reclaim cannot race disposal.
    _lock: fs::File,
    version: String,
    schema: u32,
    published: bool,
    snapshot: Option<PathBuf>,
}

pub(in crate::launch::launcher) fn prepare(
    root: &Path,
    version: &str,
    schemas: (u32, u32),
    stop: &AtomicBool,
    free_bytes: impl FnOnce(&Path) -> Result<u64>,
    progress: impl FnMut(&'static str, usize) -> Result<()>,
) -> Result<Working> {
    let original = root.join("state.sqlite");
    with_refusal(version, &original, || {
        prepare_inner(root, version, schemas, stop, free_bytes, progress)
    })
}

fn prepare_inner(
    root: &Path,
    version: &str,
    (schema, target): (u32, u32),
    stop: &AtomicBool,
    free_bytes: impl FnOnce(&Path) -> Result<u64>,
    mut progress: impl FnMut(&'static str, usize) -> Result<()>,
) -> Result<Working> {
    let lock = reclaim(root)?;
    let original = root.join("state.sqlite");
    let identity = identity_of(&original)?;
    let observer = open(&original)?;
    let baseline = pragma(&observer, "data_version")?;
    let pages = u64::from(pragma::<u32>(&observer, "page_count")?);
    let size = u64::from(pragma::<u32>(&observer, "page_size")?);
    let required = pages.saturating_mul(size).saturating_mul(2);
    let available = free_bytes(root)?;
    ensure!(available >= required, "insufficient free space for two ledger copies: required {required} bytes, available {available} bytes");
    let dir = tempfile::Builder::new().prefix(PREFIX).tempdir_in(root)?;
    let marker = dir.path().join(OWNER);
    fs::write(&marker, version)?;
    fs::File::open(marker)?.sync_all()?;
    sync_dir(dir.path())?;
    sync_dir(root)?;
    let mut work = Working {
        original,
        observer: Some(observer),
        identity,
        baseline,
        dir,
        _lock: lock,
        version: version.into(),
        schema: target,
        published: false,
        snapshot: None,
    };
    let observer = work.observer.as_ref().context("missing ledger observer")?;
    let snapshot = save(root, stop, |path| {
        ensure!(
            pragma::<u32>(observer, "user_version")? == schema,
            "original schema changed"
        );
        copy(observer, path, stop, |count| {
            progress("pre-schema backup", count)
        })
    })?;
    diagnostic(format!(
        "wrq: version {version}: backed up {} to {}",
        work.original.display(),
        snapshot.display()
    ));
    let source = open(&snapshot.join("state.sqlite"))?;
    copy(&source, &work.path(), stop, |count| {
        progress("working ledger copy", count)
    })?;
    work.check_original(observer)?;
    check_stop(stop)?;
    work.snapshot = Some(snapshot);
    Ok(work)
}

fn with_refusal<T>(version: &str, path: &Path, action: impl FnOnce() -> Result<T>) -> Result<T> {
    action().map_err(|error| {
        let reason = format!(
            "version {version}: schema raise refused at {}",
            path.display()
        );
        diagnostic(format!("wrq: {reason}: {error:#}"));
        error.context(reason)
    })
}

impl Working {
    #[cfg(test)]
    pub(in crate::launch::launcher) fn observer(&self) -> &Connection {
        self.observer.as_ref().unwrap()
    }

    pub(in crate::launch::launcher) fn path(&self) -> PathBuf {
        self.dir.path().join("state.sqlite")
    }

    pub(in crate::launch::launcher) fn snapshot(&self) -> Option<&Path> {
        self.snapshot.as_deref()
    }

    pub(in crate::launch::launcher) fn published(&self) -> bool {
        self.published
    }

    /// The caller has closed the candidate's handles. `authorize` checks that startup can still
    /// commit after sealing the candidate and taking the original's exclusive lock.
    pub(in crate::launch::launcher) fn publish(
        &mut self,
        authorize: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        ensure!(!self.published, "working ledger is already published");
        self.rename(authorize).map_err(|error| {
            let verb = if self.published {
                "published ledger sync failed"
            } else {
                "schema publication refused"
            };
            let reason = format!(
                "version {}: {verb}: {} -> {}",
                self.version,
                self.path().display(),
                self.original.display()
            );
            diagnostic(format!("wrq: {reason}: {error:#}"));
            error.context(reason)
        })
    }

    fn rename(&mut self, authorize: impl FnOnce() -> Result<()>) -> Result<()> {
        let observer = self
            .observer
            .take()
            .context("publication already attempted")?;
        let path = self.path();
        seal(&path, self.schema)?;
        self.check_original(&observer)?;
        // In WAL mode BEGIN EXCLUSIVE alone is only a WAL writer lock. Exclusive locking
        // mode also takes the database file lock and retains it across ROLLBACK, so we can
        // validate the WAL snapshot before changing journal mode without opening a writer gap.
        observer
            .execute_batch("PRAGMA locking_mode=EXCLUSIVE; BEGIN EXCLUSIVE")
            .context("cannot lock original ledger")?;
        self.check_original(&observer)?;
        observer.execute_batch("ROLLBACK")?;
        // Keep durable rollback for the mode change. TRUNCATE leaves an empty journal;
        // detach that inode under lock so closing the old pager cannot touch a new journal.
        journal_mode(&observer, "TRUNCATE", "truncate")?;
        authorize()?;
        self.check_original(&observer)?;
        remove_empty_journal(&self.original)?;
        standalone(&self.original)?;
        fs::rename(&path, &self.original)?;
        self.published = true;
        diagnostic(format!(
            "wrq: version {}: published {} at {}",
            self.version,
            path.display(),
            self.original.display()
        ));
        sync_dir(self.dir.path())?;
        sync_dir(self.original.parent().context("ledger has no parent")?)?;
        drop(observer);
        Ok(())
    }

    fn check_original(&self, observer: &Connection) -> Result<()> {
        ensure!(
            identity_of(&self.original)? == self.identity,
            "original ledger identity changed"
        );
        ensure!(
            pragma::<i64>(observer, "data_version")? == self.baseline,
            "outside commit changed the original ledger"
        );
        Ok(())
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        if !self.published() {
            diagnostic(format!(
                "wrq: version {}: discarding {} (original {})",
                self.version,
                self.path().display(),
                self.original.display()
            ));
        }
    }
}

fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    Ok(db)
}

fn identity_of(path: &Path) -> Result<(u64, u64)> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file(),
        "{} is not a regular file",
        path.display()
    );
    Ok((metadata.dev(), metadata.ino()))
}

fn pragma<T: rusqlite::types::FromSql>(db: &Connection, key: &str) -> Result<T> {
    Ok(db.pragma_query_value(None, key, |row| row.get(0))?)
}

fn delete_journal(db: &Connection) -> Result<()> {
    journal_mode(db, "DELETE", "delete")
}

fn journal_mode(db: &Connection, mode: &str, expected: &str) -> Result<()> {
    let mode: String =
        db.query_row(&format!("PRAGMA journal_mode={mode}"), [], |row| row.get(0))?;
    ensure!(
        mode == expected,
        "cannot switch ledger to standalone journal mode: {mode}"
    );
    Ok(())
}

fn seal(path: &Path, schema: u32) -> Result<()> {
    let db = open(path)?;
    ensure!(
        pragma::<u32>(&db, "user_version")? == schema,
        "working ledger did not reach schema {schema}"
    );
    delete_journal(&db)?;
    db.execute_batch("BEGIN EXCLUSIVE; ROLLBACK")?;
    db.close().map_err(|(_, error)| error)?;
    standalone(path)?;
    fs::File::open(path)?.sync_all()?;
    Ok(())
}

fn remove_empty_journal(path: &Path) -> Result<()> {
    let journal = path.with_extension("sqlite-journal");
    match fs::symlink_metadata(&journal) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(metadata) => {
            ensure!(
                metadata.is_file() && metadata.len() == 0,
                "original rollback journal is not empty"
            );
            Ok(fs::remove_file(journal)?)
        }
    }
}

fn standalone(path: &Path) -> Result<()> {
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        match fs::symlink_metadata(&sidecar) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Ok(_) => anyhow::bail!(
                "ledger sidecar still present: {}",
                Path::new(&sidecar).display()
            ),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn check_stop(stop: &AtomicBool) -> Result<()> {
    ensure!(!stop.load(Ordering::Relaxed), "ledger copy stopped");
    Ok(())
}

fn copy(
    source: &Connection,
    path: &Path,
    stop: &AtomicBool,
    mut progress: impl FnMut(usize) -> Result<()>,
) -> Result<()> {
    check_stop(stop)?;
    let mut destination = Connection::open(path)?;
    let backup = Backup::new(source, &mut destination)?;
    progress(0)?;
    loop {
        check_stop(stop)?;
        let state = backup.step(64)?;
        let pages = backup.progress();
        progress(usize::try_from(pages.pagecount - pages.remaining)?)?;
        match state {
            StepResult::Done => break,
            StepResult::More => (),
            _ => anyhow::bail!("ledger is busy during copy"),
        }
    }
    check_stop(stop)?;
    drop(backup);
    delete_journal(&destination)
}

fn sync_dir(dir: &Path) -> Result<()> {
    Ok(fs::File::open(dir)?.sync_all()?)
}

#[expect(
    unsafe_code,
    reason = "statvfs reports unprivileged free blocks on the state filesystem"
)]
pub(in crate::launch::launcher) fn available(path: &Path) -> Result<u64> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut stats = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: a NUL-terminated path and writable statvfs storage live across the call.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: a successful statvfs initialized the output.
    let stats = unsafe { stats.assume_init() };
    Ok(free_bytes(stats.f_bavail, stats.f_frsize))
}

/// The block count and fragment size need not have the same width on every target.
fn free_bytes(blocks: impl Into<u64>, fragment_size: impl Into<u64>) -> u64 {
    blocks.into().saturating_mul(fragment_size.into())
}

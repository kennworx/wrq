//! Pre-migration SQLite snapshots for launcher starts.
#[path = "launcher_isolated.rs"]
pub(super) mod isolated;
#[cfg(test)]
#[path = "tests/launcher_schema_tests.rs"]
mod tests;
use anyhow::{Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use super::{SIGINT, SIGQUIT, SIGTERM};

const PREFIX: &str = "backup-pre-schema-";
const STAGING: &str = ".pre-schema-";
const OWNER: &str = ".wrq-backup";
const STAMP: &[u8] = b"wrq pre-schema backup v1\n";

// The launcher lives for one invocation; stop signals also reach its normal child supervisor.
pub(super) fn stop_flag() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [SIGTERM, SIGINT, SIGQUIT] {
        signal_hook::flag::register(signal, Arc::clone(&stop))?;
    }
    Ok(stop)
}

pub(super) fn save(
    root: &Path,
    stop: &AtomicBool,
    copy: impl FnOnce(&Path) -> Result<()>,
) -> Result<PathBuf> {
    // Serialize cleanup and publication without taking the service's process lock.
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".pre-schema.lock"))?;
    lock.try_lock()
        .context("another launcher is preparing a pre-schema backup")?;
    let (latest, snapshots) = scan(root)?;
    let sequence = latest
        .checked_add(1)
        .context("pre-schema backup sequence exhausted")?;
    let path = root.join(format!("{PREFIX}{sequence}"));
    anyhow::ensure!(
        !path.try_exists()?,
        "backup path already exists: {}",
        path.display()
    );
    let temporary = tempfile::Builder::new().prefix(STAGING).tempdir_in(root)?;
    // Mark and sync before SQLite can create a large staging file; an interrupted copy is
    // recognizable at the next attempt. Unmarked directories are never reclaimed.
    let marker = temporary.path().join(OWNER);
    fs::write(&marker, STAMP)?;
    fs::File::open(marker)?.sync_all()?;
    fs::File::open(temporary.path())?.sync_all()?;
    fs::File::open(root)?.sync_all()?;
    let destination = temporary.path().join("state.sqlite");
    copy(&destination)?;
    fs::File::open(destination)?.sync_all()?;
    fs::File::open(temporary.path())?.sync_all()?;
    anyhow::ensure!(!stop.load(Ordering::Relaxed), "pre-schema backup stopped");
    fs::rename(temporary.path(), &path)?;
    fs::File::open(root)?.sync_all()?;
    for (_, old) in snapshots.into_iter().rev().skip(2) {
        remove_owned(&old)?;
    }
    Ok(path)
}

fn scan(root: &Path) -> Result<(u64, Vec<(u64, PathBuf)>)> {
    let mut latest = 0;
    let mut snapshots = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let path = entry.path();
        if name.to_string_lossy().starts_with(STAGING) && owned(&path)? {
            remove_owned(&path)?;
        }
        if let Some(sequence) = sequence(&name.to_string_lossy()) {
            latest = latest.max(sequence);
            if owned(&path)? {
                snapshots.push((sequence, path));
            }
        }
    }
    snapshots.sort_unstable();
    Ok((latest, snapshots))
}

fn sequence(name: &str) -> Option<u64> {
    let sequence = name.strip_prefix(PREFIX)?.parse().ok()?;
    (name == format!("{PREFIX}{sequence}")).then_some(sequence)
}

fn owned(path: &Path) -> Result<bool> {
    Ok(fs::read(path.join(OWNER)).is_ok_and(|stamp| stamp == STAMP)
        && fs::read_dir(path)?.all(|entry| {
            entry.is_ok_and(|entry| {
                matches!(
                    entry.file_name().to_str(),
                    Some(OWNER | "state.sqlite" | "state.sqlite-journal")
                )
            })
        }))
}

fn remove_owned(path: &Path) -> Result<()> {
    // Only these files are ours, even if another file appeared after the ownership check.
    for name in ["state.sqlite", "state.sqlite-journal", OWNER] {
        match fs::remove_file(path.join(name)) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    fs::remove_dir(path)?;
    Ok(())
}

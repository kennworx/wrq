//! Versions in the runner's state volume.
#[cfg(test)]
#[path = "tests/version_inventory_tests.rs"]
mod tests;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

/// Environment variable carrying the image launcher's protocol to its child.
pub const LAUNCHER_PROTOCOL: &str = "WRQ_LAUNCHER_PROTOCOL";
/// Environment variable carrying the version initially selected by the image launcher.
pub const LAUNCHER_VERSION: &str = "WRQ_LAUNCHER_VERSION";

pub(crate) fn launcher_protocol() -> Option<u32> {
    std::env::var(LAUNCHER_PROTOCOL).ok()?.parse().ok()
}

/// A version directory and the facts its manifest and markers expose.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnerVersion {
    /// Directory name.
    pub version: String,
    /// Protocol in its readable manifest.
    pub protocol: Option<u32>,
    /// Ledger schema in its readable manifest.
    pub ledger_schema: Option<u32>,
    /// Reason the version was given up, if any.
    pub bad: Option<String>,
    /// Why the ledger prevents starting it.
    pub skipped: Option<String>,
}

/// Versions eligible for removal, preserving the newest three, the running version, and the
/// newest launcher-compatible version without a bad marker or ledger schema skip.
/// An unknown launcher protocol disables pruning entirely.
#[must_use]
pub fn prune_candidates(
    versions: &[RunnerVersion],
    running: &str,
    launcher_protocol: Option<u32>,
) -> Vec<String> {
    let Some(protocol) = launcher_protocol else {
        return Vec::new();
    };
    let mut ordered: Vec<_> = versions.iter().collect();
    ordered.sort_by_key(|entry| std::cmp::Reverse(crate::switch::order(&entry.version)));
    let compatible = ordered.iter().find(|entry| {
        entry.bad.is_none()
            && entry.skipped.is_none()
            && entry
                .protocol
                .is_some_and(|candidate| wrq_core::accepts_from(candidate, protocol))
    });
    ordered
        .iter()
        .skip(crate::switch_guard::KEPT)
        .filter(|entry| {
            entry.version != running && compatible.is_none_or(|keep| keep.version != entry.version)
        })
        .map(|entry| entry.version.clone())
        .collect()
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    protocol: u32,
    ledger_schema: u32,
}

/// The ledger's current schema, including committed WAL, read without the coordinator process lock.
fn ledger_schema(root: &Path) -> Result<Option<u32>> {
    let path = root.join("state.sqlite");
    match fs::metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let db =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("cannot read ledger {}", path.display()))?;
    Ok(Some(
        db.query_row("PRAGMA user_version", [], |row| row.get(0))
            .with_context(|| format!("cannot read ledger schema {}", path.display()))?,
    ))
}

/// Explain a marker without assuming the running binary knows the image launcher's protocol.
fn bad_marker(path: &Path) -> Option<String> {
    match fs::read_to_string(path) {
        Ok(text) if text.is_empty() => Some("bad marker is empty".to_owned()),
        Ok(text) => match text.split_once('\n') {
            Some((newest, reason)) => Some(format!(
                "{} (recorded when newest {newest}; a newer candidate permits retry)",
                reason.trim()
            )),
            None => Some(format!(
                "bad marker has no reason (recorded when newest {})",
                text.trim()
            )),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => Some(format!("cannot read bad marker: {error}")),
    }
}

/// List the version directories, newest first.
pub(crate) fn list(root: &Path) -> Result<Vec<RunnerVersion>> {
    let entries = match fs::read_dir(root.join("versions")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let schema = ledger_schema(root)?;
    let mut versions = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Ok(version) = entry.file_name().into_string() else {
            continue;
        };
        let manifest = fs::read_to_string(entry.path().join("manifest.toml"))
            .ok()
            .and_then(|text| toml::from_str::<Manifest>(&text).ok())
            .filter(|manifest| manifest.version == version);
        let protocol = manifest.as_ref().map(|value| value.protocol);
        let ledger_schema = manifest.as_ref().map(|value| value.ledger_schema);
        let bad = bad_marker(&entry.path().join("bad")).or_else(|| {
            fs::read_to_string(entry.path().join("failed"))
                .ok()
                .map(|text| text.trim().to_owned())
        });
        let skipped = ledger_schema
            .zip(schema)
            .filter(|(version, ledger)| version < ledger)
            .map(|_| "ledger_schema older".to_owned());
        versions.push(RunnerVersion {
            version,
            protocol,
            ledger_schema,
            bad,
            skipped,
        });
    }
    versions.sort_by_key(|entry| std::cmp::Reverse(crate::switch::order(&entry.version)));
    Ok(versions)
}

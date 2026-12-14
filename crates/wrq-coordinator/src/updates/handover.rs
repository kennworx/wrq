//! The attribution record for an in-place exec under the runner launcher.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::Path};
use uuid::Uuid;

#[cfg(test)]
#[path = "tests/handover_tests.rs"]
mod tests;

pub(crate) const TOKEN_ENV: &str = "WRQ_STARTUP_TOKEN";
pub(crate) const ID_ENV: &str = "WRQ_HANDOVER_ID";
/// A launcher that understands the cooperative handover record sets this for its child.
pub const HANDOVER_SUPPORTED: &str = "WRQ_HANDOVER_SUPPORTED";
/// The cooperative launcher also settles operator rollback intents at readiness.
pub const HANDOVER_ROLLBACK: &str = "WRQ_HANDOVER_ROLLBACK";
/// Boot exclusion installed before a supervised reload drains and released after publication.
pub const HANDOVER_PENDING: &str = "handover-pending";

pub(crate) fn supervised() -> bool {
    std::env::var(HANDOVER_SUPPORTED).as_deref() == Ok("1") && std::env::var_os(TOKEN_ENV).is_some()
}

pub(crate) fn pending(root: &Path, version: &str) -> std::path::PathBuf {
    crate::binary_of(root, version).with_file_name(HANDOVER_PENDING)
}

pub(crate) fn reserve(root: &Path, version: &str) -> Result<()> {
    let path = pending(root, version);
    fs::File::create_new(&path)
        .with_context(|| format!("cannot reserve {version} for handover: {}", path.display()))?;
    Ok(())
}

pub(crate) fn release(root: &Path, version: &str) -> Result<()> {
    match fs::remove_file(pending(root, version)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("cannot release handover reservation"),
    }
}

/// One attempted exec by the supervised child, in the atomic `handover.json` journal.
#[derive(Deserialize, Serialize)]
pub struct Handover {
    /// Record format, independent of the client protocol.
    pub format: u32,
    /// The launcher's identity for this child lifetime.
    pub token: String,
    /// Child PID (unchanged by exec).
    pub pid: u32,
    /// Unique identity of this attempted exec.
    pub id: String,
    /// Version making the attempt.
    pub source: String,
    /// Selected volume version.
    pub target: String,
    /// Terminal reason if exec returned without starting the target.
    pub exec_failed: Option<String>,
}

impl Handover {
    /// Read handovers in publication order. A new child starts a fresh journal on its first exec.
    /// # Errors
    /// Returns an error if the journal cannot be read or decoded.
    pub fn read(root: &Path) -> Result<Vec<Self>> {
        Ok(serde_json::from_slice(&fs::read(
            root.join("handover.json"),
        )?)?)
    }

    pub(crate) fn begin(root: &Path, source: &str, target: &str) -> Result<Option<Self>> {
        let Ok(token) = std::env::var(TOKEN_ENV) else {
            return Ok(None);
        };
        let record = Self {
            format: 1,
            token,
            pid: std::process::id(),
            id: Uuid::new_v4().to_string(),
            source: source.to_owned(),
            target: target.to_owned(),
            exec_failed: None,
        };
        record
            .publish(root, std::env::var(ID_ENV).ok().as_deref())
            .context("cannot publish handover.json; switch refused")?;
        Ok(Some(record))
    }

    pub(crate) fn publish(&self, root: &Path, previous: Option<&str>) -> Result<()> {
        let records = if let Some(id) = previous {
            let mut records = Self::read(root)?;
            ensure!(
                records.last().is_some_and(|last| last.id == id
                    && last.pid == self.pid
                    && last.token == self.token),
                "handover journal does not end at {id}"
            );
            if id == self.id {
                records.pop(); // Supersede the failed exec without losing its place in the log.
            }
            records
        } else {
            Vec::new()
        };
        let mut temp = tempfile::NamedTempFile::new_in(root)?;
        let entries: Vec<_> = records.iter().chain([self]).collect();
        temp.write_all(&serde_json::to_vec(&entries)?)?;
        temp.persist(root.join("handover.json"))?;
        Ok(())
    }
}

/// Whether a name is a single volume version path component.
#[must_use]
pub fn volume_version_name(version: &str) -> bool {
    let part = Path::new(version);
    part.file_name() == Some(part.as_os_str())
}

/// The canonical directory of an attributable volume version. The state root itself may be a
/// mount alias; neither `versions` nor an individual version may resolve somewhere else.
///
/// # Errors
/// Returns an error for an unavailable or escaping directory or an invalid version name.
pub fn version_directory(root: &Path, version: &str) -> Result<std::path::PathBuf> {
    let part = Path::new(version);
    ensure!(
        volume_version_name(version),
        "invalid version name {version:?}"
    );
    let directory = root.canonicalize()?.join("versions").join(part);
    ensure!(
        directory.canonicalize()? == directory,
        "version directory resolves outside its version directory: {}",
        directory.display()
    );
    Ok(directory)
}

/// Refuse a binary or manifest that resolves outside its own version directory.
///
/// # Errors
/// Returns an error for an unavailable or escaping version layout.
pub fn check_version_layout(root: &Path, version: &str) -> Result<()> {
    let directory = version_directory(root, version)?;
    for file in ["wrq", "manifest.toml"] {
        let path = directory.join(file);
        let resolved = path
            .canonicalize()
            .with_context(|| format!("cannot resolve {file} inside its version directory"))?;
        ensure!(
            resolved.starts_with(&directory),
            "{file} resolves outside its version directory: {}",
            resolved.display()
        );
        ensure!(
            fs::metadata(&resolved)?.is_file(),
            "{file} is not a regular file"
        );
    }
    Ok(())
}

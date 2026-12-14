//! The free space of the filesystems a runner writes to, reported to the coordinator so the ledger
//! can stop admitting jobs when one is short (`DESIGN.md`, section 4).

use crate::{
    docker,
    runner::{Error, Result, Runner},
};
use std::{
    path::{Path, PathBuf},
    process::Command,
};
use wrq_core::DiskSpace;

/// Allocated bytes of a file or subtree, without following symlinks.
pub fn storage_bytes(path: &Path) -> std::io::Result<u64> {
    use std::{fs, os::unix::fs::MetadataExt};
    let metadata = fs::symlink_metadata(path)?;
    let mut bytes = metadata.blocks().saturating_mul(512);
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            bytes = bytes.saturating_add(storage_bytes(&entry?.path())?);
        }
    }
    Ok(bytes)
}

/// Read Linux block-stat field 7 (sectors written), whose unit is always 512 bytes.
pub fn parse_block_stat(text: &str) -> Option<u64> {
    text.split_whitespace()
        .nth(6)?
        .parse::<u64>()
        .ok()?
        .checked_mul(512)
}

/// Read the last line of `df -Pk`: the device, its size and what is available, in bytes. POSIX df
/// gives 1024-byte blocks in columns two and four on Linux and macOS.
pub(crate) fn parse_df(text: &str, success: bool) -> Result<DiskSpace> {
    let bytes = |column: Option<&str>| {
        column
            .and_then(|blocks| blocks.parse::<u64>().ok())
            .and_then(|blocks| blocks.checked_mul(1024))
    };
    text.lines()
        .last()
        .filter(|_| success)
        .and_then(|line| {
            let mut columns = line.split_whitespace();
            let filesystem = columns.next()?.to_owned();
            let total_bytes = bytes(columns.next())?;
            let free_bytes = bytes(columns.nth(1))?;
            Some(DiskSpace {
                filesystem,
                free_bytes,
                total_bytes,
            })
        })
        .ok_or_else(|| Error::Invalid(format!("cannot read free disk space: {text}")))
}

/// The filesystem that holds `path`.
pub(crate) fn measure(path: &Path) -> Result<DiskSpace> {
    let output = Command::new("timeout")
        .args(["-k", "10", "600", "df", "-Pk"])
        .arg(path)
        .output()?;
    parse_df(
        &String::from_utf8_lossy(&output.stdout),
        output.status.success(),
    )
}

/// Each distinct filesystem under `paths`. A path that cannot be measured is reported on stderr
/// and left out: an unmeasured filesystem does not stop admission.
pub(crate) fn spaces(paths: &[PathBuf]) -> Vec<DiskSpace> {
    let mut found: Vec<DiskSpace> = Vec::new();
    for path in paths {
        match measure(path) {
            Ok(space) if found.iter().all(|seen| seen.filesystem != space.filesystem) => {
                found.push(space);
            }
            Ok(_) => {}
            Err(error) => eprintln!("wrq: disk space of {}: {error}", path.display()),
        }
    }
    found
}

/// `text` as a path, when it is an absolute directory this process can see.
pub(crate) fn visible_dir(text: &str) -> Option<PathBuf> {
    Some(PathBuf::from(text.trim())).filter(|path| path.is_absolute() && path.is_dir())
}

/// An observed filesystem mount and its index in the guarded filesystem list, if guarded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilesystemMount {
    /// Canonical path in the runner's mount namespace.
    pub path: PathBuf,
    /// Index in the guarded filesystem list, or none for an unguarded mount.
    pub guarded: Option<usize>,
}

/// The guarded filesystem holding Docker-managed storage, if known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attribution {
    /// No reliable attribution is available.
    Unknown,
    /// Index into the guarded filesystem list.
    Filesystem(usize),
}

/// A mapped storage path proven to exist without traversing symlinks.
#[derive(Debug, Clone)]
pub struct CanonicalStoragePath(PathBuf);

/// Resolve a host path through a configured mount, refusing symlinks or inaccessible paths.
/// Symlinks cannot safely be interpreted in the runner's different mount namespace.
#[must_use]
pub fn resolve_storage_path(
    mounts: &[wrq_core::StorageMount],
    path: &Path,
) -> Option<CanonicalStoragePath> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return None;
    }
    let (mount, suffix) = mounts
        .iter()
        .filter_map(|mount| {
            path.strip_prefix(&mount.host)
                .ok()
                .map(|suffix| (mount, suffix))
        })
        .max_by_key(|(mount, _)| mount.host.components().count())?;
    let path = mount.container.join(suffix);
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component.as_os_str());
        if std::fs::symlink_metadata(&prefix)
            .ok()?
            .file_type()
            .is_symlink()
        {
            return None;
        }
    }
    let canonical = std::fs::canonicalize(&path).ok()?;
    (canonical == path).then_some(CanonicalStoragePath(canonical))
}

/// Attribute Docker storage to guarded filesystem roots visible to the runner.
///
/// The caller supplies a complete set of canonical, observed filesystem mount paths; it must not
/// supply a partial mount table, since nested mounts can be on unguarded filesystems. With one
/// guarded filesystem, Docker-managed storage is attributed to it without resolving its host path
/// (pve's policy).
#[must_use]
pub fn attribute(
    filesystems: &[FilesystemMount],
    path: Option<&CanonicalStoragePath>,
) -> Attribution {
    let guarded: std::collections::BTreeSet<_> =
        filesystems.iter().filter_map(|fs| fs.guarded).collect();
    if guarded.len() == 1 && guarded.contains(&0) {
        return Attribution::Filesystem(0);
    }
    let Some(CanonicalStoragePath(resolved)) = path else {
        return Attribution::Unknown;
    };
    filesystems
        .iter()
        .filter(|fs| resolved.starts_with(&fs.path))
        .max_by_key(|fs| fs.path.components().count())
        .and_then(|fs| fs.guarded)
        .map_or(Attribution::Unknown, Attribution::Filesystem)
}

/// The Docker daemon's storage directory, when this process can see it as a path.
fn docker_root() -> Option<PathBuf> {
    let args = docker::words(&["info", "--format", "{{.DockerRootDir}}"]);
    docker::text(&args).ok().and_then(|text| visible_dir(&text))
}

impl Runner {
    /// The free space of the filesystem that holds the attempt directories and of the one that
    /// holds the Docker root, when this runner can see it: a runner in a container sees only the
    /// first, which on pve is the same device.
    #[must_use]
    pub fn disk_space(&self) -> Vec<DiskSpace> {
        let mut paths = vec![self.root.clone()];
        paths.extend(docker_root());
        spaces(&paths)
    }
}

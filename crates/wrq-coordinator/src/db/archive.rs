//! Content-addressed gzip archives, unpacked only within a fresh directory. Archive and tree
//! survive disconnects; a content hash is published only after complete successful extraction.
use anyhow::{bail, ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

fn at<T>(result: io::Result<T>, step: &str, path: &Path) -> io::Result<T> {
    result.map_err(|error| {
        io::Error::new(error.kind(), format!("{step} {}: {error}", path.display()))
    })
}

#[derive(Default)]
pub(crate) struct Removed {
    pub entries: u64,
    pub bytes: u64,
}

impl Removed {
    pub fn add(&mut self, bytes: u64) {
        self.entries += 1;
        self.bytes = self.bytes.saturating_add(bytes);
    }
}

pub(crate) fn report_sweep(attempts: Option<Removed>, archives: Removed) -> Option<String> {
    let summary = match attempts {
        Some(attempts) if attempts.entries + archives.entries == 0 => return None,
        None if archives.entries == 0 => return None,
        Some(attempts) => format!(
            "{} attempt directories, {} archive entries; estimated {} bytes freed",
            attempts.entries, archives.entries, attempts.bytes.saturating_add(archives.bytes)
        ),
        None => format!(
            "{} archive entries; estimated {} bytes freed; attempt directories skipped on split host",
            archives.entries, archives.bytes
        ),
    };
    Some(format!("wrq: state retention: {summary}"))
}

pub(crate) fn prune_archives(
    root: &Path,
    needed: &std::collections::BTreeSet<PathBuf>,
    now: std::time::SystemTime,
    age: std::time::Duration,
) -> Result<Removed> {
    let mut removed = Removed::default();
    let archives = root.join("archives");
    if at(archives.try_exists(), "check archives", &archives)? {
        for entry in at(fs::read_dir(&archives), "list archives", &archives)? {
            let path = at(entry, "read archive entry", &archives)?.path();
            if needed.contains(&path) {
                continue;
            }
            let metadata = fs::symlink_metadata(&path)?;
            if now
                .duration_since(metadata.modified()?)
                .is_ok_and(|elapsed| elapsed >= age)
            {
                let bytes = wrq_runner::storage_bytes(&path)?;
                if metadata.is_dir() {
                    at(fs::remove_dir_all(&path), "remove archive directory", &path)?;
                } else {
                    at(fs::remove_file(&path), "remove archive", &path)?;
                }
                removed.add(bytes);
            }
        }
    }
    Ok(removed)
}

/// Prune snapshots only after the caller identifies active attempts and checkpoint references.
pub(crate) fn prune_checkpoints(
    root: &Path,
    keep: impl Fn(&std::ffi::OsStr) -> bool,
) -> Result<()> {
    let checkpoints = root.join("attempts/checkpoints");
    if checkpoints.is_dir() {
        for entry in at(fs::read_dir(&checkpoints), "list checkpoints", &checkpoints)? {
            let entry = at(entry, "read checkpoint entry", &checkpoints)?;
            if !keep(&entry.file_name()) {
                let path = entry.path();
                at(fs::remove_dir_all(&path), "remove checkpoint", &path)?;
            }
        }
    }
    Ok(())
}

/// Independent limits on wire bytes and expanded file contents.
#[derive(Debug, Clone, Copy)]
pub struct ArchiveLimits {
    /// Maximum compressed bytes.
    pub compressed: u64,
    /// Maximum decompressed tar bytes, including headers.
    pub expanded: u64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            compressed: 64 * 1024 * 1024,
            expanded: 512 * 1024 * 1024,
        }
    }
}

/// Validate, hash and unpack a base64 gzip tar. Reusing identical content never re-extracts it.
pub fn store_archive(root: &Path, encoded: &str, limits: ArchiveLimits) -> Result<PathBuf> {
    ensure!(
        encoded.len() as u64 <= limits.compressed.saturating_mul(4).div_ceil(3) + 4,
        "archive exceeds compressed size cap"
    );
    let bytes = STANDARD.decode(encoded)?;
    store_archive_bytes(root, &bytes, limits)
}

/// Validate, hash and unpack raw gzip tar bytes. Reusing identical content never re-extracts it.
pub fn store_archive_bytes(root: &Path, bytes: &[u8], limits: ArchiveLimits) -> Result<PathBuf> {
    ensure!(
        bytes.len() as u64 <= limits.compressed,
        "archive exceeds compressed size cap"
    );
    let hash = format!("{:x}", Sha256::digest(bytes));
    // The tar is read as a stream, once to check it and once to unpack it: never held whole, where
    // a cap of 512 MiB made a submission take that much of the heap.
    let mut checked = expanded(bytes, limits);
    let links = checked_links(&mut checked);
    drain(&mut checked)?;
    let links = links?;
    let archives = root.join("archives");
    fs::create_dir_all(&archives)?;
    let target = archives.join(&hash);
    let compressed = archives.join(format!("{hash}.tar.gz"));
    if target.is_dir() {
        // A retained tree may outlive its upload. Publish the validated bytes again
        // before reusing that tree for a new submission.
        if !compressed.is_file() {
            let staging = archives.join(format!("{hash}.tar.gz.new"));
            fs::write(&staging, bytes)?;
            fs::rename(staging, &compressed)?;
        }
        return Ok(target);
    }
    let staging = archives.join(format!("{hash}.new"));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir(&staging)?;
    let result = unpack(expanded(bytes, limits), &staging, &links);
    if let Err(error) = result {
        fs::remove_dir_all(staging)?;
        return Err(error);
    }
    fs::write(compressed, bytes)?;
    fs::rename(staging, &target)?;
    Ok(target)
}

/// The expanded tar of a gzip archive, cut one byte past the cap so that exceeding it shows.
pub(crate) fn expanded(
    bytes: &[u8],
    limits: ArchiveLimits,
) -> std::io::Take<flate2::read::GzDecoder<&[u8]>> {
    flate2::read::GzDecoder::new(bytes).take(limits.expanded.saturating_add(1))
}

/// Read the rest of an [`expanded`] stream to its end, which checks the gzip trailer. The cap is
/// judged first: a tar the cap cut fails to parse and would hide it; then a stream that does not
/// end well (a bad checksum or length) is refused with its own error.
pub(crate) fn drain<R: Read>(stream: &mut std::io::Take<R>) -> Result<()> {
    let drained = std::io::copy(stream, &mut std::io::sink());
    ensure!(stream.limit() > 0, "archive exceeds expanded size cap");
    drained?;
    Ok(())
}

fn checked_links(data: impl Read) -> Result<BTreeMap<PathBuf, PathBuf>> {
    let mut links = BTreeMap::new();
    let mut paths = Vec::new();
    let mut archive = tar::Archive::new(data);
    for entry in archive.entries()? {
        let entry = entry?;
        let path = entry.path()?;
        ensure!(
            !path.as_os_str().is_empty()
                && path
                    .components()
                    .all(|p| matches!(p, Component::Normal(_) | Component::CurDir)),
            "archive path escapes job tree"
        );
        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_dir() || kind.is_symlink()) {
            bail!("unsupported archive entry");
        }
        let path: PathBuf = path
            .components()
            .filter(|p| matches!(p, Component::Normal(_)))
            .collect();
        paths.push(path.clone());
        if kind.is_symlink() {
            let link = entry
                .link_name()?
                .ok_or_else(|| anyhow::anyhow!("missing symlink target"))?;
            ensure!(
                links.insert(path, link.into_owned()).is_none(),
                "duplicate archive symlink"
            );
        }
    }
    for path in paths {
        ensure!(
            !path
                .ancestors()
                .skip(1)
                .any(|parent| links.contains_key(parent)),
            "archive entry has a symlink parent"
        );
    }
    for path in links.keys() {
        resolve_link(path, &links)?;
    }
    Ok(links)
}

fn resolve_link(path: &Path, links: &BTreeMap<PathBuf, PathBuf>) -> Result<()> {
    let mut pending: VecDeque<_> = path
        .components()
        .map(|p| p.as_os_str().to_owned())
        .collect();
    let mut resolved = PathBuf::new();
    let mut followed = 0;
    while let Some(part) = pending.pop_front() {
        match Path::new(&part).components().next() {
            Some(Component::Normal(_)) => {
                resolved.push(part);
                if let Some(link) = links.get(&resolved) {
                    followed += 1;
                    ensure!(
                        followed <= 40,
                        "archive symlink cycle or chain exceeds 40 links"
                    );
                    resolved.pop();
                    for part in link.components().rev() {
                        pending.push_front(part.as_os_str().to_owned());
                    }
                }
            }
            Some(Component::CurDir) => {}
            Some(Component::ParentDir) => {
                ensure!(resolved.pop(), "archive symlink escapes job tree");
            }
            _ => bail!("archive symlink escapes job tree"),
        }
    }
    Ok(())
}

fn unpack(data: impl Read, target: &Path, links: &BTreeMap<PathBuf, PathBuf>) -> Result<()> {
    let mut archive = tar::Archive::new(data);
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.header().entry_type().is_symlink() {
            continue;
        }
        ensure!(entry.unpack_in(target)?, "archive path escapes job tree");
    }
    // No link exists while regular files are extracted, so even a link used as a later entry's
    // parent cannot redirect extraction. Validate the complete link map before publishing it.
    for (path, link) in links {
        let path = target.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(link, path)?;
    }
    Ok(())
}

//! Content-addressed gzip archives, unpacked only within a fresh directory. Archive and tree
//! survive disconnects; a content hash is published only after complete successful extraction.
use anyhow::{bail, ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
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

#[derive(Default)]
pub(crate) struct ArchiveSweep {
    pub removed: Removed,
    pub next_expiry: Option<SystemTime>,
}

pub(crate) fn prune_archives(
    root: &Path,
    needed: &std::collections::BTreeSet<PathBuf>,
    now: SystemTime,
    age: Duration,
) -> Result<ArchiveSweep> {
    let mut sweep = ArchiveSweep::default();
    sweep.prune_directory(&root.join("archives"), needed, now, age)?;
    Ok(sweep)
}

impl ArchiveSweep {
    pub(crate) fn prune_directory(
        &mut self,
        directory: &Path,
        needed: &std::collections::BTreeSet<PathBuf>,
        now: SystemTime,
        age: Duration,
    ) -> Result<()> {
        if !at(directory.try_exists(), "check archives", directory)? {
            return Ok(());
        }
        for entry in at(fs::read_dir(directory), "list archives", directory)? {
            let path = at(entry, "read archive entry", directory)?.path();
            if needed.contains(&path) {
                continue;
            }
            let metadata = fs::symlink_metadata(&path)?;
            let Some(expiry) = metadata.modified()?.checked_add(age) else {
                continue;
            };
            if expiry > now {
                self.next_expiry = Some(self.next_expiry.map_or(expiry, |next| next.min(expiry)));
                continue;
            }
            let bytes = wrq_runner::storage_bytes(&path)?;
            if metadata.is_dir() {
                at(fs::remove_dir_all(&path), "remove archive directory", &path)?;
            } else {
                at(fs::remove_file(&path), "remove archive", &path)?;
            }
            self.removed.add(bytes);
        }
        Ok(())
    }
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

/// Unpacked archive directory together with its transport-side SHA-256 receipt digests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredArchive {
    /// Content-addressed directory containing the unpacked job tree.
    pub tree: PathBuf,
    /// SHA-256 digest (`sha256:<64-hex>`) of the compressed `.tar.gz` bytes received.
    pub archive_sha256: String,
    /// SHA-256 digest (`sha256:<64-hex>`) of the canonical sorted source tree manifest.
    pub source_tree_sha256: String,
}

/// Validate and normalize a SHA-256 digest (`sha256:<64-hex>` or bare `<64-hex>`) to lowercase
/// `sha256:<64-hex>`.
pub fn normalize_sha256_digest(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix("sha256:").unwrap_or(trimmed);
    ensure!(
        hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid SHA-256 digest: expected 64 hex characters (optionally prefixed with `sha256:`)"
    );
    Ok(format!("sha256:{}", hex.to_ascii_lowercase()))
}

/// Map a Unix permission mode to its canonical Git regular-file mode (`100755` or `100644`).
#[must_use]
pub const fn canonical_git_mode(unix_mode: u32) -> &'static str {
    if unix_mode & 0o111 != 0 {
        "100755"
    } else {
        "100644"
    }
}

/// Hash a lexicographically sorted source tree manifest into `sha256:<64-hex>`.
#[must_use]
pub fn hash_source_manifest(entries: &BTreeMap<Vec<u8>, (&'static str, String)>) -> String {
    let mut hasher = Sha256::new();
    for (path, (kind_mode, content_hex)) in entries {
        hasher.update(kind_mode.as_bytes());
        hasher.update(b" ");
        hasher.update(content_hex.as_bytes());
        hasher.update(b" ");
        hasher.update(path);
        hasher.update(b"\0");
    }
    format!("sha256:{:x}", hasher.finalize())
}

/// Validate, hash and unpack a base64 gzip tar. Reusing identical content never re-extracts it.
pub fn store_archive(root: &Path, encoded: &str, limits: ArchiveLimits) -> Result<PathBuf> {
    Ok(store_archive_with_receipt(root, encoded, limits, None)?.tree)
}

/// Validate, hash, optionally verify against `expect_source_sha256`, and unpack a base64 gzip tar.
pub fn store_archive_with_receipt(
    root: &Path,
    encoded: &str,
    limits: ArchiveLimits,
    expect_source_sha256: Option<&str>,
) -> Result<StoredArchive> {
    ensure!(
        encoded.len() as u64 <= limits.compressed.saturating_mul(4).div_ceil(3) + 4,
        "archive exceeds compressed size cap"
    );
    let bytes = STANDARD.decode(encoded)?;
    store_archive_bytes_with_receipt(root, &bytes, limits, expect_source_sha256)
}

/// Validate, hash and unpack raw gzip tar bytes. Reusing identical content never re-extracts it.
pub fn store_archive_bytes(root: &Path, bytes: &[u8], limits: ArchiveLimits) -> Result<PathBuf> {
    Ok(store_archive_bytes_with_receipt(root, bytes, limits, None)?.tree)
}

/// Validate, hash, optionally verify against `expect_source_sha256`, and unpack raw gzip tar bytes.
pub fn store_archive_bytes_with_receipt(
    root: &Path,
    bytes: &[u8],
    limits: ArchiveLimits,
    expect_source_sha256: Option<&str>,
) -> Result<StoredArchive> {
    ensure!(
        bytes.len() as u64 <= limits.compressed,
        "archive exceeds compressed size cap"
    );
    let expected_tree = expect_source_sha256
        .map(normalize_sha256_digest)
        .transpose()?;
    let hash = format!("{:x}", Sha256::digest(bytes));
    let archive_sha256 = format!("sha256:{hash}");
    // The tar is read as a stream, once to check it and once to unpack it: never held whole, where
    // a cap of 512 MiB made a submission take that much of the heap.
    let mut checked = expanded(bytes, limits);
    let verified = checked_links_and_manifest(&mut checked);
    drain(&mut checked)?;
    let (links, source_tree_sha256) = verified?;
    if let Some(expected) = expected_tree {
        ensure!(
            source_tree_sha256 == expected,
            "source tree digest mismatch: expected {expected}, got {source_tree_sha256}"
        );
    }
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
        return Ok(StoredArchive {
            tree: target,
            archive_sha256,
            source_tree_sha256,
        });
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
    Ok(StoredArchive {
        tree: target,
        archive_sha256,
        source_tree_sha256,
    })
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

fn checked_links_and_manifest(data: impl Read) -> Result<(BTreeMap<PathBuf, PathBuf>, String)> {
    let mut links = BTreeMap::new();
    let mut manifest = BTreeMap::new();
    let mut paths = Vec::new();
    let mut archive = tar::Archive::new(data);
    for entry in archive.entries()? {
        let mut entry = entry?;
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
            let link_owned = link.into_owned();
            let target_hex = format!("{:x}", Sha256::digest(link_owned.as_os_str().as_bytes()));
            ensure!(
                manifest
                    .insert(
                        path.as_os_str().as_bytes().to_vec(),
                        ("L 120000", target_hex),
                    )
                    .is_none(),
                "duplicate archive entry"
            );
            links.insert(path, link_owned);
        } else if kind.is_file() {
            let mode = entry.header().mode().unwrap_or(0o644);
            let kind_mode = if canonical_git_mode(mode) == "100755" {
                "F 100755"
            } else {
                "F 100644"
            };
            let mut hasher = Sha256::new();
            io::copy(&mut entry, &mut hasher)?;
            let content_hex = format!("{:x}", hasher.finalize());
            ensure!(
                manifest
                    .insert(
                        path.as_os_str().as_bytes().to_vec(),
                        (kind_mode, content_hex)
                    )
                    .is_none(),
                "duplicate archive entry"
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
    Ok((links, hash_source_manifest(&manifest)))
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

//! TLA input contents and deterministic tarballs, carried over from tlcq's job.rs.
//!
//! A job is every `*.tla` of the model directory and of the directories its
//! spec EXTENDS, except TLC's trace files, plus the one configuration it
//! checks. The tarball lays them out as `model/` (the configuration as
//! `model/job.cfg`) and `lib/0/`, `lib/1/`…, one per EXTENDS directory. The
//! host's tarball checks (names, file types, size and entry limits) run at input too.

use std::path::{Path, PathBuf};

/// The configuration's path inside the tarball.
pub const CFG: &str = "model/job.cfg";

/// Size limits on a TLA input package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Total uncompressed bytes.
    pub bytes: u64,
    /// Number of files.
    pub entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            bytes: 16 * 1024 * 1024,
            entries: 2000,
        }
    }
}

/// One file of a job: its path inside the tarball and its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// The path inside the tarball, `/`-separated.
    pub path: String,
    /// The file's bytes.
    pub bytes: Vec<u8>,
}

/// A checked job: its files, sorted by path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contents {
    files: Vec<File>,
}

/// Why a job could not be built.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A directory or file could not be read.
    #[error("{path}: {source}")]
    Read {
        /// What was being read.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// A module is not a regular file (a link or a directory).
    #[error("{path}: not a regular file")]
    NotAFile {
        /// The entry.
        path: PathBuf,
    },
    /// A path the VM would refuse.
    #[error("{path:?}: names may hold only letters, digits, `_`, `.` and `-`, with no `..`")]
    BadName {
        /// The path inside the tarball, or the file name.
        path: String,
    },
    /// Two files at one path.
    #[error("{path}: twice in the job")]
    Duplicate {
        /// The path inside the tarball.
        path: String,
    },
    /// More files than the limit.
    #[error("{count} files, over the limit of {limit}")]
    TooMany {
        /// Files in the job.
        count: usize,
        /// The limit.
        limit: usize,
    },
    /// More bytes than the limit.
    #[error("{bytes} bytes, over the limit of {limit}")]
    TooBig {
        /// Bytes in the job.
        bytes: u64,
        /// The limit.
        limit: u64,
    },
}

impl Contents {
    /// Check `files` as the VM does and sort them by path.
    pub fn new(mut files: Vec<File>, limits: Limits) -> Result<Self, Error> {
        if files.len() > limits.entries {
            return Err(Error::TooMany {
                count: files.len(),
                limit: limits.entries,
            });
        }
        let bytes = files.iter().map(|f| f.bytes.len() as u64).sum();
        if bytes > limits.bytes {
            return Err(Error::TooBig {
                bytes,
                limit: limits.bytes,
            });
        }
        if let Some(f) = files.iter().find(|f| !is_safe_path(&f.path)) {
            return Err(Error::BadName {
                path: f.path.clone(),
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        if let Some([a, _]) = files
            .windows(2)
            .find(|w| matches!(w, [a, b] if a.path == b.path))
        {
            return Err(Error::Duplicate {
                path: a.path.clone(),
            });
        }
        Ok(Self { files })
    }

    /// The files, sorted by path.
    pub fn files(&self) -> &[File] {
        &self.files
    }

    /// The job's tarball: the files in path order, with fixed modes, owners and
    /// times, so its bytes depend only on the files.
    pub fn tarball(&self) -> std::io::Result<Vec<u8>> {
        let mut builder = tar::Builder::new(Vec::new());
        for f in &self.files {
            let mut header = tar::Header::new_ustar();
            header.set_path(&f.path)?;
            header.set_size(f.bytes.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            header.set_uid(0);
            header.set_gid(0);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder.append(&header, f.bytes.as_slice())?;
        }
        builder.into_inner()
    }
}

/// Collect the job of `dir`, with the modules of each `extends` directory, checking the configuration `cfg`.
pub fn collect(
    dir: &Path,
    extends: &[PathBuf],
    cfg: &[u8],
    limits: Limits,
) -> Result<Contents, Error> {
    collect_with_extra(dir, extends, cfg, &[], limits)
}

/// Collect the job of `dir`, with `extends` modules, `extra_files` relative to `dir`, and `cfg`.
pub fn collect_with_extra(
    dir: &Path,
    extends: &[PathBuf],
    cfg: &[u8],
    extra_files: &[PathBuf],
    limits: Limits,
) -> Result<Contents, Error> {
    let mut files = modules_of(dir, extends)?;
    for rel in extra_files {
        let raw = rel.to_string_lossy().into_owned();
        if raw.contains('\\') || !is_safe_path(&raw) {
            return Err(Error::BadName { path: raw });
        }
        let mut cursor = dir.to_path_buf();
        let parts: Vec<&str> = raw.split('/').collect();
        for &segment in parts.iter().take(parts.len().saturating_sub(1)) {
            cursor.push(segment);
            let meta = std::fs::symlink_metadata(&cursor).map_err(|source| Error::Read {
                path: cursor.clone(),
                source,
            })?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(Error::NotAFile { path: cursor });
            }
        }
        let full = dir.join(rel);
        let read = |source| Error::Read {
            path: full.clone(),
            source,
        };
        let meta = std::fs::symlink_metadata(&full).map_err(read)?;
        if !meta.is_file() {
            return Err(Error::NotAFile { path: full });
        }
        let bytes = std::fs::read(&full).map_err(read)?;
        files.push(File {
            path: format!("model/{raw}"),
            bytes,
        });
    }
    with_cfg(&files, cfg, limits)
}

/// The modules of `dir` under `model/`, and of each `extends` directory under
/// `lib/<n>/`: what every job of the directory shares.
pub fn modules_of(dir: &Path, extends: &[PathBuf]) -> Result<Vec<File>, Error> {
    let mut files = modules(dir, "model")?;
    for (n, lib) in extends.iter().enumerate() {
        files.extend(modules(&dir.join(lib), &format!("lib/{n}"))?);
    }
    Ok(files)
}

/// A job: `modules` (from [`modules_of`]) and the configuration `cfg`, checked.
pub fn with_cfg(modules: &[File], cfg: &[u8], limits: Limits) -> Result<Contents, Error> {
    let mut files = modules.to_vec();
    files.push(File {
        path: CFG.to_owned(),
        bytes: cfg.to_vec(),
    });
    Contents::new(files, limits)
}

/// Every module of `dir` (`*.tla`, except TLC's `*_TTrace_*.tla`), under `prefix`.
fn modules(dir: &Path, prefix: &str) -> Result<Vec<File>, Error> {
    let read = |path: &Path, source| Error::Read {
        path: path.to_path_buf(),
        source,
    };
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| read(dir, e))? {
        let entry = entry.map_err(|e| read(dir, e))?;
        // A name that is not UTF-8 comes out with U+FFFD, which `Contents::new` refuses.
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_module = Path::new(&name).extension().is_some_and(|e| e == "tla");
        // Hidden names (an editor's `.#Spec.tla` lock link) are no module of TLC's.
        if !is_module || name.starts_with('.') || name.contains("_TTrace_") {
            continue;
        }
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path).map_err(|e| read(&path, e))?;
        if !meta.is_file() {
            return Err(Error::NotAFile { path });
        }
        let bytes = std::fs::read(&path).map_err(|e| read(&path, e))?;
        files.push(File {
            path: format!("{prefix}/{name}"),
            bytes,
        });
    }
    Ok(files)
}

/// Whether the VM accepts `path`: relative, `/`-separated, each part made of
/// letters, digits, `_`, `.` and `-`, and none of them `.` or `..`.
pub fn is_safe_path(path: &str) -> bool {
    path.split('/').all(|part| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    })
}

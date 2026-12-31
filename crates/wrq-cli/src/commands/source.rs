//! Git source inventory and Docker ignore matching. Only source files travel to the host.
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use globset::{GlobBuilder, GlobMatcher};
use regex_automata::meta::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use wrq_manager::Source;

fn git(directory: &Path, args: &[&str]) -> Result<Vec<u8>> {
    const GIT_TIMEOUT: Duration = Duration::from_mins(10);
    let output = Command::new("timeout")
        .arg(GIT_TIMEOUT.as_secs().to_string())
        .args(["git", "-C"])
        .arg(directory)
        .args(args)
        .output()?;
    ensure!(
        output.status.success(),
        "git: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

// Quint reserves `from` for file imports. Lex comments and strings as whole tokens so
// examples in prose and strings do not introduce imports. Mirror models-results.py.
const QUINT_TOKENS: &str = r#"(?s)//[^\r\n]*|/\*.*?\*/|"[^"]*"|[a-zA-Z_][a-zA-Z_0-9]*|\S"#;

fn quint_imports<'a>(tokens: &'a Regex, source: &'a str) -> impl Iterator<Item = &'a str> {
    let mut after_from = false;
    tokens.find_iter(source).filter_map(move |m| {
        let token = source.get(m.range())?;
        if token.starts_with("//") || token.starts_with("/*") {
            return None;
        }
        let is_import = std::mem::replace(&mut after_from, token == "from");
        is_import
            .then_some(token)
            .and_then(|s| s.strip_prefix('"')?.strip_suffix('"'))
    })
}

fn quint_import_path(source: &str, import: &str) -> Option<String> {
    if import.starts_with('/') {
        return None;
    }
    let (directory, _) = source.rsplit_once('/').unwrap_or(("", source));
    let mut parts: Vec<_> = directory.split('/').filter(|p| !p.is_empty()).collect();
    let filename = format!("{import}.qnt");
    for part in filename.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    let path = parts.join("/");
    wrq_core::is_safe_model_path(&path).then_some(path)
}

/// Package the model directory's Git-visible Quint sources and their transitive file imports.
pub(crate) fn quint_contents(
    root: &Path,
    model: &str,
    limits: wrq_core::TlaLimits,
) -> Result<wrq_core::TlaContents> {
    let paths = git(
        root,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            "*.qnt",
        ],
    )?;
    let inventory: BTreeSet<_> = paths
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .collect();
    let prefix = model
        .rsplit_once('/')
        .map_or_else(String::new, |(directory, _)| format!("{directory}/"));
    let mut pending = vec![model.to_owned()];
    for name in inventory
        .iter()
        .filter(|name| name.starts_with(prefix.as_bytes()))
    {
        pending.push(
            std::str::from_utf8(name)
                .context("Quint source path is not UTF-8")?
                .to_owned(),
        );
    }
    let tokens = Regex::new(QUINT_TOKENS)?;
    let mut seen = BTreeSet::new();
    let mut files = Vec::new();
    let mut bytes = 0_u64;
    while let Some(name) = pending.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        ensure!(
            wrq_core::is_safe_model_path(&name),
            "invalid Quint source path {name:?}"
        );
        let path = root.join(&name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && name != model => continue,
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.is_file(),
            "Quint source {name:?} is not a regular file"
        );
        let mut parent = root.to_path_buf();
        for part in Path::new(&name).components() {
            parent.push(part);
            ensure!(
                !fs::symlink_metadata(&parent)?.file_type().is_symlink(),
                "Quint source {name:?} contains a symbolic link"
            );
        }
        bytes = bytes
            .checked_add(metadata.len())
            .context("Quint source size overflow")?;
        ensure!(bytes <= limits.bytes, "Quint inputs exceed size limit");
        ensure!(
            files.len() < limits.entries,
            "Quint inputs exceed file count limit"
        );
        let contents = fs::read(path)?;
        let source = std::str::from_utf8(&contents)
            .with_context(|| format!("Quint source {name:?} is not UTF-8"))?;
        for import in quint_imports(&tokens, source) {
            let target = quint_import_path(&name, import).with_context(|| {
                format!("Quint model {model:?}: invalid import {import:?} in {name}")
            })?;
            ensure!(target == model || (inventory.contains(target.as_bytes()) && root.join(&target).symlink_metadata().is_ok()),
                "Quint model {model:?}: undeclared import {target} in {name} (missing or Git-ignored)");
            pending.push(target);
        }
        files.push(wrq_core::TlaFile {
            path: format!("model/{name}"),
            bytes: contents,
        });
    }
    Ok(wrq_core::TlaContents::new(files, limits)?)
}

/// The branch `root` is on, the short commit when HEAD is detached, nothing when git cannot say
/// (a repository without commits).
fn branch(root: &Path) -> Option<String> {
    let text = |args: &[&str]| {
        let out = git(root, args).ok()?;
        Some(String::from_utf8_lossy(&out).trim().to_owned())
    };
    let name = text(&["rev-parse", "--abbrev-ref", "HEAD"])?;
    let name = if name == "HEAD" {
        text(&["rev-parse", "--short", "HEAD"])?
    } else {
        name
    };
    (!name.is_empty()).then_some(name)
}

// Keep the origin's host and path, not its credentials, query or fragment.
fn repository_identity(origin: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    let (host, path) = if let Some((_, address)) = origin.split_once("://") {
        address.split_once('/')?
    } else {
        let (host, path) = origin.split_once(':')?;
        if host.contains('/') {
            return None;
        }
        (host, path)
    };
    let host = host.rsplit('@').next()?;
    let path = path
        .split(['?', '#'])
        .next()?
        .trim_matches('/')
        .trim_end_matches(".git");
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!(
        "{repository}:{digest:x}",
        repository = path.rsplit('/').next()?,
        digest = Sha256::digest(format!("{}/{path}", host.to_ascii_lowercase()))
    ))
}

pub(crate) fn identify(directory: &Path) -> Result<(PathBuf, Source)> {
    let root = PathBuf::from(
        String::from_utf8(git(directory, &["rev-parse", "--show-toplevel"])?)?.trim_end(),
    );
    let remote = git(&root, &["config", "--get", "remote.origin.url"]);
    let mut repository = None;
    let project = if let Ok(remote) = remote {
        let remote = String::from_utf8(remote)?;
        repository = repository_identity(remote.trim());
        remote
            .trim()
            .trim_end_matches('/')
            .rsplit(['/', ':'])
            .next()
            .unwrap_or_default()
            .trim_end_matches(".git")
            .to_owned()
    } else {
        let common = PathBuf::from(
            String::from_utf8(git(
                &root,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?)?
            .trim_end(),
        );
        common
            .parent()
            .and_then(Path::file_name)
            .context("repository has no name")?
            .to_string_lossy()
            .into_owned()
    };
    let source = Source {
        project,
        worktree: root.to_string_lossy().into_owned(),
        agent: std::env::var("WRQ_AGENT").ok(),
        branch: branch(&root),
        repository,
        owner: None,
    };
    Ok((root, source))
}

struct Rule {
    include: bool,
    matcher: GlobMatcher,
}

pub(crate) struct DockerIgnore(Vec<Rule>);
impl DockerIgnore {
    pub(crate) fn parse(text: &str) -> Result<Self> {
        let mut rules = Vec::new();
        for raw in text.lines() {
            if raw.starts_with('#') {
                continue;
            }
            let text = raw.trim();
            let (include, pattern) = text
                .strip_prefix('!')
                .map_or((false, text), |p| (true, p.trim()));
            let mut parts = Vec::new();
            for part in pattern.trim_matches('/').split('/') {
                match part {
                    "" | "." => {}
                    ".." if parts.last().is_some_and(|p| *p != "..") => {
                        parts.pop();
                    }
                    other => parts.push(other),
                }
            }
            if parts.is_empty() {
                continue;
            }
            let matcher = GlobBuilder::new(&parts.join("/"))
                .literal_separator(true)
                .backslash_escape(true)
                .build()?
                .compile_matcher();
            rules.push(Rule { include, matcher });
        }
        Ok(Self(rules))
    }

    pub(crate) fn includes(&self, path: &Path) -> bool {
        let mut include = true;
        for rule in &self.0 {
            if path.ancestors().any(|p| rule.matcher.is_match(p)) {
                include = rule.include;
            }
        }
        include
    }
}

/// Packaged deterministic container job archive together with its transport-side receipt digests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourcePackage {
    pub(crate) archive: String,
    pub(crate) archive_sha256: String,
    pub(crate) source_tree_sha256: String,
    pub(crate) file_count: usize,
}

fn normalized_tar_header(entry_type: tar::EntryType, mode: u32, size: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_mode(mode);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(size);
    header.set_cksum();
    header
}

pub(crate) fn package(root: &Path, cap: u64) -> Result<SourcePackage> {
    use std::os::unix::ffi::OsStrExt;
    let ignore = match fs::read_to_string(root.join(".dockerignore")) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let ignore = DockerIgnore::parse(&ignore)?;
    let paths = git(
        root,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    )?;
    let sorted: BTreeSet<&[u8]> = paths
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .collect();
    let encoder = flate2::GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    tar.follow_symlinks(false);
    let mut manifest: BTreeMap<Vec<u8>, (&'static str, String)> = BTreeMap::new();
    for name in sorted {
        let path = Path::new(std::ffi::OsStr::from_bytes(name));
        if !ignore.includes(path) {
            continue;
        }
        let full = root.join(path);
        let metadata = match fs::symlink_metadata(&full) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if metadata.is_dir() {
            continue;
        }
        if metadata.file_type().is_symlink() {
            let target = fs::read_link(&full)?;
            let target_hex = format!("{:x}", Sha256::digest(target.as_os_str().as_bytes()));
            let mut header = normalized_tar_header(tar::EntryType::Symlink, 0o777, 0);
            tar.append_link(&mut header, path, &target)?;
            manifest.insert(name.to_vec(), ("L 120000", target_hex));
        } else {
            let data = fs::read(&full)?;
            let exec = wrq_manager::canonical_git_mode(metadata.permissions().mode()) == "100755";
            let (tar_mode, kind_mode) = if exec {
                (0o755, "F 100755")
            } else {
                (0o644, "F 100644")
            };
            let mut header =
                normalized_tar_header(tar::EntryType::Regular, tar_mode, data.len() as u64);
            tar.append_data(&mut header, path, data.as_slice())?;
            let content_hex = format!("{:x}", Sha256::digest(&data));
            manifest.insert(name.to_vec(), (kind_mode, content_hex));
        }
    }
    let bytes = tar.into_inner()?.finish()?;
    ensure!(
        bytes.len() as u64 <= cap,
        "archive exceeds compressed size cap ({cap} bytes)"
    );
    let archive_sha256 = format!("sha256:{:x}", Sha256::digest(&bytes));
    let source_tree_sha256 = wrq_manager::hash_source_manifest(&manifest);
    Ok(SourcePackage {
        archive: STANDARD.encode(bytes),
        archive_sha256,
        source_tree_sha256,
        file_count: manifest.len(),
    })
}

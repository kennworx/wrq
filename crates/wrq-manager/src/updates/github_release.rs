//! Check GitHub Releases (`releases/latest`) and stage verified prebuilt server bundles (`wrq` +
//! `ui/` + `manifest.toml`) for `wrq update`, UI manual update, and autoupdate without compiling.

use crate::{
    update_check::{valid_commit, Check, Gate},
    Job, Source, VersionBuild,
};
use anyhow::{anyhow, bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};
use url::Url;
use wrq_core::UpdateConfig;
use wrq_runner::{Outcome, Phase};

#[cfg(test)]
#[path = "tests/github_release_tests.rs"]
mod tests;

const METADATA_CAP_BYTES: usize = 262_144;
const CHECKSUMS_CAP_BYTES: usize = 65_536;
const BUNDLE_CAP_BYTES: usize = 256 * 1024 * 1024;
const UNPACK_CAP_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ASSET_REDIRECTS: usize = 5;
const MAX_DOWNLOAD_ATTEMPTS: usize = 8;
const API_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);

/// Parsed GitHub Release metadata used for update checks and binary staging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReleaseInfo {
    pub(crate) tag: String,
    pub(crate) semver: String,
    pub(crate) commit: String,
    pub(crate) assets: Vec<(String, String)>,
}

fn validate_https_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).with_context(|| format!("invalid URL: {raw}"))?;
    let loopback_fixture =
        cfg!(test) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
    ensure!(
        (url.scheme() == "https" || loopback_fixture)
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none(),
        "URL must be HTTPS without credentials: {raw}"
    );
    Ok(url)
}

/// Map `https://github.com/owner/repo` to `https://api.github.com/repos/owner/repo`.
/// In tests, `http://127.0.0.1:<port>/owner/repo` maps to `http://127.0.0.1:<port>/repos/owner/repo`.
pub(crate) fn github_repo_api(repository: &str) -> Result<Url> {
    let mut url = validate_https_url(repository).context("invalid update repository URL")?;
    ensure!(
        url.query().is_none() && url.fragment().is_none(),
        "update repository URL must not include query or fragment"
    );
    let path = url.path().trim_end_matches('/').trim_start_matches('/');
    let repo = path.strip_suffix(".git").unwrap_or(path).to_owned();
    ensure!(
        repo.split('/').count() == 2
            && repo.split('/').all(|part| !part.is_empty())
            && repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)),
        "update repository URL must name an owner and repository"
    );
    if url.host_str() == Some("github.com") {
        url.set_host(Some("api.github.com"))
            .context("failed to set GitHub API host")?;
    }
    url.set_path(&format!("/repos/{repo}"));
    Ok(url)
}

fn optional_bearer(token_file: &Path) -> Result<Option<String>> {
    if token_file.as_os_str().is_empty() {
        return Ok(None);
    }
    let token = fs::read_to_string(token_file)
        .with_context(|| format!("read GitHub token {}", token_file.display()))?;
    let trimmed = token.trim();
    ensure!(
        !trimmed.is_empty() && !trimmed.contains(['\r', '\n']),
        "GitHub token file is empty or multiline"
    );
    Ok(Some(format!("Bearer {trimmed}")))
}

fn read_capped(response: ureq::Response, cap: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    response
        .into_reader()
        .take(cap.saturating_add(1) as u64)
        .read_to_end(&mut body)?;
    ensure!(body.len() <= cap, "GitHub response exceeds {cap} bytes");
    Ok(body)
}

fn http_get_json(url: &str, token_file: &Path) -> Result<serde_json::Value> {
    let parsed = validate_https_url(url)?;
    let agent = crate::http_tls::agent_builder()
        .redirects(0)
        .timeout(API_TIMEOUT)
        .build();
    let mut req = agent
        .get(parsed.as_str())
        .set("User-Agent", "wrq")
        .set("Accept", "application/vnd.github+json");
    if let Some(auth) = optional_bearer(token_file)? {
        req = req.set("Authorization", &auth);
    }
    let response = req
        .call()
        .map_err(|error| anyhow!("GitHub API request failed for {url}: {error}"))?;
    ensure!(
        response.status() == 200,
        "GitHub API returned unexpected HTTP {} for {url}",
        response.status()
    );
    let bytes = read_capped(response, METADATA_CAP_BYTES)?;
    Ok(serde_json::from_slice(&bytes)?)
}

enum OpenAssetError {
    Transient(anyhow::Error),
    Fatal(anyhow::Error),
}

fn open_asset_response(
    agent: &ureq::Agent,
    initial: &Url,
    offset: usize,
) -> std::result::Result<ureq::Response, OpenAssetError> {
    let mut current = initial.clone();
    for _ in 0..=MAX_ASSET_REDIRECTS {
        let mut req = agent
            .get(current.as_str())
            .set("User-Agent", "wrq")
            .set("Accept", "application/octet-stream")
            .set("Accept-Encoding", "identity");
        if offset > 0 {
            req = req.set("Range", &format!("bytes={offset}-"));
        }
        let response = match req.call() {
            Ok(response) => response,
            Err(ureq::Error::Status(code, _)) if (500..600).contains(&code) => {
                return Err(OpenAssetError::Transient(anyhow!(
                    "GitHub asset download returned HTTP {code} for {current}"
                )));
            }
            Err(ureq::Error::Transport(error)) => {
                return Err(OpenAssetError::Transient(anyhow!(
                    "GitHub asset download failed for {current}: {error}"
                )));
            }
            Err(error) => {
                return Err(OpenAssetError::Fatal(anyhow!(
                    "GitHub asset download failed for {current}: {error}"
                )));
            }
        };
        if matches!(response.status(), 301 | 302 | 303 | 307 | 308) {
            let location = response
                .header("location")
                .context("GitHub asset redirect missing Location header")
                .map_err(OpenAssetError::Fatal)?;
            let next = current
                .join(location)
                .with_context(|| format!("invalid redirect Location {location:?}"))
                .map_err(OpenAssetError::Fatal)?;
            current = validate_https_url(next.as_str()).map_err(OpenAssetError::Fatal)?;
            continue;
        }
        return Ok(response);
    }
    Err(OpenAssetError::Fatal(anyhow!(
        "GitHub asset download exceeded {MAX_ASSET_REDIRECTS} redirects for {current}"
    )))
}

fn validate_asset_status(
    response: &ureq::Response,
    url: &Url,
    body: &mut Vec<u8>,
    expected_total: &mut Option<usize>,
    cap: usize,
) -> Result<()> {
    match response.status() {
        200 => {
            body.clear();
            *expected_total = response
                .header("content-length")
                .and_then(|v| v.parse::<usize>().ok());
            if let Some(total) = *expected_total {
                ensure!(total <= cap, "GitHub response exceeds {cap} bytes");
            }
            Ok(())
        }
        206 => {
            let offset = body.len();
            ensure!(offset > 0, "unexpected HTTP 206 without Range request");
            let range = response
                .header("content-range")
                .context("GitHub partial asset response missing Content-Range")?;
            let prefix = format!("bytes {offset}-");
            ensure!(
                range.starts_with(&prefix),
                "GitHub partial asset Content-Range {range:?} does not start at {offset}"
            );
            if let Some(total) = *expected_total {
                let suffix = format!("/{total}");
                ensure!(
                    range.ends_with(&suffix),
                    "GitHub partial asset Content-Range {range:?} total mismatch (expected {total})"
                );
            }
            Ok(())
        }
        status => bail!("GitHub asset download returned HTTP {status} for {url}"),
    }
}

/// Download a release asset with bounded size, following HTTPS redirects and resuming truncated
/// transfers with HTTP `Range` requests.
pub(crate) fn http_get_asset(url: &str, timeout: Duration, cap: usize) -> Result<Vec<u8>> {
    let agent = crate::http_tls::agent_builder()
        .redirects(0)
        .timeout(timeout)
        .build();
    let initial = validate_https_url(url)?;
    let mut body = Vec::new();
    let mut expected_total = None;
    let mut attempt = 0;
    loop {
        attempt += 1;
        let response = match open_asset_response(&agent, &initial, body.len()) {
            Ok(response) => response,
            Err(OpenAssetError::Transient(error)) if attempt < MAX_DOWNLOAD_ATTEMPTS => {
                let _ = error;
                continue;
            }
            Err(OpenAssetError::Transient(error) | OpenAssetError::Fatal(error)) => {
                return Err(error);
            }
        };
        validate_asset_status(&response, &initial, &mut body, &mut expected_total, cap)?;
        let limit = cap.saturating_add(1).saturating_sub(body.len()) as u64;
        let read_res = response.into_reader().take(limit).read_to_end(&mut body);
        ensure!(body.len() <= cap, "GitHub response exceeds {cap} bytes");
        ensure!(
            expected_total.is_none_or(|total| body.len() <= total),
            "GitHub asset download exceeded expected Content-Length"
        );
        let incomplete = match read_res {
            Ok(_) => expected_total
                .filter(|&total| body.len() < total)
                .map(|total| {
                    anyhow!(
                        "GitHub asset download truncated at {}/{total} bytes",
                        body.len()
                    )
                }),
            Err(error) => Some(error.into()),
        };
        let Some(error) = incomplete else {
            return Ok(body);
        };
        if attempt >= MAX_DOWNLOAD_ATTEMPTS {
            return Err(error);
        }
    }
}

/// Resolve the latest GitHub Release tag, semver, commit SHA, and asset URLs.
pub(crate) fn latest_release(config: &UpdateConfig) -> Result<ReleaseInfo> {
    let api = github_repo_api(&config.repository)?;
    let release_url = format!("{api}/releases/latest");
    let payload = http_get_json(&release_url, &config.token_file)?;
    let tag = payload
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .filter(|t| !t.is_empty())
        .context("GitHub release missing tag_name")?
        .to_owned();
    let semver = tag.strip_prefix('v').unwrap_or(&tag).to_owned();
    ensure!(
        !semver.contains('-') && wrq_core::is_runner_version(&semver),
        "GitHub release tag {tag:?} is not a valid semver version"
    );
    let commit = resolve_tag_commit(&api, &tag, &payload, &config.token_file)?;
    let assets = payload
        .get("assets")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let name = item.get("name").and_then(serde_json::Value::as_str)?;
            let url = item
                .get("browser_download_url")
                .and_then(serde_json::Value::as_str)?;
            Some((name.to_owned(), url.to_owned()))
        })
        .collect();
    Ok(ReleaseInfo {
        tag,
        semver,
        commit,
        assets,
    })
}

fn resolve_tag_commit(
    api: &Url,
    tag: &str,
    release_payload: &serde_json::Value,
    token_file: &Path,
) -> Result<String> {
    if let Some(sha) = release_payload
        .get("target_commitish")
        .and_then(serde_json::Value::as_str)
        .filter(|s| valid_commit(s))
    {
        return Ok(sha.to_owned());
    }
    let ref_url = format!("{api}/git/ref/tags/{tag}");
    let git_ref = http_get_json(&ref_url, token_file)?;
    let obj_type = git_ref
        .pointer("/object/type")
        .and_then(serde_json::Value::as_str);
    let obj_sha = git_ref
        .pointer("/object/sha")
        .and_then(serde_json::Value::as_str)
        .filter(|s| valid_commit(s))
        .context("GitHub tag ref has no valid commit SHA")?;
    if obj_type == Some("tag") {
        let tag_url = format!("{api}/git/tags/{obj_sha}");
        let annotated = http_get_json(&tag_url, token_file)?;
        let commit_sha = annotated
            .pointer("/object/sha")
            .and_then(serde_json::Value::as_str)
            .filter(|s| valid_commit(s))
            .context("GitHub annotated tag has no valid commit SHA")?;
        return Ok(commit_sha.to_owned());
    }
    Ok(obj_sha.to_owned())
}

/// Check whether `releases/latest` is newer than the currently `running` version.
pub(crate) fn check_release(config: &UpdateConfig, running: &str) -> Result<Check> {
    let current_commit =
        wrq_core::version_commit(running).context("current runner commit is unknown")?;
    let release = latest_release(config)?;
    if release.commit.starts_with(current_commit) {
        return Ok(Check::UpToDate);
    }
    Ok(Check::Newer {
        commit: release.commit,
        gate: Gate::Green,
    })
}

/// Return the semver string for `commit` from the latest GitHub Release.
pub(crate) fn candidate_release(config: &UpdateConfig, commit: &str) -> Result<String> {
    let release = latest_release(config)?;
    ensure!(
        release.commit == commit,
        "GitHub latest release commit {} does not match requested {commit}",
        release.commit
    );
    Ok(release.semver)
}

/// Expected server bundle filename for `tag` on the given Rust architecture (`x86_64` / `aarch64`).
pub(crate) fn server_bundle_name(tag: &str, arch: &str) -> Result<String> {
    let target = match arch {
        "x86_64" => "x86_64-unknown-linux-gnu",
        "aarch64" => "aarch64-unknown-linux-gnu",
        other => bail!("unsupported Linux architecture for release updates: {other}"),
    };
    Ok(format!("wrqd-{tag}-{target}.tar.gz"))
}

/// Look up `asset_name`'s expected SHA-256 hex digest in a `SHA256SUMS` file.
pub(crate) fn lookup_sha256(checksums: &str, asset_name: &str) -> Result<String> {
    for line in checksums.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        if name.trim_start_matches('*') == asset_name
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Ok(hash.to_ascii_lowercase());
        }
    }
    bail!("SHA256SUMS missing entry for {asset_name}");
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn normalize_tar_path(rel: &Path) -> Result<PathBuf> {
    let mut clean = PathBuf::new();
    for component in rel.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => bail!("unsafe path in release bundle: {}", rel.display()),
        }
    }
    Ok(clean)
}

fn unpack_release_bundle(tar_gz: &[u8], dest: &Path) -> Result<()> {
    let decoder = flate2::read::GzDecoder::new(tar_gz);
    let mut archive = tar::Archive::new(decoder);
    let mut remaining = UNPACK_CAP_BYTES;
    for entry in archive.entries()? {
        let entry = entry?;
        let raw_rel = entry.path()?.into_owned();
        let clean = normalize_tar_path(&raw_rel)?;
        let entry_type = entry.header().entry_type();
        ensure!(
            entry_type.is_file() || entry_type.is_dir(),
            "release bundle contains non-regular entry: {}",
            raw_rel.display()
        );
        if entry_type.is_dir() {
            if !clean.as_os_str().is_empty() {
                fs::create_dir_all(dest.join(&clean))?;
            }
            continue;
        }
        ensure!(
            !clean.as_os_str().is_empty(),
            "release bundle contains file with empty path"
        );
        let out_path = dest.join(&clean);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = fs::File::create(&out_path)?;
        let copied = std::io::copy(&mut entry.take(remaining.saturating_add(1)), &mut out_file)?;
        ensure!(
            copied <= remaining,
            "release bundle unpacked size exceeds {UNPACK_CAP_BYTES} bytes"
        );
        remaining -= copied;
        if clean == Path::new("wrq") || clean == Path::new("wrqd") {
            fs::set_permissions(&out_path, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

fn run_version_check(binary: &Path, timeout: Duration) -> Result<std::process::Output> {
    let mut child = Command::new(binary)
        .args(["version", "--check"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .with_context(|| format!("spawn {} version --check", binary.display()))?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            return Ok(child.wait_with_output()?);
        }
        if std::time::Instant::now() >= deadline {
            let _killed = child.kill();
            let _reaped = child.wait();
            bail!(
                "{} version --check timed out after {timeout:?}",
                binary.display()
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn write_candidate_manifest(candidate_dir: &Path, version: &str) -> Result<()> {
    let binary = candidate_dir.join("wrq");
    ensure!(binary.is_file(), "release bundle missing `wrq` binary");
    let output = run_version_check(&binary, Duration::from_secs(10))?;
    ensure!(
        output.status.success(),
        "release binary `wrq version --check` failed with {}",
        output.status
    );
    let info: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    let protocol = info
        .get("protocol")
        .and_then(serde_json::Value::as_u64)
        .context("missing protocol in `wrq version --check`")?;
    let ledger_schema = info
        .get("ledger_schema")
        .and_then(serde_json::Value::as_u64)
        .context("missing ledger_schema in `wrq version --check`")?;
    let manifest = format!(
        "version = \"{version}\"\nprotocol = {protocol}\nledger_schema = {ledger_schema}\n"
    );
    fs::write(candidate_dir.join("manifest.toml"), manifest)?;
    Ok(())
}

fn find_asset_url<'a>(release: &'a ReleaseInfo, asset_name: &str) -> Result<&'a str> {
    release
        .assets
        .iter()
        .find(|(name, _)| name == asset_name)
        .map(|(_, url)| url.as_str())
        .with_context(|| format!("GitHub release {} missing asset {asset_name}", release.tag))
}

fn fetch_verified_bundle(release: &ReleaseInfo, arch: &str) -> Result<Vec<u8>> {
    let asset_name = server_bundle_name(&release.tag, arch)?;
    let asset_url = find_asset_url(release, &asset_name)?;
    let sums_url = find_asset_url(release, "SHA256SUMS")?;
    let sums_bytes = http_get_asset(sums_url, API_TIMEOUT, CHECKSUMS_CAP_BYTES)?;
    let expected_hash = lookup_sha256(&String::from_utf8(sums_bytes)?, &asset_name)?;
    let bundle_bytes = http_get_asset(asset_url, DOWNLOAD_TIMEOUT, BUNDLE_CAP_BYTES)?;
    let actual_hash = sha256_hex(&bundle_bytes);
    ensure!(
        actual_hash == expected_hash,
        "SHA-256 mismatch for {asset_name}: expected {expected_hash}, got {actual_hash}"
    );
    Ok(bundle_bytes)
}

fn synthetic_job(root: &Path, id: &str, build: &VersionBuild, repository: &str) -> Result<Job> {
    let now = crate::service::now();
    let job: Job = serde_json::from_value(serde_json::json!({
        "id": id,
        "source": Source {
            project: "wrq".into(),
            worktree: root.display().to_string(),
            agent: None,
            branch: None,
            repository: Some(repository.to_owned()),
            owner: None,
        },
        "name": "runner-version",
        "job_file": "",
        "args": build.args(),
        "tree": root.join("archives").join(id),
        "phase": Phase::Ended,
        "outcome": Outcome::Passed,
        "submitted_at": wrq_core::UnixMillis::from_millis(now).to_utc_text(),
        "ended_at": wrq_core::UnixMillis::from_millis(now).to_utc_text(),
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until":"1970-01-01T00:00:00.000Z"
    }))?;
    Ok(job)
}

/// Unpack a verified `wrqd` release `.tar.gz` bundle into `<root>/versions/<version>/`, write its
/// verified `manifest.toml`, and atomically publish it for the launcher on restart.
pub(crate) fn install_verified_bundle(root: &Path, version: &str, tar_gz: &[u8]) -> Result<()> {
    install_verified_bundle_with_mode(root, version, tar_gz, None)
}

/// Unpack a verified `wrqd` release `.tar.gz` bundle into `<root>/versions/<version>/` with the
/// staged marker and cached `bundle-<arch>.tar.gz` written atomically before the directory rename.
pub(crate) fn install_staged_bundle(
    root: &Path,
    version: &str,
    arch: &str,
    tar_gz: &[u8],
) -> Result<()> {
    install_verified_bundle_with_mode(root, version, tar_gz, Some(arch))
}

fn install_verified_bundle_with_mode(
    root: &Path,
    version: &str,
    tar_gz: &[u8],
    staged_arch: Option<&str>,
) -> Result<()> {
    ensure!(
        wrq_core::is_runner_version(version),
        "invalid runner version: {version}"
    );
    let versions_dir = root.join("versions");
    fs::create_dir_all(&versions_dir)?;
    let target_dir = versions_dir.join(version);
    if staged_arch.is_none()
        && target_dir.is_dir()
        && !target_dir.join(crate::switch::FAILED).exists()
        && crate::handover::check_version_layout(root, version).is_ok()
    {
        return Ok(());
    }
    let temp = tempfile::Builder::new()
        .prefix(".stage-update-")
        .tempdir_in(&versions_dir)?;
    unpack_release_bundle(tar_gz, temp.path())?;
    write_candidate_manifest(temp.path(), version)?;
    if let Some(arch) = staged_arch {
        fs::write(temp.path().join(format!("bundle-{arch}.tar.gz")), tar_gz)?;
        fs::write(
            temp.path().join(crate::switch::FAILED),
            "staged: not yet applied\n",
        )?;
    }
    let backup_dir = target_dir
        .exists()
        .then(|| versions_dir.join(format!(".replace-{version}-{}", uuid::Uuid::new_v4())));
    if let Some(backup) = &backup_dir {
        fs::rename(&target_dir, backup)?;
    }
    let staged_path = temp.keep();
    if let Err(error) = fs::rename(&staged_path, &target_dir) {
        let _removed = fs::remove_dir_all(&staged_path);
        if let Some(backup) = &backup_dir {
            let _restored = fs::rename(backup, &target_dir);
        }
        return Err(error.into());
    }
    if let Some(backup) = &backup_dir {
        let _removed = fs::remove_dir_all(backup);
    }
    crate::handover::check_version_layout(root, version)?;
    Ok(())
}

/// Download and SHA-256-verify the release bundle bytes for `config` and `arch`, checking that the
/// latest release commit matches `expected_commit`.
pub(crate) fn fetch_verified_bundle_for_commit(
    config: &UpdateConfig,
    expected_commit: &str,
    arch: &str,
) -> Result<Vec<u8>> {
    let release = latest_release(config)?;
    ensure!(
        release.commit == expected_commit,
        "GitHub latest release commit {} does not match requested {}",
        release.commit,
        expected_commit
    );
    fetch_verified_bundle(&release, arch)
}

/// Download, verify, and unpack the GitHub Release server bundle into
/// `<root>/attempts/<id>/outputs/candidate/`, returning a synthetic ended `Job` for
/// `finish_candidate` to validate and atomically stage into `<root>/versions/<version>`.
pub(crate) fn stage_release_candidate(
    root: &Path,
    id: &str,
    build: &VersionBuild,
    config: &UpdateConfig,
) -> Result<Job> {
    stage_release_candidate_for_arch(root, id, build, config, std::env::consts::ARCH)
}

pub(crate) fn stage_release_candidate_for_arch(
    root: &Path,
    id: &str,
    build: &VersionBuild,
    config: &UpdateConfig,
    arch: &str,
) -> Result<Job> {
    let release = latest_release(config)?;
    ensure!(
        release.commit == build.commit(),
        "GitHub latest release commit {} does not match requested {}",
        release.commit,
        build.commit()
    );
    let bundle_bytes = fetch_verified_bundle(&release, arch)?;
    let candidate_dir = root
        .join("attempts")
        .join(id)
        .join("outputs")
        .join("candidate");
    if candidate_dir.try_exists()? {
        fs::remove_dir_all(&candidate_dir)?;
    }
    fs::create_dir_all(&candidate_dir)?;
    unpack_release_bundle(&bundle_bytes, &candidate_dir)?;
    write_candidate_manifest(&candidate_dir, build.version())?;
    synthetic_job(root, id, build, &config.repository)
}

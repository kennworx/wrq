//! Read the configured branch head and its gate evidence, without submitting a job.
use anyhow::{ensure, Context, Result};
use url::Url;
use wrq_core::UpdateConfig;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    Green,
    Red,
    Pending,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Check {
    UpToDate,
    Newer { commit: String, gate: Gate },
    Failed { reason: String },
}

impl std::fmt::Display for Check {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UpToDate => out.write_str("up to date"),
            Self::Newer { commit, gate } => {
                let gate = match gate {
                    Gate::Green => "green",
                    Gate::Red => "red",
                    Gate::Pending => "pending",
                    Gate::Unknown => "unknown",
                };
                write!(out, "newer: {commit}, gate {gate}")
            }
            Self::Failed { reason } => write!(out, "check failed: {reason}"),
        }
    }
}

pub(crate) fn valid_commit(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn check(config: &UpdateConfig, running: &str) -> Check {
    read(config, running).unwrap_or_else(|error| Check::Failed {
        reason: error.to_string(),
    })
}

pub(crate) fn repository_api(repository: &str) -> Result<Url> {
    let mut url = Url::parse(repository).context("invalid update repository URL")?;
    let loopback_fixture =
        cfg!(test) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
    ensure!(
        (url.scheme() == "https" || loopback_fixture)
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "update repository must be HTTPS without credentials"
    );
    let path = url.path().trim_end_matches('/').trim_start_matches('/');
    let repo = path.strip_suffix(".git").unwrap_or(path);
    ensure!(
        repo.split('/').count() == 2
            && repo.split('/').all(|part| !part.is_empty())
            && repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)),
        "update repository URL must name an owner and repository"
    );
    url.set_path(&format!("/api/v1/repos/{repo}"));
    Ok(url)
}

fn metadata(url: &str, token_file: &std::path::Path) -> Result<serde_json::Value> {
    use std::io::Read;
    let token = crate::forgejo::read_token(token_file)?;
    let response = crate::http_tls::agent_builder()
        .timeout(std::time::Duration::from_secs(2))
        .redirects(0)
        .build()
        .get(url)
        .set("Authorization", &format!("token {token}"))
        .call()
        .map_err(|_| anyhow::anyhow!("Forgejo metadata request failed"))?;
    let mut body = Vec::new();
    response
        .into_reader()
        .take(262_145)
        .read_to_end(&mut body)?;
    ensure!(
        body.len() <= 262_144,
        "Forgejo update metadata exceeds 256 KiB"
    );
    Ok(serde_json::from_slice(&body)?)
}

pub(crate) fn candidate_release(config: &UpdateConfig, commit: &str) -> Result<String> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    if config.source == wrq_core::UpdateSource::GithubRelease {
        return crate::github_release::candidate_release(config, commit);
    }
    let metadata = |route: &str, sha: &str| {
        let repo = repository_api(&config.repository)?;
        metadata(&format!("{repo}/git/{route}/{sha}"), &config.token_file)
    };
    let tree = metadata("trees", commit)?;
    ensure!(
        tree["sha"].as_str() == Some(commit),
        "Forgejo returned a different tree"
    );
    let entry = tree["tree"]
        .as_array()
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry["path"] == "Cargo.toml" && entry["type"] == "blob")
        })
        .context("commit has no workspace Cargo.toml")?;
    let blob = entry["sha"]
        .as_str()
        .filter(|sha| valid_commit(sha))
        .context("invalid Cargo.toml blob identity")?;
    ensure!(
        entry["size"].as_u64().is_some_and(|size| size <= 65536),
        "Cargo.toml exceeds 64 KiB"
    );
    let reply = metadata("blobs", blob)?;
    let content = reply["content"]
        .as_str()
        .filter(|text| text.len() <= 90000)
        .context("invalid Cargo.toml blob content")?;
    let text = String::from_utf8(STANDARD.decode(content)?)?;
    let manifest: toml::Value = toml::from_str(&text)?;
    Ok(manifest
        .get("workspace")
        .and_then(|v| v.get("package"))
        .and_then(|v| v.get("version"))
        .and_then(toml::Value::as_str)
        .context("missing workspace.package.version")?
        .to_owned())
}

fn read(config: &UpdateConfig, running: &str) -> Result<Check> {
    if config.source == wrq_core::UpdateSource::GithubRelease {
        return crate::github_release::check_release(config, running);
    }
    let current = wrq_core::version_commit(running)
        .filter(|sha| {
            sha.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .context("current runner commit is unknown")?;
    let repo = repository_api(&config.repository)?;
    let mut branch = repo.clone();
    branch
        .path_segments_mut()
        .ok()
        .context("invalid Forgejo branch URL")?
        .extend(["branches", &config.branch]);
    let head = metadata(branch.as_str(), &config.token_file)?;
    let commit = head
        .pointer("/commit/id")
        .and_then(serde_json::Value::as_str)
        .filter(|sha| valid_commit(sha))
        .context("Forgejo branch has no valid commit")?;
    if commit.starts_with(current) {
        return Ok(Check::UpToDate);
    }
    let mut status = repo;
    status
        .path_segments_mut()
        .ok()
        .context("invalid Forgejo status URL")?
        .extend(["commits", commit, "status"]);
    let gate = read_gate(&mut status, config, commit).unwrap_or(Gate::Unknown);
    Ok(Check::Newer {
        commit: commit.into(),
        gate,
    })
}

fn read_gate(url: &mut Url, config: &UpdateConfig, commit: &str) -> Option<Gate> {
    const MAX_PAGES: u8 = 4;
    for page in 1..=MAX_PAGES {
        url.set_query(Some(&format!("page={page}&limit=30")));
        let reply = metadata(url.as_str(), &config.token_file).ok()?;
        // Forgejo resolves named refs before literal SHAs on the combined status route.
        if reply.get("sha").and_then(serde_json::Value::as_str) != Some(commit) {
            return None;
        }
        let statuses = reply.get("statuses")?.as_array()?;
        if let Some(gate) = gate_state(statuses, &config.gate_context) {
            return Some(gate);
        }
        // The body's total_count counts only this page.
        if statuses.is_empty() {
            break;
        }
    }
    None
}

fn gate_state(statuses: &[serde_json::Value], context: &str) -> Option<Gate> {
    let mut matching = statuses.iter().filter(|status| {
        status.get("context").and_then(serde_json::Value::as_str) == Some(context)
    });
    let status = matching
        .next()?
        .get("status")
        .and_then(serde_json::Value::as_str);
    if matching.next().is_some() {
        return Some(Gate::Unknown);
    }
    Some(match status {
        Some("success") => Gate::Green,
        Some("failure" | "error") => Gate::Red,
        Some("pending") => Gate::Pending,
        _ => Gate::Unknown,
    })
}

#[cfg(test)]
#[path = "tests/update_check_tests.rs"]
pub(crate) mod tests;

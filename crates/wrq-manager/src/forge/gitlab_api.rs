//! GitLab REST API v4 client for conditional polling, ephemeral runner creation, job status
//! reads, and runner cleanup.
//!
//! Uses `PRIVATE-TOKEN` authentication, `ETag` caching, RFC 5988 `Link` pagination with
//! same-origin guards, and `Retry-After` / `RateLimit-Reset` rate-limit backoff.

use anyhow::{Context, Result};
use std::{
    collections::VecDeque,
    io::Read,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

const MAX_PAGES: usize = 100;
const MAX_BODY: u64 = 2 * 1024 * 1024;
const LIMIT_FALLBACK: Duration = Duration::from_secs(60);

/// Percent-encode a GitLab project or group path (`group/sub/project` -> `group%2Fsub%2Fproject`).
pub(crate) fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 8);
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[derive(Default)]
pub(super) struct Api {
    token: String,
    pages: VecDeque<(Url, Page)>,
    backoff: Option<(tokio::time::Instant, Duration)>,
}

#[derive(Clone)]
struct Page {
    etag: Option<String>,
    body: Arc<[u8]>,
    next: Option<Url>,
}

pub(super) struct Poll<'a> {
    api: &'a mut Api,
    base: Url,
    agent: ureq::Agent,
    requests: usize,
}

impl Api {
    pub(super) fn poll(&mut self, base: &str, token: String) -> Result<Poll<'_>> {
        if token != self.token {
            *self = Self {
                token,
                ..Self::default()
            };
        }
        Ok(Poll {
            api: self,
            base: Url::parse(&format!("{}/", base.trim_end_matches('/')))
                .context("invalid GitLab API URL")?,
            agent: crate::http_tls::agent_builder()
                .timeout(Duration::from_secs(5))
                .redirects(0)
                .build(),
            requests: 0,
        })
    }
}

impl Poll<'_> {
    pub(super) fn pages<T: serde::de::DeserializeOwned>(&mut self, route: &str) -> Result<Vec<T>> {
        let first = self.base.join(route.trim_start_matches('/'))?;
        let mut next = Some(first.clone());
        let mut result = Vec::new();
        while let Some(url) = next.take() {
            anyhow::ensure!(
                url.path() == first.path(),
                "GitLab pagination link leaves the requested endpoint"
            );
            let page = self.page(&url)?;
            let decoded: Vec<T> = serde_json::from_slice(&page.body)
                .map_err(|_decode| anyhow::anyhow!("invalid GitLab response"))?;
            result.extend(decoded);
            next.clone_from(&page.next);
            let cache = &mut self.api.pages;
            cache.retain(|(key, _)| *key != url);
            if page.etag.is_some() {
                if cache.len() == MAX_PAGES {
                    drop(cache.pop_front());
                }
                cache.push_back((url, page));
            }
        }
        Ok(result)
    }

    fn page(&mut self, url: &Url) -> Result<Page> {
        if let Some((received, delay)) = self.api.backoff {
            let remaining = delay.saturating_sub(received.elapsed());
            anyhow::ensure!(
                remaining.is_zero(),
                "GitLab API rate limited (retry in {:.1}s)",
                remaining.as_secs_f64()
            );
        }
        anyhow::ensure!(
            self.requests < MAX_PAGES,
            "GitLab poll exceeded {MAX_PAGES} pages"
        );
        self.requests += 1;
        let cached = self
            .api
            .pages
            .iter()
            .find_map(|(key, page)| (key == url).then_some(page));
        let mut request = self
            .agent
            .get(url.as_str())
            .set("Accept", "application/json")
            .set("User-Agent", "wrq")
            .set("PRIVATE-TOKEN", &self.api.token);
        if let Some(etag) = cached.and_then(|page| page.etag.as_deref()) {
            request = request.set("If-None-Match", etag);
        }
        let response = match request.call() {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(ureq::Error::Transport(_)) => anyhow::bail!("GitLab API request failed"),
        };
        let status = response.status();
        let links = response.all("Link");
        if status == 304 {
            let mut page = cached
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("GitLab returned 304 without a cached page"))?;
            if !links.is_empty() {
                page.next = next_link(&self.base, url, &links)?;
            }
            return Ok(page);
        }
        if status == 429 {
            let delay = retry_delay(&response);
            self.api.backoff = Some((wrq_runner::clock::instant(), delay));
            anyhow::bail!("GitLab API rate limited (HTTP {status})");
        }
        anyhow::ensure!(status == 200, "GitLab API returned HTTP {status}");
        let etag = response.header("ETag").map(str::to_owned);
        let next = next_link(&self.base, url, &links)?;
        let body = read_body(response)?;
        Ok(Page {
            etag,
            body: body.into(),
            next,
        })
    }
}

fn read_body(response: ureq::Response) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_BODY + 1)
        .read_to_end(&mut body)
        .context("read GitLab API response")?;
    anyhow::ensure!(
        body.len() as u64 <= MAX_BODY,
        "GitLab API response exceeded {MAX_BODY} bytes"
    );
    Ok(body)
}

fn retry_delay(response: &ureq::Response) -> Duration {
    if let Some(seconds) = response
        .header("Retry-After")
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        return Duration::from_secs(seconds.max(1));
    }
    if let Some(reset) = response
        .header("RateLimit-Reset")
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        // This forge compares whole epoch seconds. Keep the header's full numeric range.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        return Duration::from_secs(reset)
            .saturating_sub(Duration::from_secs(now))
            .max(Duration::from_secs(1));
    }
    LIMIT_FALLBACK
}

fn next_link(base: &Url, current: &Url, headers: &[&str]) -> Result<Option<Url>> {
    for header in headers {
        for part in header.split(',') {
            let mut segments = part.split(';');
            let Some(target) = segments
                .next()
                .map(str::trim)
                .and_then(|s| s.strip_prefix('<'))
                .and_then(|s| s.strip_suffix('>'))
            else {
                continue;
            };
            let is_next = segments.any(|param| {
                let trimmed = param.trim();
                trimmed == r#"rel="next""# || trimmed == "rel=next"
            });
            if is_next {
                let next = current
                    .join(target)
                    .map_err(|_parse| anyhow::anyhow!("invalid GitLab pagination URL"))?;
                anyhow::ensure!(
                    next.origin() == base.origin()
                        && next.path().starts_with(base.path())
                        && next.username().is_empty()
                        && next.password().is_none()
                        && next.fragment().is_none(),
                    "GitLab pagination link leaves the configured API"
                );
                return Ok(Some(next));
            }
        }
    }
    Ok(None)
}

/// Ephemeral GitLab runner authentication token returned by `POST /user/runners`.
/// Never prints the runner token in `Debug` output.
pub(crate) struct GitlabRunnerToken {
    /// GitLab's numeric runner ID, used for verification and cleanup.
    pub(crate) runner_id: u64,
    /// Ephemeral `glrt-...` runner authentication token.
    pub(crate) token: String,
}

impl std::fmt::Debug for GitlabRunnerToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitlabRunnerToken")
            .field("runner_id", &self.runner_id)
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Runner metadata nested inside a GitLab job status response.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct GitlabJobRunner {
    /// Numeric runner ID that ran the job.
    pub(crate) id: u64,
}

/// Observed status of one GitLab CI job.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct GitlabJobStatus {
    /// GitLab's numeric job ID.
    pub(crate) id: u64,
    /// `created`, `pending`, `running`, `success`, `failed`, `canceled`, `skipped`, etc.
    pub(crate) status: String,
    /// Runner that claimed the job, if assigned.
    pub(crate) runner: Option<GitlabJobRunner>,
}

fn api_agent() -> ureq::Agent {
    crate::http_tls::agent_builder()
        .timeout(Duration::from_secs(10))
        .redirects(0)
        .build()
}

fn api_url(base: &str, route: &str) -> Result<String> {
    let base = Url::parse(&format!("{}/", base.trim_end_matches('/')))
        .context("invalid GitLab API URL")?;
    Ok(base.join(route.trim_start_matches('/'))?.to_string())
}

/// Create one ephemeral project runner via `POST /api/v4/user/runners`.
pub(crate) fn create_runner(
    base: &str,
    token: &str,
    project_id: u64,
    description: &str,
    tag_list: &[String],
    maximum_timeout: Duration,
) -> Result<GitlabRunnerToken> {
    #[derive(serde::Deserialize)]
    struct Reply {
        id: u64,
        token: String,
    }

    let url = api_url(base, "/user/runners")?;
    let body = serde_json::json!({
        "runner_type": "project_type",
        "project_id": project_id,
        "description": description,
        "tag_list": tag_list,
        "run_untagged": false,
        "locked": true,
        "maximum_timeout": maximum_timeout.max(Duration::from_secs(600)).as_secs(),
    });
    let payload = serde_json::to_vec(&body).context("encode GitLab create runner body")?;
    let response = match api_agent()
        .post(&url)
        .set("Accept", "application/json")
        .set("Content-Type", "application/json")
        .set("User-Agent", "wrq")
        .set("PRIVATE-TOKEN", token)
        .send_bytes(&payload)
    {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(_)) => anyhow::bail!("GitLab create runner request failed"),
    };
    let status = response.status();
    anyhow::ensure!(status == 201, "GitLab create runner returned HTTP {status}");
    let reply: Reply = serde_json::from_slice(&read_body(response)?)
        .map_err(|_decode| anyhow::anyhow!("invalid GitLab create runner response"))?;
    anyhow::ensure!(
        !reply.token.is_empty(),
        "GitLab returned empty runner token"
    );
    Ok(GitlabRunnerToken {
        runner_id: reply.id,
        token: reply.token,
    })
}

/// Read one GitLab CI job's status via `GET /projects/{encoded_project}/jobs/{job_id}`.
pub(crate) fn get_job(
    base: &str,
    token: &str,
    project_path: &str,
    job_id: u64,
) -> Result<GitlabJobStatus> {
    let encoded = encode_path(project_path);
    let url = api_url(base, &format!("/projects/{encoded}/jobs/{job_id}"))?;
    let response = match api_agent()
        .get(&url)
        .set("Accept", "application/json")
        .set("User-Agent", "wrq")
        .set("PRIVATE-TOKEN", token)
        .call()
    {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(_)) => anyhow::bail!("GitLab job status request failed"),
    };
    let status = response.status();
    anyhow::ensure!(status == 200, "GitLab job status returned HTTP {status}");
    serde_json::from_slice(&read_body(response)?)
        .map_err(|_decode| anyhow::anyhow!("invalid GitLab job status response"))
}

/// Remove an ephemeral runner via `DELETE /runners/{runner_id}`.
/// Returns `Ok(true)` when removed or already gone (`200`/`204`/`404`), `Ok(false)` on conflict (`409`/`422`).
pub(crate) fn delete_runner(base: &str, token: &str, runner_id: u64) -> Result<bool> {
    let url = api_url(base, &format!("/runners/{runner_id}"))?;
    let response = match api_agent()
        .delete(&url)
        .set("Accept", "application/json")
        .set("User-Agent", "wrq")
        .set("PRIVATE-TOKEN", token)
        .call()
    {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(_)) => anyhow::bail!("GitLab delete runner request failed"),
    };
    match response.status() {
        200 | 204 | 404 => Ok(true),
        409 | 422 => Ok(false),
        other => anyhow::bail!("GitLab delete runner returned HTTP {other}"),
    }
}

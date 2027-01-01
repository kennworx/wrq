//! Conditional reads and rate limits scoped to one GitHub poller and credential.
//! Registration and claim checks use fresh responses without shared page state.
use anyhow::{Context, Result};
use std::{
    any::Any,
    collections::VecDeque,
    io::Read,
    sync::{Arc, LazyLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::Url;

const MAX_PAGES: usize = 500;
const MAX_BODY: u64 = 2 * 1024 * 1024;
const LIMIT_FALLBACK: Duration = Duration::from_secs(60);

static POLL_AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    crate::forge::poll_http::agent_builder()
        .timeout(Duration::from_secs(3))
        .redirects(0)
        .build()
});

#[derive(Default)]
pub(super) struct Api {
    token: String,
    pages: VecDeque<(Url, Page)>,
    backoff: Option<Backoff>,
}

struct Backoff {
    received: tokio::time::Instant,
    delay: Duration,
    status: u16,
}

impl Backoff {
    fn check(&self) -> Result<()> {
        let remaining = self.delay.saturating_sub(self.received.elapsed());
        if remaining.is_zero() {
            return Ok(());
        }
        // Keep the original poll problem visible without logging a new countdown each poll.
        anyhow::ensure!(self.status != 401, "GitHub API HTTP 401");
        anyhow::bail!(
            "GitHub API rate limited (retry in {:.1}s)",
            remaining.as_secs_f64()
        )
    }
}

struct Page {
    etag: String,
    // All response types share one eviction limit. A validator is usable only
    // for the type that decoded the page, even if a Link reuses another URL.
    data: Arc<dyn Any + Send + Sync>,
    next: Option<Url>,
}

pub(super) struct Poll<'a> {
    api: &'a mut Api,
    base: Url,
    requests: usize,
}

impl Api {
    pub(super) fn poll(&mut self, base: &str, token: &str) -> Result<Poll<'_>> {
        if token != self.token {
            *self = Self {
                token: token.to_owned(),
                ..Self::default()
            };
        }
        Ok(Poll {
            api: self,
            base: Url::parse(&format!("{base}/")).context("invalid GitHub API URL")?,
            requests: 0,
        })
    }
}

impl Poll<'_> {
    pub(super) fn pages<T: serde::de::DeserializeOwned + Send + Sync + 'static>(
        &mut self,
        route: &str,
        attempt_alias: Option<&str>,
    ) -> Result<Vec<Arc<T>>> {
        let first = self.base.join(route.trim_start_matches('/'))?;
        let alias = attempt_alias
            .map(|alias| self.base.join(alias.trim_start_matches('/')))
            .transpose()?;
        let mut next = Some(first.clone());
        let mut result = Vec::new();
        while let Some(url) = next.take() {
            // Keep both fresh and cached next links on the same run attempt.
            anyhow::ensure!(
                alias
                    .as_ref()
                    .is_none_or(|alias| url.path() == first.path() || url.path() == alias.path()),
                "GitHub job pagination link leaves the observed attempt"
            );
            let (data, following) = self.page(url)?;
            result.push(data);
            next = following;
        }
        Ok(result)
    }

    fn page<T: serde::de::DeserializeOwned + Send + Sync + 'static>(
        &mut self,
        url: Url,
    ) -> Result<(Arc<T>, Option<Url>)> {
        let cached = self
            .api
            .pages
            .iter()
            .position(|(key, page)| *key == url && page.data.is::<T>());
        let (response, mut next) = self.request(&url, cached)?;
        let cache = &mut self.api.pages;
        let (data, etag) = if response.status() == 304 {
            let (data, etag, following) = cached
                .and_then(|index| cache.remove(index))
                .and_then(|(_, page)| Some((page.data.downcast::<T>().ok()?, page.etag, page.next)))
                .context("GitHub returned 304 without a cached page")?;
            if response.header("Link").is_none() {
                next = following;
            }
            (data, Some(etag))
        } else {
            let etag = response.header("ETag").map(str::to_owned);
            let data = serde_json::from_slice(&read_body(response)?)
                .map_err(|_decode| anyhow::anyhow!("invalid GitHub response"))?;
            // Replace the previous page only after decoding succeeds.
            if let Some(index) = cached {
                drop(cache.remove(index));
            }
            (Arc::new(data), etag)
        };
        if let Some(etag) = etag {
            if cache.len() == MAX_PAGES {
                drop(cache.pop_front());
            }
            let page = Page {
                etag,
                data: data.clone(),
                next: next.clone(),
            };
            cache.push_back((url, page));
        }
        Ok((data, next))
    }

    fn request(
        &mut self,
        url: &Url,
        cached: Option<usize>,
    ) -> Result<(ureq::Response, Option<Url>)> {
        if let Some(backoff) = &self.api.backoff {
            backoff.check()?;
        }
        anyhow::ensure!(
            self.requests < MAX_PAGES,
            "GitHub poll exceeded {MAX_PAGES} pages"
        );
        self.requests += 1;
        let mut request = POLL_AGENT
            .get(url.as_str())
            .set("Accept", "application/vnd.github+json")
            .set("User-Agent", "wrq")
            .set("Authorization", &format!("Bearer {}", self.api.token));
        if let Some((_, page)) = cached.and_then(|index| self.api.pages.get(index)) {
            request = request.set("If-None-Match", &page.etag);
        }
        let response = match request.call() {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(ureq::Error::Transport(_)) => anyhow::bail!("GitHub API request failed"),
        };
        let status = response.status();
        let delay = retry_delay(&response);
        let backoff = |delay| Backoff {
            received: wrq_runner::clock::instant(),
            delay,
            status,
        };
        self.api.backoff = delay.map(backoff);
        if !matches!(status, 200 | 304) {
            if status == 403 && delay.is_none() {
                if secondary_limit(response) {
                    self.api.backoff = Some(backoff(LIMIT_FALLBACK));
                }
            } else {
                discard_body(response);
            }
            anyhow::bail!("GitHub API HTTP {status}");
        }
        let next = match next_link(&response, &self.base, url) {
            Ok(next) => next,
            Err(error) => {
                discard_body(response);
                return Err(error);
            }
        };
        Ok((response, next))
    }
}

// ureq pools bodyless 304s immediately, but streamed errors only after EOF. Keep
// the original HTTP or pagination error if draining fails or reaches the cap.
fn discard_body(response: ureq::Response) {
    if response
        .header("Connection")
        .is_some_and(|value| value.eq_ignore_ascii_case("close"))
    {
        return;
    }
    let mut body = response.into_reader().take(MAX_BODY + 1);
    let _drained = std::io::copy(&mut body, &mut std::io::sink());
}

fn read_body(response: ureq::Response) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX_BODY + 1)
        .read_to_end(&mut body)
        .map_err(|_read| anyhow::anyhow!("cannot read GitHub response"))?;
    anyhow::ensure!(body.len() as u64 <= MAX_BODY, "GitHub API page too large");
    Ok(body)
}

fn secondary_limit(response: ureq::Response) -> bool {
    #[derive(serde::Deserialize)]
    struct Failure {
        message: String,
    }

    read_body(response).is_ok_and(|body| {
        serde_json::from_slice::<Failure>(&body).is_ok_and(|failure| {
            failure
                .message
                .to_ascii_lowercase()
                .contains("secondary rate limit")
        })
    })
}

fn retry_delay(response: &ureq::Response) -> Option<Duration> {
    let number = |header| {
        response
            .header(header)
            .and_then(|text| text.parse::<u64>().ok())
    };
    let primary = (number("X-RateLimit-Remaining") == Some(0)).then(|| {
        // Interpret the wire epoch in seconds without rounding the local clock to milliseconds.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        number("X-RateLimit-Reset")
            .map(Duration::from_secs)
            .and_then(|reset| reset.checked_sub(now))
            .unwrap_or(LIMIT_FALLBACK)
    });
    let secondary = number("Retry-After")
        .map(Duration::from_secs)
        .or_else(|| (response.status() == 429 && primary.is_none()).then_some(LIMIT_FALLBACK));
    // A rejected credential is unlikely to work on the next poll. Api::poll
    // discards this delay on rotation, just like the credential's validators.
    let rejected = (response.status() == 401).then_some(LIMIT_FALLBACK);
    primary.max(secondary).max(rejected)
}

fn next_link(response: &ureq::Response, base: &Url, current: &Url) -> Result<Option<Url>> {
    for header in response.all("Link") {
        for link in header.split(',') {
            let Some((target, params)) = link
                .trim()
                .strip_prefix('<')
                .and_then(|link| link.split_once('>'))
            else {
                anyhow::bail!("invalid GitHub pagination link")
            };
            if params
                .split(';')
                .map(str::trim)
                .any(|param| matches!(param, "rel=\"next\"" | "rel=next"))
            {
                let next = current
                    .join(target)
                    .map_err(|_parse| anyhow::anyhow!("invalid GitHub pagination URL"))?;
                anyhow::ensure!(
                    next.origin() == base.origin()
                        && next.path().starts_with(base.path())
                        && next.username().is_empty()
                        && next.password().is_none()
                        && next.fragment().is_none(),
                    "GitHub pagination link leaves the configured API"
                );
                return Ok(Some(next));
            }
        }
    }
    Ok(None)
}

/// Just-in-time GitHub Actions runner registration returned by `generate-jitconfig`.
/// Never prints the encoded bootstrap secret in `Debug` output.
pub(crate) struct JitConfig {
    /// GitHub's numeric runner ID, used for best-effort cleanup if container start fails.
    pub(crate) runner_id: u64,
    /// Ephemeral runner name registered on GitHub.
    pub(crate) runner_name: String,
    /// Base64-encoded JIT configuration passed to `./run.sh --jitconfig` via a transient file.
    pub(crate) encoded_jit_config: String,
}

impl std::fmt::Debug for JitConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JitConfig")
            .field("runner_id", &self.runner_id)
            .field("runner_name", &self.runner_name)
            .field("encoded_jit_config", &"<redacted>")
            .finish()
    }
}

/// Observed status and conclusion of one GitHub Actions workflow job.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct GithubJobStatus {
    /// GitHub's numeric job ID.
    pub(crate) id: u64,
    /// `queued`, `in_progress`, or `completed`.
    pub(crate) status: String,
    /// `success`, `failure`, `cancelled`, `timed_out`, `skipped`, etc.
    pub(crate) conclusion: Option<String>,
    /// Numeric runner ID that claimed the job, if assigned.
    pub(crate) runner_id: Option<u64>,
    /// Runner name that claimed the job, if assigned.
    pub(crate) runner_name: Option<String>,
}

fn api_agent() -> ureq::Agent {
    crate::http_tls::agent_builder()
        .timeout(Duration::from_secs(10))
        .redirects(0)
        .build()
}

fn api_url(base: &str, route: &str) -> Result<String> {
    let base = Url::parse(&format!("{}/", base.trim_end_matches('/')))
        .context("invalid GitHub API URL")?;
    Ok(base.join(route.trim_start_matches('/'))?.to_string())
}

fn registration_request(
    base: &str,
    token: &str,
    route: &str,
    method: &str,
) -> Result<ureq::Response> {
    let url = api_url(base, route)?;
    match api_agent()
        .request(method, &url)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28")
        .set("User-Agent", "wrq")
        .set("Authorization", &format!("Bearer {token}"))
        .call()
    {
        Ok(response) | Err(ureq::Error::Status(_, response)) => Ok(response),
        Err(ureq::Error::Transport(_)) => anyhow::bail!("GitHub runner request failed"),
    }
}

fn registration_response<T: serde::de::DeserializeOwned>(
    response: ureq::Response,
    expected: u16,
) -> Result<T> {
    let status = response.status();
    anyhow::ensure!(
        status == expected,
        "GitHub runner API returned HTTP {status}"
    );
    serde_json::from_slice(&read_body(response)?)
        .map_err(|_decode| anyhow::anyhow!("invalid GitHub runner response"))
}

/// Request the short-lived credential for manager-side configuration only.
pub(crate) fn registration_token(base: &str, token: &str, scope: &str) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct Reply {
        token: String,
    }

    let route = format!("{scope}/actions/runners/registration-token");
    let reply: Reply =
        registration_response(registration_request(base, token, &route, "POST")?, 201)?;
    anyhow::ensure!(
        !reply.token.is_empty() && reply.token.bytes().all(|b| b.is_ascii_graphic()),
        "invalid GitHub runner registration token"
    );
    Ok(reply.token)
}

/// The listener takes a group name, not the REST group's numeric ID.
pub(crate) fn runner_group_name(base: &str, token: &str, scope: &str, id: u64) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct Group {
        id: u64,
        name: String,
    }

    let route = format!("{scope}/actions/runner-groups/{id}");
    let group: Group =
        registration_response(registration_request(base, token, &route, "GET")?, 200)?;
    anyhow::ensure!(
        group.id == id && !group.name.trim().is_empty(),
        "unexpected GitHub runner group"
    );
    Ok(group.name)
}

#[derive(serde::Deserialize)]
struct RunnerLabel {
    name: String,
}

#[derive(serde::Deserialize)]
struct RegisteredRunner {
    id: u64,
    name: String,
    status: String,
    busy: bool,
    ephemeral: Option<bool>,
    runner_group_id: Option<u64>,
    labels: Vec<RunnerLabel>,
}

fn in_group(
    ci: &crate::github_launch::GithubCiRequest,
    token: &str,
    runner: &RegisteredRunner,
) -> Result<bool> {
    #[derive(serde::Deserialize)]
    struct Members {
        runners: Vec<Member>,
    }
    #[derive(serde::Deserialize)]
    struct Member {
        id: u64,
        name: String,
    }

    if let Some(id) = runner.runner_group_id {
        return Ok(id == ci.runner_group_id);
    }
    if ci.scope_prefix.starts_with("/repos/") {
        return Ok(ci.runner_group_id == 1);
    }
    // Older servers omit runner_group_id. A missing page isn't evidence of removal.
    let route = format!(
        "{}/actions/runner-groups/{}/runners?per_page=100",
        ci.scope_prefix, ci.runner_group_id
    );
    let members = Api::default()
        .poll(&ci.api_url, token)?
        .pages::<Members>(&route, Some(&route))?;
    anyhow::ensure!(
        members
            .iter()
            .flat_map(|page| &page.runners)
            .any(|m| m.id == runner.id && m.name == runner.name),
        "cannot confirm GitHub runner group membership"
    );
    Ok(true)
}

/// A 404 may mask missing permissions. Require an authenticated scope read before retirement.
fn confirm_absent(base: &str, token: &str, route: &str, name: &str) -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Matches {
        total_count: u64,
        runners: Vec<serde::de::IgnoredAny>,
    }

    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("name", name)
        .finish();
    let response = registration_request(base, token, &format!("{route}?{query}"), "GET")?;
    let found: Matches = registration_response(response, 200)?;
    anyhow::ensure!(
        found.total_count == 0 && found.runners.is_empty(),
        "cannot confirm missing GitHub runner"
    );
    Ok(())
}

/// Verify the registration is still ours and no previous listener is online.
pub(crate) fn runner_availability(
    ci: &crate::github_launch::GithubCiRequest,
    token: &str,
    id: u64,
    name: &str,
) -> Result<crate::forge::registration::Availability> {
    use crate::forge::registration::Availability;

    let route = format!("{}/actions/runners", ci.scope_prefix);
    let response = registration_request(&ci.api_url, token, &format!("{route}/{id}"), "GET")?;
    if response.status() == 404 {
        confirm_absent(&ci.api_url, token, &route, name)?;
        return Ok(Availability::Retired);
    }
    let mut runner: RegisteredRunner = registration_response(response, 200)?;
    anyhow::ensure!(
        runner.id == id && runner.name == name,
        "unexpected GitHub runner identity"
    );
    if runner.busy || runner.status == "online" {
        return Ok(Availability::Busy);
    }
    anyhow::ensure!(runner.status == "offline", "unknown GitHub runner status");
    let mut labels: Vec<_> = ci.labels.iter().collect();
    labels.sort_unstable();
    labels.dedup();
    runner.labels.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    if runner.ephemeral == Some(true)
        || !runner.labels.iter().map(|l| &l.name).eq(labels)
        || !in_group(ci, token, &runner)?
    {
        return Ok(Availability::Retired);
    }
    Ok(Availability::Ready)
}

/// Create one capacity-one JIT runner registration via `POST .../actions/runners/generate-jitconfig`.
pub(crate) fn generate_jitconfig(
    base: &str,
    token: &str,
    scope_prefix: &str,
    runner_name: &str,
    runner_group_id: u64,
    labels: &[String],
) -> Result<JitConfig> {
    #[derive(serde::Deserialize)]
    struct RunnerRef {
        id: u64,
        name: String,
    }
    #[derive(serde::Deserialize)]
    struct Reply {
        runner: RunnerRef,
        #[serde(default)]
        encoded_jit_config: String,
    }

    let url = api_url(
        base,
        &format!("{scope_prefix}/actions/runners/generate-jitconfig"),
    )?;
    let body = serde_json::json!({
        "name": runner_name,
        "runner_group_id": runner_group_id,
        "labels": labels,
        "work_folder": "_work",
    });
    let payload = serde_json::to_vec(&body).context("encode GitHub generate-jitconfig body")?;
    let response = match api_agent()
        .post(&url)
        .set("Accept", "application/vnd.github+json")
        .set("Content-Type", "application/json")
        .set("X-GitHub-Api-Version", "2022-11-28")
        .set("User-Agent", "wrq")
        .set("Authorization", &format!("Bearer {token}"))
        .send_bytes(&payload)
    {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(_)) => {
            anyhow::bail!("GitHub generate-jitconfig request failed")
        }
    };
    let status = response.status();
    anyhow::ensure!(
        status == 201,
        "GitHub generate-jitconfig returned HTTP {status}"
    );
    let reply: Reply = serde_json::from_slice(&read_body(response)?)
        .map_err(|_decode| anyhow::anyhow!("invalid GitHub generate-jitconfig response"))?;
    anyhow::ensure!(
        reply.runner.id != 0 && reply.runner.name == runner_name,
        "GitHub returned an unexpected JIT runner identity"
    );
    if reply.encoded_jit_config.trim().is_empty() {
        let _removed = delete_runner(base, token, scope_prefix, reply.runner.id);
        anyhow::bail!("GitHub returned empty encoded_jit_config")
    }
    Ok(JitConfig {
        runner_id: reply.runner.id,
        runner_name: reply.runner.name,
        encoded_jit_config: reply.encoded_jit_config,
    })
}

/// Read one GitHub Actions job's status and conclusion via `GET /repos/{repo}/actions/jobs/{id}`.
pub(crate) fn get_job(base: &str, token: &str, repo: &str, job_id: u64) -> Result<GithubJobStatus> {
    let url = api_url(base, &format!("/repos/{repo}/actions/jobs/{job_id}"))?;
    let response = match api_agent()
        .get(&url)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28")
        .set("User-Agent", "wrq")
        .set("Authorization", &format!("Bearer {token}"))
        .call()
    {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(_)) => anyhow::bail!("GitHub job status request failed"),
    };
    let status = response.status();
    anyhow::ensure!(status == 200, "GitHub job status returned HTTP {status}");
    serde_json::from_slice(&read_body(response)?)
        .map_err(|_decode| anyhow::anyhow!("invalid GitHub job status response"))
}

/// Remove an unclaimed JIT runner via `DELETE .../actions/runners/{runner_id}`.
/// Returns `Ok(true)` when removed or already gone (`204`/`404`), `Ok(false)` when busy (`422`).
pub(crate) fn delete_runner(
    base: &str,
    token: &str,
    scope_prefix: &str,
    runner_id: u64,
) -> Result<bool> {
    let url = api_url(base, &format!("{scope_prefix}/actions/runners/{runner_id}"))?;
    let response = match api_agent()
        .delete(&url)
        .set("Accept", "application/vnd.github+json")
        .set("X-GitHub-Api-Version", "2022-11-28")
        .set("User-Agent", "wrq")
        .set("Authorization", &format!("Bearer {token}"))
        .call()
    {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(ureq::Error::Transport(_)) => anyhow::bail!("GitHub delete runner request failed"),
    };
    match response.status() {
        204 | 404 => Ok(true),
        422 => Ok(false),
        other => anyhow::bail!("GitHub delete runner returned HTTP {other}"),
    }
}

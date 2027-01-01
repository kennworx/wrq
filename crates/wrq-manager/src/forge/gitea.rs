//! Gitea Actions discovery and `ForgeAdapter` integration.
//! Each admission starts a one-job runner with a repository registration.
#[path = "gitea_launch.rs"]
pub(crate) mod launch;
use crate::forge_adapter::{ForgeAdapter, Pin, Provisioned, Waiting, WaitingJob};
use crate::forgejo_job::{sized_labels, JOB_NAME};
use crate::{ForgeSource, Source, State};
use anyhow::{Context, Result};
pub use launch::{idle_withdrawal, FencedUnclaimed, LaunchPlan, VerifiedClaim, Withdrawal};
use serde::Deserialize;
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use wrq_core::{GiteaConfig, JobId};

const PAGE_SIZE: usize = 50;
const MAX_PAGES: usize = 50;

static POLL_AGENT: LazyLock<ureq::Agent> = LazyLock::new(agent);

/// Gitea API settings, optionally carrying full validated `GiteaConfig` for coordinator intake.
#[derive(Clone, PartialEq, Eq)]
pub struct Gitea {
    api_url: String,
    token_file: PathBuf,
    config: Option<Arc<GiteaConfig>>,
}

#[derive(Deserialize)]
struct Page {
    total_count: usize,
    jobs: Vec<JobRecord>,
}

#[derive(Deserialize)]
struct JobRecord {
    id: u64,
    run_id: u64,
    name: String,
    labels: Option<Vec<String>>,
    head_sha: String,
    url: String,
}

/// A queued Gitea Actions job and the data supplied by the admin poll.
pub struct QueuedJob {
    /// Owner and repository derived from the API job URL.
    repository: String,
    /// The job's id (as its handle), requested labels, run id, name and queued commit.
    pub waiting: WaitingJob,
}

/// Metadata of a Gitea workflow run, looked up by the global run id, not its run number.
#[derive(Debug, Deserialize)]
pub struct RunMetadata {
    id: u64,
    /// The account returned as the run's actor, if present.
    pub actor: Option<Actor>,
    /// Gitea's event name.
    pub event: String,
    /// The full commit SHA.
    pub head_sha: String,
    /// The run number in the repository.
    pub run_number: u64,
    /// The title shown for the run.
    pub display_title: String,
    /// The browser URL for the run.
    pub html_url: String,
}

/// The actor identity supplied with a run.
#[derive(Debug, Deserialize)]
pub struct Actor {
    /// The account's Gitea login.
    pub login: String,
}

impl Gitea {
    /// Use a Gitea API base ending in `/api/v1` and a private API token file.
    pub fn new(api_url: &str, token_file: &Path) -> Self {
        Self {
            api_url: api_url.trim_end_matches('/').to_owned(),
            token_file: token_file.to_owned(),
            config: None,
        }
    }

    /// Construct a Gitea adapter from a validated host forge configuration.
    #[must_use]
    pub fn from_config(config: GiteaConfig) -> Self {
        Self {
            api_url: config.api_url.clone(),
            token_file: config.token_file.clone(),
            config: Some(Arc::new(config)),
        }
    }

    /// Find the host config (and optional pool pin) that owns a named Gitea forge.
    pub(crate) fn host_config_for<'a>(
        state: &'a State,
        name: &str,
    ) -> Option<(&'a wrq_core::HostConfig, Option<Pin>)> {
        match &state.pool {
            Some(pool) => pool.hosts.values().find_map(|host| {
                let config = host.ledger.config();
                config.forges.get(name)?.as_gitea()?;
                Some((config, Some((host.name.clone(), host.platform.clone()))))
            }),
            None => {
                let config = state.ledger.config();
                config.forges.get(name)?.as_gitea()?;
                Some((config, None))
            }
        }
    }

    fn token(&self) -> Result<String> {
        let token = crate::forge_token::read(&self.token_file, "Gitea")?;
        anyhow::ensure!(
            token.bytes().all(|byte| byte.is_ascii_graphic()),
            "invalid Gitea token"
        );
        Ok(token)
    }

    /// List observed queued jobs in API order. Only an empty first page with a zero total
    /// proves completeness: Gitea can clamp the limit and count a full page in a separate
    /// read. A matching count or an exhausted sequence of offsets cannot prove absence.
    pub fn queued_jobs(&self) -> Result<(Vec<QueuedJob>, bool)> {
        self.queued_with_token(&self.token()?)
    }

    fn queued_with_token(&self, token: &str) -> Result<(Vec<QueuedJob>, bool)> {
        let mut jobs = Vec::new();
        let mut seen = HashSet::new();
        let mut total = None;
        for page in 1..=MAX_PAGES {
            let response: Page = self.get(
                &POLL_AGENT,
                token,
                &format!("/admin/actions/jobs?status=queued&page={page}&limit={PAGE_SIZE}"),
            )?;
            let count_changed = total
                .replace(response.total_count)
                .is_some_and(|previous| previous != response.total_count);
            let before = jobs.len();
            let count = response.jobs.len();
            for job in response.jobs {
                if seen.insert(job.id) {
                    jobs.push(job.queued()?);
                }
            }
            if count_changed || jobs.len() - before != count {
                return Ok((jobs, false));
            }
            if jobs.len() >= response.total_count || count == 0 {
                let complete = page == 1 && count == 0 && response.total_count == 0;
                return Ok((jobs, complete));
            }
        }
        Ok((jobs, false))
    }

    fn get<T: serde::de::DeserializeOwned>(
        &self,
        agent: &ureq::Agent,
        token: &str,
        route: &str,
    ) -> Result<T> {
        decode(self.request(agent, token, "GET", route)?)
    }

    fn request(
        &self,
        agent: &ureq::Agent,
        token: &str,
        method: &str,
        route: &str,
    ) -> Result<ureq::Response> {
        response(
            agent
                .request(method, &format!("{}{route}", self.api_url))
                .set("Authorization", &format!("token {token}"))
                .call(),
        )
    }
}

fn response(result: Result<ureq::Response, ureq::Error>) -> Result<ureq::Response> {
    match result {
        Ok(response) | Err(ureq::Error::Status(_, response)) => Ok(response),
        Err(ureq::Error::Transport(_)) => anyhow::bail!("Gitea API request failed"),
    }
}

fn decode<T: serde::de::DeserializeOwned>(response: ureq::Response) -> Result<T> {
    anyhow::ensure!(
        response.status() == 200,
        "Gitea API HTTP {}",
        response.status()
    );
    // A JSON type error can quote response content, so don't forward it.
    serde_json::from_reader(response.into_reader())
        .map_err(|_error| anyhow::anyhow!("invalid Gitea response"))
}

fn agent() -> ureq::Agent {
    super::poll_http::agent_builder()
        .timeout(Duration::from_secs(3))
        .timeout_connect(Duration::from_secs(1))
        .redirects(0)
        .build()
}

impl JobRecord {
    fn queued(self) -> Result<QueuedJob> {
        Ok(QueuedJob {
            repository: repository(&self.url, self.id).context("invalid Gitea job URL")?,
            waiting: WaitingJob {
                handle: self.id.to_string(),
                labels: self.labels.unwrap_or_default(),
                repo_id: 0,
                run_id: self.run_id,
                name: self.name,
                head_sha: Some(self.head_sha),
                metadata: None,
            },
        })
    }
}

fn repository(url: &str, id: u64) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let segments: Vec<_> = url.path_segments()?.collect();
    let [.., "api", "v1", "repos", owner, repo, "actions", "jobs", job_id] = segments.as_slice()
    else {
        return None;
    };
    let valid = |name: &str| {
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    };
    (job_id.parse::<u64>() == Ok(id) && valid(owner) && valid(repo))
        .then(|| format!("{owner}/{repo}"))
}

impl QueuedJob {
    /// Owner and repository (`owner/name`).
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// Read a queued job's run metadata at the configured API origin, not the origin in its URL.
    pub fn run_metadata(&self, gitea: &Gitea) -> Result<RunMetadata> {
        let token = gitea.token()?;
        let run_id = self.waiting.run_id;
        let run: RunMetadata = gitea.get(
            &agent(),
            &token,
            &format!("/repos/{}/actions/runs/{run_id}", self.repository),
        )?;
        anyhow::ensure!(run.id == run_id, "Gitea run id mismatch");
        Ok(run)
    }
}

impl ForgeAdapter for Gitea {
    type Settings = Self;
    type PollCredentials = String;
    const NAME: &'static str = "Gitea";
    const INCOMPLETE_POLL: Option<&'static str> = Some("Gitea queued jobs poll incomplete");

    fn settings_for(state: &State, name: Option<&str>) -> Option<(Self, Option<Pin>)> {
        let name = name?;
        let (host, pin) = Self::host_config_for(state, name)?;
        let config = host.forges.get(name)?.as_gitea()?.clone();
        Some((Self::from_config(config), pin))
    }

    fn poll_interval(settings: &Self) -> Duration {
        settings
            .config
            .as_ref()
            .map_or(Duration::from_secs(2), |cfg| {
                crate::forge_adapter::poll_interval_from_secs(cfg.poll_interval_secs)
            })
    }

    fn poll_credentials(settings: &Self) -> Result<String> {
        settings.token()
    }

    fn poll_with_credentials(
        settings: &Self,
        token: &Self::PollCredentials,
    ) -> Result<(Waiting, bool)> {
        let (jobs, complete) = settings.queued_with_token(token)?;
        let waiting = jobs
            .into_iter()
            .map(|job| (job.repository, job.waiting))
            .collect();
        Ok((waiting, complete))
    }

    fn provision(
        settings: &Self,
        repository: &str,
        job: &WaitingJob,
    ) -> Result<Option<Provisioned>> {
        let Some(config) = settings.config.as_deref() else {
            anyhow::bail!("Gitea provision requires GiteaConfig")
        };
        if !job
            .labels
            .iter()
            .any(|label| label.eq_ignore_ascii_case(&config.job_label))
        {
            return Ok(None);
        }
        let cpu_values: Vec<u32> = config.cpu_values.iter().map(|n| n.get()).collect();
        let mem_values: Vec<u32> = config.memory_values_gib.iter().map(|n| n.get()).collect();
        let folded: Vec<String> = job
            .labels
            .iter()
            .map(|label| label.to_ascii_lowercase())
            .collect();
        let (mut profile, freeze_ready) = sized_labels(
            &folded,
            Some(&config.job_label.to_ascii_lowercase()),
            [&cpu_values, &mem_values],
            [config.default_cpus.get(), config.default_memory_gib.get()],
        )
        .map_err(anyhow::Error::msg)?;
        // Match LaunchPlan::plan_launch's default-floor rule so admission never under-allocates.
        profile.cpus = profile.cpus.max(config.default_cpus.get());
        profile.memory_mib = profile
            .memory_mib
            .max(u64::from(config.default_memory_gib.get()) * 1024);
        let job_id: u64 = job
            .handle
            .parse()
            .context("invalid Gitea job handle (expected numeric job ID)")?;
        let launch = launch::GiteaCiRequest::from_waiting(
            config,
            repository,
            job_id,
            job.run_id,
            job.labels.clone(),
            profile.cpus,
            profile.memory_mib,
        );
        let id = launch::GiteaCiRequest::wrq_id(job_id);
        let name = if job.name.is_empty() {
            JOB_NAME.to_owned()
        } else {
            job.name.clone()
        };
        let metadata = ForgeSource {
            forge: "gitea".into(),
            forge_name: None,
            repo_id: job.repo_id,
            run_id: job.run_id,
            project: repository.to_owned(),
            commit: job.head_sha.clone(),
            run: (job.run_id > 0).then_some(job.run_id),
            r#ref: None,
            branch: None,
            branch_checked: true,
            run_url: None,
            title: None,
            workflow_id: None,
            actor: None,
            event: None,
            resolved_repository: true,
        };
        Ok(Some(Provisioned {
            named: !job.name.is_empty(),
            freeze_ready,
            compose: launch.compose(),
            job_file: launch.named_job_file(&name),
            demand: launch.job_request(JobId::new(&id)),
            id,
            name,
            source: Source {
                project: repository.to_owned(),
                worktree: format!("gitea:{repository}"),
                agent: None,
                branch: None,
                repository: None,
                owner: None,
            },
            metadata,
            launch: None,
            github_launch: None,
            gitlab_launch: None,
            gitea_launch: Some(launch),
        }))
    }
}

/// Print queued jobs. A partial list is printed, but returns `false` so it cannot pass the check.
/// Credentials are read from disk and never printed in the check's diagnostics.
pub fn check(api_url: &str, token_file: &Path, out: &mut impl Write) -> Result<bool> {
    let (jobs, complete) = Gitea::new(api_url, token_file).queued_jobs()?;
    for job in &jobs {
        let repo = job.repository();
        let id = &job.waiting.handle;
        let run = job.waiting.run_id;
        let name = job.waiting.name.escape_debug();
        let labels = job.waiting.labels.join(", ");
        let labels = labels.escape_debug();
        let sha = job
            .waiting
            .head_sha
            .as_deref()
            .unwrap_or_default()
            .escape_debug();
        writeln!(out, "{repo} job {id} run {run} {name} [{labels}] {sha}")?;
    }
    let summary = if complete {
        format!("{} queued Gitea jobs", jobs.len())
    } else {
        format!(
            "{}: {} jobs listed",
            Gitea::INCOMPLETE_POLL.unwrap_or_default(),
            jobs.len()
        )
    };
    writeln!(out, "{summary}")?;
    Ok(complete)
}

#[cfg(test)]
#[path = "tests/gitea_tests.rs"]
mod tests;

//! GitHub Actions discovery, launch eligibility, and ForgeAdapter integration.
#[path = "github_api.rs"]
pub(crate) mod api;
#[cfg(test)]
#[path = "tests/github_tests.rs"]
mod tests;

use crate::forge_adapter::{ForgeAdapter, Pin, Provisioned, Waiting, WaitingJob};
use crate::forgejo_job::{sized_labels, JOB_NAME};
use crate::github_launch::GithubCiRequest;
use crate::{ForgeSource, Source, State};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    io::Write,
    sync::{Arc, LazyLock, Mutex},
};
use wrq_core::{
    GithubAuth, GithubConfig, GithubScope, JobId, JobKind, PoolAccept, PoolForgeSource,
    PoolJobSource,
};

static API_CACHE: LazyLock<Mutex<HashMap<String, Arc<Mutex<api::Api>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn cached_api(key: &str) -> Arc<Mutex<api::Api>> {
    let mut cache = API_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        cache
            .entry(key.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(api::Api::default()))),
    )
}

/// An explicit GitHub poller. Clones share their page cache and rate-limit deadline.
#[derive(Clone)]
pub struct Github {
    config: Arc<GithubConfig>,
    accept: Option<Arc<PoolAccept>>,
    api: Arc<Mutex<api::Api>>,
}

impl PartialEq for Github {
    fn eq(&self, other: &Self) -> bool {
        self.config == other.config && self.accept == other.accept
    }
}

/// A queued workflow job with policy and view metadata from the same poll.
#[derive(Debug)]
pub struct QueuedJob {
    /// The job's intake handle, labels and commit.
    pub waiting: WaitingJob,
    /// Verified API repository and run metadata, before any runner is started.
    pub source: ForgeSource,
    head_repository: Option<HeadRepository>,
    run_attempt: std::num::NonZeroU64,
    triggering_actor: Option<String>,
}

impl QueuedJob {
    /// Evaluate launch eligibility before reserving any capacity or registering a runner.
    /// This does not check the job's labels, size, or place in the forge's queue.
    pub fn launch_eligibility(&self, accept: Option<&PoolAccept>) -> Result<(), String> {
        let accept = accept.ok_or("no accept list")?;
        let head = self
            .head_repository
            .as_ref()
            .ok_or("missing head repository")?;
        if head.fork == Some(true) {
            return Err(format!("head repository {:?} is a fork", head.full_name));
        }
        if head.id != self.source.repo_id
            || !head.full_name.eq_ignore_ascii_case(&self.source.project)
        {
            return Err(format!(
                "head repository {:?} differs from {:?}",
                head.full_name, self.source.project
            ));
        }
        if head.fork.is_none() {
            return Err(format!(
                "head repository {:?} has no fork flag",
                head.full_name
            ));
        }
        let source = &self.source;
        let event = source.event.as_deref().ok_or("missing event")?;
        if event != "push" {
            return Err(format!("event {event:?} not accepted"));
        }
        for (what, value, list) in [
            ("event", Some(event), accept.events.as_deref()),
            ("actor", source.actor.as_deref(), accept.actors.as_deref()),
            (
                "branch",
                source.branch.as_deref(),
                accept.branches.as_deref(),
            ),
        ] {
            let value = value.ok_or_else(|| format!("missing {what}"))?;
            let matched = list.is_some_and(|list| {
                list.iter().any(|entry| {
                    if what == "actor" {
                        entry.eq_ignore_ascii_case(value)
                    } else {
                        entry == value
                    }
                })
            });
            if !matched {
                return Err(format!("{what} {value:?} not accepted"));
            }
        }
        self.check_rerun_actor(accept)?;
        let name = (!self.waiting.name.is_empty()).then_some(self.waiting.name.as_str());
        let facts = PoolJobSource {
            project: source.project.clone(),
            branch: source.branch.clone(),
            repository: None,
            forge: Some(PoolForgeSource {
                forge: source.forge.clone(),
                forge_name: source.forge_name.clone(),
                job_named: name.is_some(),
                repository: source.project.clone(),
                actor: source.actor.clone(),
                event: source.event.clone(),
                r#ref: source.r#ref.clone(),
            }),
        };
        accept
            .source_exclusion(JobKind::Container, true, name, Some(&facts))
            .map_or(Ok(()), |key| Err(format!("{key} does not match")))
    }

    fn check_rerun_actor(&self, accept: &PoolAccept) -> Result<(), String> {
        let initiator = self.triggering_actor.as_deref();
        match self.run_attempt.get() {
            1 if initiator.is_some_and(|init| {
                self.source
                    .actor
                    .as_deref()
                    .is_none_or(|actor| !init.eq_ignore_ascii_case(actor))
            }) =>
            {
                Err("first run actor and triggering actor differ".into())
            }
            1 => Ok(()),
            _ => {
                let login = initiator
                    .filter(|login| !login.is_empty())
                    .ok_or("missing rerun actor")?;
                if accept.actors.as_ref().is_some_and(|actors| {
                    actors.iter().any(|actor| actor.eq_ignore_ascii_case(login))
                }) {
                    Ok(())
                } else {
                    Err(format!("rerun actor {login:?} not accepted"))
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct OrgRepo {
    full_name: String,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    disabled: bool,
}

fn is_valid_org_repo(full_name: &str) -> bool {
    let Some((owner, name)) = full_name.split_once('/') else {
        return false;
    };
    !owner.is_empty()
        && !name.is_empty()
        && !name.contains('/')
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && name != "."
        && name != ".."
}

#[derive(Deserialize)]
struct Runs {
    workflow_runs: Vec<WorkflowRun>,
}

#[derive(Deserialize)]
struct WorkflowRun {
    id: u64,
    status: String,
    repository: Repository,
    head_repository: Option<HeadRepository>,
    head_sha: String,
    head_branch: Option<String>,
    actor: Option<Actor>,
    run_attempt: Option<u64>,
    triggering_actor: Option<Actor>,
    event: String,
    run_number: u64,
    display_title: String,
    html_url: String,
}

#[derive(Deserialize)]
struct Repository {
    id: u64,
    full_name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct HeadRepository {
    id: u64,
    full_name: String,
    fork: Option<bool>,
}

#[derive(Deserialize)]
struct Actor {
    login: String,
}

#[derive(Deserialize)]
struct Jobs {
    jobs: Vec<JobRecord>,
}

#[derive(Deserialize)]
struct JobRecord {
    id: u64,
    run_id: u64,
    run_attempt: Option<u64>,
    status: String,
    name: String,
    labels: Vec<String>,
    head_sha: String,
}

impl Github {
    /// Set up a read-only poll of a validated GitHub config. Reads no file yet.
    /// Supports explicit repositories or organization discovery with a token file.
    #[must_use]
    pub fn new(config: GithubConfig) -> Self {
        Self::with_accept(config, None)
    }

    /// Set up discovery and the accept list used to select eligible jobs from a poll.
    #[must_use]
    pub fn with_accept(config: GithubConfig, accept: Option<PoolAccept>) -> Self {
        Self {
            config: Arc::new(config),
            accept: accept.map(Arc::new),
            api: Arc::new(Mutex::new(api::Api::default())),
        }
    }

    fn with_cached_api(name: &str, config: GithubConfig, accept: Option<PoolAccept>) -> Self {
        let api = cached_api(&format!("{name}\0{}", config.api_url));
        Self {
            config: Arc::new(config),
            accept: accept.map(Arc::new),
            api,
        }
    }

    /// Synthesize a single-host `PoolAccept` from `GithubConfig` when no pool accept list is set.
    pub(crate) fn effective_accept(
        config: &GithubConfig,
        pool_accept: Option<PoolAccept>,
    ) -> Option<PoolAccept> {
        if pool_accept.is_some() {
            return pool_accept;
        }
        if config.accept_actors.is_empty() && config.accept_branches.is_empty() {
            return None;
        }
        Some(PoolAccept {
            events: Some(vec!["push".to_owned()]),
            actors: (!config.accept_actors.is_empty()).then(|| config.accept_actors.clone()),
            branches: (!config.accept_branches.is_empty()).then(|| config.accept_branches.clone()),
            ..PoolAccept::default()
        })
    }

    /// Find the host config (and optional pool pin + accept policy) that owns a named GitHub forge.
    pub(crate) fn host_config_for<'a>(
        state: &'a State,
        name: &str,
    ) -> Option<(&'a wrq_core::HostConfig, Option<Pin>, Option<PoolAccept>)> {
        match &state.pool {
            Some(pool) => pool.hosts.values().find_map(|host| {
                let config = host.ledger.config();
                config.forges.get(name)?.as_github()?;
                Some((
                    config,
                    Some((host.name.clone(), host.platform.clone())),
                    host.accept.clone(),
                ))
            }),
            None => {
                let config = state.ledger.config();
                config.forges.get(name)?.as_github()?;
                Some((config, None, None))
            }
        }
    }

    fn token(&self) -> Result<String> {
        let GithubAuth::TokenFile(path) = &self.config.auth else {
            anyhow::bail!("GitHub check requires token_file; App authentication is not supported")
        };
        let token = crate::forge_token::read(path, "GitHub")?;
        anyhow::ensure!(
            token.bytes().all(|byte| byte.is_ascii_graphic()),
            "invalid GitHub token"
        );
        Ok(token)
    }

    /// Read queued jobs of queued runs, returning no listing if a page could not be read.
    pub fn queued_jobs(&self) -> Result<Vec<QueuedJob>> {
        self.queued_jobs_with_token(&self.token()?)
    }

    fn queued_jobs_with_token(&self, token: &str) -> Result<Vec<QueuedJob>> {
        let mut api = self
            .api
            .lock()
            .map_err(|_poisoned| anyhow::anyhow!("GitHub poll lock poisoned"))?;
        let mut poll = api.poll(&self.config.api_url, token)?;
        let repos: Cow<'_, [String]> = match &self.config.scope {
            GithubScope::Repositories(repos) => Cow::Borrowed(repos),
            GithubScope::Organization(org) => Cow::Owned(
                poll.pages::<Vec<OrgRepo>>(
                    &format!("/orgs/{org}/repos?type=all&per_page=100"),
                    None,
                )?
                .iter()
                .flat_map(|page| page.iter())
                .filter(|r| !r.archived && !r.disabled && is_valid_org_repo(&r.full_name))
                .map(|r| r.full_name.clone())
                .collect(),
            ),
        };
        let mut jobs = Vec::new();
        let mut seen = HashSet::new();
        let mut seen_runs = HashSet::new();
        for repo in repos.iter() {
            let runs = format!("/repos/{repo}/actions/runs");
            for status_filter in ["in_progress", "queued"] {
                let pages = poll.pages::<Runs>(&format!("{runs}?status={status_filter}"), None)?;
                for run in pages.iter().flat_map(|page| &page.workflow_runs) {
                    if !matches!(run.status.as_str(), "queued" | "in_progress")
                        || !seen_runs.insert(run.id)
                    {
                        continue;
                    }
                    anyhow::ensure!(
                        run.repository.full_name.eq_ignore_ascii_case(repo),
                        "GitHub run repository mismatch"
                    );
                    let attempt = run
                        .run_attempt
                        .and_then(std::num::NonZeroU64::new)
                        .with_context(|| {
                            format!("GitHub run {}: missing or invalid run attempt", run.id)
                        })?;
                    let jobs_path = format!("actions/runs/{}/attempts/{attempt}/jobs", run.id);
                    let route = format!("/repos/{repo}/{jobs_path}");
                    let alias = format!("/repositories/{}/{jobs_path}", run.repository.id);
                    let pages = poll.pages::<Jobs>(&route, Some(&alias))?;
                    for job in pages.iter().flat_map(|page| &page.jobs) {
                        anyhow::ensure!(
                            job.run_id == run.id && job.head_sha == run.head_sha,
                            "GitHub job does not match its run"
                        );
                        anyhow::ensure!(
                            job.run_attempt.is_none_or(|actual| actual == attempt.get()),
                            "GitHub job attempt mismatch"
                        );
                        if job.status == "queued" && seen.insert(job.id) {
                            jobs.push(run.queued(job, attempt));
                        }
                    }
                }
            }
        }
        Ok(jobs)
    }
}

impl WorkflowRun {
    fn queued(&self, job: &JobRecord, run_attempt: std::num::NonZeroU64) -> QueuedJob {
        let branch = self.head_branch.clone().filter(|name| !name.is_empty());
        let repository = self.repository.full_name.clone();
        let source = ForgeSource {
            forge: "github".into(),
            forge_name: None,
            repo_id: self.repository.id,
            run_id: self.id,
            project: repository,
            commit: Some(self.head_sha.clone()),
            run: Some(self.run_number),
            r#ref: branch.clone(),
            branch,
            branch_checked: true,
            run_url: Some(self.html_url.clone()),
            title: Some(self.display_title.clone()),
            workflow_id: None,
            actor: self
                .actor
                .as_ref()
                .map(|actor| actor.login.clone())
                .filter(|login| !login.is_empty()),
            event: Some(self.event.clone()),
            resolved_repository: true,
        };
        QueuedJob {
            head_repository: self.head_repository.clone(),
            run_attempt,
            triggering_actor: self
                .triggering_actor
                .as_ref()
                .map(|actor| actor.login.clone()),
            waiting: WaitingJob {
                handle: job.id.to_string(),
                labels: job.labels.clone(),
                repo_id: self.repository.id,
                run_id: job.run_id,
                name: job.name.clone(),
                head_sha: Some(job.head_sha.clone()),
                metadata: Some(source.clone()),
            },
            source,
        }
    }
}

/// The operator's image and the access it grants to a listener.
#[derive(Clone, Copy)]
pub(crate) enum RunnerImage<'a> {
    Ordinary(&'a str),
    Kvm(&'a str),
}

struct Route<'a> {
    image: RunnerImage<'a>,
    label: &'a str,
}

impl Route<'_> {
    fn profile(
        &self,
        config: &GithubConfig,
        labels: &[String],
        allowed: [&[u32]; 2],
    ) -> Result<(crate::forgejo_job::CiProfile, bool), String> {
        // Ordinary routes can double as size labels. The derived KVM label
        // is never a size, even if its base is `cpu` or `mem`.
        let kvm = matches!(self.image, RunnerImage::Kvm(_));
        sized_labels(
            labels.iter().filter(|label| !kvm || *label != self.label),
            Some(self.label),
            allowed,
            [config.default_cpus.get(), config.default_memory_gib.get()],
        )
    }
}

// GitHub can assign any job matching a subset of the offered labels. Never
// advertise another workflow's routing label on a device-enabled runner.
fn runner_image<'a>(config: &'a GithubConfig, labels: &'a [String]) -> Result<Route<'a>, String> {
    let ordinary = |label: &str| label.eq_ignore_ascii_case(&config.job_label);
    let kvm = |label: &str| {
        label
            .rsplit_once('-')
            .is_some_and(|(base, suffix)| ordinary(base) && suffix.eq_ignore_ascii_case("kvm"))
    };
    let mut routes = labels.iter().filter(|label| ordinary(label) || kvm(label));
    let route = routes
        .next()
        .ok_or_else(|| format!("missing label {}", config.job_label))?;
    if routes.next().is_some() {
        return Err("request exactly one GitHub runner route".into());
    }
    if ordinary(route) {
        // GitHub matches labels without regard to case. A noncanonical size must
        // not bypass the size parser and silently select the default instead.
        for label in labels {
            if let Some(prefix) = label.get(..4) {
                if ["cpu-", "mem-"]
                    .iter()
                    .any(|&key| prefix != key && prefix.eq_ignore_ascii_case(key))
                {
                    return Err(format!("malformed size label: {label}"));
                }
            }
        }
        return Ok(Route {
            image: RunnerImage::Ordinary(&config.image),
            label: route,
        });
    }
    if matches!(config.scope, GithubScope::Organization(_)) {
        return Err("KVM requires repository-scoped registration".into());
    }
    let image = config
        .kvm_image
        .as_deref()
        .ok_or("kvm_image is not configured")?;
    for label in labels {
        if label != route
            && !label.starts_with("cpu-")
            && !label.starts_with("mem-")
            && !label.eq_ignore_ascii_case(crate::forgejo_job::HIGH_PRIORITY_LABEL)
            && !label.eq_ignore_ascii_case(crate::forgejo_job::LOW_PRIORITY_LABEL)
        {
            return Err(format!("unsupported KVM label: {label}"));
        }
    }
    Ok(Route {
        image: RunnerImage::Kvm(image),
        label: route,
    })
}

/// A rerun's triggering actor is checked at discovery, not stored on the job.
/// Require fresh discovery if either the forge or its host's accept list changes.
pub(crate) fn revoked_kvm_jobs<'a>(
    state: &State,
    incoming: impl Fn(Option<&str>) -> Option<(&'a wrq_core::HostConfig, Option<&'a PoolAccept>)>,
) -> Vec<String> {
    let unchanged = |ci: &GithubCiRequest, host: Option<&str>| {
        let name = ci.forge_name.as_deref()?;
        let (previous, accept) = match (&state.pool, host) {
            (Some(pool), Some(name)) => {
                let entry = pool.hosts.get(name)?;
                (entry.ledger.config(), entry.accept.as_ref())
            }
            (None, None) => (state.ledger.config(), None),
            _ => return None,
        };
        let (next, next_accept) = incoming(host)?;
        let config = next.forges.get(name)?.as_github()?;
        Some(
            accept == next_accept
                && previous.forges.get(name)?.as_github()? == config
                && matches!(runner_image(config, &ci.labels), Ok(Route { image: RunnerImage::Kvm(image), .. }) if image == ci.image),
        )
    };
    state
        .jobs
        .values()
        .filter(|job| job.phase == wrq_runner::Phase::Queued)
        .filter_map(|job| {
            let ci = job.github_ci.as_ref().filter(|ci| ci.kvm)?;
            (unchanged(ci, job.host.as_deref()) != Some(true)).then(|| job.id.clone())
        })
        .collect()
}

impl ForgeAdapter for Github {
    type Settings = Self;
    type PollCredentials = String;
    const NAME: &'static str = "GitHub";
    const INCOMPLETE_POLL: Option<&'static str> = None;

    fn settings_for(state: &State, name: Option<&str>) -> Option<(Self, Option<Pin>)> {
        let name = name?;
        let (host, pin, pool_accept) = Self::host_config_for(state, name)?;
        let config = host.forges.get(name)?.as_github()?.clone();
        let accept = Self::effective_accept(&config, pool_accept);
        Some((Self::with_cached_api(name, config, accept), pin))
    }

    fn poll_interval(settings: &Self) -> std::time::Duration {
        crate::forge_adapter::poll_interval_from_secs(settings.config.poll_interval_secs)
    }

    fn poll_credentials(settings: &Self) -> Result<String> {
        settings.token()
    }

    fn poll_with_credentials(settings: &Self, credentials: &String) -> Result<(Waiting, bool)> {
        let jobs = settings
            .queued_jobs_with_token(credentials)?
            .into_iter()
            .filter(|job| job.launch_eligibility(settings.accept.as_deref()).is_ok())
            .map(|job| (job.source.project, job.waiting))
            .collect();
        // Separate run and job lists do not prove a job has left the queue.
        Ok((jobs, false))
    }

    fn provision(
        settings: &Self,
        repository: &str,
        job: &WaitingJob,
    ) -> Result<Option<Provisioned>> {
        let config = &settings.config;
        let Ok(runner) = runner_image(config, &job.labels) else {
            return Ok(None);
        };
        let cpu_values: Vec<u32> = config.cpu_values.iter().map(|n| n.get()).collect();
        let mem_values: Vec<u32> = config.memory_values_gib.iter().map(|n| n.get()).collect();
        let (profile, freeze_ready) = runner
            .profile(config, &job.labels, [&cpu_values, &mem_values])
            .map_err(anyhow::Error::msg)?;
        let job_id: u64 = job
            .handle
            .parse()
            .context("invalid GitHub job handle (expected numeric job ID)")?;
        let launch = GithubCiRequest::from_waiting(
            config,
            repository,
            job_id,
            job.run_id,
            job.labels.clone(),
            profile,
            runner.image,
        )?;
        let id = GithubCiRequest::wrq_id(job_id);
        let name = if job.name.is_empty() {
            JOB_NAME.to_owned()
        } else {
            job.name.clone()
        };
        let metadata = job.metadata.clone().unwrap_or_else(|| ForgeSource {
            forge: "github".into(),
            forge_name: None,
            repo_id: job.repo_id,
            run_id: job.run_id,
            project: repository.to_owned(),
            commit: job.head_sha.clone(),
            run: None,
            r#ref: None,
            branch: None,
            branch_checked: true,
            run_url: None,
            title: None,
            workflow_id: None,
            actor: None,
            event: None,
            resolved_repository: true,
        });
        Ok(Some(Provisioned {
            named: !job.name.is_empty(),
            freeze_ready,
            compose: launch.compose(None),
            job_file: launch.named_job_file(&name),
            demand: launch.job_request(JobId::new(&id)),
            id,
            name,
            source: Source {
                project: repository.to_owned(),
                worktree: format!("github:{repository}"),
                agent: None,
                branch: metadata.branch.clone(),
                repository: None,
                owner: metadata.actor.clone(),
            },
            metadata,
            launch: None,
            github_launch: Some(launch),
            gitlab_launch: None,
            gitea_launch: None,
        }))
    }
}

/// Print observed queued jobs and their requested sizes. Starts nothing.
pub fn check(
    config: &GithubConfig,
    accept: Option<PoolAccept>,
    out: &mut impl Write,
) -> Result<()> {
    let github = Github::with_accept(config.clone(), accept);
    let jobs = github.queued_jobs()?;
    let cpu: Vec<_> = config.cpu_values.iter().map(|n| n.get()).collect();
    let mem: Vec<_> = config.memory_values_gib.iter().map(|n| n.get()).collect();
    for job in &jobs {
        let job_profile = if let Err(reason) = job.launch_eligibility(github.accept.as_deref()) {
            format!("refused: {reason}")
        } else {
            runner_image(config, &job.waiting.labels)
                .and_then(|route| route.profile(config, &job.waiting.labels, [&cpu, &mem]))
                .map_or_else(
                    |reason| format!("skipped: {}", reason.escape_debug()),
                    |(size, _)| format!("{} CPU, {} GiB", size.cpus, size.memory_mib / 1024),
                )
        };
        let waiting = &job.waiting;
        let sha = waiting
            .head_sha
            .as_deref()
            .unwrap_or_default()
            .escape_debug();
        writeln!(
            out,
            "{} job {} run {} {} [{}] {job_profile} {sha}",
            job.source.project.escape_debug(),
            waiting.handle,
            waiting.run_id,
            waiting.name.escape_debug(),
            waiting.labels.join(", ").escape_debug(),
        )?;
    }
    writeln!(out, "{} queued GitHub jobs", jobs.len()).context("write GitHub check output")
}

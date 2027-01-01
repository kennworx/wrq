//! GitLab CI job discovery, launch eligibility, and `ForgeAdapter` integration.
//!
//! Polls pending pipeline jobs across configured projects or groups using conditional GETs,
//! filters them by runner tags and accept rules, and provisions one-job GitLab listeners.

#[path = "gitlab_api.rs"]
pub(crate) mod api;
#[cfg(test)]
#[path = "tests/gitlab_tests.rs"]
mod tests;

use crate::forge_adapter::{ForgeAdapter, Pin, Provisioned, Waiting, WaitingJob};
use crate::forgejo_job::{sized_labels, JOB_NAME};
use crate::gitlab_launch::GitlabCiRequest;
use crate::{ForgeSource, Source, State};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
};
use wrq_core::{
    GitlabConfig, GitlabScope, JobId, JobKind, PoolAccept, PoolForgeSource, PoolJobSource,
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

/// An explicit GitLab poller. Clones share their page cache and rate-limit deadline.
#[derive(Clone)]
pub struct Gitlab {
    config: Arc<GitlabConfig>,
    accept: Option<Arc<PoolAccept>>,
    api: Arc<Mutex<api::Api>>,
}

impl PartialEq for Gitlab {
    fn eq(&self, other: &Self) -> bool {
        self.config == other.config && self.accept == other.accept
    }
}

/// A pending GitLab CI job with policy and view metadata from the same poll.
#[derive(Debug)]
pub struct PendingJob {
    /// The job's intake handle, tags and commit.
    pub waiting: WaitingJob,
    /// Verified API project and pipeline metadata, before any runner is started.
    pub source: ForgeSource,
    /// Whether the pipeline ran for a Git tag (`Some(false)` required for branch eligibility).
    tag: Option<bool>,
}

impl PendingJob {
    /// Evaluate launch eligibility before reserving capacity or creating an ephemeral runner.
    pub fn launch_eligibility(&self, accept: Option<&PoolAccept>) -> Result<(), String> {
        let accept = accept.ok_or("no accept list")?;
        if self.tag != Some(false) {
            return Err("tagged pipeline ref not accepted".into());
        }
        let source = &self.source;
        let event = source.event.as_deref().ok_or("missing event")?;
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
            let matched = list.is_some_and(|list| match what {
                "actor" => {
                    let lower = value.to_ascii_lowercase();
                    list.iter()
                        .any(|entry| wrq_core::matches_glob(&entry.to_ascii_lowercase(), &lower))
                }
                "branch" => list
                    .iter()
                    .any(|entry| wrq_core::matches_glob(entry, value)),
                _ => list.iter().any(|entry| entry == value),
            });
            if !matched {
                return Err(format!("{what} {value:?} not accepted"));
            }
        }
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
}

#[derive(Deserialize)]
struct GroupProject {
    id: u64,
    path_with_namespace: String,
}

#[derive(Deserialize)]
struct JobRecord {
    id: u64,
    name: String,
    status: String,
    #[serde(rename = "ref")]
    git_ref: Option<String>,
    tag: Option<bool>,
    #[serde(default)]
    tag_list: Vec<String>,
    web_url: Option<String>,
    commit: Option<CommitRef>,
    user: Option<UserRef>,
    pipeline: Option<PipelineRef>,
}

#[derive(Deserialize)]
struct CommitRef {
    id: String,
    title: Option<String>,
}

#[derive(Deserialize)]
struct UserRef {
    username: String,
}

#[derive(Deserialize)]
struct PipelineRef {
    id: u64,
    project_id: Option<u64>,
    source: Option<String>,
    web_url: Option<String>,
    sha: Option<String>,
}

impl Gitlab {
    /// Construct a poller for one validated GitLab forge configuration.
    #[must_use]
    pub fn new(config: GitlabConfig) -> Self {
        Self::with_accept(config, None)
    }

    /// Construct a poller with an explicit launch eligibility policy.
    #[must_use]
    pub fn with_accept(config: GitlabConfig, accept: Option<PoolAccept>) -> Self {
        Self {
            config: Arc::new(config),
            accept: accept.map(Arc::new),
            api: Arc::new(Mutex::new(api::Api::default())),
        }
    }

    fn with_cached_api(name: &str, config: GitlabConfig, accept: Option<PoolAccept>) -> Self {
        let api = cached_api(&format!("{name}\0{}", config.api_url));
        Self {
            config: Arc::new(config),
            accept: accept.map(Arc::new),
            api,
        }
    }

    /// Synthesize a single-host `PoolAccept` from `GitlabConfig` when no pool accept list is set.
    pub(crate) fn effective_accept(
        config: &GitlabConfig,
        pool_accept: Option<PoolAccept>,
    ) -> Option<PoolAccept> {
        if pool_accept.is_some() {
            return pool_accept;
        }
        if config.accept_actors.is_empty()
            && config.accept_branches.is_empty()
            && config.accept_events.is_empty()
        {
            return None;
        }
        let events = if config.accept_events.is_empty() {
            vec!["push".to_owned()]
        } else {
            config.accept_events.clone()
        };
        Some(PoolAccept {
            events: Some(events),
            actors: (!config.accept_actors.is_empty()).then(|| config.accept_actors.clone()),
            branches: (!config.accept_branches.is_empty()).then(|| config.accept_branches.clone()),
            ..PoolAccept::default()
        })
    }

    /// Find the host config (and optional pool pin + accept policy) that owns a named GitLab forge.
    pub(crate) fn host_config_for<'a>(
        state: &'a State,
        name: &str,
    ) -> Option<(&'a wrq_core::HostConfig, Option<Pin>, Option<PoolAccept>)> {
        match &state.pool {
            Some(pool) => pool.hosts.values().find_map(|host| {
                let config = host.ledger.config();
                config.forges.get(name)?.as_gitlab()?;
                Some((
                    config,
                    Some((host.name.clone(), host.platform.clone())),
                    host.accept.clone(),
                ))
            }),
            None => {
                let config = state.ledger.config();
                config.forges.get(name)?.as_gitlab()?;
                Some((config, None, None))
            }
        }
    }

    fn token(&self) -> Result<String> {
        let token = crate::forge_token::read(&self.config.token_file, "GitLab")?;
        anyhow::ensure!(
            token.bytes().all(|byte| byte.is_ascii_graphic()),
            "invalid GitLab token"
        );
        Ok(token)
    }

    /// Read pending jobs across the configured GitLab projects or group.
    pub fn pending_jobs(&self) -> Result<Vec<PendingJob>> {
        self.pending_with_token(&self.token()?)
    }

    fn pending_with_token(&self, token: &str) -> Result<Vec<PendingJob>> {
        let mut api = self
            .api
            .lock()
            .map_err(|_poisoned| anyhow::anyhow!("GitLab poll lock poisoned"))?;
        let mut poll = api.poll(&self.config.api_url, token)?;
        let projects: Vec<(Option<u64>, String)> = match &self.config.scope {
            GitlabScope::Projects(paths) => paths.iter().map(|p| (None, p.clone())).collect(),
            GitlabScope::Group(group) => {
                let encoded = api::encode_path(group);
                poll.pages::<GroupProject>(&format!(
                    "/groups/{encoded}/projects?include_subgroups=true&archived=false&per_page=100"
                ))?
                .into_iter()
                .map(|p| (Some(p.id), p.path_with_namespace))
                .collect()
            }
        };
        let mut jobs = Vec::new();
        let mut seen = HashSet::new();
        for (known_project_id, project_path) in projects {
            let encoded = api::encode_path(&project_path);
            let route = format!("/projects/{encoded}/jobs?scope[]=pending&per_page=100");
            for record in poll.pages::<JobRecord>(&route)? {
                if record.status != "pending" || !seen.insert(record.id) {
                    continue;
                }
                if let Some(pending) = record.into_pending(&project_path, known_project_id) {
                    jobs.push(pending);
                }
            }
        }
        Ok(jobs)
    }
}

impl JobRecord {
    fn into_pending(self, project_path: &str, known_project_id: Option<u64>) -> Option<PendingJob> {
        let pipeline = self.pipeline.as_ref();
        let pipeline_project_id = pipeline.and_then(|p| p.project_id);
        if let (Some(actual), Some(expected)) = (pipeline_project_id, known_project_id) {
            if actual != expected {
                return None;
            }
        }
        let project_id = pipeline_project_id
            .or(known_project_id)
            .filter(|&id| id > 0)?;
        let run_id = pipeline.map_or(0, |p| p.id);
        let head_sha = self
            .commit
            .as_ref()
            .map(|c| c.id.clone())
            .or_else(|| pipeline.and_then(|p| p.sha.clone()))
            .filter(|s| !s.is_empty());
        let branch = self.git_ref.filter(|r| !r.is_empty());
        let run_url = self
            .web_url
            .or_else(|| pipeline.and_then(|p| p.web_url.clone()));
        let title = self.commit.and_then(|c| c.title);
        let actor = self
            .user
            .map(|u| u.username)
            .filter(|name| !name.is_empty());
        let event = pipeline.and_then(|p| p.source.clone());
        let source = ForgeSource {
            forge: "gitlab".into(),
            forge_name: None,
            repo_id: project_id,
            run_id,
            project: project_path.to_owned(),
            commit: head_sha.clone(),
            run: (run_id > 0).then_some(run_id),
            r#ref: branch.clone(),
            branch,
            branch_checked: true,
            run_url,
            title,
            workflow_id: None,
            actor,
            event,
            resolved_repository: true,
        };
        Some(PendingJob {
            waiting: WaitingJob {
                handle: self.id.to_string(),
                labels: self.tag_list,
                repo_id: project_id,
                run_id,
                name: self.name,
                head_sha,
                metadata: Some(source.clone()),
            },
            source,
            tag: self.tag,
        })
    }
}

impl ForgeAdapter for Gitlab {
    type Settings = Self;
    type PollCredentials = String;
    const NAME: &'static str = "GitLab";
    const INCOMPLETE_POLL: Option<&'static str> = None;

    fn settings_for(state: &State, name: Option<&str>) -> Option<(Self, Option<Pin>)> {
        let name = name?;
        let (host, pin, pool_accept) = Self::host_config_for(state, name)?;
        let config = host.forges.get(name)?.as_gitlab()?.clone();
        let accept = Self::effective_accept(&config, pool_accept);
        Some((Self::with_cached_api(name, config, accept), pin))
    }

    fn poll_interval(settings: &Self) -> std::time::Duration {
        crate::forge_adapter::poll_interval_from_secs(settings.config.poll_interval_secs)
    }

    fn poll_credentials(settings: &Self) -> Result<String> {
        settings.token()
    }

    fn poll_with_credentials(
        settings: &Self,
        token: &Self::PollCredentials,
    ) -> Result<(Waiting, bool)> {
        let jobs = settings
            .pending_with_token(token)?
            .into_iter()
            .filter(|job| job.launch_eligibility(settings.accept.as_deref()).is_ok())
            .map(|job| (job.source.project, job.waiting))
            .collect();
        Ok((jobs, false))
    }

    fn provision(
        settings: &Self,
        repository: &str,
        job: &WaitingJob,
    ) -> Result<Option<Provisioned>> {
        let config = &settings.config;
        if !job.labels.contains(&config.job_label) {
            return Ok(None);
        }
        let cpu_values: Vec<u32> = config.cpu_values.iter().map(|n| n.get()).collect();
        let mem_values: Vec<u32> = config.memory_values_gib.iter().map(|n| n.get()).collect();
        let (profile, freeze_ready) = sized_labels(
            &job.labels,
            Some(&config.job_label),
            [&cpu_values, &mem_values],
            [config.default_cpus.get(), config.default_memory_gib.get()],
        )
        .map_err(anyhow::Error::msg)?;
        let job_id: u64 = job
            .handle
            .parse()
            .context("invalid GitLab job handle (expected numeric job ID)")?;
        let launch = GitlabCiRequest::from_waiting(
            config,
            repository,
            job.repo_id,
            job_id,
            job.run_id,
            job.labels.clone(),
            profile.cpus,
            profile.memory_mib,
        )?;
        let id = GitlabCiRequest::wrq_id(job_id);
        let name = if job.name.is_empty() {
            JOB_NAME.to_owned()
        } else {
            job.name.clone()
        };
        let metadata = job.metadata.clone().unwrap_or_else(|| ForgeSource {
            forge: "gitlab".into(),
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
                worktree: format!("gitlab:{repository}"),
                agent: None,
                branch: metadata.branch.clone(),
                repository: None,
                owner: metadata.actor.clone(),
            },
            metadata,
            launch: None,
            github_launch: None,
            gitlab_launch: Some(launch),
            gitea_launch: None,
        }))
    }
}

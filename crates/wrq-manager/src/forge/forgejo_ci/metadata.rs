//! Resolves repository and run metadata independently of CI intake.
//! Owns lookup caches and the lifecycle of pollers for every configured forge.
use crate::forge_adapter::{self, ForgeAdapter, ForgePolling, Forgejo, Pin, PollCadence};
use crate::{Job, Manager, Store};
use anyhow::Result;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::thread::JoinHandle;
use tokio::time::Instant;
use wrq_core::{ForgejoConfig, UnixMillis};
use wrq_runner::Phase;

/// Inspect early one-job output; the repository API remains authoritative.
pub(crate) fn observe_log_result(job: &mut Job, result: &Result<wrq_runner::Attempt>) {
    if let Ok(attempt) = result {
        observe_log_project(job, attempt);
    }
}

pub(crate) fn observe_log_project(job: &mut Job, attempt: &wrq_runner::Attempt) {
    let Some(source) = &mut job.forgejo else {
        return;
    };
    if job.forgejo_log_checked || source.resolved_repository {
        return;
    }
    for (index, line) in attempt.log_lines().iter().enumerate() {
        if index >= 64 || line.sequence > 64 {
            job.forgejo_log_checked = true;
            break;
        }
        if !line.newline {
            break;
        }
        if let Some((_, project)) = line.forgejo_task() {
            project.clone_into(&mut source.project);
            job.forgejo_log_checked = true;
            break;
        }
        if index == 63 || line.sequence == 64 {
            job.forgejo_log_checked = true;
            break;
        }
    }
}

type ForgeSettings = (ForgejoConfig, Option<Pin>);
type ResolveResult = (ForgeSettings, String, crate::ForgejoSource, Option<bool>);

/// Resolve at most one job per pass, outside both placement and the waiting-jobs poll.
#[cfg(test)]
pub(crate) fn resolve(
    config: &ForgejoConfig,
    source: crate::ForgejoSource,
) -> crate::ForgejoSource {
    resolve_observed(config, source).0
}

pub(crate) fn resolve_observed(
    config: &ForgejoConfig,
    mut source: crate::ForgejoSource,
) -> (crate::ForgejoSource, Option<bool>) {
    let token = Path::new(&config.token_file);
    let mut repository_result = None;
    if !source.resolved_repository {
        match crate::forgejo::repository_name(&config.api_url, source.repo_id, token) {
            Ok(project) => {
                source.project = project;
                source.resolved_repository = true;
                repository_result = Some(true);
            }
            Err(error) if error.is::<crate::forgejo::MissingRepositoryScope>() => {
                repository_result = Some(false);
            }
            Err(_) => {}
        }
    }
    if source.resolved_repository
        && source.run_id != 0
        && (source.run.is_none() || !source.branch_checked)
    {
        if let Ok(value) =
            crate::forgejo::run_metadata(&config.api_url, &source.project, source.run_id, token)
        {
            record_run_trigger(&mut source, &value);
            if source.run.is_some() {
                // A backfill adds only verified policy metadata to an already saved run.
                return (source, repository_result);
            }
            source.workflow_id = value
                .get("workflow_id")
                .and_then(serde_json::Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            if let (Some(sha), Some(run), Some(url)) = (
                value.get("commit_sha").and_then(serde_json::Value::as_str),
                value
                    .get("index_in_repo")
                    .and_then(serde_json::Value::as_u64),
                value.get("html_url").and_then(serde_json::Value::as_str),
            ) {
                if sha.len() >= 8 && sha.is_ascii() {
                    source.commit = Some(sha.chars().take(8).collect());
                    source.run = Some(run);
                    source.r#ref = value
                        .get("prettyref")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                    source.run_url = Some(url.to_owned());
                    source.title = value
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                }
            }
        }
    }
    (source, repository_result)
}

pub(in crate::forge) fn record_run_trigger(
    source: &mut crate::ForgejoSource,
    run: &serde_json::Value,
) {
    if run["id"].as_u64() != Some(source.run_id)
        || run
            .pointer("/repository/id")
            .and_then(serde_json::Value::as_u64)
            != Some(source.repo_id)
    {
        return;
    }
    // `event` is the webhook, which may have registered a schedule rather than triggered the run.
    source.event = ["trigger_event", "event"]
        .into_iter()
        .filter_map(|key| run[key].as_str())
        .find(|event| {
            !event.is_empty()
                && event
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
        .map(str::to_owned);
    source.branch = push_branch(run);
    source.branch_checked = true;
    source.actor = source
        .event
        .as_deref()
        .filter(|event| *event != "schedule" && run["ScheduleID"].as_u64().unwrap_or(0) == 0)
        .and_then(|_| {
            let user = &run["trigger_user"];
            user["id"].as_u64().filter(|id| *id > 0)?;
            user["login"].as_str().filter(|login| {
                !login.is_empty() && !login.chars().any(|c| c.is_whitespace() || c.is_control())
            })
        })
        .map(str::to_owned);
}

// Forgejo's prettyref is a short display name for both branches and tags. Only
// the matching run's recorded push payload identifies a branch unambiguously.
fn push_branch(run: &serde_json::Value) -> Option<String> {
    if run.get("event")?.as_str()? != "push" {
        return None;
    }
    let payload: serde_json::Value =
        serde_json::from_str(run.get("event_payload")?.as_str()?).ok()?;
    let branch = payload.get("ref")?.as_str()?.strip_prefix("refs/heads/")?;
    (!branch.is_empty() && run.get("prettyref")?.as_str() == Some(branch))
        .then(|| branch.to_owned())
}

fn pending_source(job: &Job) -> Option<&crate::ForgejoSource> {
    let source = job.forgejo.as_ref()?;
    if job.phase == Phase::Ended {
        return job.forgejo_trigger_pending.then_some(source);
    }
    let backfill_branch = job.phase == Phase::Queued && !source.branch_checked;
    (!source.resolved_repository
        || (source.run_id != 0 && (source.run.is_none() || backfill_branch)))
        .then_some(source)
}

fn apply_resolved_source(job: &mut Job, mut source: crate::ForgejoSource) -> bool {
    if !source.resolved_repository {
        if let Some(current) = &job.forgejo {
            source.project.clone_from(&current.project);
        }
    }
    // Finish after a complete read/cache hit, or the final attempt for an ended job.
    let finished = (job.phase == Phase::Ended || source.run.is_some())
        && std::mem::take(&mut job.forgejo_trigger_pending);
    let changed = job.forgejo.as_ref() != Some(&source);
    if changed {
        job.forgejo = Some(source);
    }
    changed || finished
}

/// Forgejo's waiting-jobs poll and its separate repository and run metadata lookup.
#[derive(Default)]
pub(crate) struct ForgejoPoller {
    name: Option<String>,
    intake: forge_adapter::CiPoller<Forgejo>,
    resolving: Option<JoinHandle<ResolveResult>>,
    repositories: HashMap<u64, String>,
    runs: HashMap<(u64, u64), crate::ForgejoSource>,
    resolve_after: String,
    resolve_config: Option<ForgeSettings>,
    resolve_cadence: PollCadence,
    repository_refusal_logged: bool,
}

#[cfg(test)]
pub(crate) use ForgejoPoller as CiPoller;

impl ForgejoPoller {
    pub(crate) fn step<S: Store>(
        &mut self,
        coordinator: &mut Manager<S>,
        now: UnixMillis,
        instant: Instant,
    ) {
        self.resolve_step(coordinator, now, instant);
        self.intake
            .step_for(coordinator, self.name.as_deref(), now, instant);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "finish one lookup and start the next from the same forge cache"
    )]
    pub(crate) fn resolve_step<S: Store>(
        &mut self,
        coordinator: &mut Manager<S>,
        now: UnixMillis,
        instant: Instant,
    ) {
        let Some(settings) = Forgejo::settings_for(&coordinator.state, self.name.as_deref()) else {
            return;
        };
        let (config, pin) = &settings;
        let publish_status = Forgejo::default_name(&coordinator.state).is_some();
        if self
            .resolving
            .as_ref()
            .is_some_and(|task| !task.is_finished())
            || (self.resolving.is_none() && !self.resolve_cadence.due(instant))
        {
            return;
        }
        if self.resolve_config.as_ref() != Some(&settings) {
            self.repositories.clear();
            self.runs.clear();
            self.resolve_config = Some(settings.clone());
            if publish_status {
                coordinator.forgejo_status = None;
            }
        }
        if let Some(task) = self.resolving.take_if(|task| task.is_finished()) {
            if let Ok((used, id, source, result)) = task.join() {
                if used == settings {
                    if let Some(line) = self.record_repository_result(coordinator, result) {
                        eprintln!("{line}");
                    }
                    if source.resolved_repository {
                        self.repositories
                            .insert(source.repo_id, source.project.clone());
                    }
                    if source.run.is_some() {
                        self.runs
                            .insert((source.repo_id, source.run_id), source.clone());
                    }
                    if let Some(job) = coordinator.state.jobs.get_mut(&id) {
                        if apply_resolved_source(job, source) {
                            if let Some(pool) = &mut coordinator.state.pool {
                                pool.update_job_source(
                                    &wrq_core::JobId::new(&id),
                                    job.pool_source(coordinator.state.legacy_ci.name()),
                                );
                            }
                            coordinator.unsaved = true;
                            coordinator.urgent_unsaved = true;
                            match coordinator
                                .store
                                .save_as(&coordinator.state, "forgejo_metadata")
                            {
                                Ok(()) => {
                                    coordinator.unsaved = false;
                                    coordinator.urgent_unsaved = false;
                                    coordinator.saved_ms = now;
                                }
                                Err(error) => eprintln!("wrq: Forgejo metadata save: {error:#}"),
                            }
                        }
                    }
                }
            }
        }
        if self.resolving.is_some() || !self.resolve_cadence.due(instant) {
            return;
        }
        self.resolve_cadence
            .schedule(instant, Forgejo::poll_interval(config));
        let Some((host_config, _)) = Forgejo::host_config(&coordinator.state) else {
            return;
        };
        let forge_name = self
            .name
            .as_deref()
            .or_else(|| Forgejo::default_name(&coordinator.state));
        let mut pending: Vec<_> = coordinator
            .state
            .jobs
            .iter()
            .filter_map(|(id, job)| {
                if coordinator.state.legacy_ci.job_forge_name(job, host_config) != forge_name
                    || (!Forgejo::uses_registration_secret(job)
                        && job.host.as_deref() != pin.as_ref().map(|(host, _)| host.as_str()))
                {
                    return None;
                }
                let source = pending_source(job)?;
                Some((id.clone(), source.clone()))
            })
            .collect();
        pending.sort_by(|a, b| a.0.cmp(&b.0));
        let Some((id, mut source)) = pending
            .iter()
            .find(|(id, _)| *id > self.resolve_after)
            .or_else(|| pending.first())
            .cloned()
        else {
            return;
        };
        self.resolve_after.clone_from(&id);
        if let Some(project) = self.repositories.get(&source.repo_id) {
            source.project.clone_from(project);
            source.resolved_repository = true;
        }
        if let Some(cached) = self.runs.get(&(source.repo_id, source.run_id)) {
            source = crate::ForgejoSource {
                forge_name: source.forge_name,
                ..cached.clone()
            };
        }
        self.resolving = Some(wrq_runner::spawn_named("forge-source", move || {
            let (source, result) = resolve_observed(&settings.0, source);
            (settings, id, source, result)
        }));
    }

    pub(crate) fn record_repository_result<S: Store>(
        &mut self,
        coordinator: &mut Manager<S>,
        result: Option<bool>,
    ) -> Option<String> {
        const REFUSAL: &str =
            "HTTP 403: token lacks read:repository: CI project names rely on one-job logs";
        let ok = result?;
        let single = Forgejo::default_name(&coordinator.state).is_some();
        if single {
            coordinator.forgejo_status = Some(if ok { "ok" } else { REFUSAL }.into());
        }
        if !ok && !std::mem::replace(&mut self.repository_refusal_logged, true) {
            let name = self.name.as_deref().filter(|_| !single);
            let label = name.map_or_else(|| "forgejo".into(), |name| format!("forgejo {name:?}"));
            return Some(format!("wrq: {label} {REFUSAL}"));
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn resolution_finished(&self) -> bool {
        self.resolving.as_ref().is_some_and(JoinHandle::is_finished)
    }

    #[cfg(test)]
    pub(crate) fn poll_finished(&self) -> bool {
        self.intake.poll_finished()
    }

    #[cfg(test)]
    pub(crate) fn changed(&mut self, problem: Option<String>) -> Option<String> {
        self.intake.changed_for(None, problem)
    }

    /// Wait for a poll in flight, so none outlives the service.
    pub(crate) fn finish(self) {
        if let Some(task) = self.resolving {
            let _resolved = task.join();
        }
        self.intake.finish();
    }
}

/// Keep an independent intake and metadata lookup for every configured Forgejo and GitHub forge.
#[derive(Default)]
pub(crate) struct NamedPollers {
    active: BTreeMap<String, ForgejoPoller>,
    retired: Vec<ForgejoPoller>,
    github_active: BTreeMap<String, crate::forge_adapter::CiPoller<crate::github::Github>>,
    github_retired: Vec<crate::forge_adapter::CiPoller<crate::github::Github>>,
    gitlab_active: BTreeMap<String, crate::forge_adapter::CiPoller<crate::gitlab::Gitlab>>,
    gitlab_retired: Vec<crate::forge_adapter::CiPoller<crate::gitlab::Gitlab>>,
    gitea_active: BTreeMap<String, crate::forge_adapter::CiPoller<crate::gitea::Gitea>>,
    gitea_retired: Vec<crate::forge_adapter::CiPoller<crate::gitea::Gitea>>,
}

fn configured_github_names(state: &crate::State) -> Vec<String> {
    let mut names: Vec<String> = match &state.pool {
        Some(pool) => pool
            .hosts
            .values()
            .flat_map(|host| {
                host.ledger
                    .config()
                    .github_forges()
                    .map(|(name, _)| name.to_owned())
            })
            .collect(),
        None => state
            .ledger
            .config()
            .github_forges()
            .map(|(name, _)| name.to_owned())
            .collect(),
    };
    names.sort();
    names.dedup();
    names
}

fn configured_gitlab_names(state: &crate::State) -> Vec<String> {
    let mut names: Vec<String> = match &state.pool {
        Some(pool) => pool
            .hosts
            .values()
            .flat_map(|host| {
                host.ledger
                    .config()
                    .gitlab_forges()
                    .map(|(name, _)| name.to_owned())
            })
            .collect(),
        None => state
            .ledger
            .config()
            .gitlab_forges()
            .map(|(name, _)| name.to_owned())
            .collect(),
    };
    names.sort();
    names.dedup();
    names
}

fn configured_gitea_names(state: &crate::State) -> Vec<String> {
    let mut names: Vec<String> = match &state.pool {
        Some(pool) => pool
            .hosts
            .values()
            .flat_map(|host| {
                host.ledger
                    .config()
                    .gitea_forges()
                    .map(|(name, _)| name.to_owned())
            })
            .collect(),
        None => state
            .ledger
            .config()
            .gitea_forges()
            .map(|(name, _)| name.to_owned())
            .collect(),
    };
    names.sort();
    names.dedup();
    names
}

impl ForgePolling for NamedPollers {
    fn step(&mut self, coordinator: &mut Manager<crate::SqliteStore>, now: u64) {
        let now = UnixMillis::from_millis(now);
        let instant = wrq_runner::clock::instant();
        let names: Vec<_> = Forgejo::host_config(&coordinator.state)
            .into_iter()
            .flat_map(|(config, _)| config.forgejo_forges().map(|(name, _)| name.to_owned()))
            .collect();
        if names.len() != 1 {
            coordinator.forgejo_status = None;
        }
        self.retired.extend(
            self.active
                .extract_if(.., |name, _| names.binary_search(name).is_err())
                .map(|(_, poller)| poller),
        );
        self.retired.retain(|poller| {
            poller.intake.busy()
                || poller
                    .resolving
                    .as_ref()
                    .is_some_and(|task| !task.is_finished())
        });
        for name in names {
            self.active
                .entry(name)
                .or_insert_with_key(|name| ForgejoPoller {
                    name: Some(name.clone()),
                    ..Default::default()
                })
                .step(coordinator, now, instant);
        }

        let github_names = configured_github_names(&coordinator.state);
        self.github_retired.extend(
            self.github_active
                .extract_if(.., |name, _| github_names.binary_search(name).is_err())
                .map(|(_, poller)| poller),
        );
        self.github_retired
            .retain(crate::forge_adapter::CiPoller::busy);
        for name in github_names {
            self.github_active
                .entry(name.clone())
                .or_default()
                .step_for(coordinator, Some(&name), now, instant);
        }

        let gitlab_names = configured_gitlab_names(&coordinator.state);
        self.gitlab_retired.extend(
            self.gitlab_active
                .extract_if(.., |name, _| gitlab_names.binary_search(name).is_err())
                .map(|(_, poller)| poller),
        );
        self.gitlab_retired
            .retain(crate::forge_adapter::CiPoller::busy);
        for name in gitlab_names {
            self.gitlab_active
                .entry(name.clone())
                .or_default()
                .step_for(coordinator, Some(&name), now, instant);
        }

        let gitea_names = configured_gitea_names(&coordinator.state);
        self.gitea_retired.extend(
            self.gitea_active
                .extract_if(.., |name, _| gitea_names.binary_search(name).is_err())
                .map(|(_, poller)| poller),
        );
        self.gitea_retired
            .retain(crate::forge_adapter::CiPoller::busy);
        for name in gitea_names {
            self.gitea_active.entry(name.clone()).or_default().step_for(
                coordinator,
                Some(&name),
                now,
                instant,
            );
        }
    }

    fn finish(self: Box<Self>) {
        for poller in self.active.into_values().chain(self.retired) {
            poller.finish();
        }
        for poller in self.github_active.into_values().chain(self.github_retired) {
            poller.finish();
        }
        for poller in self.gitlab_active.into_values().chain(self.gitlab_retired) {
            poller.finish();
        }
        for poller in self.gitea_active.into_values().chain(self.gitea_retired) {
            poller.finish();
        }
    }
}

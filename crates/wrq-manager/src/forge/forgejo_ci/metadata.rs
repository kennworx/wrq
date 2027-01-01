//! Resolves repository and run metadata independently of CI intake.
//! Owns lookup caches and the lifecycle of pollers for every configured forge.
use crate::forge_adapter::{self, ForgeAdapter, ForgePolling, Forgejo, Pin, PollCadence};
use crate::service::Background;
use crate::{Job, Manager, Store};
use anyhow::Result;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::{Duration, Instant as StdInstant};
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
    resolving: Option<Background<ResolveResult>>,
    repositories: HashMap<u64, String>,
    runs: HashMap<(u64, u64), crate::ForgejoSource>,
    resolve_after: String,
    resolve_config: Option<ForgeSettings>,
    idle_jobs: Option<u64>,
    resolve_cadence: PollCadence,
    repository_refusal_logged: bool,
}

#[cfg(test)]
pub(crate) use ForgejoPoller as CiPoller;

impl ForgejoPoller {
    fn next_poll_in(&self, now: StdInstant) -> Duration {
        let resolve = self
            .resolve_cadence
            .next_poll_in(now, self.resolving.is_some());
        resolve.min(self.intake.next_poll_in(now))
    }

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
        let completed = self.resolving.take_if(|task| task.is_finished());
        if self.resolving.is_some() {
            return;
        }
        let due = self.resolve_cadence.due(instant);
        if completed.is_none() && !due {
            return;
        }
        let resolved = completed.and_then(|task| task.join().ok());
        let Some(settings) = Forgejo::settings_for(&coordinator.state, self.name.as_deref()) else {
            self.resolve_cadence = PollCadence::default();
            self.idle_jobs = None;
            return;
        };
        let (config, pin) = &settings;
        if self.resolve_config.as_ref() != Some(&settings) {
            self.repositories.clear();
            self.runs.clear();
            self.resolve_config = Some(settings.clone());
            self.idle_jobs = None;
            if Forgejo::default_name(&coordinator.state).is_some() {
                coordinator.forgejo_status = None;
            }
        }
        if let Some((_, id, source, result)) = resolved.filter(|(used, ..)| *used == settings) {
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
        if !due {
            return;
        }
        self.resolve_cadence
            .schedule(instant, Forgejo::poll_interval(config));
        // Only a scan with no candidates can be reused. A failed lookup still
        // needs a retry, even when the jobs themselves haven't changed.
        let version = coordinator.state.jobs.version();
        if self.idle_jobs == Some(version) {
            return;
        }
        let Some((host_config, _)) = Forgejo::host_config(&coordinator.state) else {
            return;
        };
        let forge_name = self
            .name
            .as_deref()
            .or_else(|| Forgejo::default_name(&coordinator.state));
        let jobs = &coordinator.state.jobs;
        // The job map is already ordered. Start after the last lookup and wrap once.
        let after = std::ops::Bound::Excluded(&self.resolve_after);
        let mut candidates = jobs
            .range::<String, _>((after, std::ops::Bound::Unbounded))
            .chain(jobs.range::<String, _>(..=&self.resolve_after));
        let Some((id, mut source)) = candidates.find_map(|(id, job)| {
            let source = pending_source(job)?;
            if coordinator.state.legacy_ci.job_forge_name(job, host_config) != forge_name
                || (!Forgejo::uses_registration_secret(job)
                    && job.host.as_deref() != pin.as_ref().map(|(host, _)| host.as_str()))
            {
                return None;
            }
            Some((id.clone(), source.clone()))
        }) else {
            self.idle_jobs = Some(version);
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
        let wake = coordinator.background_wake.clone();
        self.resolving = Some(Background::spawn(wake, move || {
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
        self.resolving.as_ref().is_some_and(Background::is_finished)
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

/// Reuse the active map as the name index. A name can occur on several hosts;
/// mark it once per pass and retire only pollers no longer configured anywhere.
#[derive(Default)]
struct Pollers<P> {
    active: BTreeMap<String, (P, bool)>,
    retired: Vec<P>,
}

impl<P> Pollers<P> {
    fn mark(&mut self, name: &str, create: impl FnOnce() -> P) {
        if let Some((_, present)) = self.active.get_mut(name) {
            *present = true;
        } else {
            self.active.insert(name.to_owned(), (create(), true));
        }
    }

    fn reconcile(&mut self, busy: impl FnMut(&P) -> bool) {
        self.retired.extend(
            self.active
                .extract_if(.., |_, (_, present)| !std::mem::take(present))
                .map(|(_, (poller, _))| poller),
        );
        self.retired.retain(busy);
    }

    fn all(self) -> impl Iterator<Item = P> {
        self.active
            .into_values()
            .map(|(p, _)| p)
            .chain(self.retired)
    }
}

impl<A: ForgeAdapter> Pollers<forge_adapter::CiPoller<A>> {
    fn step(
        &mut self,
        coordinator: &mut Manager<crate::SqliteStore>,
        now: UnixMillis,
        instant: Instant,
    ) {
        self.reconcile(forge_adapter::CiPoller::busy);
        for (name, (poller, _)) in &mut self.active {
            poller.step_for(coordinator, Some(name), now, instant);
        }
    }

    fn next_poll_in(&self, now: StdInstant) -> Duration {
        self.active
            .values()
            .map(|(p, _)| p.next_poll_in(now))
            .min()
            .unwrap_or(Duration::MAX)
    }
}

/// Keep independent intake for each configured forge and metadata lookups for Forgejo.
#[derive(Default)]
pub(crate) struct NamedPollers {
    forgejo: Pollers<ForgejoPoller>,
    github: Pollers<forge_adapter::CiPoller<crate::github::Github>>,
    gitlab: Pollers<forge_adapter::CiPoller<crate::gitlab::Gitlab>>,
    gitea: Pollers<forge_adapter::CiPoller<crate::gitea::Gitea>>,
}

impl NamedPollers {
    fn configure(&mut self, state: &crate::State) {
        use wrq_core::ForgeConfig;
        // Forgejo uses the first host with any such tables. Other adapters
        // select the first host independently for each name.
        let mut found_forgejo = false;
        let mut visit = |config: &wrq_core::HostConfig| {
            let first = !found_forgejo;
            for (name, forge) in &config.forges {
                match forge {
                    ForgeConfig::Forgejo(_) if first => {
                        found_forgejo = true;
                        self.forgejo.mark(name, || ForgejoPoller {
                            name: Some(name.clone()),
                            ..Default::default()
                        });
                    }
                    ForgeConfig::Forgejo(_) => {}
                    ForgeConfig::Github(_) => self.github.mark(name, Default::default),
                    ForgeConfig::Gitlab(_) => self.gitlab.mark(name, Default::default),
                    ForgeConfig::Gitea(_) => self.gitea.mark(name, Default::default),
                }
            }
        };
        if let Some(pool) = &state.pool {
            for host in pool.hosts.values() {
                visit(host.ledger.config());
            }
        } else {
            visit(state.ledger.config());
        }
    }
}

impl ForgePolling for NamedPollers {
    fn step(&mut self, coordinator: &mut Manager<crate::SqliteStore>, now: u64) {
        let now = UnixMillis::from_millis(now);
        let instant = wrq_runner::clock::std_instant().into();
        self.configure(&coordinator.state);
        self.forgejo.reconcile(|poller| {
            poller.intake.busy()
                || poller
                    .resolving
                    .as_ref()
                    .is_some_and(|task| !task.is_finished())
        });
        if self.forgejo.active.len() != 1 {
            coordinator.forgejo_status = None;
        }
        for (poller, _) in self.forgejo.active.values_mut() {
            poller.step(coordinator, now, instant);
        }
        self.github.step(coordinator, now, instant);
        self.gitlab.step(coordinator, now, instant);
        self.gitea.step(coordinator, now, instant);
        // Discard deliveries for names removed between receipt and this pass.
        coordinator.forge_wakes.clear();
    }

    fn next_poll_in(&self, now: StdInstant) -> Duration {
        // Retired pollers have no deadlines; their completions still wake the manager.
        self.forgejo
            .active
            .values()
            .map(|(p, _)| p.next_poll_in(now))
            .min()
            .unwrap_or(Duration::MAX)
            .min(self.github.next_poll_in(now))
            .min(self.gitlab.next_poll_in(now))
            .min(self.gitea.next_poll_in(now))
    }

    fn finish(self: Box<Self>) {
        for poller in self.forgejo.all() {
            poller.finish();
        }
        for poller in self.github.all() {
            poller.finish();
        }
        for poller in self.gitlab.all() {
            poller.finish();
        }
        for poller in self.gitea.all() {
            poller.finish();
        }
    }
}

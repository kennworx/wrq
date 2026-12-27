//! CI intake and Forgejo's waiting-job lookup, metadata resolution and launch preparation.
use crate::forge_adapter::{
    self, ForgeAdapter, ForgePolling, Forgejo, Pin, Provisioned, Waiting, WaitingJob,
};
use crate::forgejo::{instance_jobs_polled, waiting_jobs_polled};
use crate::forgejo_job::{CiJobRequest, COMPOSE_FILE};
use crate::forgejo_registration::{Format, Registration};
use crate::{store_archive, CiHandle, Coordinator, Job, Store};
use anyhow::{Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::thread::JoinHandle;
use wrq_core::{ForgejoConfig, ForgejoScope};
use wrq_runner::Phase;

#[cfg(test)]
pub(crate) use forge_adapter::FORGET_AFTER_MS;

/// Every waiting job of the configured scope, before filtering by job label. A request that
/// fails fails the poll.
pub(crate) fn poll_all(config: &ForgejoConfig) -> Result<(Waiting, bool)> {
    let token = crate::forgejo::read_token(Path::new(&config.token_file))?;
    let registration = poll_registration(config)?;
    let waiting = match config.scope {
        ForgejoScope::Instance => poll_instance(config)?,
        ForgejoScope::Repositories => poll_repositories(config)?,
    };
    anyhow::ensure!(
        token == crate::forgejo::read_token(Path::new(&config.token_file))?
            && registration == poll_registration(config)?,
        "Forgejo credentials changed during poll"
    );
    Ok(waiting)
}

/// With a runner-local reference the coordinator has only the poll token.
pub(crate) fn poll_registration(config: &ForgejoConfig) -> Result<Option<Vec<u8>>> {
    if config.registration_secret.is_some() {
        return Ok(None);
    }
    std::fs::read(&config.registration_file)
        .context("cannot read Forgejo registration during poll")
        .map(Some)
}

/// One request per listed repository.
fn poll_repositories(config: &ForgejoConfig) -> Result<(Waiting, bool)> {
    let none = HashSet::new();
    let mut waiting = Vec::new();
    let mut complete = true;
    for repository in &config.repositories {
        let (jobs, page_complete) = waiting_jobs_polled(
            &config.api_url,
            repository,
            Path::new(&config.token_file),
            &none,
        )
        .with_context(|| format!("repository {repository}"))?;
        waiting.extend(jobs.into_iter().map(|job| (repository.clone(), job)));
        complete &= page_complete;
    }
    Ok((waiting, complete))
}

/// The instance scope: one request to the admin route. A job names its repository by id only, so
/// its source is `repo-<id>`.
fn poll_instance(config: &ForgejoConfig) -> Result<(Waiting, bool)> {
    let (jobs, complete) = instance_jobs_polled(
        &config.api_url,
        Path::new(&config.token_file),
        &HashSet::new(),
    )?;
    Ok((
        jobs.into_iter()
            .map(|job| (format!("repo-{}", job.repo_id), job))
            .collect(),
        complete,
    ))
}

/// The base64 gzip tar that holds only the compose file, as `store_archive` takes it.
fn tree_archive(compose: &str) -> Result<String> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_size(compose.len() as u64);
    header.set_mode(0o644);
    tar.append_data(&mut header, COMPOSE_FILE, compose.as_bytes())?;
    Ok(STANDARD.encode(tar.into_inner()?.finish()?))
}

/// Prepare a config without source metadata for existing tests.
#[cfg(test)]
pub(crate) fn prepare(
    request: &CiJobRequest,
    cpu_ids: &[u32],
    network: &str,
    labels: (&str, &str, &str),
) -> Result<Prepared> {
    let mut request = request.clone();
    let registration = resolve_registration(&mut request)?;
    prepare_with_source(
        &request,
        &registration,
        cpu_ids,
        network,
        labels,
        None,
        None,
    )
}

/// Read the registration before making any Docker resources. Only this local request gets the path.
pub(crate) fn resolve_registration(request: &mut CiJobRequest) -> Result<Registration> {
    if let Some(secret) = &request.registration_bytes {
        let text = std::str::from_utf8(&secret.0)
            .map_err(|_error| anyhow::anyhow!("inline Forgejo registration is not valid UTF-8"))?;
        let registration = Registration::parse(text)
            .map_err(|_error| anyhow::anyhow!("cannot parse inline Forgejo registration"))?;
        if registration.format != Format::Connections {
            if let Some(dir) = request.config_file.parent() {
                std::fs::create_dir_all(dir)
                    .context("cannot create the Forgejo config directory")?;
            }
            let path = request.config_file.with_extension("runner");
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)
                .context("cannot write inline Forgejo registration")?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .and_then(|()| file.write_all(&secret.0))
                .context("cannot write inline Forgejo registration")?;
            request.registration_file = path;
        }
        return Ok(registration);
    }
    if let Some(name) = &request.registration_secret {
        let (path, registration) = Registration::read_named(name)?;
        request.registration_file = path;
        return Ok(registration);
    }
    Registration::read(&request.registration_file)
}

/// Write the job's runner config for the CPU ids admission pinned it
/// to, readable by its owner only, before its container is created and the files are copied in.
/// A registration in the connections format is in the config (which then holds its token, and is
/// removed once the container has its copy) and is not copied as `.runner`; a `.runner` one is
/// copied, and its labels go in the config, which has no token then.
pub(crate) fn prepare_with_source(
    request: &CiJobRequest,
    registration: &Registration,
    cpu_ids: &[u32],
    network: &str,
    labels: (&str, &str, &str),
    source: Option<(&crate::ForgejoSource, &str)>,
    pool_quota: Option<u32>,
) -> Result<Prepared> {
    let in_config = registration.format == Format::Connections;
    let cpuset = cpu_ids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let text = request.config(&cpuset, network, labels, Some(registration))?;
    let frozen_source = source.map(|(source, name)| {
        let mut source = source.clone();
        source.workflow_id.clone_from(&request.workflow_id);
        (source, name)
    });
    let text = crate::forgejo_job::with_source_labels(
        &text,
        frozen_source.as_ref().map(|(source, name)| (source, *name)),
    )?;
    let text = if let Some(cpus) = pool_quota {
        let mut config: serde_norway::Value = serde_norway::from_str(&text)?;
        let options = config
            .get_mut("container")
            .and_then(|c| c.get_mut("options"))
            .context("Forgejo config has no container options")?;
        let value = options
            .as_str()
            .context("Forgejo options are not a string")?;
        *options = format!("{value} --cpus {cpus}").into();
        serde_norway::to_string(&config)?
    } else {
        text
    };
    if let Some(dir) = request.config_file.parent() {
        std::fs::create_dir_all(dir).context("cannot create the Forgejo config directory")?;
    }
    // `mode` applies to a new file only; a config left by an earlier start keeps its own.
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&request.config_file)
        .context("cannot write the Forgejo one-job config")?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .and_then(|()| file.write_all(text.as_bytes()))
        .context("cannot write the Forgejo one-job config")?;
    Ok(Prepared {
        files: request.files(in_config),
        config_has_token: in_config,
    })
}

/// What [`prepare_with_source`] made ready.
#[derive(Debug)]
pub(crate) struct Prepared {
    /// The local files to copy into the container, as `(source, target)`.
    pub(crate) files: Vec<(std::path::PathBuf, String)>,
    /// Whether the config file holds the runner's token.
    pub(crate) config_has_token: bool,
}

impl<S: Store> Coordinator<S> {
    /// Record what a poll saw and queue a CI job for each handle not recorded yet, then forget the
    /// handles unseen for `forget_after_ms`. Everything commits in one save, so a restart never
    /// starts a recorded handle again. A storage fault is the error; a handle that could not be
    /// queued does not hold up the others, and the first such problem is returned for reporting.
    #[cfg(test)]
    pub(crate) fn place_ci_jobs(
        &mut self,
        waiting: &[(String, WaitingJob)],
        now: u64,
        forget_after_ms: u64,
    ) -> Result<Option<anyhow::Error>> {
        self.apply_ci_poll(waiting, true, now, forget_after_ms)
    }

    /// Forgejo fixture entry point; production pollers apply results through their adapter.
    #[cfg(test)]
    pub(crate) fn apply_ci_poll(
        &mut self,
        waiting: &[(String, WaitingJob)],
        complete: bool,
        now: u64,
        forget_after_ms: u64,
    ) -> Result<Option<anyhow::Error>> {
        self.apply_named_ci_poll::<Forgejo>(None, waiting, complete, now, forget_after_ms)
    }

    /// Apply a poll using the provisioner of the adapter that produced it.
    #[expect(
        clippy::too_many_lines,
        reason = "apply the forge's handle changes in one transaction"
    )]
    pub(crate) fn apply_named_ci_poll<A: ForgeAdapter>(
        &mut self,
        name: Option<&str>,
        waiting: &[(String, WaitingJob)],
        complete: bool,
        now: u64,
        forget_after_ms: u64,
    ) -> Result<Option<anyhow::Error>> {
        self.state.assign_legacy_ci();
        let Some((config, pin)) = A::settings_for(&self.state, name) else {
            return Ok(None);
        };
        let forge_name = name
            .or_else(|| A::default_name(&self.state))
            .map(str::to_owned);
        // A validated raw handle cannot contain NUL. Length delimits even quoted forge names.
        // Only Forgejo may omit the prefix for its legacy unnamed handle namespace.
        let prefix = forge_name
            .as_deref()
            .filter(|n| A::NAME != "Forgejo" || Some(*n) != self.state.legacy_ci.name())
            .map(|n| format!("\0{}:{n}", n.len()));
        let own_handle = |key: &str| {
            prefix
                .as_ref()
                .map_or_else(|| !key.starts_with('\0'), |prefix| key.starts_with(prefix))
        };
        let key_for = |handle: &str| {
            prefix
                .as_ref()
                .map_or_else(|| handle.to_owned(), |prefix| format!("{prefix}{handle}"))
        };
        let present: HashSet<String> = waiting
            .iter()
            .map(|(_, job)| key_for(&job.handle))
            .collect();
        let omitted = |handle: &str| own_handle(handle) && !present.contains(handle);
        let missing: Vec<String> = self
            .state
            .ci_handles
            .iter()
            .filter(|(handle, known)| {
                omitted(handle)
                    && self
                        .state
                        .jobs
                        .get(&known.job)
                        .is_some_and(|job| job.phase == Phase::Queued)
            })
            .map(|(_, known)| known.job.clone())
            .collect();
        let mut changed = false;
        if complete {
            if self
                .deferred_intake
                .as_ref()
                .and_then(|pending| pending.forgejo_handle.as_deref())
                .is_some_and(omitted)
            {
                self.withdraw_forgejo_intake();
            }
            for id in missing {
                self.withdraw_omitted_ci_job(&id, now)?;
                changed = true;
            }
        }
        let mut problem = None;
        for (repository, job) in waiting {
            let key = key_for(&job.handle);
            if !own_handle(&key) {
                problem.get_or_insert_with(|| anyhow::anyhow!("invalid CI handle"));
                continue;
            }
            let place = self.forgejo_handle_needs_placement(&key, now);
            if place {
                let placed = A::provision(&config, repository, job).and_then(|provisioned| {
                    provisioned
                        .map(|mut provisioned| {
                            provisioned.metadata.forge_name.clone_from(&forge_name);
                            if let Some(ref mut gh) = provisioned.github_launch {
                                gh.forge_name.clone_from(&forge_name);
                            }
                            if let Some(ref mut gl) = provisioned.gitlab_launch {
                                gl.forge_name.clone_from(&forge_name);
                            }
                            if let Some(ref mut gt) = provisioned.gitea_launch {
                                gt.forge_name.clone_from(&forge_name);
                            }
                            if prefix.is_some() {
                                provisioned.qualify(&key);
                            }
                            self.place_ci_job(&key, provisioned, pin.as_ref(), now)
                        })
                        .transpose()
                });
                match placed {
                    Ok(queued) => changed |= queued.is_some(),
                    Err(mut error) => {
                        if self.defer_intake(&mut error, now, || {
                            let waiting = [(repository.clone(), job.clone())];
                            let settings = (config.clone(), pin.clone());
                            let forge_name = forge_name.clone();
                            (
                                Box::new(move |coordinator, now| {
                                    anyhow::ensure!(
                                        A::settings_for(&coordinator.state, forge_name.as_deref())
                                            .as_ref()
                                            == Some(&settings),
                                        "{} config or pin changed during intake; retry",
                                        A::NAME
                                    );
                                    coordinator.commit_deferred_ci::<A>(
                                        forge_name.as_deref(),
                                        &waiting,
                                        now,
                                        forget_after_ms,
                                    )
                                }),
                                Box::new(|result| {
                                    if let Err(error) = result {
                                        eprintln!("wrq: {} intake: {error:#}", A::NAME);
                                    }
                                }),
                            )
                        }) {
                            self.deferred_intake
                                .as_mut()
                                .expect("deferred Forgejo intake")
                                .forgejo_handle = Some(key);
                        } else {
                            problem.get_or_insert(error);
                        }
                    }
                }
            }
        }
        let before = self.state.ci_handles.len();
        let jobs = &self.state.jobs;
        self.state.ci_handles.retain(|key, known| {
            if !own_handle(key) {
                return true;
            }
            let stale = now.saturating_sub(known.last_seen_ms) >= forget_after_ms;
            if complete {
                !stale
            } else {
                !stale
                    || jobs
                        .get(&known.job)
                        .is_some_and(|job| job.phase != Phase::Ended)
            }
        });
        changed |= self.state.ci_handles.len() != before;
        if changed {
            self.unsaved = true;
            self.urgent_unsaved = true;
            self.store.save_as(&self.state, "forgejo_poll")?;
            self.unsaved = false;
            self.urgent_unsaved = false;
            self.saved_ms = now;
        }
        Ok(problem)
    }

    fn withdraw_omitted_ci_job(&mut self, id: &str, now: u64) -> Result<()> {
        self.cancel(id, now)?;
        self.state
            .jobs
            .get_mut(id)
            .expect("cancelled job")
            .forgejo_poll_withdrawn = true;
        Ok(())
    }

    fn forgejo_handle_needs_placement(&mut self, handle: &str, now: u64) -> bool {
        let Some(known) = self.state.ci_handles.get_mut(handle) else {
            return true;
        };
        // This refresh is intentionally in memory until a durable change requires a save.
        known.last_seen_ms = now;
        known.poll_withdrawn || withdrawn(self.state.jobs.get(&known.job))
    }

    fn commit_deferred_ci<A: ForgeAdapter>(
        &mut self,
        forge_name: Option<&str>,
        waiting: &[(String, WaitingJob); 1],
        now: u64,
        forget_after_ms: u64,
    ) -> Result<crate::Response> {
        let before = self.state.clone();
        let flags = (self.unsaved, self.urgent_unsaved);
        let result = self
            .apply_named_ci_poll::<A>(forge_name, waiting, false, now, forget_after_ms)
            .and_then(|problem| problem.map_or(Ok(crate::Response::default()), Err));
        if result.is_err() {
            self.state = before;
            (self.unsaved, self.urgent_unsaved) = flags;
        }
        result
    }

    /// Queue the job for one new handle. The last step that can fail comes before any state
    /// changes. A forgotten handle is recorded again without another start, unless its
    /// job was withdrawn by a poll before admission. That job can be rebuilt at the same id.
    fn place_ci_job(
        &mut self,
        handle: &str,
        provisioned: Provisioned,
        pin: Option<&Pin>,
        now: u64,
    ) -> Result<()> {
        let Provisioned {
            id,
            name,
            named,
            freeze_ready,
            source,
            metadata,
            compose,
            job_file,
            demand,
            launch,
            github_launch,
            gitlab_launch,
            gitea_launch,
        } = provisioned;
        let existing = self.state.jobs.get(&id);
        if existing.is_none() || withdrawn(existing) {
            if self.state.pool.is_none() {
                crate::image_fence::intake(self, true)?;
            }
            let tree = store_archive(&self.root, &tree_archive(&compose)?, self.limits)?;
            let priority = demand.priority;
            let platforms = pin.map(|(_, platform)| vec![platform.clone()]);
            let requires_host = launch
                .as_ref()
                .is_some_and(crate::forgejo_job::CiJobRequest::requires_settings_host)
                || github_launch
                    .as_ref()
                    .is_some_and(crate::github_launch::GithubCiRequest::requires_settings_host)
                || gitlab_launch
                    .as_ref()
                    .is_some_and(crate::gitlab_launch::GitlabCiRequest::requires_settings_host)
                || gitea_launch
                    .as_ref()
                    .is_some_and(crate::gitea::launch::GiteaCiRequest::requires_settings_host);
            let host = pin.filter(|_| requires_host).map(|(host, _)| host.clone());
            if let Some(pool) = &mut self.state.pool {
                let mut pool_job = wrq_core::PoolJob {
                    name: Some(name.clone()),
                    source: Some(source.for_pool(Some((&metadata, named)))),
                    request: demand,
                    platforms: platforms.clone(),
                    volumes: std::collections::BTreeSet::new(),
                    pinned: host.clone(),
                    requires_privileged: false,
                    tmpfs_mib: 0,
                    log_reserve_mib: wrq_core::ENGINE_LOG_CAP_MIB,
                    ci: true,
                };
                self.pool_fence.require(pool, &mut pool_job, &id)?;
                pool.submit(pool_job)?;
            } else {
                self.state.ledger.submit_ci(demand, Some(&name))?;
            }
            let job = Job {
                admitted: None,
                admitted_ms: None,
                lent_move: None,
                lent_placement: None,
                lent_growth_pending: None,
                lent_launch_cpus: None,
                direct_lent_launch_cpus: None,
                lent_placement_unknown: false,
                pool_placement_stale: Default::default(),
                run: crate::history::RunTrack::default(),
                prior_level_series: Vec::new(),
                prior_running_ms: 0,
                meter: crate::meter::Meter::default(),
                checkpoint: None,
                checkpoint_bytes: None,
                resume: None,
                attempts: Vec::new(),
                attempt_lines: None,
                attempt_number: 0,
                platforms,
                host,
                id: id.clone(),
                source,
                forgejo_log_checked: false,
                forgejo_poll_withdrawn: false,
                forgejo_job_named: named,
                ci_freeze_ready: freeze_ready,
                forgejo_trigger_pending: metadata.forge == "forgejo"
                    && metadata.repo_id != 0
                    && metadata.run_id != 0,
                main_service: None,
                forgejo: Some(metadata),
                privileged_services: vec![],
                job_file,
                rerun_on_loss: false,
                critical: false,
                name,
                args: vec![],
                tree,
                archive_sha256: None,
                source_tree_sha256: None,
                phase: Phase::Queued,
                outcome: None,
                written_bytes: None,
                log_bytes: None,
                submitted_ms: now,
                cpu_ids: vec![],
                attempt: None,
                fault: None,
                manager_note: None,
                start_not_confirmed_secs: None,
                start_confirmation_instance: None,
                start_reconciled: false,
                image_build_warning: None,
                tla: None,
                expectation: None,
                references: vec![],
                priority,
                held: None,
                frozen: false,
                ci_freeze_cap_reached: false,
                pause_requested: false,
                stopping_ms: None,
                ended_ms: None,
                size: None,
                ci: launch,
                github_ci: github_launch,
                gitlab_ci: gitlab_launch,
                gitea_ci: gitea_launch,
                progress: None,
                waiting: None,
                waiting_truncated: false,
                checkpoint_workers: None,
                original_selection: None,
                next_steps: None,
                cleaning_up: false,
                contact: wrq_core::JobContact::Running,
                grace_left_secs: None,
                host_lost_cpu_hold: false,
                model_dispatch_instance: None,
                prepared_start_retries: None,
                placement_preparation: None,
                placement_successor: false,
                placement_lease: None,
                host_state: None,
                lease: None,
                lease_until: 0,
                lease_window_ms: None,
                lease_expired: false,
            };
            self.state.jobs.insert(id.clone(), job);
        }
        self.state.ci_handles.insert(
            handle.to_owned(),
            CiHandle {
                job: id,
                last_seen_ms: now,
                poll_withdrawn: false,
            },
        );
        Ok(())
    }
}

impl Provisioned {
    fn qualify(&mut self, key: &str) {
        self.id = crate::forgejo_job::ci_job_id(key);
        self.demand.id = wrq_core::JobId::new(&self.id);
        if let Some(launch) = &mut self.launch {
            launch
                .config_file
                .set_file_name(format!("{}.yaml", self.id));
            launch.scoped_history = true;
        }
    }
}

fn withdrawn(job: Option<&Job>) -> bool {
    job.is_some_and(|job| job.forgejo_poll_withdrawn)
}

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

pub(super) fn record_run_trigger(source: &mut crate::ForgejoSource, run: &serde_json::Value) {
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
    next_resolve_ms: u64,
    repository_refusal_logged: bool,
}

#[cfg(test)]
pub(crate) use ForgejoPoller as CiPoller;

impl ForgejoPoller {
    pub(crate) fn step<S: Store>(&mut self, coordinator: &mut Coordinator<S>, now: u64) {
        self.resolve_step(coordinator, now);
        self.intake.step_for(coordinator, self.name.as_deref(), now);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "finish one lookup and start the next from the same forge cache"
    )]
    pub(crate) fn resolve_step<S: Store>(&mut self, coordinator: &mut Coordinator<S>, now: u64) {
        let Some(settings) = Forgejo::settings_for(&coordinator.state, self.name.as_deref()) else {
            return;
        };
        let (config, pin) = &settings;
        let publish_status = Forgejo::default_name(&coordinator.state).is_some();
        if self
            .resolving
            .as_ref()
            .is_some_and(|task| !task.is_finished())
            || (self.resolving.is_none() && now < self.next_resolve_ms)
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
        if self.resolving.is_some() || now < self.next_resolve_ms {
            return;
        }
        self.next_resolve_ms = now.saturating_add(config.poll_interval_secs.saturating_mul(1000));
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
        coordinator: &mut Coordinator<S>,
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
    fn step(&mut self, coordinator: &mut Coordinator<crate::SqliteStore>, now: u64) {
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
                .step(coordinator, now);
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
                .step_for(coordinator, Some(&name), now);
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
                .step_for(coordinator, Some(&name), now);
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

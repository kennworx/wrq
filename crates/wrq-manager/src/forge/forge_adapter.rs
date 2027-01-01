//! Forge operations used by CI intake and execution.
use crate::forgejo_job::CiJobRequest;
use crate::service::Background;
use crate::{ForgeSource, Job, Manager, Source, SqliteStore, State};
use anyhow::Result;
use std::time::{Duration, Instant as StdInstant};
use tokio::time::Instant;
use wrq_core::{Admission, ForgejoConfig, JobId, JobRequest, UnixMillis};
use wrq_runner::{Attempt, PreparedImages, RunRequest, Runner};

/// A waiting CI job and its requested labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingJob {
    /// Opaque identifier for the job attempt.
    pub handle: String,
    /// Workflow `runs-on` labels.
    pub labels: Vec<String>,
    /// Repository id, or 0 when the poll did not supply one.
    pub repo_id: u64,
    /// Run id used for metadata lookup, or 0 when unavailable.
    pub run_id: u64,
    /// The workflow job's name.
    pub name: String,
    /// The commit SHA reported for this queued job, if the forge supplied it.
    pub head_sha: Option<String>,
    /// Verified forge metadata captured during discovery (used by GitHub).
    pub metadata: Option<ForgeSource>,
}

pub(crate) type Waiting = Vec<(String, WaitingJob)>;
/// Settings host and its platform. Host-local dependencies pin placement to this host.
pub(crate) type Pin = (String, String);
pub(crate) type StartFence<'a, 'b> = Option<(
    &'a PreparedImages,
    &'b mut dyn FnMut() -> std::io::Result<()>,
)>;

pub(crate) struct Provisioned {
    pub(crate) named: bool,
    pub(crate) freeze_ready: bool,
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) source: Source,
    pub(crate) metadata: ForgeSource,
    pub(crate) compose: String,
    pub(crate) job_file: String,
    pub(crate) demand: JobRequest,
    /// Kept in the existing durable job and runner request format (Forgejo).
    pub(crate) launch: Option<CiJobRequest>,
    /// Secret-free GitHub Actions JIT runner launch parameters.
    pub(crate) github_launch: Option<crate::github_launch::GithubCiRequest>,
    /// Secret-free GitLab CI listener launch parameters.
    pub(crate) gitlab_launch: Option<crate::gitlab_launch::GitlabCiRequest>,
    /// Secret-free Gitea Actions ephemeral runner launch parameters.
    pub(crate) gitea_launch: Option<crate::gitea::launch::GiteaCiRequest>,
}

// Discovery can be implemented before a forge is ready to bind a lifecycle at startup.
pub(crate) trait ForgeAdapter: Sized + 'static {
    type Settings: Clone + PartialEq + Send + 'static;
    type PollCredentials: PartialEq + Send + 'static;
    const NAME: &'static str;
    /// Warning message when a poll finishes with `complete == false`, or `None` when the forge
    /// never authorizes withdrawal from poll listings.
    const INCOMPLETE_POLL: Option<&'static str>;

    fn settings_for(state: &State, name: Option<&str>) -> Option<(Self::Settings, Option<Pin>)>;
    #[cfg(test)]
    fn settings(state: &State) -> Option<(Self::Settings, Option<Pin>)> {
        Self::settings_for(state, None)
    }
    fn default_name(_state: &State) -> Option<&str> {
        None
    }
    fn poll_interval(settings: &Self::Settings) -> Duration;
    /// Snapshot the credentials whose rotation invalidates a poll in flight.
    fn poll_credentials(settings: &Self::Settings) -> Result<Self::PollCredentials>;
    /// Use the same credentials for every request in this listing.
    fn poll_with_credentials(
        settings: &Self::Settings,
        credentials: &Self::PollCredentials,
    ) -> Result<(Waiting, bool)>;
    #[cfg(test)]
    fn poll(settings: &Self::Settings) -> Result<(Waiting, bool)> {
        Discovery::<Self>::fetch(settings)?.checked(settings)
    }
    /// Prepare a launch request, or skip a job that did not ask for wrq.
    fn provision(
        settings: &Self::Settings,
        repository: &str,
        job: &WaitingJob,
    ) -> Result<Option<Provisioned>>;
}

/// The poller selected with a coordinator's lifecycle binding.
pub(crate) trait ForgePolling {
    /// `now` is the manager tick's event timestamp, in Unix milliseconds.
    fn step(&mut self, coordinator: &mut Manager<SqliteStore>, now: u64);
    /// Time until the next request, or `Duration::MAX` if only a wake can make progress.
    fn next_poll_in(&self, now: StdInstant) -> Duration;
    fn finish(self: Box<Self>);
}

pub(crate) trait ForgeLifecycle: Sync {
    /// Bind intake to the same adapter that handles this coordinator's CI lifecycle.
    fn poller(&self) -> Box<dyn ForgePolling>;
    fn start(
        &self,
        runner: &Runner,
        job: &Job,
        request: RunRequest<'_>,
        admission: &Admission,
        fence: StartFence<'_, '_>,
    ) -> Result<Attempt>;
    fn read_outcome(
        &self,
        state: &State,
        job: &Job,
        attempt: Attempt,
    ) -> std::thread::JoinHandle<Result<Attempt>>;
    fn cancel_queued(&self, state: &mut State, id: &JobId);
    fn cancel_running(&self, job: &mut Job, now: u64);
}

/// How long a handle that no poll sees waiting any more stays recorded.
pub(crate) const FORGET_AFTER: Duration = Duration::from_mins(10);

#[cfg(test)]
pub(crate) const FORGET_AFTER_MS: u64 = FORGET_AFTER.as_secs() * 1000;

pub(super) fn poll_interval_from_secs(seconds: u64) -> Duration {
    // Keep the old millisecond ceiling for an oversized configured interval.
    Duration::from_secs(seconds).min(Duration::from_millis(u64::MAX))
}

/// Start-to-start cadence. Keep the span separate to avoid overflowing an instant.
#[derive(Default)]
pub(super) struct PollCadence(Option<(Instant, Duration)>);

impl PollCadence {
    fn remaining(&self, now: Instant) -> Option<Duration> {
        let (started, interval) = self.0?;
        Some(interval.saturating_sub(now.saturating_duration_since(started)))
    }

    pub(super) fn due(&self, now: Instant) -> bool {
        self.remaining(now).is_none_or(|wait| wait.is_zero())
    }

    pub(super) fn next_poll_in(&self, now: StdInstant, pending: bool) -> Duration {
        // Completion wakes the manager, even if the request runs past its interval.
        if pending {
            Duration::MAX
        } else {
            self.remaining(now.into()).unwrap_or(Duration::MAX)
        }
    }

    pub(super) fn schedule(&mut self, now: Instant, interval: Duration) {
        self.0 = Some((now, interval));
    }
}

/// Keep the credential snapshot until intake, not just until the HTTP call returns.
struct Discovery<A: ForgeAdapter> {
    credentials: A::PollCredentials,
    listing: (Waiting, bool),
}

impl<A: ForgeAdapter> Discovery<A> {
    fn fetch(settings: &A::Settings) -> Result<Self> {
        let credentials = A::poll_credentials(settings)?;
        let listing = A::poll_with_credentials(settings, &credentials)?;
        Ok(Self {
            credentials,
            listing,
        })
    }

    fn checked(self, settings: &A::Settings) -> Result<(Waiting, bool)> {
        anyhow::ensure!(
            self.credentials == A::poll_credentials(settings)?,
            "{} credentials changed during poll",
            A::NAME
        );
        Ok(self.listing)
    }
}

type PollResult<A> = Result<(<A as ForgeAdapter>::Settings, Option<Pin>, Discovery<A>)>;

/// Poll off the coordinator loop, and apply a result only under the settings it used.
pub(crate) struct CiPoller<A: ForgeAdapter> {
    cadence: PollCadence,
    running: Option<Background<PollResult<A>>>,
    problem: Option<String>,
}

impl<A: ForgeAdapter> Default for CiPoller<A> {
    fn default() -> Self {
        Self {
            cadence: PollCadence::default(),
            running: None,
            problem: None,
        }
    }
}

impl<A: ForgeAdapter> CiPoller<A> {
    pub(crate) fn step_for<S: crate::Store>(
        &mut self,
        coordinator: &mut Manager<S>,
        name: Option<&str>,
        now: UnixMillis,
        instant: Instant,
    ) {
        // Shorten the existing deadline, even during a poll. A burst needs just one
        // follow-up, and a replay must not start more than one poll per second.
        if name.is_some_and(|name| coordinator.forge_wakes.remove(name)) {
            if let Some((_, interval)) = &mut self.cadence.0 {
                *interval = (*interval).min(Duration::from_secs(1));
            }
        }
        if let Some(task) = self.running.take_if(|task| task.is_finished()) {
            let polled = task
                .join()
                .map_err(|_panic| anyhow::anyhow!("the poll panicked"))
                .and_then(|result| {
                    let (settings, pin, discovery) = result?;
                    anyhow::ensure!(
                        A::settings_for(&coordinator.state, name).is_some_and(
                            |(current, current_pin)| current == settings && current_pin == pin
                        ),
                        "{} config changed during poll",
                        A::NAME
                    );
                    discovery.checked(&settings)
                });
            let problem = match polled {
                Ok((waiting, complete)) => {
                    let problem = coordinator
                        .apply_named_ci_poll::<A>(name, &waiting, complete, now, FORGET_AFTER)
                        .unwrap_or_else(Some);
                    match (complete, A::INCOMPLETE_POLL) {
                        (false, Some(incomplete)) => Some(match problem {
                            Some(error) => error.context(incomplete),
                            None => anyhow::anyhow!(incomplete),
                        }),
                        _ => problem,
                    }
                }
                Err(error) => Some(error),
            };
            let label = name.filter(|name| Some(*name) != A::default_name(&coordinator.state));
            if let Some(line) = self.changed_for(label, problem.map(|error| format!("{error:#}"))) {
                eprintln!("{line}");
            }
        }
        if self.running.is_none() && self.cadence.due(instant) {
            let Some((settings, pin)) = A::settings_for(&coordinator.state, name) else {
                self.cadence = PollCadence::default();
                return;
            };
            self.cadence.schedule(instant, A::poll_interval(&settings));
            let wake = coordinator.background_wake.clone();
            self.running = Some(Background::spawn(wake, move || {
                let discovery = Discovery::<A>::fetch(&settings)?;
                Ok((settings, pin, discovery))
            }));
        }
    }

    /// The line to print when the problem differs from the last one reported, if any.
    pub(crate) fn changed_for(
        &mut self,
        name: Option<&str>,
        problem: Option<String>,
    ) -> Option<String> {
        if problem == self.problem {
            return None;
        }
        let label = name.map_or_else(
            || A::NAME.to_owned(),
            |name| format!("{} {name:?}", A::NAME),
        );
        let line = problem.as_ref().map_or_else(
            || format!("wrq: {label} poll recovered"),
            |message| format!("wrq: {label} poll: {message}"),
        );
        self.problem = problem;
        Some(line)
    }

    pub(crate) fn busy(&self) -> bool {
        self.running
            .as_ref()
            .is_some_and(|task| !task.is_finished())
    }

    #[cfg(test)]
    pub(crate) fn poll_finished(&self) -> bool {
        self.running.as_ref().is_some_and(Background::is_finished)
    }

    /// Join the poll in flight, so it cannot outlive the service.
    pub(crate) fn finish(self) {
        if let Some(task) = self.running {
            let _polled = task.join();
        }
    }
}

impl<A: ForgeAdapter> ForgePolling for CiPoller<A> {
    fn step(&mut self, coordinator: &mut Manager<SqliteStore>, now: u64) {
        self.step_for(
            coordinator,
            None,
            UnixMillis::from_millis(now),
            wrq_runner::clock::std_instant().into(),
        );
    }

    fn next_poll_in(&self, now: StdInstant) -> Duration {
        self.cadence.next_poll_in(now, self.running.is_some())
    }

    fn finish(self: Box<Self>) {
        CiPoller::finish(*self);
    }
}

/// In-process startup choice, separate from the persisted host or pool configuration.
pub(crate) struct ForgeStartup<T> {
    pub(crate) config: T,
    pub(crate) forge: &'static dyn ForgeLifecycle,
}

impl<T> From<T> for ForgeStartup<T> {
    fn from(config: T) -> Self {
        Self {
            config,
            forge: &Forgejo,
        }
    }
}

/// The only production adapter.
pub(crate) struct Forgejo;

/// Ownership of the old unqualified handle, CI job id and admission history namespace.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) enum LegacyCi {
    #[default]
    Unassigned,
    Named(String),
    Disabled,
}

impl LegacyCi {
    pub(crate) fn unassigned(&self) -> bool {
        matches!(self, Self::Unassigned)
    }

    pub(crate) fn name(&self) -> Option<&str> {
        match self {
            Self::Named(name) => Some(name),
            _ => None,
        }
    }

    pub(crate) fn job_forge_name<'a>(
        &'a self,
        job: &'a Job,
        config: &'a wrq_core::HostConfig,
    ) -> Option<&'a str> {
        job.forgejo
            .as_ref()
            .and_then(|source| source.forge_name.as_deref())
            .or_else(|| self.name())
            .or_else(|| single_forge_name(config))
    }
}

impl State {
    pub(crate) fn assign_legacy_ci(&mut self) {
        if !self.legacy_ci.unassigned() {
            return;
        }
        if let Some((config, _)) = Forgejo::host_config(self) {
            let legacy = {
                let mut forges = config.forgejo_forges();
                match (forges.next(), forges.next()) {
                    (None, _) => LegacyCi::Unassigned,
                    (Some((name, _)), None) => LegacyCi::Named(name.to_owned()),
                    _ => LegacyCi::Disabled,
                }
            };
            self.legacy_ci = legacy;
        }
    }
}

/// Display policy from the CI host, independent of the jobs in a page or window.
pub(crate) struct ForgeNames {
    multiple: bool,
    legacy: Option<String>,
}

impl ForgeNames {
    pub(crate) fn capture(state: &State) -> Self {
        let count = match &state.pool {
            Some(pool) => {
                let mut names = std::collections::BTreeSet::new();
                for host in pool.hosts.values() {
                    names.extend(host.ledger.config().forges.keys().map(String::as_str));
                }
                names.len()
            }
            None => state.ledger.config().forges.len(),
        };
        Self {
            multiple: count > 1,
            legacy: state.legacy_ci.name().map(str::to_owned),
        }
    }

    pub(crate) fn visible<'a>(
        &'a self,
        recorded: Option<&'a str>,
        detail: bool,
    ) -> Option<&'a str> {
        recorded
            .or(self.legacy.as_deref())
            .filter(|_| detail || self.multiple)
    }

    pub(crate) fn source(
        &self,
        source: Option<&crate::ForgeSource>,
        detail: bool,
    ) -> Option<crate::ForgeSource> {
        source.map(|source| crate::ForgeSource {
            forge_name: self
                .visible(source.forge_name.as_deref(), detail)
                .map(str::to_owned),
            ..source.clone()
        })
    }
}

pub(crate) fn single_forge_name(config: &wrq_core::HostConfig) -> Option<&str> {
    let mut forges = config.forgejo_forges();
    let (name, _) = forges.next()?;
    forges.next().is_none().then_some(name)
}

impl Forgejo {
    /// In a pool select the first host with Forgejo settings, then poll its Forgejo tables.
    pub(crate) fn host_config(state: &State) -> Option<(&wrq_core::HostConfig, Option<Pin>)> {
        Self::ci_host_config(state.pool.as_ref(), &state.ledger)
    }

    pub(crate) fn ci_host_config<'a>(
        pool: Option<&'a wrq_core::Pool>,
        ledger: &'a wrq_core::Ledger,
    ) -> Option<(&'a wrq_core::HostConfig, Option<Pin>)> {
        match pool {
            Some(pool) => pool.hosts.values().find_map(|host| {
                let config = host.ledger.config();
                config
                    .forgejo_forges()
                    .next()
                    .is_some()
                    .then(|| (config, Some((host.name.clone(), host.platform.clone()))))
            }),
            None => Some((ledger.config(), None)),
        }
    }

    pub(crate) fn uses_registration_secret(job: &Job) -> bool {
        job.ci
            .as_ref()
            .is_some_and(CiJobRequest::has_pool_registration)
    }

    pub(crate) fn job_config<'a>(state: &'a State, job: &Job) -> Option<&'a ForgejoConfig> {
        let config = match &state.pool {
            Some(pool) if !Self::uses_registration_secret(job) => {
                pool.hosts.get(job.host.as_deref()?)?.ledger.config()
            }
            _ => Self::host_config(state)?.0,
        };
        let name = state.legacy_ci.job_forge_name(job, config)?;
        config.forges.get(name)?.as_forgejo()
    }
}

impl ForgeAdapter for Forgejo {
    type Settings = ForgejoConfig;
    type PollCredentials = (String, Option<Vec<u8>>);
    const NAME: &'static str = "Forgejo";
    const INCOMPLETE_POLL: Option<&'static str> =
        Some("Forgejo response reached the safety limit of 50 records");

    fn settings_for(state: &State, name: Option<&str>) -> Option<(ForgejoConfig, Option<Pin>)> {
        let (config, pin) = Self::host_config(state)?;
        let name = name.or_else(|| single_forge_name(config))?;
        Some((config.forges.get(name)?.as_forgejo()?.clone(), pin))
    }

    fn default_name(state: &State) -> Option<&str> {
        single_forge_name(Self::host_config(state)?.0)
    }

    fn poll_interval(settings: &ForgejoConfig) -> Duration {
        poll_interval_from_secs(settings.poll_interval_secs)
    }

    fn poll_credentials(settings: &ForgejoConfig) -> Result<Self::PollCredentials> {
        Ok((
            crate::forgejo::read_token(std::path::Path::new(&settings.token_file))?,
            crate::forgejo_ci::poll_registration(settings)?,
        ))
    }

    fn poll_with_credentials(
        settings: &ForgejoConfig,
        credentials: &Self::PollCredentials,
    ) -> Result<(Waiting, bool)> {
        crate::forgejo_ci::poll_with_token(settings, &credentials.0)
    }

    fn provision(
        config: &ForgejoConfig,
        repository: &str,
        job: &WaitingJob,
    ) -> Result<Option<Provisioned>> {
        use crate::forgejo_job::{ci_job_id, ci_job_request, profile_for_labels, JOB_NAME};
        if config
            .job_label
            .as_ref()
            .is_some_and(|label| !job.labels.contains(label))
        {
            return Ok(None);
        }
        let (profile, freeze_ready) =
            profile_for_labels(&job.labels, config).map_err(anyhow::Error::msg)?;
        let mut launch = ci_job_request(&job.handle, repository, profile, config)?;
        launch.priority = crate::forgejo_job::ci_priority(&job.labels, launch.priority);
        let id = ci_job_id(&job.handle);
        let name = if job.name.is_empty() {
            JOB_NAME.to_owned()
        } else {
            job.name.clone()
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
                worktree: format!("forgejo:{repository}"),
                agent: None,
                branch: None,
                repository: None,
                owner: None,
            },
            metadata: ForgeSource {
                forge: "forgejo".into(),
                forge_name: None,
                repo_id: job.repo_id,
                run_id: job.run_id,
                project: format!("repo-{}", job.repo_id),
                commit: None,
                run: None,
                r#ref: None,
                branch: None,
                branch_checked: false,
                run_url: None,
                title: None,
                workflow_id: None,
                actor: None,
                event: None,
                resolved_repository: false,
            },
            launch: Some(launch),
            github_launch: None,
            gitlab_launch: None,
            gitea_launch: None,
        }))
    }
}

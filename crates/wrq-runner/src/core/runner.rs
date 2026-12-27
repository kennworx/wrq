//! Preparing and saving attempts. Mutations are serialized by the caller, as with the ledger.

use crate::{
    docker,
    identity_locks::{lock, IdentityLocks},
    logs::LogLine,
    model::{Attempt, Phase, PlacementPreparation, ResourceUse, RunRequest, RunnerConfig},
    round::Round,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};
use wrq_core::{
    compose_override, Compose, OverrideRequest, COMPONENT_JOB, LABEL_COMPONENT, LABEL_MANAGED,
};

type VolumeIdentity<'a> = (&'a str, Arc<RwLock<()>>);

/// A runner fault. Start and log faults become the attempt's `error` outcome. Other observation
/// and storage faults are returned so callers can retry observation without rerunning the job.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The attempt's files could not be read or written.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// Persistent state or Docker's reply was malformed.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// A runner-local database could not be read or written.
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    /// Docker refused a command.
    #[error("{0}")]
    Docker(String),
    /// The engine explicitly refused the job's logging driver or its options.
    #[error("docker compose create: engine refused the logging driver or options")]
    LogOptionRefused,
    /// A Docker wait client was cancelled without affecting its container.
    #[error("wait cancelled")]
    Cancelled,
    /// The daemon returned an HTTP error to a log request.
    #[error("HTTP {0}")]
    LogHttp(u16),
    /// A declaration cannot safely be run.
    #[error("{0}")]
    Invalid(String),
    /// The supplied prepared image claim cannot be handed to a start.
    #[error("prepared image claim is stale")]
    StalePreparedClaim,
    /// The compose override cannot be generated.
    #[error(transparent)]
    Override(#[from] wrq_core::OverrideError),
    /// The compose file cannot be read.
    #[error(transparent)]
    Compose(#[from] wrq_core::ComposeError),
    /// The compose override cannot be encoded.
    #[error(transparent)]
    Yaml(#[from] serde_norway::Error),
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

#[derive(serde::Deserialize, serde::Serialize)]
struct StartReceipt {
    process: String,
    expires: Duration,
}

#[derive(Clone, Copy)]
enum StartMode {
    Launch,
    PreparePlacement(u64),
}

pub(crate) trait IoContext<T> {
    fn at(self, step: &str, path: &Path) -> std::io::Result<T>;
}

impl<T> IoContext<T> for std::io::Result<T> {
    fn at(self, step: &str, path: &Path) -> std::io::Result<T> {
        self.map_err(|error| {
            std::io::Error::new(error.kind(), format!("{step} {}: {error}", path.display()))
        })
    }
}

// The detailed poll marks are limited to the first 30 seconds of an attempt.
pub(crate) fn detailed_poll_enabled(started: u64, now: u64) -> bool {
    now.saturating_sub(started) < 30_000
}

pub(crate) fn detailed_mark(id: &str, name: &'static str, enabled: bool) {
    if enabled {
        phase_mark(id, name, now());
    }
}

// Epoch milliseconds make marks from the coordinator, runner and Docker comparable.
pub(crate) fn phase_mark(id: &str, name: &'static str, ms: u64) {
    phase_mark_source(id, name, ms, None);
}

pub(crate) fn phase_mark_source(id: &str, name: &'static str, ms: u64, source: Option<&str>) {
    let suffix = source.map_or_else(String::new, |value| format!(" source={value}"));
    eprintln!("phase job={id} name={name} ms={ms}{suffix}");
    #[cfg(test)]
    PHASE_MARKS.with(|marks| marks.borrow_mut().push((id.to_owned(), name, ms)));
}

#[cfg(test)]
thread_local! {
    static PHASE_MARKS: std::cell::RefCell<Vec<(String, &'static str, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn take_phase_marks() -> Vec<(&'static str, u64)> {
    take_phase_events()
        .into_iter()
        .map(|(_, name, ms)| (name, ms))
        .collect()
}

#[cfg(test)]
pub(crate) fn take_phase_events() -> Vec<(String, &'static str, u64)> {
    PHASE_MARKS.with(|marks| std::mem::take(&mut *marks.borrow_mut()))
}

/// Runs jobs on the local Docker daemon and stores their attempts under `root`. Call `poll` for
/// active jobs and `maintain` every few minutes. `new` recovers saved attempts and sweeps orphans.
pub struct Runner {
    pub(crate) start_clock: (String, Instant),
    pub(crate) root: PathBuf,
    /// Image build operations and their separate logs.
    pub builds: crate::Builds,
    pub(crate) config: RunnerConfig,
    pub(crate) configured_images: std::sync::RwLock<Vec<String>>,
    /// The instance id (`wrq.runner` on every resource this runner creates).
    pub(crate) instance: String,
    pub(crate) scratch: Option<crate::ScratchDirs>,
    pub(crate) job_logs: crate::job_logs::JobLogs,
    pub(crate) oom: crate::oom::Observer,
    /// The latest readings of the running containers' use, and what takes them ([`Runner::sample_stats`]).
    pub(crate) sampled: crate::stats::Sampled,
    pub(crate) waiters: crate::waiters::Waiters,
    pub(crate) container_api_proxies: crate::container_api_proxy::ContainerApiProxies,
    pub(crate) device_writes: Option<std::sync::Mutex<crate::device_writes::DeviceWrites>>,
    pub(crate) teardown_images: std::sync::Mutex<BTreeMap<String, std::time::Instant>>,
    pub(crate) image_report: std::sync::Mutex<Option<wrq_core::ImageReport>>,
    pub(crate) image_sweep_after: std::sync::Mutex<String>,
    pub(crate) remote_sweep_keys: std::sync::Arc<crate::SweepBuildKeys>,
    pub(crate) remote_sweep_keys_at: std::sync::Mutex<Option<Instant>>,
    pub(crate) image_use_coverage: Option<std::sync::Arc<crate::ImageUseCoverage>>,
    pub(crate) state_volume: std::sync::Mutex<crate::state_volume::Watch>,
    pub(crate) symlink_faults: std::sync::Mutex<BTreeMap<PathBuf, std::time::Instant>>,
    pub(crate) quota_removals: crate::job_cpu_quota::Removals,
    pub(crate) cleaning_attempts: std::sync::Mutex<BTreeSet<String>>,
    pub(crate) attempt_locks: IdentityLocks,
    pub(crate) volume_locks: IdentityLocks<std::sync::RwLock<()>>,
    pub(crate) attempt_stores: std::sync::Mutex<Option<RunnerStores>>,
}

pub(crate) struct RunnerStores {
    pub(crate) attempts: std::sync::Arc<dyn crate::attempt_db::AttemptStore>,
    pub(crate) logs: std::sync::Arc<dyn crate::attempt_db::AttemptLogStore>,
}

struct ModelStart<'a> {
    compose: &'a str,
    exec: &'a crate::ExecRequest,
    expected: &'a wrq_core::Expectation,
    checkpoint: Option<&'a crate::Checkpoint>,
}

impl Runner {
    /// Open durable attempt storage, recover attempts and remove old labelled orphans.
    pub fn new(root: PathBuf, config: RunnerConfig) -> Result<Self> {
        let runner = Self::open(root, config)?;
        runner.maintain()?;
        Ok(runner)
    }

    /// Open durable attempt storage and do nothing else. The caller runs `maintain` (which `new`
    /// does) before relying on any attempt: a service that answers while it recovers does so on a
    /// thread of its own. Refuse to open if existing volume reservations cannot be restored.
    pub fn open(root: PathBuf, config: RunnerConfig) -> Result<Self> {
        if config.log_cap < 512 {
            return Err(Error::Invalid(
                "log_cap must be at least 512 bytes, including the omission marker".into(),
            ));
        }
        fs::create_dir_all(&root).at("create runner directory", &root)?;
        let original = root.clone();
        let root = fs::canonicalize(root).at("canonicalize runner directory", &original)?;
        let restored = crate::volume_reservations::VolumeReservations::restore_names(&root)?;
        let device_writes = config.disk_device.as_deref().and_then(|device| {
            match crate::device_writes::DeviceWrites::open(&root, device) {
                Ok(writes) => Some(std::sync::Mutex::new(writes)),
                Err(error) => {
                    eprintln!("wrq: device write sampling disabled until restart: {error}");
                    None
                }
            }
        });
        let instance = crate::instance::load(&root)?;
        crate::Claims::new(&root, &instance).retire_ready_on_open()?;
        let scratch = config.scratch_dir.as_deref().and_then(|path| {
            match crate::scratch_dirs::startup(path, &instance) {
                Ok(scratch) => Some(scratch),
                Err(error) => {
                    eprintln!("wrq: {error}; scratch is disabled until restart");
                    None
                }
            }
        });
        let job_logs = crate::job_logs::JobLogs::open(&instance, &config.log_dir)?;
        let mut builds = crate::Builds::new(&root, &instance, config.log_cap);
        if let Some(socket) = crate::socket_client::resolve_socket_path() {
            builds = builds.with_build_helper(socket);
        }
        builds.set_job_image(config.job_image.clone());
        let mut configured_images = config.image_names.clone();
        configured_images.extend(config.optional_image_names.iter().cloned());
        Ok(Self {
            start_clock: (crate::instance::random_id()?, Instant::now()),
            builds,
            instance,
            scratch,
            job_logs,
            root,
            configured_images: std::sync::RwLock::new(configured_images),
            config,
            oom: crate::oom::Observer::new(
                cfg!(target_os = "linux").then(|| PathBuf::from("/sys/fs/cgroup")),
            ),
            sampled: crate::stats::Sampled::default(),
            waiters: crate::waiters::Waiters::default(),
            container_api_proxies: crate::container_api_proxy::ContainerApiProxies::default(),
            device_writes,
            teardown_images: std::sync::Mutex::default(),
            image_report: std::sync::Mutex::default(),
            image_sweep_after: std::sync::Mutex::default(),
            remote_sweep_keys: std::sync::Arc::new(std::sync::Mutex::new(None)),
            remote_sweep_keys_at: std::sync::Mutex::default(),
            image_use_coverage: None,
            state_volume: std::sync::Mutex::default(),
            symlink_faults: std::sync::Mutex::new(BTreeMap::new()),
            quota_removals: crate::job_cpu_quota::Removals::default(),
            cleaning_attempts: std::sync::Mutex::default(),
            attempt_locks: IdentityLocks::default(),
            volume_locks: IdentityLocks::with_restored(restored),
            attempt_stores: std::sync::Mutex::new(None),
        })
    }

    /// Open `attempts/` under the combined service root and start a fresh image-use coverage window.
    pub fn open_combined(root: &Path, config: RunnerConfig) -> Result<Self> {
        let mut runner = Self::open(root.join("attempts"), config)?;
        // Keep even a malformed journal path outside attempt recovery's directory scan.
        match crate::ImageUseCoverage::open(root) {
            Ok(coverage) => runner.image_use_coverage = Some(std::sync::Arc::new(coverage)),
            Err(error) => eprintln!("wrq: image-use coverage unavailable until restart: {error}"),
        }
        runner
            .builds
            .set_combined_coverage(runner.image_use_coverage.clone());
        Ok(runner)
    }

    /// This combined process's journal. Absence means there is no trustworthy coverage record.
    #[must_use]
    pub fn image_use_coverage(&self) -> Option<&crate::ImageUseCoverage> {
        self.image_use_coverage.as_deref()
    }

    /// Open this runner's durable store for prepared Compose image claims.
    #[must_use]
    pub fn image_claims(&self) -> crate::Claims {
        crate::Claims::new(&self.root, &self.instance)
    }

    /// Set the loop's wake channel for container exit waits.
    pub fn set_exit_wake(&self, wake: std::sync::mpsc::Sender<()>) {
        self.waiters.set_wake(wake);
    }

    /// Whether a container exit has requested a service pass.
    #[must_use]
    pub fn exit_wake_pending(&self) -> &std::sync::atomic::AtomicBool {
        &self.waiters.pending
    }

    /// Exit facts recorded by the container waiters.
    #[must_use]
    pub fn exit_notes(&self) -> &crate::ExitNotes {
        &self.waiters.notes
    }

    /// A pending note for an attempt with exactly one registered container.
    #[must_use]
    pub fn note_for_poll(&self, id: &str) -> Option<crate::ExitNote> {
        self.waiters.note_for_poll(id)
    }

    /// Cancel and join exit waits without stopping the jobs' containers.
    pub fn stop_exit_waiters(&self) {
        self.waiters.shutdown();
    }

    /// The effective host configuration.
    pub fn config(&self) -> &RunnerConfig {
        &self.config
    }

    /// Hold the accepted image references unchanged through resolution and removal.
    pub fn configured_images(&self) -> Result<std::sync::RwLockReadGuard<'_, Vec<String>>> {
        self.configured_images
            .read()
            .map_err(|error| Error::Invalid(format!("cannot read configured images: {error}")))
    }

    /// Reserve publication of new references for a reload without blocking the service loop.
    pub fn try_reload_images(&self) -> Result<std::sync::RwLockWriteGuard<'_, Vec<String>>> {
        self.configured_images
            .try_write()
            .map_err(|error| Error::Invalid(format!("cannot reload configured images: {error}")))
    }

    /// The runner's instance id: random, kept in its state directory across restarts, and put on
    /// every resource it creates as `wrq.runner`.
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// Name of the labelled default network created for an attempt. It takes the project name for
    /// the attempt, as `start` does, and asking again or starting afterwards gives the same name.
    pub fn default_network(&self, id: &str) -> Result<String> {
        valid_id(id)?;
        let identity = self.attempt_locks.get(id)?;
        let _attempt = lock(&identity)?;
        Ok(format!("{}-default", self.project_name(id)?))
    }

    /// The attempt's compose project name: the one it was saved with, else a short name no other
    /// project on the Docker host has (see [`crate::project_name`]), taken for the attempt on the
    /// spot by creating a volume of that name.
    pub(crate) fn project_name(&self, id: &str) -> Result<String> {
        self.project_name_with(id, |name| Ok(!self.claim_project(id, name)?))
    }

    fn claim_project(&self, id: &str, name: &str) -> Result<bool> {
        let identity = self.volume_locks.get(name)?;
        let _volume = self.volume_locks.read(name, &identity)?;
        let created = now().to_string();
        let labels = [
            (LABEL_MANAGED, "true"),
            (LABEL_COMPONENT, COMPONENT_JOB),
            ("wrq.created", created.as_str()),
            ("wrq.runner", self.instance.as_str()),
            ("wrq.host", self.config.host.as_str()),
            ("wrq.job", id),
        ];
        docker::claim_name(id, name, &labels)
    }

    /// Claim the resolved name immediately before admission. A collision requires a fresh probe.
    pub fn claim_prepared_project(&self, id: &str, images: &crate::PreparedImages) -> Result<bool> {
        if images.keys.is_empty() {
            return Ok(true);
        }
        let identity = self.attempt_locks.get(id)?;
        let _attempt = lock(&identity)?;
        self.claim_project(id, &images.project)
    }

    pub(crate) fn project_name_with(
        &self,
        id: &str,
        taken: impl FnMut(&str) -> Result<bool>,
    ) -> Result<String> {
        if self.has_attempt(id).unwrap_or(false) {
            return Ok(self.attempt(id)?.project_name);
        }
        crate::project_name::short(id, taken)
    }

    /// Where the attempt's state, override and copied outputs live. `id` must be a validated id
    /// returned by this runner; command entry points validate it before accessing any files.
    pub fn directory(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// Start a fresh, already admitted job. A duplicate id is refused, including an ended job.
    /// The outcome of a Docker start fault is persisted and cleaned just like any other outcome.
    pub fn start(&self, request: RunRequest<'_>) -> Result<Attempt> {
        self.start_inner(
            request,
            None,
            (&[], false, false),
            None,
            StartMode::Launch,
            || Ok(()),
        )
    }

    /// Prepare an ordinary container attempt without starting its containers or using a lease.
    /// The caller serializes this with other mutations for the same attempt. A repeated request
    /// returns its saved preparation or settles an interrupted create without issuing it again.
    pub fn prepare_placement(&self, request: RunRequest<'_>, until_ms: u64) -> Result<Attempt> {
        valid_id(request.id)?;
        if self.has_attempt(request.id)? || self.expired_path(request.id).try_exists()? {
            let attempt = self.recover_attempt(request.id)?;
            return match attempt.placement_preparation {
                None => Err(Error::Invalid(
                    "attempt was not made by placement preparation".into(),
                )),
                Some(PlacementPreparation::Preparing) if !attempt.cleaned => self.poll(request.id),
                Some(_) => Ok(attempt),
            };
        }
        if now() >= until_ms {
            return Err(Error::Invalid("placement preparation expired".into()));
        }
        if request.job.tools && request.job.image.is_some() {
            return Err(Error::Invalid(
                "placement preparation does not support a foreign-tools probe".into(),
            ));
        }
        self.start_inner(
            request,
            None,
            (&[], false, false),
            None,
            StartMode::PreparePlacement(until_ms),
            || Ok(()),
        )
    }

    /// Whether preparation can preserve the specified Compose pull policy with a local create.
    #[must_use]
    pub fn placement_preflight_policy(policy: Option<&str>) -> bool {
        matches!(policy, None | Some("missing" | "if_not_present" | "never"))
    }

    /// Whether the saved attempt completed placement preparation and has not been launched.
    #[must_use]
    pub fn placement_prepared(attempt: &Attempt) -> bool {
        attempt.phase == Phase::Queued
            && attempt.started_ms == 0
            && attempt.placement_preparation == Some(PlacementPreparation::Prepared)
    }

    /// Whether the bound runner durably cancelled a preparation before starting it.
    #[must_use]
    pub fn placement_cancelled_before_launch(attempt: &Attempt) -> bool {
        attempt.placement_preparation.is_some()
            && attempt.started_ms == 0
            && attempt.phase == Phase::Ended
            && attempt.cleaned
            && attempt.outcome == Some(crate::Outcome::Cancelled)
    }

    /// Authorize execution of an already prepared attempt under the caller's attempt lock.
    /// Persist the launch transition before Compose start so it cannot be repeated on recovery.
    pub fn launch_placement(&self, id: &str, instance: &str, deadline_ms: u64) -> Result<Attempt> {
        let mut attempt = self.recover_attempt(id).map_err(|error| match error {
            Error::Io(ref io) if io.kind() == std::io::ErrorKind::NotFound => {
                Error::Invalid("attempt is not prepared".into())
            }
            _ => error,
        })?;
        if attempt.placement_prepare_until_ms.is_some() && attempt.started_ms != 0 {
            return self.confirm_launch_receipt(&attempt).map(|()| attempt);
        }
        let Some(containers) = attempt
            .container_identities
            .as_ref()
            .filter(|_| Self::placement_prepared(&attempt))
        else {
            return Err(Error::Invalid("attempt is not prepared".into()));
        };
        if attempt.boot_id != boot_id()?
            || attempt
                .placement_prepare_until_ms
                .is_some_and(|until| now() >= until)
        {
            return self.cancel(id);
        }
        self.install_placement_grant(id, instance, deadline_ms, false)?;
        attempt.placement_preparation = None;
        attempt.started_ms = now();
        self.save(&attempt)?;
        match self.launch_created(
            &attempt,
            containers.iter().map(|container| container.id.as_str()),
            true,
        ) {
            Ok(()) => {
                attempt.phase = Phase::Running;
                self.save(&attempt)?;
            }
            Err(error) => self.end_failed_start(&mut attempt, &error, true)?,
        }
        self.confirm_launch_receipt(&attempt).map(|()| attempt)
    }

    /// Remove a never-launched preparation under the attempt lock. A settled create must
    /// have no resources left before it can release the origin's lost-capacity hold.
    pub fn discard_unlaunched_placement(&self, id: &str) -> Result<bool> {
        match self.recover_attempt(id) {
            Ok(attempt) if attempt.placement_preparation.is_some() && attempt.started_ms == 0 => {
                if attempt.cleaned {
                    Ok(true)
                } else {
                    Ok(self.cancel(id)?.cleaned)
                }
            }
            Ok(_) => Ok(true),
            Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
        }
    }

    /// Resolve image keys without claiming the Compose project or creating job resources.
    pub fn resolve_images(
        &self,
        tree: &Path,
        job: &wrq_core::ContainerJob,
        id: &str,
    ) -> Result<(crate::PreparedImages, BTreeMap<String, crate::BuildInputs>)> {
        relative(&job.compose)?;
        let probe = |name: &str| docker::volume_labels(name, Some(id));
        let project = self.project_name_with(id, |name| match probe(name) {
            Ok(labels) => Ok(labels.get("wrq.runner").and_then(serde_json::Value::as_str)
                != Some(self.instance())
                || labels.get("wrq.job").and_then(serde_json::Value::as_str) != Some(id)),
            Err(Error::Docker(message))
                if message.to_ascii_lowercase().contains("no such volume")
                    || message.contains("no volume with name") =>
            {
                Ok(false)
            }
            Err(error) => Err(error),
        })?;
        let inputs = crate::BuildInputs::resolve(tree, job, id, &project)?;
        let keys = inputs
            .iter()
            .map(|(name, input)| (name.clone(), input.key().to_owned()))
            .collect();
        Ok((
            crate::PreparedImages {
                project,
                keys,
                base: None,
                warning: None,
                claim: None,
                prepared_by: None,
            },
            inputs,
        ))
    }

    /// Start using prepared images. The caller must first claim their Compose project name.
    pub fn start_prepared(
        &self,
        request: RunRequest<'_>,
        images: &crate::PreparedImages,
    ) -> Result<Attempt> {
        self.start_inner(
            request,
            None,
            (&[], false, false),
            Some(images),
            StartMode::Launch,
            || Ok(()),
        )
    }

    /// Start a fresh job after copying local files into its created container, each as
    /// `(source, target)`, so the files need not exist on the container host.
    pub fn start_with_files(
        &self,
        request: RunRequest<'_>,
        files: &[(PathBuf, String)],
    ) -> Result<Attempt> {
        self.start_inner(
            request,
            None,
            (files, false, false),
            None,
            StartMode::Launch,
            || Ok(()),
        )
    }

    /// Start an admitted runner version build with a verified source archive and no timer.
    pub fn start_version_build(
        &self,
        request: RunRequest<'_>,
        source: PathBuf,
        images: Option<&crate::PreparedImages>,
        mark: impl FnOnce() -> io::Result<()>,
    ) -> Result<Attempt> {
        let files = [(source, "/work/wrq-source.tar".into())];
        self.start_inner(
            request,
            None,
            (&files, false, true),
            images,
            StartMode::Launch,
            mark,
        )
    }

    /// Start a Forgejo one-job after copying its local config and registration files.
    pub fn start_forgejo_with_files(
        &self,
        request: RunRequest<'_>,
        files: &[(PathBuf, String)],
    ) -> Result<Attempt> {
        self.start_inner(
            request,
            None,
            (files, true, false),
            None,
            StartMode::Launch,
            || Ok(()),
        )
    }

    /// Start a fenced job, recording its obligation after preparation but before Compose create.
    pub fn start_fenced(
        &self,
        request: RunRequest<'_>,
        files: Option<&[(PathBuf, String)]>,
        images: &crate::PreparedImages,
        mark: impl FnOnce() -> io::Result<()>,
    ) -> Result<Attempt> {
        let files = (files.unwrap_or_default(), files.is_some(), false);
        self.start_inner(request, None, files, Some(images), StartMode::Launch, mark)
    }

    /// Start a model expansion with attempt-local Compose, copying packaged inputs before start.
    pub fn start_tla(
        &self,
        request: RunRequest<'_>,
        compose: &str,
        exec: &crate::ExecRequest,
        expected: &wrq_core::Expectation,
    ) -> Result<Attempt> {
        self.start_tla_from(request, compose, exec, expected, None)
    }

    /// Start a model expansion, optionally from a copy of a host-local checkpoint.
    pub fn start_tla_from(
        &self,
        request: RunRequest<'_>,
        compose: &str,
        exec: &crate::ExecRequest,
        expected: &wrq_core::Expectation,
        checkpoint: Option<&crate::Checkpoint>,
    ) -> Result<Attempt> {
        self.start_tla_from_marked(request, compose, exec, expected, checkpoint, || Ok(()))
    }

    /// Start a model, committing its acceptance immediately before Compose can create containers.
    pub fn start_tla_from_marked(
        &self,
        request: RunRequest<'_>,
        compose: &str,
        exec: &crate::ExecRequest,
        expected: &wrq_core::Expectation,
        checkpoint: Option<&crate::Checkpoint>,
        mark: impl FnOnce() -> io::Result<()>,
    ) -> Result<Attempt> {
        // A supervisor baked into the engine image may predate newer request fields.
        if self.config.supervisor.is_none() {
            if exec.engine == wrq_core::Engine::Tlx && !exec.autosymmetry {
                return Err(Error::Invalid(
                    "autosymmetry = false requires a runner-installed supervisor; the image supervisor may not support it".into(),
                ));
            }
            if exec.simulate.is_some()
                || exec.continue_on_error
                || exec.coverage.is_some()
                || !exec.env.is_empty()
            {
                return Err(Error::Invalid(
                    "simulate, continue_on_error, coverage, and env require a runner-installed supervisor; the image supervisor may not support them".into(),
                ));
            }
        }
        let mut exec = exec.clone();
        exec.recovery = checkpoint.map(|checkpoint| checkpoint.recovery.clone());
        self.start_inner(
            request,
            Some(&ModelStart {
                compose,
                exec: &exec,
                expected,
                checkpoint,
            }),
            (&[], false, false),
            None,
            StartMode::Launch,
            mark,
        )
    }

    fn start_inner(
        &self,
        request: RunRequest<'_>,
        tla: Option<&ModelStart<'_>>,
        launch: (&[(PathBuf, String)], bool, bool),
        images: Option<&crate::PreparedImages>,
        mode: StartMode,
        mark: impl FnOnce() -> io::Result<()>,
    ) -> Result<Attempt> {
        valid_id(request.id)?;
        let identity = self.attempt_locks.get(request.id)?;
        let _attempt = lock(&identity)?;
        self.start_locked(request, tla, launch, images, mode, mark)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "attempt preparation and its start outcome share one lifecycle boundary"
    )]
    fn start_locked(
        &self,
        request: RunRequest<'_>,
        tla: Option<&ModelStart<'_>>,
        (files, forgejo, untimed): (&[(PathBuf, String)], bool, bool),
        images: Option<&crate::PreparedImages>,
        mode: StartMode,
        mark: impl FnOnce() -> io::Result<()>,
    ) -> Result<Attempt> {
        let leased = self.placement_deadline(request.id)?.is_some();
        let prepare_until = match mode {
            StartMode::Launch => None,
            StartMode::PreparePlacement(until) => Some(until),
        };
        let prepare_only = prepare_until.is_some();
        if prepare_only && leased {
            return Err(Error::Invalid(
                "cannot prepare after installing a placement grant".into(),
            ));
        }
        phase_mark(request.id, "runner_start", now());
        if self.expired_path(request.id).try_exists()? {
            return Err(Error::Invalid(
                "job id was already used by an expired attempt".into(),
            ));
        }
        check_outputs(&request.job.outputs)?;
        relative(&request.job.compose)?;
        phase_mark(request.id, "compose_prepare_begin", now());
        let tree = fs::canonicalize(request.tree)?;
        let dir = self.directory(request.id);
        let (compose_path, compose) = load_compose(&request, &tree, &dir, tla)?;
        self.validate_scratch_names(&request, &compose)?;
        phase_mark(request.id, "project_claim_begin", now());
        let prepared = images.filter(|images| !images.keys.is_empty());
        let project_name = prepared.map_or_else(
            || self.project_name(request.id),
            |images| Ok(images.project.clone()),
        )?;
        phase_mark(request.id, "project_claim_end", now());
        let (mut doc, logging, started) =
            self.start_override(&request, &compose, &project_name, tla, prepared)?;
        let scratch_volumes = self.scratch_volume_override(&request, &project_name, &mut doc);
        let scratch_dir = scratch_volumes
            .first()
            .and_then(|path| path.parent())
            .map(Path::to_path_buf);
        phase_mark(request.id, "override_write_begin", now());
        let prepared_claim = images.and_then(|images| images.claim.clone());
        let mut attempt = Attempt {
            forgejo_cleanup: forgejo.then(crate::model::CiTaskCleanup::default),
            forgejo_task: None,
            level_facts: Vec::new(),
            checkpoint: None,
            checkpoint_bytes: None,
            expectation: tla.map(|model| model.expected.clone()),
            facts: None,
            level_series: Vec::new(),
            platforms: request.job.platforms.clone(),
            id: request.id.into(),
            host: self.config.host.clone(),
            project_name,
            scratch_dir,
            tree,
            compose: compose_path,
            env: request.job.env.for_job(request.id),
            service: request.job.service.clone(),
            main_container_id: None,
            main_container_name: None,
            container_identities: None,
            source_project: request.project.into(),
            source_worktree: request.worktree.into(),
            cpu_ids: request.cpu_ids.to_vec(),
            launched_in_tests_pool: request.tests_pool.is_some_and(|share| !share.lent),
            memory_limit: request.job.resources.memory.bytes(),
            phase: Phase::Queued,
            placement_preparation: prepare_only.then_some(PlacementPreparation::Preparing),
            placement_prepare_until_ms: prepare_until,
            outcome: None,
            end: None,
            started_ms: if prepare_only { 0 } else { started },
            ended_ms: None,
            timeout_ms: attempt_timeout(
                &request,
                self.config.timeout_cap,
                tla.is_some() || forgejo,
                untimed,
            ),
            boot_id: boot_id()?,
            outputs: request.job.outputs.clone(),
            stop_reason: None,
            cap_stop_requested_ms: None,
            sent_stop_signal: None,
            frozen: false,
            overload_freeze: Default::default(),
            observed_instance: None,
            freeze_intent: None,
            unfreeze_ack: false,
            pause_requested: false,
            runner_stopped: false,
            oom_reason: None,
            built_images: Vec::new(),
            prepared_create_settled: prepared_claim.is_some() || prepare_only,
            prepared_claim,
            cleaned: false,
            written_bytes: None,
            write_counters: Default::default(),
            log_bytes: None,
            usage: ResourceUse::default(),
            last_output_ms: None,
            steps: Vec::new(),
            diagnostics: Vec::new(),
            log: Vec::new(),
            next_log_sequence: 0,
            truncated_lines: Some(0),
            omitted: 0,
            seen: BTreeMap::new(),
            log_cursors: BTreeMap::new(),
            log_generations: BTreeMap::new(),
        };
        self.persist_prepared_start(&attempt, images, || {
            write_compose_files(&dir, &attempt.compose, tla, &doc)
                .and_then(|()| self.install_start_confirmation(request.id))
        })?;
        if prepare_only {
            // Persist the directory entry too, before Docker can create containers.
            fs::File::open(&self.root)?.sync_all()?;
        }
        self.sampled.start(request.id);
        if let Some(share) = request.tests_pool {
            self.keep_sample_pool(request.id, share.lent);
        }
        phase_mark(request.id, "override_write_end", now());
        phase_mark(request.id, "compose_prepare_end", now());
        let result: Result<()> = (|| {
            let declared_tools = request.job.tools && request.job.image.is_some();
            let mut image_use_scope = None;
            let (mark, foreign_tools) = if declared_tools {
                image_use_scope = self.begin_compose_image_use()?;
                mark()?;
                (
                    None,
                    self.prepare_declared_tools(&attempt, &request, prepared, &mut doc)?,
                )
            } else {
                (Some(mark), false)
            };
            if let Some(parent) = crate::job_cpu_quota::create(
                &dir,
                &self.quota_pod_name(&attempt.id),
                request.job.resources.cpus,
                attempt.memory_limit,
            )? {
                crate::job_cpu_quota::set_compose_parent(&mut doc, &parent);
                fs::write(dir.join("override.yml"), serde_norway::to_string(&doc)?)?;
            }
            self.prepare_scratch_volumes(&attempt, &scratch_volumes, &mut doc, &dir)?;
            let started = compose.started_by(&attempt.service)?;
            phase_mark(&attempt.id, "resolved_config_begin", now());
            let config = self.resolved_start_config(
                &attempt,
                &started,
                leased || prepare_only,
                foreign_tools,
            )?;
            phase_mark(&attempt.id, "resolved_config_end", now());
            if !declared_tools {
                image_use_scope = self.begin_compose_image_use()?;
            }
            self.pull_cold_placement_images(&attempt, &config, prepare_only)?;
            let tools = request.job.tools || forgejo;
            let identities = self.start_volume_locks(&config, tools)?;
            let volumes = identities
                .iter()
                .map(|(name, identity)| self.volume_locks.read(name, identity))
                .collect::<io::Result<Vec<_>>>()?;
            phase_mark(&attempt.id, "create_volumes_begin", now());
            self.create_volumes(&request, &attempt, &config, tools)?;
            phase_mark(&attempt.id, "create_volumes_end", now());
            if let Some(mark) = mark {
                mark()?;
            }
            phase_mark(&attempt.id, "compose_create_begin", now());
            self.guard_tokenless_create(&mut attempt, images)?;
            let receipt_scope = image_use_scope.filter(|_| {
                !forgejo
                    && !untimed
                    && tla.is_none()
                    && request.job.image.is_none()
                    && config.exact_image_roster(&started)
            });
            let single_create = self.create_with_claim_evidence(
                &mut attempt,
                images.is_some() || leased || prepare_only || forgejo || receipt_scope.is_some(),
                request.tests_pool.is_some_and(|share| share.lent),
                logging,
            )?;
            drop(volumes);
            let created_ms = now();
            phase_mark(&attempt.id, "compose_create_end", created_ms);
            phase_mark(&attempt.id, "create_inspect_begin", now());
            let containers = self.inspect_with_context(&attempt.id, Some(&attempt.id))?;
            phase_mark(&attempt.id, "create_inspect_end", now());
            self.save_create_result(
                &mut attempt,
                &containers,
                prepared.is_none().then_some(&compose),
            )?;
            // A retry's roster cannot account for image use during the failed first call.
            if let Some(scope) = receipt_scope.filter(|_| single_create) {
                self.capture_create_image_use(scope, &attempt, &started, &containers, created_ms);
            }
            if prepare_only {
                return Ok(());
            }
            if let Some(&ModelStart {
                exec, checkpoint, ..
            }) = tla
            {
                self.install_tla(request.id, request.tree, exec, checkpoint)?;
            }
            self.install_files(request.id, files)?;
            self.launch_created(
                &attempt,
                containers.iter().map(|container| container.id.as_str()),
                leased,
            )
        })();
        match result {
            Ok(()) if !prepare_only => {
                attempt.phase = Phase::Running;
                self.save(&attempt)?;
            }
            Ok(()) => (),
            Err(error) => self.end_failed_start(&mut attempt, &error, leased)?,
        }
        self.confirm_launch_receipt(&attempt).map(|()| attempt)
    }

    fn start_volume_locks<'a>(
        &self,
        config: &'a crate::compose_config::Config,
        tools: bool,
    ) -> io::Result<Vec<VolumeIdentity<'a>>> {
        // Use resolved names, and take overlapping names in one order.
        let mut names: BTreeSet<_> = config
            .volumes
            .values()
            .filter_map(|v| v.name.as_deref())
            .collect();
        if tools {
            names.insert(wrq_core::tools_volume::NAME);
        }
        names
            .into_iter()
            .map(|name| Ok((name, self.volume_locks.get(name)?)))
            .collect()
    }

    fn pull_cold_placement_images(
        &self,
        attempt: &Attempt,
        config: &crate::compose_config::Config,
        prepare_only: bool,
    ) -> Result<()> {
        if !prepare_only {
            return Ok(());
        }
        let cold = config.cold_pull_services(&attempt.id)?;
        if !cold.is_empty() {
            // There is no create marker yet: even an interrupted pull cannot create containers.
            let mut action = vec!["pull"];
            action.extend(cold);
            self.compose(attempt, &action)?;
        }
        Ok(())
    }

    fn start_override(
        &self,
        request: &RunRequest<'_>,
        compose: &Compose,
        project_name: &str,
        tla: Option<&ModelStart<'_>>,
        prepared: Option<&crate::PreparedImages>,
    ) -> Result<(serde_norway::Value, crate::job_logs::Logging, u64)> {
        let override_doc = compose_override(&OverrideRequest {
            job: request.job,
            compose,
            job_id: request.id,
            project_name,
            host: &self.config.host,
            cpu_ids: request.cpu_ids,
            tests_pool: request.tests_pool,
            args: request.args,
        })?;
        let mut doc: serde_norway::Value = serde_norway::from_str(&override_doc.to_yaml()?)?;
        let started = now();
        let kind = match tla {
            None => "container",
            Some(model) if model.exec.quint.is_some() => "quint",
            Some(_) => "tla",
        };
        // Compose interpolates values in the override. The submitter's label must stay literal.
        let owner = request.owner.map(|name| name.replace('$', "$$"));
        let mut container_labels = vec![
            ("wrq.kind", kind),
            ("wrq.name", request.job.name.as_str()),
            ("wrq.source", request.project),
        ];
        if let Some(owner) = owner.as_deref() {
            container_labels.push(("wrq.source.owner", owner));
        }
        self.prepare_model_scratch_override(&mut doc, request, tla.is_some())?;
        stamp(
            &mut doc,
            started,
            project_name,
            &self.instance,
            &container_labels,
        );
        let logging = self
            .job_logs
            .override_logging(&mut doc, &self.instance, request.id)?;
        apply_images(&mut doc, prepared, &self.instance);
        persistent(&mut doc, request, compose, &self.config.shared_volumes)?;
        Ok((doc, logging, started))
    }

    fn save_create_result(
        &self,
        attempt: &mut Attempt,
        containers: &[docker::Container],
        build_source: Option<&Compose>,
    ) -> Result<()> {
        record_created_containers(attempt, containers);
        if let Some(compose) = build_source {
            // Legacy cleanup only: a backing ID is not a build receipt.
            attempt.built_images = containers
                .iter()
                .filter_map(|container| {
                    let service = container.config.labels.get("com.docker.compose.service")?;
                    compose.builds(service).then(|| container.image.clone())
                })
                .collect();
        }
        if attempt.placement_preparation.is_some() {
            if attempt.main_container_id.is_none() {
                return Err(Error::Invalid(
                    "main container missing after placement preparation".into(),
                ));
            }
            fs::File::open(self.directory(&attempt.id).join("override.yml"))?.sync_all()?;
            attempt.placement_preparation = Some(PlacementPreparation::Prepared);
        }
        self.save(attempt)
    }

    /// Where the runner service stages a receipt under the attempt lock.
    pub(crate) fn staged_start_confirmation(&self, id: &str) -> PathBuf {
        self.root.join(format!("start-confirm-deadline-{id}.json"))
    }

    fn start_confirmation_path(&self, id: &str) -> PathBuf {
        self.directory(id).join("start-confirm-deadline.json")
    }

    pub(crate) fn install_start_confirmation(&self, id: &str) -> Result<()> {
        match fs::rename(
            self.staged_start_confirmation(id),
            self.start_confirmation_path(id),
        ) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Save a monotonic launch budget, measured from receipt, before preparation can begin.
    /// The caller holds the attempt lock. A repeated request cannot renew an existing receipt.
    pub fn stage_start_confirmation(
        &self,
        id: &str,
        received: Instant,
        seconds: u64,
    ) -> Result<()> {
        valid_id(id)?;
        let path = self.staged_start_confirmation(id);
        if self.start_confirmation_path(id).try_exists()? || path.try_exists()? {
            return Ok(());
        }
        let (process, origin) = &self.start_clock;
        let expires = received
            .saturating_duration_since(*origin)
            .saturating_add(Duration::from_secs(seconds));
        let pending = tempfile::NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(
            pending.as_file(),
            &StartReceipt {
                process: process.clone(),
                expires,
            },
        )?;
        pending.as_file().sync_all()?;
        pending.persist(path).map_err(|error| error.error)?;
        fs::File::open(&self.root)?.sync_all()?;
        Ok(())
    }

    pub(crate) fn check_start_confirmation(&self, id: &str) -> Result<()> {
        let bytes = match fs::read(self.start_confirmation_path(id)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let receipt: StartReceipt = serde_json::from_slice(&bytes)?;
        let (process, origin) = &self.start_clock;
        if receipt.process != *process || origin.elapsed() >= receipt.expires {
            return Err(Error::Invalid(
                "start confirmation budget exhausted or receipt lost on restart".into(),
            ));
        }
        Ok(())
    }

    /// Check the original receipt before confirming a running launch, including on replay.
    /// Recovery and close may still inspect a live attempt whose receipt no longer permits confirmation.
    pub fn confirm_launch_receipt(&self, attempt: &Attempt) -> Result<()> {
        if attempt.phase == Phase::Running {
            // A slow launch can leave a live attempt even when we cannot return confirmation.
            self.check_start_confirmation(&attempt.id)?;
        }
        Ok(())
    }

    /// Verify that the exact main container is alive, not just its saved attempt phase.
    pub fn start_is_live(&self, attempt: &Attempt) -> Result<bool> {
        Ok(self.inspect(&attempt.id)?.iter().any(|container| {
            attempt.main_container_id.as_deref() == Some(container.id.as_str())
                && container.state.running
        }))
    }

    fn launch_created<'a>(
        &self,
        attempt: &Attempt,
        ids: impl Iterator<Item = &'a str>,
        leased: bool,
    ) -> Result<()> {
        // Compose start does not create anything. Expiry can remove all it could start.
        let image_use = self.begin_compose_image_use()?.and_then(|scope| {
            self.prepare_launch_image_use(attempt)
                .map(|evidence| (scope, evidence))
        });
        self.check_placement_launch(&attempt.id, leased)?;
        self.check_start_confirmation(&attempt.id)?;
        let begin_ms = now();
        phase_mark(&attempt.id, "container_start_begin", begin_ms);
        self.compose(attempt, &["start", &attempt.service])?;
        let end_ms = now();
        phase_mark(&attempt.id, "container_start_end", end_ms);
        if let Some((scope, evidence)) = image_use {
            self.capture_launch_image_use(scope, attempt, evidence, begin_ms, end_ms);
        }
        for id in ids {
            self.waiters.start(&attempt.id, id);
        }
        Ok(())
    }

    fn install_files(&self, id: &str, files: &[(PathBuf, String)]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        let containers = self.resources(id)?;
        let main = containers
            .first()
            .ok_or_else(|| Error::Invalid("container missing after create".into()))?;
        for (source, target) in files {
            docker::command(&docker::words(&[
                "cp",
                &source.to_string_lossy(),
                &format!("{main}:{target}"),
            ]))?;
        }
        Ok(())
    }

    fn install_tla(
        &self,
        id: &str,
        tree: &Path,
        exec: &crate::ExecRequest,
        checkpoint: Option<&crate::Checkpoint>,
    ) -> Result<()> {
        let input = self.directory(id).join("exec.json");
        fs::write(&input, serde_json::to_vec(exec)?)?;
        let containers = self.resources(id)?;
        let main = containers
            .first()
            .ok_or_else(|| Error::Invalid("TLA container missing after create".into()))?;
        let mut files = vec![(tree.join("."), "/job"), (input, "/job/exec.json")];
        // A configured supervisor replaces the one baked into the engine image, which may be older.
        if let Some(supervisor) = &self.config.supervisor {
            files.push((supervisor.clone(), "/usr/local/bin/wrq"));
        }
        if let Some(checkpoint) = checkpoint {
            let directory = self.checkpoint_directory(checkpoint)?;
            files.extend(checkpoint_files(&directory, exec.quint.is_some())?);
        }
        for (source, target) in files {
            docker::command(&docker::words(&[
                "cp",
                &source.to_string_lossy(),
                &format!("{main}:{target}"),
            ]))?;
        }
        Ok(())
    }

    pub(crate) fn compose(&self, attempt: &Attempt, action: &[&str]) -> Result<()> {
        self.compose_output(attempt, action)?;
        Ok(())
    }

    pub(crate) fn compose_output(
        &self,
        attempt: &Attempt,
        action: &[&str],
    ) -> Result<std::process::Output> {
        attempt.env.validate_process().map_err(Error::Invalid)?;
        let args = self.compose_args(attempt, action);
        let engine = crate::engine::container_engine::active_engine()
            .ok_or_else(|| Error::Docker("no container engine socket available".into()))?;
        let envs: Vec<(String, String)> = attempt
            .env
            .values()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if action.first() == Some(&"create") {
            phase_mark(&attempt.id, "compose_client_spawn_begin", now());
            phase_mark(&attempt.id, "compose_client_spawn_end", now());
        }
        let output = engine.compose(&args, &envs, std::time::Duration::from_secs(600))?;
        if action.first() == Some(&"create") {
            phase_mark(&attempt.id, "compose_client_wait_end", now());
        }
        if !output.status.success() {
            if action.first() == Some(&"create")
                && crate::job_logs::log_option_refused(&output.stderr)
            {
                return Err(Error::LogOptionRefused);
            }
            return Err(Error::Docker(format!(
                "docker compose {} failed ({}); environment names: {:?}",
                action.first().copied().unwrap_or_default(),
                output.status,
                attempt.env
            )));
        }
        Ok(output)
    }

    fn resolved_start_config(
        &self,
        attempt: &Attempt,
        started: &BTreeSet<String>,
        require_no_build: bool,
        foreign_tools: bool,
    ) -> Result<crate::compose_config::Config> {
        let config = self.resolved_config(attempt, started)?;
        if require_no_build {
            config.check_no_builds()?;
        }
        if foreign_tools {
            config.check_tools_entry(&attempt.service)?;
        }
        Ok(config)
    }

    pub(crate) fn resolved_config(
        &self,
        attempt: &Attempt,
        started: &BTreeSet<String>,
    ) -> Result<crate::compose_config::Config> {
        let mut action = vec!["config", "--format", "json"];
        action.extend(started.iter().map(String::as_str));
        let output = self.compose_output(attempt, &action)?;
        let config: crate::compose_config::Config = serde_json::from_slice(&output.stdout)?;
        config.check_mounts(&attempt.tree, started)?;
        Ok(config)
    }

    pub(crate) fn inspect(&self, id: &str) -> Result<Vec<docker::Container>> {
        self.inspect_with_context(id, None)
    }

    fn inspect_with_context(
        &self,
        id: &str,
        preparation: Option<&str>,
    ) -> Result<Vec<docker::Container>> {
        let mut containers = docker::inspect_with_context(&self.resources(id)?, preparation)?;
        self.oom.observe(&self.directory(id), &mut containers);
        Ok(containers)
    }

    /// The containers of job `id` as `round` read them, else as Docker answers now: a round that
    /// holds none of them (it was read before they were made, or failed) is no proof there are none.
    pub(crate) fn inspect_in(
        &self,
        id: &str,
        round: &Round,
        detailed: bool,
    ) -> Result<Vec<docker::Container>> {
        let mut containers = round.containers_of(id, detailed);
        if containers.is_empty() {
            detailed_mark(id, "fallback_inspect_begin", detailed);
            let inspected = self.inspect(id);
            detailed_mark(id, "fallback_inspect_end", detailed);
            return inspected;
        }
        self.oom.observe(&self.directory(id), &mut containers);
        Ok(containers)
    }

    /// A new [`Round`] of this runner's polls.
    #[must_use]
    pub fn round(&self) -> Round {
        Round::new(&self.instance, &self.config.host)
    }

    pub(crate) fn compose_args(&self, attempt: &Attempt, action: &[&str]) -> Vec<String> {
        // A generated model file lives outside its tree. Keep Compose's project directory
        // at the tree root; declared files (including saved legacy attempts) keep their default.
        let mut args = docker::words(&["compose", "--project-name", &attempt.project_name]);
        if attempt.compose.is_absolute() {
            args.extend([
                "--project-directory".into(),
                attempt.tree.to_string_lossy().into_owned(),
            ]);
        }
        args.push("--file".into());
        args.push(
            attempt
                .tree
                .join(&attempt.compose)
                .to_string_lossy()
                .into_owned(),
        );
        args.push("--file".into());
        args.push(
            self.directory(&attempt.id)
                .join("override.yml")
                .to_string_lossy()
                .into_owned(),
        );
        args.extend(docker::words(action));
        args
    }

    fn create_volumes(
        &self,
        request: &RunRequest<'_>,
        attempt: &Attempt,
        config: &crate::compose_config::Config,
        tools: bool,
    ) -> Result<()> {
        if tools {
            let mut args = docker::words(&["volume", "create"]);
            for (key, value) in wrq_core::tools_volume::labels(now()) {
                args.extend(["--label".to_owned(), format!("{key}={value}")]);
            }
            args.push(wrq_core::tools_volume::NAME.to_owned());
            docker::create_named_volume(&attempt.id, "docker volume create wrq-tools", &args)?;
        }
        for name in &request.job.volumes {
            let actual = config
                .volumes
                .get(name)
                .and_then(|v| v.name.as_deref())
                .ok_or_else(|| {
                    Error::Invalid(format!("persistent volume `{name}` has no resolved name"))
                })?;
            let args = docker::words(&[
                "volume",
                "create",
                "--label",
                "wrq.persistent=true",
                "--label",
                &format!("{LABEL_MANAGED}=true"),
                "--label",
                &format!("{LABEL_COMPONENT}={COMPONENT_JOB}"),
                "--label",
                &format!("wrq.created={}", now()),
                "--label",
                &format!("wrq.source.project={}", request.project),
                "--label",
                &format!("wrq.source.worktree={}", request.worktree),
                "--label",
                &format!("wrq.host={}", self.config.host),
                "--label",
                &format!("wrq.runner={}", self.instance),
                "--label",
                &format!("wrq.job={}", request.id),
                "--label",
                &format!("wrq.volume.key={name}"),
                actual,
            ]);
            docker::create_named_volume(&attempt.id, "docker volume create", &args).map_err(
                |error| {
                    if docker::preparation_timed_out(&error) {
                        error
                    } else {
                        Error::Docker(format!(
                            "docker volume create failed for key `{name}`; environment names: {:?}",
                            attempt.env
                        ))
                    }
                },
            )?;
        }
        Ok(())
    }

    /// Inject explicit relational (`AttemptStore`, e.g. PostgreSQL) and log (`AttemptLogStore`,
    /// e.g. ClickHouse) storage backends, separating runner logic from the default SQLite DB.
    #[must_use]
    pub fn with_stores(
        self,
        attempts: std::sync::Arc<dyn crate::attempt_db::AttemptStore>,
        logs: std::sync::Arc<dyn crate::attempt_db::AttemptLogStore>,
    ) -> Self {
        *self
            .attempt_stores
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(RunnerStores { attempts, logs });
        self
    }

    fn stores(
        &self,
    ) -> Result<(
        std::sync::Arc<dyn crate::attempt_db::AttemptStore>,
        std::sync::Arc<dyn crate::attempt_db::AttemptLogStore>,
    )> {
        let mut slot = self
            .attempt_stores
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(stores) = slot.as_ref() {
            return Ok((
                std::sync::Arc::clone(&stores.attempts),
                std::sync::Arc::clone(&stores.logs),
            ));
        }
        let db = std::sync::Arc::new(crate::attempt_db::SqliteAttemptDb::open(&self.root)?);
        let attempts: std::sync::Arc<dyn crate::attempt_db::AttemptStore> =
            std::sync::Arc::clone(&db) as _;
        let logs: std::sync::Arc<dyn crate::attempt_db::AttemptLogStore> = db;
        *slot = Some(RunnerStores {
            attempts: std::sync::Arc::clone(&attempts),
            logs: std::sync::Arc::clone(&logs),
        });
        Ok((attempts, logs))
    }

    /// Fast indexed check whether `id` is already recorded as ended and cleaned in the store.
    pub fn is_ended_and_cleaned(&self, id: &str) -> bool {
        self.stores()
            .ok()
            .is_some_and(|(attempts, _)| attempts.is_ended_and_cleaned(id))
    }

    /// List all attempt IDs stored in the relational attempt store.
    pub fn list_attempt_ids(&self) -> Result<Vec<String>> {
        let (attempts, _) = self.stores()?;
        attempts.list_attempt_ids()
    }

    /// Whether `id` exists in the relational attempt store (or as a legacy `state.json`).
    pub fn has_attempt(&self, id: &str) -> Result<bool> {
        valid_id(id)?;
        let (attempts, _) = self.stores()?;
        if attempts.attempt_exists(id)? {
            return Ok(true);
        }
        Ok(self.directory(id).join("state.json").is_file())
    }

    pub(crate) fn delete_attempt_db(&self, id: &str) {
        if let Ok((attempts, logs)) = self.stores() {
            let _ = logs.delete_logs(id);
            let _ = attempts.delete_attempt(id);
        }
    }

    /// Persist an updated attempt directly to the configured stores.
    pub fn save_attempt(&self, attempt: &Attempt) -> Result<()> {
        self.save(attempt)
    }

    /// Read one saved attempt from the configured stores (falling back to legacy `state.json`).
    pub fn attempt(&self, id: &str) -> Result<Attempt> {
        valid_id(id)?;
        let (attempts, logs) = self.stores()?;
        if let Some(mut attempt) = attempts.load_attempt(id)? {
            if let Some(lines) = logs.read_logs(id)? {
                attempt.log = lines;
            }
            attempt.usage.running_container_ids = None;
            return Ok(attempt);
        }
        let path = self.directory(id).join("state.json");
        let mut attempt: Attempt = serde_json::from_slice(
            &fs::read(&path).at("read attempt state", &path)?,
        )
        .map_err(|error| {
            Error::Json(serde_json::Error::io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("parse attempt state {}: {error}", path.display()),
            )))
        })?;
        if attempt.log.is_empty() {
            if let Ok(Some(lines)) = logs.read_logs(id) {
                attempt.log = lines;
            }
        }
        // Only a successful live inspection can supply the roster to admission.
        attempt.usage.running_container_ids = None;
        Ok(attempt)
    }

    pub(crate) fn save(&self, attempt: &Attempt) -> Result<()> {
        let (attempts, logs) = self.stores()?;
        let meta = crate::attempt_db::AttemptLogMeta {
            ended: attempt.phase == Phase::Ended,
            next_log_sequence: attempt.next_log_sequence,
            omitted: attempt.omitted,
        };
        attempts.save_attempt(attempt, now())?;
        logs.save_logs(&attempt.id, meta, &attempt.log)?;
        let path = self.directory(&attempt.id).join("state.json");
        attempt.publish_log(&path);
        Ok(())
    }

    /// Bounded timestamped log records, ordered across stdout, stderr and services. A marker
    /// records omitted output when retention removed the middle of the log.
    pub fn logs(&self, id: &str) -> Result<Vec<LogLine>> {
        let attempt = self.attempt(id)?;
        Ok(crate::logs::with_marker(attempt.log, attempt.omitted))
    }

    /// Read retained output and newly omitted intervals after `after`. A deliberate expiration
    /// returns a notice, while unexpected missing/corrupt attempt files remain storage faults.
    pub fn log_page(&self, id: &str, after: u64) -> Result<crate::LogPage> {
        if after == crate::CHECK_LOG_RETENTION && crate::log_retained(&self.root, id)? {
            return Ok(crate::LogPage {
                cursor: after,
                lines: Vec::new(),
            });
        }
        valid_id(id)?;
        if self.expired_path(id).try_exists()? {
            let _ = self.recover_attempt(id)?;
            return Ok(crate::LogPage {
                cursor: after,
                lines: vec![LogLine {
                    sequence: 0,
                    newline: true,
                    timestamp_ms: 0,
                    service: "wrq".into(),
                    stream: crate::Stream::Marker,
                    text: format!("wrq: job {id} logs expired by host retention"),
                }],
            });
        }
        if let Ok((_, logs)) = self.stores() {
            if let Ok(Some((meta, lines))) = logs.read_logs_after(id, after) {
                return Ok(crate::logs::page_from_rows(meta, lines, after));
            }
        }
        let attempt = self.recover_attempt(id)?;
        Ok(crate::logs::page(&attempt, after))
    }

    /// Recover live attempt facts or the final facts retained by deliberate expiration. The
    /// latter exclude logs, but preserve an outcome not yet committed by the coordinator.
    pub fn recover_attempt(&self, id: &str) -> Result<Attempt> {
        valid_id(id)?;
        let expired = self.expired_path(id);
        if expired.try_exists().at("check expired attempt", &expired)? {
            return Ok(serde_json::from_slice(
                &fs::read(&expired).at("read expired attempt", &expired)?,
            )?);
        }
        self.attempt(id)
    }

    /// Whether the attempt's end is recorded and its cleanup has not completed.
    #[must_use]
    pub fn cleaning_up(&self, id: &str) -> bool {
        self.cleaning_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(id)
    }

    /// Read the saved poll result with inventory verified by this runner process.
    pub fn poll_snapshot(&self, id: &str) -> Result<Attempt> {
        let mut attempt = self.recover_attempt(id)?;
        if let Ok(observed) = self.sampled.poll_inventory.lock() {
            attempt.usage.running_container_ids = observed
                .get(id)
                .filter(|entry| {
                    attempt.phase == Phase::Running
                        && entry.started_ms == attempt.started_ms
                        && entry.observed.elapsed() <= POLL_INVENTORY_AGE
                })
                .map(|entry| entry.ids.clone());
        }
        Ok(attempt)
    }

    pub(crate) fn expired_path(&self, id: &str) -> PathBuf {
        self.root.join("expired").join(id)
    }

    /// Container ids currently bearing this runner's id and this job's and host's labels.
    pub fn resources(&self, id: &str) -> Result<Vec<String>> {
        valid_id(id)?;
        docker::owned_ids(
            &docker::Local,
            "container",
            &self.instance,
            &self.config.host,
            Some(id),
        )
    }
}

pub(crate) const POLL_INVENTORY_AGE: std::time::Duration = std::time::Duration::from_secs(15);

pub(crate) struct PollInventory {
    pub(crate) started_ms: u64,
    pub(crate) observed: std::time::Instant,
    pub(crate) ids: Vec<String>,
}

#[cfg(test)]
pub(crate) fn write_attempt_state(
    writer: impl io::Write,
    attempt: &Attempt,
    staging: &Path,
) -> Result<()> {
    use io::Write as _;

    // Frequent saves must not issue a file write for every JSON fragment.
    let mut writer = io::BufWriter::new(writer);
    serde_json::to_writer(&mut writer, attempt)?;
    writer.flush().at("flush attempt state", staging)?;
    Ok(())
}

fn load_compose(
    request: &RunRequest<'_>,
    tree: &Path,
    dir: &Path,
    model: Option<&ModelStart<'_>>,
) -> Result<(PathBuf, Compose)> {
    let path = model.map_or_else(|| request.job.compose.clone(), |_| dir.join("compose.yml"));
    // Validate generated YAML before claiming a project or creating attempt storage.
    let compose = Compose::load(tree, &path, &|file| match model {
        Some(model) if file == path => Ok(model.compose.to_owned()),
        _ => fs::read_to_string(file),
    })?;
    Ok((path, compose))
}

fn attempt_timeout(
    request: &RunRequest<'_>,
    cap: std::time::Duration,
    use_declared: bool,
    untimed: bool,
) -> u64 {
    if untimed {
        u64::MAX
    } else if use_declared {
        millis(request.job.timeout)
    } else {
        millis(request.job.timeout_under(cap))
    }
}

fn record_created_containers(attempt: &mut Attempt, containers: &[docker::Container]) {
    if let Some(main) = containers.iter().find(|container| {
        container.config.labels.get("com.docker.compose.service") == Some(&attempt.service)
    }) {
        attempt.container_identities = Some(
            containers
                .iter()
                .map(|container| crate::ContainerIdentity {
                    id: container.id.clone(),
                    name: container.name.clone(),
                })
                .collect(),
        );
        attempt.main_container_id = Some(main.id.clone());
        attempt.main_container_name = Some(main.name.clone());
    }
}

fn apply_images(
    doc: &mut serde_norway::Value,
    images: Option<&crate::PreparedImages>,
    instance: &str,
) {
    let Some(images) = images else { return };
    for (service, key) in &images.keys {
        let image = images
            .base
            .as_ref()
            .filter(|base| &base.service == service)
            .map_or_else(
                || crate::image_build::shared_image(instance, key),
                |base| base.image.clone(),
            );
        doc["services"][service]["image"] = image.into();
        doc["services"][service]["pull_policy"] = "never".into();
    }
}

fn write_compose_files(
    dir: &Path,
    path: &Path,
    model: Option<&ModelStart<'_>>,
    override_doc: &serde_norway::Value,
) -> Result<()> {
    fs::create_dir(dir)?;
    if let Some(model) = model {
        fs::write(path, model.compose)?;
    }
    fs::write(
        dir.join("override.yml"),
        serde_norway::to_string(override_doc)?,
    )?;
    Ok(())
}

pub(crate) fn checkpoint_files(
    directory: &Path,
    quint: bool,
) -> Result<Vec<(PathBuf, &'static str)>> {
    let mut files = Vec::new();
    if quint {
        let emitted = directory.join(".wrq-emit");
        if !emitted.is_dir() {
            return Err(Error::Invalid(
                "Quint checkpoint is missing its emitted model".into(),
            ));
        }
        files.push((emitted, "/job/state/emit"));
    }
    files.push((directory.to_path_buf(), "/job/state/recover"));
    Ok(files)
}

pub(crate) fn valid_id(id: &str) -> Result<()> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(Error::Invalid(
            "job id must contain only lowercase ASCII letters, digits and hyphens".into(),
        ));
    }
    Ok(())
}

fn relative(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(Error::Invalid(format!(
            "{} must be a relative path without '..'",
            path.display()
        )));
    }
    Ok(())
}

fn check_outputs(outputs: &[PathBuf]) -> Result<()> {
    for output in outputs {
        relative(output)?;
    }
    let outputs: Vec<PathBuf> = outputs
        .iter()
        .map(|path| {
            path.components()
                .filter(|part| matches!(part, Component::Normal(_)))
                .collect()
        })
        .collect();
    for (index, path) in outputs.iter().enumerate() {
        if outputs
            .iter()
            .skip(index + 1)
            .any(|other| path.starts_with(other) || other.starts_with(path))
        {
            return Err(Error::Invalid(format!(
                "output {} overlaps another declared output",
                path.display()
            )));
        }
    }
    Ok(())
}

pub(crate) fn now() -> u64 {
    crate::clock::now_ms()
}
pub(crate) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
/// Identifies this boot so recovery notices a host restart.
#[cfg(target_os = "linux")]
pub(crate) fn boot_id() -> Result<String> {
    let path = Path::new("/proc/sys/kernel/random/boot_id");
    Ok(fs::read_to_string(path)
        .at("read boot identity", path)?
        .trim()
        .into())
}

/// macOS exposes a boot-session UUID that survives calendar-clock corrections.
#[cfg(target_os = "macos")]
pub(crate) fn boot_id() -> Result<String> {
    macos_boot_id(std::process::Command::new("timeout").args(["-k", "10", "600", "sysctl"]))
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn macos_boot_id(command: &mut std::process::Command) -> Result<String> {
    let output = command.args(["-n", "kern.bootsessionuuid"]).output()?;
    let text = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || text.trim().is_empty() {
        return Err(Error::Invalid(format!(
            "cannot read host boot identity: {text}"
        )));
    }
    Ok(text.trim().into())
}

#[expect(
    clippy::indexing_slicing,
    reason = "the override generator always creates mappings and labels here"
)]
pub(crate) fn stamp(
    doc: &mut serde_norway::Value,
    started: u64,
    project_name: &str,
    instance: &str,
    container_labels: &[(&str, &str)],
) {
    for section in ["services", "networks", "volumes"] {
        if let Some(serde_norway::Value::Mapping(entries)) = doc.get_mut(section) {
            for (name, entry) in entries {
                if section == "volumes"
                    && entry.get("external").and_then(serde_norway::Value::as_bool) == Some(true)
                {
                    continue;
                }
                entry["labels"]["wrq.created"] = started.to_string().into();
                entry["labels"]["wrq.runner"] = instance.into();
                if section == "services" {
                    for (key, value) in container_labels {
                        entry["labels"][*key] = (*value).into();
                    }
                } else {
                    entry["name"] =
                        format!("{project_name}-{}", name.as_str().unwrap_or_default()).into();
                }
            }
        }
    }
    if let Some(serde_norway::Value::Mapping(services)) = doc.get_mut("services") {
        for service in services.values_mut() {
            if service.get("build").is_some() {
                service["build"]["labels"]["wrq.image.created"] = started.to_string().into();
                service["build"]["labels"]["wrq.created"] = started.to_string().into();
                service["build"]["labels"]["wrq.image.runner"] = instance.into();
            }
            service["restart"] = "no".into();
            service["tty"] = false.into();
            service["scale"] = 1.into();
            service["deploy"]["replicas"] = 1.into();
            service["deploy"]["restart_policy"]["condition"] = "none".into();
        }
    }
}

fn sanitize_volume_segment(raw: &str) -> String {
    let clean: String = raw
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
                (b as char).to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = clean.trim_matches('-');
    if trimmed.is_empty() {
        "default".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) fn persistent_volume_name(project: &str, name: &str) -> String {
    format!(
        "wrq-vol-{}-{}",
        sanitize_volume_segment(project),
        sanitize_volume_segment(name)
    )
}

#[expect(
    clippy::indexing_slicing,
    reason = "volumes is initialized as a mapping before inserting entries"
)]
fn persistent(
    doc: &mut serde_norway::Value,
    request: &RunRequest<'_>,
    compose: &Compose,
    shared_volumes: &[String],
) -> Result<()> {
    for name in &request.job.volumes {
        if !compose.declares_volume(name) {
            let keys = compose.declared_volumes().collect::<Vec<_>>().join(", ");
            let keys = if keys.is_empty() { "(none)" } else { &keys };
            return Err(Error::Invalid(format!(
                "persistent volume `{name}` is not declared in compose; use compose volume keys: {keys} (not resolved external names)"
            )));
        }
        if doc.get("volumes").is_none() {
            doc["volumes"] = serde_norway::Mapping::new().into();
        }
        let is_shared = shared_volumes.iter().any(|shared| shared == name);
        let value = if is_shared {
            // Explicitly shared volumes inherit external declarations (including interpolation), or
            // keep their logical name when declared as a local compose volume.
            if compose.created_volumes().contains(name) {
                let value = serde_norway::from_str(&format!(
                    "external: true\nname: {}",
                    serde_json::to_string(name)?
                ))?;
                serde_norway::Value::Tagged(Box::new(serde_norway::value::TaggedValue {
                    tag: serde_norway::value::Tag::new("!override"),
                    value,
                }))
            } else {
                serde_norway::from_str("external: true")?
            }
        } else {
            // Unshared persistent volumes are always namespaced per project so projects declaring
            // the same volume key never collide.
            let namespaced = persistent_volume_name(request.project, name);
            let value = serde_norway::from_str(&format!(
                "external: true\nname: {}",
                serde_json::to_string(&namespaced)?
            ))?;
            serde_norway::Value::Tagged(Box::new(serde_norway::value::TaggedValue {
                tag: serde_norway::value::Tag::new("!override"),
                value,
            }))
        };
        doc["volumes"][name.as_str()] = value;
    }
    Ok(())
}

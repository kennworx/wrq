//! Preparing and saving attempts. Mutations are serialized by the caller, as with the ledger.
//! Child modules own startup, prepared placement, Compose resources and durable access.

mod compose;
mod placement;
mod start;
pub(crate) use compose::stamp;
use compose::{apply_images, load_compose, persistent, write_compose_files};
#[cfg(test)]
pub(crate) use compose::{checkpoint_files, persistent_volume_name};
mod store;
#[cfg(test)]
pub(crate) use store::write_attempt_state;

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
    compose_override, Compose, OverrideRequest, UnixMillis, COMPONENT_JOB, LABEL_COMPONENT,
    LABEL_MANAGED,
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
    PreparePlacement(UnixMillis),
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
pub(crate) fn detailed_poll_enabled(started: UnixMillis, now: UnixMillis) -> bool {
    now.saturating_duration_since(started) < Duration::from_secs(30)
}

pub(crate) fn detailed_mark(id: &str, name: &'static str, enabled: bool) {
    if enabled {
        phase_mark(id, name, crate::clock::now_unix());
    }
}

// Epoch milliseconds make marks from the coordinator, runner and Docker comparable.
pub(crate) fn phase_mark(id: &str, name: &'static str, at: UnixMillis) {
    phase_mark_source(id, name, at, None);
}

pub(crate) fn phase_mark_source(
    id: &str,
    name: &'static str,
    at: UnixMillis,
    source: Option<&str>,
) {
    let ms = at.as_millis();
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
    pub(crate) attempt_stores: std::sync::Mutex<Option<Arc<dyn crate::attempt_db::AttemptStore>>>,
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
        crate::attempt_db::check_existing_schema(&root)?;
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
                cfg!(target_os = "linux").then(crate::stats::cgroup_root),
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

    /// Check existing runner SQLite schemas without creating or migrating either store.
    ///
    /// The combined service calls this before opening its own databases for writing.
    ///
    /// # Errors
    /// Returns an error if either existing store cannot be read or uses an unsupported schema.
    pub fn check_combined_storage(root: &Path) -> Result<()> {
        let attempts = root.join("attempts");
        let checked = crate::attempt_db::check_existing_schema(&attempts).and_then(|()| {
            crate::volume_reservations::VolumeReservations::check_existing_schema(&attempts)
        });
        match checked {
            Err(Error::Io(error)) => Err(error)
                .at("check runner directory", &attempts)
                .map_err(Error::from),
            result => result,
        }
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
}

pub(crate) const POLL_INVENTORY_AGE: std::time::Duration = std::time::Duration::from_secs(15);

pub(crate) struct PollInventory {
    pub(crate) started: UnixMillis,
    pub(crate) observed: std::time::Instant,
    pub(crate) ids: Vec<String>,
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

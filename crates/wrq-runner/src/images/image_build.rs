//! Shared image builds and their requester-visible state.
//! The registry coordinates reuse while child modules resolve inputs, execute and retain builds.

mod inputs;
pub(crate) use inputs::shared_image;
pub use inputs::BuildInputs;
#[cfg(test)]
use inputs::BuildUses;
mod execution;
use execution::{contain_build, run, Alias, PreparedUses};
mod retention;
use retention::retain;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard, Weak},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wrq_core::{BuildQuota, ContainerJob};

use crate::{
    runner::{Error, Result},
    ImageUseCoverage, ImageUseScope,
};

#[cfg(test)]
#[path = "tests/image_build_coverage_tests.rs"]
mod coverage_tests;
#[cfg(test)]
#[path = "tests/image_build_tests.rs"]
mod tests;

/// The selected runner's resolved service images.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreparedImages {
    /// Compose project name used to resolve the keys.
    pub project: String,
    /// The build key of each service that builds an image.
    pub keys: BTreeMap<String, String>,
    /// The named base image on the main service, instead of a shared Compose build tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<PreparedBase>,
    /// Alias publication warning for the requester of a successful build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Exact runner claim for the prepared images, when supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<crate::ClaimToken>,
    /// Runner whose readiness reply supplied these images, when bound by the pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_by: Option<String>,
}

/// The selected runner's base image and the build generation its requester joined.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedBase {
    /// Main Compose service.
    pub service: String,
    /// Versioned local image reference.
    pub image: String,
    generation: Option<u64>,
}

/// Failed image build and its last output lines, shared by all requesters of the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildFailure {
    /// A diagnostic beginning with `image build failed:`.
    pub message: String,
    /// Up to the last 50 lines from the build.
    pub tail: Vec<String>,
}

#[derive(Clone)]
/// A requester's view of a build. Dropping it does not stop the build.
pub struct Build(Arc<Mutex<State>>);

/// The state of one resolved image key on this runner.
#[derive(Debug, PartialEq, Eq)]
pub enum BuildReadiness {
    /// No image and no running or retained failed build for this key.
    Absent,
    /// The image exists locally.
    Present,
    /// The version exists, but publishing its alias failed.
    PresentWithWarning(String),
    /// A build is in progress, shared by all requesters of this key.
    Building(BuildProgress),
    /// The retained failure and output tail, shared by all requesters of this key.
    Failed(BuildFailure),
}

/// Timing of the build, measured until it ends.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildProgress {
    /// Time since the build started.
    pub elapsed: Duration,
    /// Time since its last output (or since start if there was none).
    pub idle: Duration,
    /// The build client has started and has not yet been reaped.
    #[serde(default)]
    pub process_running: bool,
}

#[derive(Default)]
struct BuildControl {
    state: Mutex<ControlledBuild>,
    ended: Condvar,
}

#[derive(Default)]
struct ControlledBuild {
    group: Option<crate::image_build_group::BuildGroup>,
    exit: Option<EngineExit>,
    removed: Option<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EngineExit {
    NotLaunched,
    Unknown,
    Succeeded,
    Rejected,
}

struct State {
    generation: u64,
    control: Arc<BuildControl>,
    started: Instant,
    output: Instant,
    ended: Option<Instant>,
    log_ready: bool,
    process_running: bool,
    settled: bool,
    warning: Option<String>,
    result: std::result::Result<(), BuildFailure>,
}

impl Build {
    /// Elapsed and idle time, independent of when a requester joined.
    #[must_use]
    pub fn progress(&self) -> BuildProgress {
        lock(&self.0).progress()
    }

    /// The shared result, or `None` while building.
    #[must_use]
    pub fn result(&self) -> Option<std::result::Result<(), BuildFailure>> {
        let state = lock(&self.0);
        state.ended.map(|_| state.result.clone())
    }

    /// The engine work completed or the Docker client was never launched.
    #[must_use]
    pub fn settlement_confirmed(&self) -> bool {
        lock(&self.0).settled
    }

    fn control(&self) -> Arc<BuildControl> {
        Arc::clone(&lock(&self.0).control)
    }

    fn finish(
        &self,
        result: std::result::Result<(), BuildFailure>,
        warning: Option<String>,
        settled: bool,
    ) {
        let mut state = lock(&self.0);
        state.settled = settled;
        state.ended = Some(Instant::now());
        state.result = result;
        state.warning = warning;
    }
}

impl State {
    fn progress(&self) -> BuildProgress {
        let at = self.ended.unwrap_or_else(Instant::now);
        BuildProgress {
            elapsed: at - self.started,
            idle: at - self.output,
            process_running: self.process_running,
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One host's image builds and their retained logs. Keep one registry per runner.
pub struct Builds {
    directory: PathBuf,
    claims: crate::Claims,
    instance: String,
    cap: usize,
    registry: Mutex<Registry>,
    eviction_done: Condvar,
    job_image: Mutex<Option<String>>,
    build_helper: Option<PathBuf>,
    coverage: BuildCoverage,
}

#[derive(Clone)]
enum BuildCoverage {
    Untracked,
    Unavailable,
    Journal(Arc<ImageUseCoverage>),
}

impl BuildCoverage {
    fn begin(&self) -> io::Result<Option<(&ImageUseCoverage, ImageUseScope)>> {
        match self {
            Self::Untracked => Ok(None),
            Self::Unavailable => Err(io::Error::other(
                "image-use coverage unavailable until restart",
            )),
            Self::Journal(journal) => journal
                .begin_operation()
                .map(|scope| Some((journal.as_ref(), scope)))
                .map_err(|error| {
                    io::Error::other(format!("reserving image-use coverage: {error}"))
                }),
        }
    }
}

#[derive(Default)]
struct Registry {
    entries: BTreeMap<String, Build>,
    failures: BTreeMap<(String, u64), Build>,
    joined: BTreeMap<(String, String), Weak<Mutex<State>>>,
    evicting: BTreeSet<String>,
}

impl Registry {
    fn joined(&self, requester: &(String, String)) -> Option<Build> {
        let build = Build(self.joined.get(requester)?.upgrade()?);
        // A successful build no longer binds the job if its image disappears.
        (!matches!(build.result(), Some(Ok(())))).then_some(build)
    }

    // Keep the tail until the age limit: a replay can lose its reply too.
    fn retire(&mut self, key: String, within_age: bool) {
        if let Some(build) = self.entries.remove(&key).filter(|_| within_age) {
            let state = lock(&build.0);
            let joined = Arc::downgrade(&build.0);
            if state.result.is_err() && self.joined.values().any(|request| request.ptr_eq(&joined))
            {
                self.failures.insert((key, state.generation), build.clone());
            }
        }
    }

    fn remember(&mut self, requester: Option<(String, String)>, build: &Build) {
        if let Some(requester) = requester {
            self.joined.insert(requester, Arc::downgrade(&build.0));
        }
    }
}

impl Builds {
    /// Publish the accepted job image reference for subsequent builds.
    pub fn set_job_image(&self, image: Option<String>) {
        *lock(&self.job_image) = image;
    }

    pub(crate) fn alias_lock_path(&self) -> PathBuf {
        self.directory.with_file_name("alias-publisher.lock")
    }

    /// Whether a shared image build has yet to settle.
    #[must_use]
    pub fn in_flight(&self) -> bool {
        lock(&self.registry)
            .entries
            .values()
            .any(|build| lock(&build.0).ended.is_none())
    }

    /// Open storage under the runner root with the attempt log's byte cap.
    #[must_use]
    pub fn new(root: &Path, instance: &str, log_cap: usize) -> Self {
        Self {
            directory: root.join("image-builds"),
            claims: crate::Claims::new(root, instance),
            instance: instance.into(),
            cap: log_cap.max(512),
            registry: Mutex::default(),
            eviction_done: Condvar::new(),
            job_image: Mutex::default(),
            build_helper: None,
            coverage: BuildCoverage::Untracked,
        }
    }

    pub(crate) fn set_combined_coverage(&mut self, journal: Option<Arc<ImageUseCoverage>>) {
        self.coverage = journal.map_or(BuildCoverage::Unavailable, BuildCoverage::Journal);
    }

    /// Supply the host helper for a registry on a verified Podman compatibility engine.
    /// An ordinary registry does not start contained builds.
    #[must_use]
    pub fn with_build_helper(mut self, socket: PathBuf) -> Self {
        self.build_helper = Some(socket);
        self
    }

    /// List active keys and idle times on this runner.
    #[must_use]
    pub fn active_report(&self) -> String {
        use std::fmt::Write as _;
        let mut report = String::new();
        for (key, build) in &lock(&self.registry).entries {
            let state = lock(&build.0);
            if state.ended.is_none() {
                let _written = writeln!(report, "{key} idle {}s", state.progress().idle.as_secs());
            }
        }
        if report.is_empty() {
            return "no active image builds".into();
        }
        report.truncate(report.trim_end().len());
        report
    }

    /// Stop an active contained build and report the proof and slice cleanup.
    /// A cgroup kill is not a receipt: await the engine's own terminal rejection of this
    /// execution, without rewriting its outcome or killing the client.
    pub fn stop(&self, key: &str) -> Result<String> {
        if !build_key(key) {
            return Err(Error::Invalid(
                "invalid image build key (expected 64 hex digits)".into(),
            ));
        }
        let missing = || Error::Invalid(format!("no active image build for {key}"));
        let build = lock(&self.registry)
            .entries
            .get(key)
            .cloned()
            .ok_or_else(missing)?;
        let control = {
            let state = lock(&build.0);
            if state.ended.is_some() {
                return Err(missing());
            }
            Arc::clone(&state.control)
        };
        // Hold only this generation's control lock over the helper call, not the status lock.
        let state = lock(&control.state);
        if state.exit.is_some() {
            return Err(missing());
        }
        let group = state.group.as_ref().ok_or_else(|| {
            Error::Invalid(format!("cannot stop build {key}: no verified build cgroup"))
        })?;
        let unit = group.unit.clone();
        group.kill().map_err(|error| {
            Error::Invalid(format!(
                "stop not confirmed for build {key} in {unit}: {error}"
            ))
        })?;
        let (state, _) = control
            .ended
            .wait_timeout_while(state, Duration::from_secs(3), |state| state.exit.is_none())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.exit != Some(EngineExit::Rejected) {
            return Err(Error::Invalid(format!(
                "stop not confirmed for build {key} in {unit}: no terminal engine rejection"
            )));
        }
        let (state, _) = control
            .ended
            .wait_timeout_while(state, Duration::from_secs(2), |state| {
                state.removed.is_none()
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cleanup = if state.removed == Some(true) {
            "slice removal confirmed"
        } else {
            "slice removal not confirmed"
        };
        Ok(format!("build {key}: helper accepted cgroup.kill in {unit}; verified empty; same-generation terminal engine rejection; {cleanup}; no images or logs removed"))
    }

    fn after_eviction(&self, key: &str) -> MutexGuard<'_, Registry> {
        self.eviction_done
            .wait_while(lock(&self.registry), |registry| {
                registry.evicting.contains(key)
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Check a key without starting a build or pulling an image. A shared build or its retained
    /// failure takes precedence over an image inspection. A successful build must still have
    /// its image locally to be present.
    pub fn readiness(&self, inputs: &BuildInputs) -> Result<BuildReadiness> {
        self.key_readiness(inputs.key())
    }

    /// Recheck a previously resolved key without retaining its job tree.
    pub fn key_readiness(&self, key: &str) -> Result<BuildReadiness> {
        self.prepared_readiness(key, None)
    }

    /// Recheck the exact generation a named image requester joined, even after a retry.
    pub fn prepared_readiness(
        &self,
        key: &str,
        base: Option<&PreparedBase>,
    ) -> Result<BuildReadiness> {
        self.prepared_readiness_for(None, key, base)
    }

    /// Recheck readiness, attributing any timed-out Docker inspection retry to `job`.
    pub fn prepared_readiness_for(
        &self,
        job: Option<&str>,
        key: &str,
        base: Option<&PreparedBase>,
    ) -> Result<BuildReadiness> {
        if !build_key(key) {
            return Err(Error::Invalid("invalid image build key".into()));
        }
        let registry = self.after_eviction(key);
        let generation = base.and_then(|base| base.generation);
        let build = registry
            .entries
            .get(key)
            .filter(|build| base.is_none() || Some(lock(&build.0).generation) == generation)
            .or_else(|| {
                generation
                    .and_then(|generation| registry.failures.get(&(key.to_owned(), generation)))
            })
            .cloned();
        drop(registry);
        let mut warning = None;
        if let Some(build) = build {
            let state = lock(&build.0);
            if state.ended.is_none() {
                return Ok(BuildReadiness::Building(state.progress()));
            }
            if let Err(failure) = &state.result {
                return Ok(BuildReadiness::Failed(failure.clone()));
            }
            warning.clone_from(&state.warning);
        }
        let image = base.map_or_else(
            || shared_image(&self.instance, key),
            |base| base.image.clone(),
        );
        Ok(if BuildInputs::inspect_image(&image, job)? {
            warning.map_or(BuildReadiness::Present, BuildReadiness::PresentWithWarning)
        } else {
            BuildReadiness::Absent
        })
    }

    /// Join or start the operation. For a new build, the caller must keep the resolved job tree
    /// unchanged and available through this call. Before launching Docker the runner takes a
    /// private copy, which outlives both the job tree and all requesters. A present image needs
    /// no request. After a reservation is published, preparation failures are shared as results.
    pub fn request(&self, inputs: &BuildInputs, quota: &BuildQuota) -> Result<Build> {
        self.request_inner(inputs, quota, None, None)
    }

    /// Join or start a shared build during preparation for `job`.
    pub fn request_for(
        &self,
        job: &str,
        inputs: &BuildInputs,
        quota: &BuildQuota,
    ) -> Result<Build> {
        self.request_inner(inputs, quota, None, Some(job))
    }

    /// Inspect or request the named image, replaying the job's joined generation after a lost reply.
    pub fn prepare_base(
        &self,
        job: &str,
        service: &str,
        inputs: &BuildInputs,
        quota: &BuildQuota,
    ) -> Result<PreparedBase> {
        self.prepare_base_observed(job, service, inputs, quota, |_| ())
    }

    /// Retain the exact build generation that can still use image references after this call.
    pub fn prepare_base_observed(
        &self,
        job: &str,
        service: &str,
        inputs: &BuildInputs,
        quota: &BuildQuota,
        observe: impl FnOnce(Build),
    ) -> Result<PreparedBase> {
        let requester = (inputs.key().into(), job.into());
        let build = if BuildInputs::inspect_image(&inputs.image(&self.instance), Some(job))? {
            // The daemon may publish the tag just before the build client exits.
            let mut registry = self.after_eviction(inputs.key());
            if let Some(joined) = registry.joined(&requester) {
                Some(joined)
            } else {
                let running = registry
                    .entries
                    .get(inputs.key())
                    .filter(|build| build.result().is_none())
                    .cloned();
                if let Some(build) = &running {
                    registry.remember(Some(requester), build);
                }
                running
            }
        } else {
            Some(self.request_inner(inputs, quota, Some(requester), Some(job))?)
        };
        let generation = build.map(|build| {
            let generation = lock(&build.0).generation;
            observe(build);
            generation
        });
        Ok(PreparedBase {
            service: service.into(),
            image: inputs.image(&self.instance),
            generation,
        })
    }

    fn request_inner(
        &self,
        inputs: &BuildInputs,
        quota: &BuildQuota,
        requester: Option<(String, String)>,
        job: Option<&str>,
    ) -> Result<Build> {
        let key = inputs.key();
        let mut registry = self.after_eviction(key);
        let mut failed_generation = None;
        loop {
            if let Some(joined) = requester.as_ref().and_then(|id| registry.joined(id)) {
                return Ok(joined);
            }
            let Some(previous) = registry.entries.get(key).cloned() else {
                break;
            };
            match previous.result() {
                Some(Err(_)) if requester.is_some() => {
                    let generation = lock(&previous.0).generation;
                    registry.failures.insert((key.into(), generation), previous);
                    failed_generation = Some(generation);
                    break;
                }
                Some(Ok(())) => (),
                _ => {
                    registry.remember(requester, &previous);
                    return Ok(previous);
                }
            }
            drop(registry);
            let present = BuildInputs::inspect_image(&inputs.image(&self.instance), job)?;
            registry = self.after_eviction(key);
            if registry
                .entries
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(&current.0, &previous.0))
            {
                if present {
                    return Ok(previous);
                }
                break;
            }
        }
        let start = Instant::now();
        // The coordinator can retain a PreparedBase across a runner restart.
        let mut generation = [0; 8];
        fs::File::open("/dev/urandom")?.read_exact(&mut generation)?;
        let build = Build(Arc::new(Mutex::new(State {
            generation: u64::from_le_bytes(generation),
            control: Arc::default(),
            started: start,
            output: start,
            ended: None,
            log_ready: false,
            process_running: false,
            settled: false,
            warning: None,
            result: Ok(()),
        })));
        // Publish the reservation before any I/O so only this requester prepares the copy.
        registry.entries.insert(key.into(), build.clone());
        registry.remember(requester, &build);
        drop(registry);
        if let Err(error) = self.launch(inputs, quota, build.clone(), failed_generation) {
            build.finish(
                Err(BuildFailure {
                    message: format!("image build failed: {error}"),
                    tail: Vec::new(),
                }),
                None,
                true,
            );
        }
        Ok(build)
    }

    fn launch(
        &self,
        inputs: &BuildInputs,
        quota: &BuildQuota,
        build: Build,
        failed_generation: Option<u64>,
    ) -> Result<()> {
        fs::create_dir_all(&self.directory)?;
        let path = self.directory.join(inputs.key());
        if let Some(generation) = failed_generation {
            match fs::rename(&path, path.with_extension(format!("failed-{generation}"))) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            }
        }
        fs::File::create(&path)?;
        let source = inputs.keep_source(&self.directory)?;
        let generation = source
            .path()
            .extension()
            .unwrap_or_default()
            .to_string_lossy();
        let joined = lock(&build.0).generation;
        fs::write(&path, format!("wrq-build {joined}/{generation}\n"))?;
        lock(&build.0).log_ready = true;
        let tree = source.path().join("tree");
        let mut command = inputs.command(quota, &self.instance, &tree);
        let job_image = crate::job_image::JobImage {
            dockerfile: tree.join(&inputs.dockerfile),
            configured: lock(&self.job_image).clone(),
            lock_path: self.alias_lock_path(),
            claims: self.claims.clone(),
            options: inputs.options.clone(),
        };
        let alias =
            inputs
                .base
                .as_ref()
                .zip(inputs.alias_project.as_ref())
                .map(|((name, _), project)| Alias {
                    reference: format!("localhost/{name}:current"),
                    project: project.clone(),
                    image: inputs.image(&self.instance),
                    instance: self.instance.clone(),
                    lock_path: self.alias_lock_path(),
                    claims: self.claims.clone(),
                });
        let cap = self.cap;
        let helper = self.build_helper.clone();
        let instance = self.instance.clone();
        let key = inputs.key().to_owned();
        let context = tree.join(&inputs.context);
        let uses = inputs
            .uses
            .source
            .as_ref()
            .map(|(project, job)| PreparedUses {
                root: self.directory.with_file_name(""),
                project: project.clone(),
                job: job.clone(),
                tag: inputs.image(&self.instance),
                key: key.clone(),
                generation: joined,
                service_images: inputs.uses.service_images.clone(),
            });
        let coverage = self.coverage.clone();
        let builder = std::thread::Builder::new().name("build-contain".into());
        builder.spawn(move || {
            if let Err(error) = contain_build(
                &mut command,
                &build,
                helper.as_deref(),
                &instance,
                &key,
                joined,
                source.path().join("image.iid"),
            ) {
                build.finish(
                    Err(BuildFailure {
                        message: format!("image build failed: preparing build cgroup: {error}"),
                        tail: Vec::new(),
                    }),
                    None,
                    true,
                );
                return;
            }
            command.arg("--").arg(context);
            run(
                command,
                &build,
                &path,
                cap,
                source,
                alias,
                (&job_image, uses.as_ref(), &coverage),
            );
        })?;
        Ok(())
    }
}

pub(crate) fn build_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn alias_lock(path: &Path) -> Result<fs::File> {
    Ok(fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?)
}

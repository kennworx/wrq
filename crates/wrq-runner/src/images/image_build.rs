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

/// Resolved local build inputs, with an identity independent of the requesting job.
#[derive(Debug)]
pub struct BuildInputs {
    key: String,
    base: Option<(String, String)>,
    alias_project: Option<String>,
    tree: PathBuf,
    context: PathBuf,
    dockerfile: PathBuf,
    options: Vec<String>,
    uses: BuildUses,
}

#[derive(Clone, Debug, Default)]
struct BuildUses {
    source: Option<(String, String)>,
    service_images: BTreeSet<String>,
}

#[derive(Deserialize)]
struct ComposeBuild {
    context: PathBuf,
    #[serde(default = "default_dockerfile")]
    dockerfile: PathBuf,
    #[serde(default)]
    args: BTreeMap<String, Option<String>>,
    #[serde(default)]
    labels: BTreeMap<String, String>,
    #[serde(default)]
    extra_hosts: Vec<String>,
    target: Option<String>,
    network: Option<String>,
    isolation: Option<String>,
    #[serde(default)]
    no_cache: bool,
    #[serde(default)]
    pull: bool,
    #[serde(flatten)]
    unsupported: BTreeMap<String, serde_json::Value>,
}

impl ComposeBuild {
    fn options(&self) -> Result<Vec<String>> {
        if let Some(name) = self.unsupported.keys().next() {
            return Err(Error::Invalid(format!(
                "unsupported image build option `{name}`"
            )));
        }
        let mut args = Vec::new();
        for (name, value) in &self.args {
            let value = value.as_ref().ok_or_else(|| {
                Error::Invalid(format!("unresolved image build argument `{name}`"))
            })?;
            args.push(format!("--build-arg={name}={value}"));
        }
        args.push("--label=com.docker.compose.image.builder=classic".into());
        for (name, value) in &self.labels {
            if name.starts_with("wrq.") {
                return Err(Error::Invalid(format!(
                    "reserved image build label `{name}`"
                )));
            }
            if name != "com.docker.compose.image.builder" {
                args.push(format!("--label={name}={value}"));
            }
        }
        for host in &self.extra_hosts {
            args.push(format!("--add-host={}", host.replacen('=', ":", 1)));
        }
        for (name, value) in [
            ("target", &self.target),
            ("network", &self.network),
            ("isolation", &self.isolation),
        ] {
            if let Some(value) = value {
                args.push(format!("--{name}={value}"));
            }
        }
        for (name, enabled) in [("no-cache", self.no_cache), ("pull", self.pull)] {
            if enabled {
                args.push(format!("--{name}"));
            }
        }
        Ok(args)
    }
}

fn default_dockerfile() -> PathBuf {
    "Dockerfile".into()
}

#[derive(Deserialize)]
struct ComposeService {
    build: Option<ComposeBuild>,
    image: Option<String>,
}

impl BuildInputs {
    /// Resolve the main service and its dependencies using the job's Compose environment.
    /// `project_name` is the same Compose project name used at start.
    pub fn resolve(
        tree: &Path,
        job: &ContainerJob,
        id: &str,
        project_name: &str,
    ) -> Result<BTreeMap<String, Self>> {
        #[derive(Deserialize)]
        struct Model {
            services: BTreeMap<String, ComposeService>,
        }
        let tree = tree.canonicalize()?;
        let env = job.env.for_job(id);
        env.validate_process().map_err(Error::Invalid)?;
        let compose_args = vec![
            "compose".to_owned(),
            "--project-name".to_owned(),
            project_name.to_owned(),
            "--file".to_owned(),
            tree.join(&job.compose).to_string_lossy().into_owned(),
            "config".to_owned(),
            "--format".to_owned(),
            "json".to_owned(),
            job.service.clone(),
        ];
        let output = if let Some(engine) = crate::engine::container_engine::active_engine() {
            let envs: Vec<(String, String)> = env
                .values()
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            engine.compose(&compose_args, &envs, Duration::from_secs(600))?
        } else {
            Command::new("timeout")
                .args(["-k", "10", "600", "docker"])
                .args(&compose_args)
                .envs(env.values())
                .output()?
        };
        if !output.status.success() {
            return Err(Error::Docker(format!(
                "docker compose config failed ({})",
                output.status
            )));
        }
        let model = serde_json::from_slice::<Model>(&output.stdout)?;
        let service_images: BTreeSet<_> = model
            .services
            .iter()
            .filter(|(name, service)| {
                service.build.is_none() && (job.image.is_none() || *name != &job.service)
            })
            .filter_map(|(_, service)| service.image.clone())
            .collect();
        let mut inputs = model
            .services
            .into_iter()
            .filter(|(name, _)| job.image.is_none() || name != &job.service)
            .filter_map(|(name, service)| service.build.map(|build| (name, build)))
            .map(|(name, build)| Self::from_compose(&tree, build).map(|inputs| (name, inputs)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        if let Some(base) = Self::declared(&tree, job)? {
            inputs.insert(job.service.clone(), base);
        }
        for input in inputs.values_mut() {
            input.uses.service_images.clone_from(&service_images);
        }
        Ok(inputs)
    }

    fn from_compose(tree: &Path, build: ComposeBuild) -> Result<Self> {
        let options = build.options()?;
        let context = build.context.canonicalize()?;
        let dockerfile = context.join(build.dockerfile).canonicalize()?;
        let outside_tree =
            |_| Error::Invalid("build context and Dockerfile must be within the job tree".into());
        let context_relative = context.strip_prefix(tree).map_err(outside_tree)?;
        let dockerfile_relative = dockerfile.strip_prefix(tree).map_err(outside_tree)?;
        let mut hash = Sha256::new();
        hash.update(serde_json::to_vec(&(dockerfile_relative, &options))?);
        fingerprint(&mut hash, &context, Path::new(""), &[])?;
        fingerprint(&mut hash, &dockerfile, Path::new(""), &[])?;
        Ok(Self {
            key: format!("{:x}", hash.finalize()),
            base: None,
            alias_project: None,
            tree: tree.to_path_buf(),
            context: context_relative.to_path_buf(),
            dockerfile: dockerfile_relative.to_path_buf(),
            options,
            uses: BuildUses::default(),
        })
    }

    /// Validate and fingerprint a declared base image without consulting Docker.
    pub fn declared(tree: &Path, job: &ContainerJob) -> Result<Option<Self>> {
        let Some(base) = &job.image else {
            return Ok(None);
        };
        let tree = tree.canonicalize()?;
        let dockerfile: PathBuf = base.dockerfile.components().collect();
        let ignored = ignore_controls(&dockerfile);
        let recipe = read_recipe(&tree, &dockerfile, &ignored).map_err(|error| {
            Error::Invalid(format!(
                "image `{}` Dockerfile {}: {error}",
                base.name,
                base.dockerfile.display()
            ))
        })?;
        let mut hash = Sha256::new();
        component(&mut hash, b"wrq base image: uploaded context");
        component(&mut hash, recipe.as_bytes());
        crate::dockerfile_sources::for_each(&recipe, |source| {
            let result = literal_path(&tree, source, &ignored)
                .and_then(|()| fingerprint(&mut hash, &tree, source, &ignored));
            result.map_err(|error| format!("COPY/ADD source `{}`: {error}", source.display()))
        })
        .map_err(|error| Error::Invalid(format!("{}:{error}", base.dockerfile.display())))?;
        let version = format!("{:x}", hash.finalize());
        let key = format!(
            "{:x}",
            Sha256::digest(format!("base:{}:{version}", base.name))
        );
        Ok(Some(Self {
            key,
            base: Some((base.name.clone(), version)),
            alias_project: None,
            tree,
            context: PathBuf::new(),
            dockerfile,
            options: Vec::new(),
            uses: BuildUses::default(),
        }))
    }

    /// Content identity used to share the operation and log.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The local image reference of this build.
    #[must_use]
    pub fn image(&self, instance: &str) -> String {
        self.base.as_ref().map_or_else(
            || shared_image(instance, &self.key),
            |(name, version)| format!("localhost/{name}:{version}"),
        )
    }

    /// Whether this is a declared base rather than a Compose build.
    #[must_use]
    pub fn is_base(&self) -> bool {
        self.base.is_some()
    }

    /// Record the originating project and job without changing the build key or launch identity.
    pub fn set_use_source(&mut self, project: &str, job: &str) {
        self.uses.source = Some((project.into(), job.into()));
    }

    /// Record the submitting project for publication of a declared base image alias.
    pub fn set_alias_project(&mut self, project: &str) {
        self.alias_project = Some(project.to_owned());
    }

    /// Check whether the local image of this key already exists, without pulling it.
    pub fn image_exists(&self, instance: &str) -> Result<bool> {
        Self::inspect_image(&self.image(instance), None)
    }

    pub(crate) fn inspect_image(image: &str, job: Option<&str>) -> Result<bool> {
        if let Some(engine) = crate::engine::container_engine::active_engine() {
            let mut exists = false;
            crate::docker::preparation_output(job, "docker image inspect", || {
                exists = engine
                    .inspect_image(image, Duration::from_secs(10))?
                    .is_some();
                Ok(std::process::Output {
                    status: std::process::ExitStatus::default(),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                })
            })
            .map_err(|error| {
                if error.kind() == io::ErrorKind::TimedOut {
                    Error::Io(error)
                } else {
                    Error::Docker(format!("image build inspect failed: {error}"))
                }
            })?;
            return Ok(exists);
        }
        let output = crate::docker::preparation_output(job, "docker image inspect", || {
            crate::bounded::output(
                Command::new("docker").args(["image", "inspect", image]),
                Duration::from_secs(10),
            )
        })?;
        if output.status.success() {
            return Ok(true);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if crate::docker::image_not_found(&stderr) {
            return Ok(false);
        }
        Err(Error::Docker(format!(
            "image build inspect failed: {stderr}"
        )))
    }

    fn keep_source(&self, directory: &Path) -> Result<tempfile::TempDir> {
        let source = tempfile::Builder::new()
            .prefix(&format!("{}.", self.key))
            .rand_bytes(16)
            .tempdir_in(directory)?;
        let output = Command::new("cp")
            .arg("-a")
            .arg(&self.tree)
            .arg(source.path().join("tree"))
            .output()?;
        if !output.status.success() {
            return Err(Error::Invalid(format!(
                "could not retain image build inputs: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        if self.is_base() {
            for path in ignore_controls(&self.dockerfile) {
                let path = source.path().join("tree").join(path);
                match fs::remove_file(&path) {
                    Ok(()) => (),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                    Err(error) if error.kind() == io::ErrorKind::IsADirectory => {
                        fs::remove_dir_all(path)?
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(source)
    }

    /// `--force-rm` cleans intermediate containers on a normal build exit, including failure.
    /// It does not guarantee cleanup on interruption: on Podman 5.4.2 a running build step
    /// can survive the killed client.
    fn command(&self, quota: &BuildQuota, instance: &str, tree: &Path) -> Command {
        let mut command = Command::new("docker");
        command
            .env("DOCKER_BUILDKIT", "0")
            // Classic Compose leaves the platform to the daemon.
            .env_remove("DOCKER_DEFAULT_PLATFORM")
            .args([
                "build",
                "--force-rm",
                "--cpu-period",
                "100000",
                "--cpu-quota",
                &(u64::from(quota.cpus) * 100_000).to_string(),
                "--memory",
                &(quota.memory_mib << 20).to_string(),
                "--label",
                "wrq.managed=true",
                "--label",
                if self.base.is_some() {
                    "wrq.component=job-base-image"
                } else {
                    "wrq.component=job"
                },
                "--label",
                &format!("wrq.image.runner={instance}"),
                "--label",
                &format!("wrq.created={}", crate::runner::now()),
                "--tag",
                &self.image(instance),
                "--file",
            ])
            .arg(tree.join(&self.dockerfile));
        if let Some((_, version)) = &self.base {
            command.args(["--label", &format!("wrq.pin={version}")]);
            if let Some(project) = &self.alias_project {
                command.args(["--label", &format!("wrq.alias.project={project}")]);
            }
        }
        command.args(&self.options);
        command
    }
}

pub(crate) fn shared_image(instance: &str, key: &str) -> String {
    format!("localhost/wrq-build/{instance}:{key}")
}

// The uploaded tree is already the context. Neither Docker nor Podman may filter it again.
fn ignore_controls(dockerfile: &Path) -> [PathBuf; 3] {
    let mut specific = dockerfile.as_os_str().to_os_string();
    specific.push(".dockerignore");
    [
        ".dockerignore".into(),
        ".containerignore".into(),
        specific.into(),
    ]
}

fn read_recipe(root: &Path, path: &Path, ignored: &[PathBuf]) -> io::Result<String> {
    literal_path(root, path, ignored)?;
    fs::read_to_string(root.join(path))
}

fn literal_path(root: &Path, path: &Path, ignored: &[PathBuf]) -> io::Result<()> {
    if ignored.iter().any(|control| path.starts_with(control)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "build context ignore controls are not image inputs",
        ));
    }
    if root.join(path).canonicalize()? != root.join(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "symlink paths are unsupported for declared images",
        ));
    }
    Ok(())
}

fn fingerprint(
    hash: &mut Sha256,
    root: &Path,
    relative: &Path,
    ignored: &[PathBuf],
) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let path = if relative.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    };
    let metadata = fs::symlink_metadata(&path)?;
    component(hash, relative.as_os_str().as_encoded_bytes());
    hash.update(metadata.mode().to_le_bytes());
    if metadata.is_dir() {
        let mut entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
        entries.retain(|entry| !ignored.contains(&relative.join(entry.file_name())));
        entries.sort_unstable_by_key(fs::DirEntry::file_name);
        hash.update(entries.len().to_le_bytes());
        for entry in entries {
            fingerprint(hash, root, &relative.join(entry.file_name()), ignored)?;
        }
    } else if metadata.is_symlink() {
        component(hash, fs::read_link(path)?.as_os_str().as_encoded_bytes());
    } else if metadata.is_file() {
        hash.update(metadata.len().to_le_bytes());
        io::copy(&mut fs::File::open(path)?, hash)?;
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unsupported build context entry",
        ));
    }
    Ok(())
}

fn component(hash: &mut Sha256, bytes: &[u8]) {
    hash.update(bytes.len().to_le_bytes());
    hash.update(bytes);
}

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

    pub(crate) fn expire(
        &self,
        age: Duration,
        floor: u64,
        mut free_disk: impl FnMut() -> Result<u64>,
        mut evict_image: impl FnMut(&str) -> Result<bool>,
    ) -> Result<()> {
        let mut registry = lock(&self.registry);
        registry.failures.retain(|_, build| {
            lock(&build.0)
                .ended
                .is_some_and(|ended| ended.elapsed() < age)
        });
        // A reservation can fail before it can create a log; age those results in memory.
        registry.entries.retain(|_, build| {
            let state = lock(&build.0);
            state.log_ready || state.ended.is_none_or(|ended| ended.elapsed() < age)
        });
        registry.joined.retain(|_, build| build.strong_count() != 0);
        let entries = match fs::read_dir(&self.directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        let mut finished = Vec::new();
        let now = Instant::now();
        let wall = std::time::SystemTime::now();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            // The compaction temporary belongs to the same in-flight build as its log.
            let key = Path::new(&name)
                .file_stem()
                .unwrap_or(&name)
                .to_string_lossy();
            let build = registry.entries.get(key.as_ref());
            let completion_age = match build {
                Some(build) => match lock(&build.0).ended {
                    Some(ended) => Some(now.saturating_duration_since(ended)),
                    None => continue,
                },
                None => None,
            };
            let metadata = match entry.metadata() {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let elapsed = match completion_age {
                Some(elapsed) => elapsed,
                None => wall
                    .duration_since(metadata.modified()?)
                    .unwrap_or_default(),
            };
            finished.push((
                elapsed,
                entry.path(),
                key.into_owned(),
                build.cloned(),
                metadata.is_dir(),
            ));
        }
        drop(registry);
        // At equal age, remove sidecars before their log retires the registry entry.
        finished.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.extension().is_none().cmp(&b.1.extension().is_none()))
                .then_with(|| a.1.cmp(&b.1))
        });
        let mut free = free_disk()?;
        for (elapsed, path, key, previous, directory) in finished {
            if free >= floor && elapsed < age {
                break;
            }
            let mut registry = lock(&self.registry);
            // A request may have replaced this build while we measured free space.
            let identity = |build: &Build| Arc::as_ptr(&build.0);
            if previous.as_ref().map(identity) != registry.entries.get(&key).map(identity)
                || registry.evicting.contains(&key)
            {
                continue;
            }
            if has_cached_image(&path, &key, previous.as_ref()) {
                // Keep this key from being rebuilt until its image and index are retired.
                registry.evicting.insert(key.clone());
                drop(registry);
                let evicted = evict_or_report(&mut evict_image, &key);
                registry = lock(&self.registry);
                registry.evicting.remove(&key);
                self.eviction_done.notify_all();
                if !evicted {
                    continue;
                }
            }
            if !remove_retained(&path, directory)? {
                continue;
            }
            if path.extension().is_none() {
                registry.retire(key, elapsed < age);
            }
            drop(registry);
            free = free_disk()?;
        }
        Ok(())
    }

    // Keep the log as the durable index until the image is gone or was not ours.
    pub(crate) fn evict_image(
        &self,
        key: &str,
        protected: &std::collections::BTreeSet<String>,
        configured: &[String],
    ) -> Result<bool> {
        use crate::docker;
        if protected.contains(key) {
            return Ok(false);
        }
        let tag = shared_image(&self.instance, key);
        let output = match docker::text(&docker::words(&["image", "inspect", &tag])) {
            Ok(output) => output,
            Err(Error::Docker(message)) if docker::image_not_found(&message) => return Ok(true),
            Err(error) => return Err(error),
        };
        for image in docker::parse_image_inspection(&output)? {
            if image.labels.get("wrq.image.runner") == Some(&self.instance)
                && image
                    .labels
                    .get("wrq.component")
                    .is_some_and(|value| value == "job")
                && image.repo_tags.contains(&tag)
            {
                if image.configured(&docker::configured_image_references(configured)?) {
                    return Ok(false);
                }
                return docker::remove_unused_image(&image.id, || {
                    let mut removed = false;
                    self.claims.sweep_unclaimed(&image.id, || {
                        crate::image_sweep::remove_by_id(&image.id)?;
                        removed = true;
                        Ok(())
                    })?;
                    Ok(removed)
                });
            }
        }
        Ok(true)
    }

    /// Read the live or retained build log; it is separate from any attempt log.
    pub fn log(&self, inputs: &BuildInputs) -> io::Result<String> {
        if !self.log_ready(inputs.key()) {
            return Ok(String::new());
        }
        let raw = fs::read_to_string(self.directory.join(inputs.key()))?;
        Ok(if raw.starts_with("wrq-build ") {
            raw.lines()
                .skip(1)
                .filter_map(record)
                .map(|(_, text, _)| format!("{text}\n"))
                .collect()
        } else {
            raw
        })
    }

    fn log_ready(&self, key: &str) -> bool {
        lock(&self.registry)
            .entries
            .get(key)
            .is_none_or(|build| lock(&build.0).log_ready)
    }

    /// Read complete retained records after the acknowledged sequence of this build generation.
    /// An omitted interval is represented by a marker at its final sequence.
    pub fn records(
        &self,
        key: &str,
        base: Option<&PreparedBase>,
        cursors: &BTreeMap<String, u64>,
    ) -> io::Result<Option<(String, Vec<crate::LogLine>)>> {
        if !build_key(key) {
            return Ok(None);
        }
        let path = self.directory.join(key);
        let joined = base.and_then(|base| base.generation);
        if joined.is_none() && !self.log_ready(key) {
            return Ok(None);
        }
        let read = || {
            let current = fs::read(&path);
            let Some(joined) = joined else { return current };
            let prefix = format!("wrq-build {joined}/");
            match current {
                Ok(raw) if raw.starts_with(prefix.as_bytes()) => Ok(raw),
                Ok(_) => fs::read(path.with_extension(format!("failed-{joined}"))),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    fs::read(path.with_extension(format!("failed-{joined}")))
                }
                Err(error) => Err(error),
            }
        };
        let raw = match read() {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let end = raw
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |at| at + 1);
        let mut lines = std::str::from_utf8(&raw[..end])
            .map_err(io::Error::other)?
            .lines();
        let Some(generation) = lines
            .next()
            .and_then(|line| line.strip_prefix("wrq-build "))
        else {
            return Ok(None);
        };
        let identity = format!("{key}/{generation}");
        let after = match cursors.get(&identity) {
            Some(&after) => after,
            None if cursors.contains_key("") => return Ok(None),
            None => 0,
        };
        let records = lines
            .filter_map(record)
            .filter(|(seq, _, _)| *seq > after)
            .map(|(sequence, text, omitted)| crate::LogLine {
                sequence,
                text: text.into(),
                service: "build:".into(),
                newline: true,
                timestamp_ms: 0,
                stream: if omitted {
                    crate::Stream::Marker
                } else {
                    crate::Stream::Stdout
                },
            })
            .collect();
        Ok(Some((identity, records)))
    }
}

fn evict_or_report(evict: impl FnOnce(&str) -> Result<bool>, key: &str) -> bool {
    evict(key).unwrap_or_else(|error| {
        eprintln!("wrq: could not evict shared image {key}: {error}");
        false
    })
}

fn remove_retained(path: &Path, directory: bool) -> io::Result<bool> {
    let result = if directory {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result.map(|()| true),
    }
}

fn has_cached_image(path: &Path, key: &str, build: Option<&Build>) -> bool {
    path.extension().is_none()
        && build_key(key)
        && !build.is_some_and(|build| matches!(build.result(), Some(Err(_))))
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

struct Alias {
    reference: String,
    project: String,
    image: String,
    instance: String,
    lock_path: PathBuf,
    claims: crate::Claims,
}

impl Alias {
    fn publish(&self) -> Result<()> {
        self.with_publication_guard(|| self.move_if_owned())
    }

    fn with_publication_guard(&self, publish: impl FnOnce() -> Result<()>) -> Result<()> {
        use crate::docker::{text, volume_labels, words};
        // This durable claim elects a runner, not a build; the OS releases build locks on exit.
        let claim = "wrq-base-image-alias-publisher";
        text(&words(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.persistent=true",
            "--label",
            &format!("wrq.alias.runner={}", self.instance),
            "--label",
            &format!("wrq.created={}", crate::runner::now()),
            claim,
        ]))?;
        if volume_labels(claim, None)?
            .get("wrq.alias.runner")
            .and_then(serde_json::Value::as_str)
            != Some(&self.instance)
        {
            return Err(Error::Invalid(
                format!("only one alias-publishing runner per Docker engine; if the old publisher cannot publish again, clear the claim on this engine with `docker volume rm {claim}`"),
            ));
        }
        let file = alias_lock(&self.lock_path)?;
        file.lock()?;
        publish()
    }

    fn move_if_owned(&self) -> Result<()> {
        use crate::docker::{image_not_found, parse_image_inspection, text, words};
        match text(&words(&["image", "inspect", &self.reference])) {
            Ok(json) => {
                let images = parse_image_inspection(&json)?;
                let existing = images
                    .first()
                    .ok_or_else(|| Error::Invalid("empty alias inspection".into()))?;
                self.claims.ensure_not_sweep_reserved(&existing.id)?;
                let labels = &existing.labels;
                let owner = labels.get("wrq.alias.project").map(String::as_str);
                if labels.get("wrq.managed").map(String::as_str) != Some("true")
                    || owner != Some(&self.project)
                {
                    return Err(Error::Invalid(format!("existing tag belongs to {:?} or is unmanaged; only managed tags owned by {:?} can be moved", owner.unwrap_or("no recorded project"), self.project)));
                }
            }
            Err(Error::Docker(message)) if image_not_found(&message) => (),
            Err(error) => return Err(error),
        }
        let source = crate::docker::inspect_images(std::slice::from_ref(&self.image))?
            .pop()
            .ok_or_else(|| Error::Invalid(format!("alias source {} is unavailable", self.image)))?;
        self.claims.ensure_not_sweep_reserved(&source.id)?;
        text(&words(&["tag", &source.id, &self.reference])).map(drop)
    }
}

fn contain_build(
    command: &mut Command,
    build: &Build,
    helper: Option<&Path>,
    instance: &str,
    key: &str,
    generation: u64,
    iidfile: PathBuf,
) -> io::Result<()> {
    if let Some(helper) = helper {
        if let Some(group) = crate::image_build_group::BuildGroup::create(
            helper, instance, key, generation, iidfile,
        )? {
            command.args(["--cgroup-parent", &group.parent]);
            command.arg("--iidfile").arg(&group.iidfile);
            eprintln!("wrq: build {key}/{generation} owns slice {}", group.unit);
            lock(&build.control().state).group = Some(group);
        }
    }
    Ok(())
}

struct PreparedUses {
    root: PathBuf,
    project: String,
    job: String,
    tag: String,
    key: String,
    generation: u64,
    service_images: BTreeSet<String>,
}

impl PreparedUses {
    fn site(&self) -> crate::image_uses::UseSite<'_> {
        crate::image_uses::UseSite {
            root: &self.root,
            project: &self.project,
            job: &self.job,
            scope: crate::image_uses::Scope::Build {
                key: &self.key,
                generation: self.generation,
            },
        }
    }

    fn bases(&self, image: &crate::job_image::JobImage) {
        let mut references = self.service_images.clone();
        if let Ok(recipe) = fs::read_to_string(&image.dockerfile) {
            references.extend(crate::job_image::bases(&recipe, &image.options).into_values());
        }
        self.site().bases(references);
    }
}

fn run(
    command: Command,
    build: &Build,
    path: &Path,
    cap: usize,
    source: tempfile::TempDir,
    alias: Option<Alias>,
    (job_image, uses, coverage): (
        &crate::job_image::JobImage,
        Option<&PreparedUses>,
        &BuildCoverage,
    ),
) {
    let mut tail = VecDeque::new();
    let mut exit = EngineExit::NotLaunched;
    let mut sequence = 0;
    let mut log = |line: &str| {
        sequence = retain(
            format!("{line}\n").as_bytes(),
            build,
            path,
            cap,
            &mut tail,
            sequence,
        )?;
        Ok(())
    };
    let result = match job_image.check(&mut log) {
        Ok(()) => coverage.begin().and_then(|scope| {
            if let Some(uses) = uses {
                uses.bases(job_image);
            }
            let result = capture(command, build, path, cap, &mut tail, &mut exit, sequence);
            settle_build_coverage(scope, exit, build);
            result
        }),
        Err(error) => {
            let _logged = log(&error.to_string());
            Err(io::Error::other(error))
        }
    };
    if let (Some(uses), Ok((_, Some(id)))) = (uses, &result) {
        uses.site().built(vec![(id.clone(), uses.tag.clone())]);
    }
    let settled = exit != EngineExit::Unknown;
    let control = build.control();
    let group = {
        let mut state = lock(&control.state);
        state.exit = Some(exit);
        control.ended.notify_all();
        // On a lost client the engine could still enter another step. Do not drop its cgroup.
        if settled {
            state.group.take()
        } else {
            None
        }
    };
    if let Some(group) = group {
        let removed = group.remove();
        lock(&control.state).removed = Some(removed);
        control.ended.notify_all();
    }
    let warning = result
        .as_ref()
        .ok()
        .zip(alias)
        .and_then(|(&(sequence, _), alias)| {
            let error = alias.publish().err()?;
            let line = format!(
                "wrq: warning: could not publish base image alias {}: {error}",
                alias.reference
            );
            let _logged = retain(
                format!("{line}\n").as_bytes(),
                build,
                path,
                cap,
                &mut tail,
                sequence,
            );
            Some(line)
        });
    drop(source);
    build.finish(
        result.map(drop).map_err(|error| {
            let tail: Vec<_> = tail.into();
            let mut message = format!("image build failed: {error}");
            if !tail.is_empty() {
                message.push('\n');
                message.push_str(&tail.join("\n"));
            }
            BuildFailure { message, tail }
        }),
        warning,
        settled,
    );
}

fn settle_build_coverage(
    scope: Option<(&ImageUseCoverage, ImageUseScope)>,
    exit: EngineExit,
    build: &Build,
) {
    let Some((journal, scope)) = scope else {
        return;
    };
    // Uncontained success is inferred from the CLI status. Only the contained path
    // checks an engine output ID, which proves termination but not the inputs used.
    let settled = match exit {
        EngineExit::NotLaunched | EngineExit::Rejected => true,
        EngineExit::Succeeded => lock(&build.control().state).group.is_some(),
        EngineExit::Unknown => false,
    };
    if settled && scope.is_individual() {
        if let Err(error) = journal.settle_unknown(scope) {
            eprintln!("wrq: could not settle prepared-build image-use coverage: {error}");
        }
    }
}

// Suppress Docker's argument injection without masking Dockerfile defaults. Preserve
// named contexts, default-context TLS files and registry credentials.
fn build_client_config() -> io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    let source = std::env::var_os("DOCKER_CONFIG")
        .filter(|value| !value.is_empty())
        .map_or_else(
            || std::env::home_dir().unwrap_or_default().join(".docker"),
            PathBuf::from,
        );
    let source = std::path::absolute(source)?;
    let snapshot = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    match fs::read(source.join("config.json")) {
        Ok(bytes) => {
            let mut config: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&bytes)?;
            config.retain(|name, _| !name.eq_ignore_ascii_case("proxies"));
            serde_json::to_writer(
                fs::File::create(snapshot.path().join("config.json"))?,
                &config,
            )?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    for name in ["contexts", "ca.pem", "cert.pem", "key.pem"] {
        std::os::unix::fs::symlink(source.join(name), snapshot.path().join(name))?;
    }
    Ok(snapshot)
}

fn capture(
    mut command: Command,
    build: &Build,
    path: &Path,
    cap: usize,
    tail: &mut VecDeque<String>,
    exit: &mut EngineExit,
    sequence: u64,
) -> io::Result<(u64, Option<String>)> {
    if let Some(engine) = crate::engine::container_engine::test_engine() {
        let iidfile = lock(&build.control().state)
            .group
            .as_ref()
            .map(|group| group.iidfile.clone());
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        lock(&build.0).process_running = true;
        *exit = EngineExit::Unknown;
        let mut live_seq = sequence;
        let mut on_line = |line: &str| {
            let mut bytes = line.as_bytes().to_vec();
            if !bytes.ends_with(b"\n") {
                bytes.push(b'\n');
            }
            if let Ok(next) = retain(io::Cursor::new(bytes), build, path, cap, tail, live_seq) {
                live_seq = next;
            }
        };
        let result =
            engine.build_image_streaming(&args, &[], Duration::from_secs(3600), &mut on_line);
        lock(&build.0).process_running = false;
        let output = result?;
        let rejected = iidfile.is_some()
            && crate::image_build_group::relay_stderr(io::Cursor::new(&output.stderr), io::sink())
                .unwrap_or(false);
        let mut combined = output.stdout;
        combined.extend_from_slice(&output.stderr);
        let sequence = retain(io::Cursor::new(combined), build, path, cap, tail, live_seq)?;
        let image_id = iidfile
            .as_deref()
            .and_then(crate::image_build_group::image_id);
        let succeeded = iidfile
            .as_ref()
            .map_or_else(|| output.status.success(), |_| image_id.is_some());
        if succeeded {
            *exit = EngineExit::Succeeded;
        } else if rejected && !output.status.success() {
            *exit = EngineExit::Rejected;
        }
        return if !output.status.success() {
            Err(io::Error::other(output.status.to_string()))
        } else if succeeded {
            Ok((sequence, image_id))
        } else {
            Err(io::Error::other(
                "engine result unconfirmed: no verified image ID",
            ))
        };
    }
    let config = build_client_config()?;
    let (reader, writer) = io::pipe()?;
    let iidfile = lock(&build.control().state)
        .group
        .as_ref()
        .map(|group| group.iidfile.clone());
    let stderr = if iidfile.is_some() {
        Stdio::piped()
    } else {
        Stdio::from(writer.try_clone()?)
    };
    let mut child = command
        .env("DOCKER_CONFIG", config.path())
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(stderr)
        .spawn()?;
    lock(&build.0).process_running = true;
    *exit = EngineExit::Unknown;
    drop(command);
    let receipt = child.stderr.take().map(|stderr| {
        crate::spawn_named("build-stderr", move || {
            crate::image_build_group::relay_stderr(stderr, writer)
        })
    });
    let output = retain(BufReader::new(reader), build, path, cap, tail, sequence);
    let status = child.wait();
    lock(&build.0).process_running = false;
    let status = status?;
    let rejected =
        receipt.is_some_and(|task| task.join().is_ok_and(|result| result.unwrap_or(false)));
    let image_id = iidfile
        .as_deref()
        .and_then(crate::image_build_group::image_id);
    let succeeded = iidfile
        .as_ref()
        .map_or_else(|| status.success(), |_| image_id.is_some());
    if succeeded {
        *exit = EngineExit::Succeeded;
    } else if rejected && !status.success() {
        *exit = EngineExit::Rejected;
    }
    let sequence = output?;
    if !status.success() {
        Err(io::Error::other(status.to_string()))
    } else if succeeded {
        Ok((sequence, image_id))
    } else {
        Err(io::Error::other(
            "engine result unconfirmed: no verified image ID",
        ))
    }
}

fn retain(
    mut reader: impl BufRead,
    build: &Build,
    path: &Path,
    cap: usize,
    tail: &mut VecDeque<String>,
    mut sequence: u64,
) -> io::Result<u64> {
    let limit = (cap / 8).min(16 * 1024);
    let mut size = usize::try_from(fs::metadata(path)?.len()).map_err(io::Error::other)?;
    let mut line = Vec::new();
    while reader
        .by_ref()
        .take(limit as u64)
        .read_until(b'\n', &mut line)?
        != 0
    {
        lock(&build.0).output = Instant::now();
        let mut suffix = "";
        if !line.ends_with(b"\n") {
            if reader
                .fill_buf()?
                .first()
                .is_some_and(|&byte| byte != b'\n')
            {
                suffix = " [truncated]";
                if let Some(chunk) = line.utf8_chunks().last() {
                    if std::str::from_utf8(chunk.invalid())
                        .is_err_and(|error| error.error_len().is_none())
                    {
                        line.truncate(line.len() - chunk.invalid().len());
                    }
                }
            }
            reader.skip_until(b'\n')?;
        }
        let text = String::from_utf8_lossy(&line);
        let text = format!("{}{suffix}", text.trim_end_matches(['\r', '\n']));
        if tail.len() == 50 {
            tail.pop_front();
        }
        tail.push_back(text.clone());
        sequence += 1;
        let entry = format!("{sequence:016x}\t{text}\n");
        if size + entry.len() > cap {
            size = compact(path, cap)?;
        }
        fs::OpenOptions::new()
            .append(true)
            .open(path)?
            .write_all(entry.as_bytes())?;
        size += entry.len();
        line.clear();
    }
    Ok(sequence)
}

const OMITTED: &str = "wrq: build log output omitted";

fn record(line: &str) -> Option<(u64, &str, bool)> {
    let (sequence, text) = line.split_once('\t')?;
    let omitted = sequence.ends_with('!');
    Some((
        u64::from_str_radix(sequence.trim_end_matches('!'), 16).ok()?,
        text,
        omitted,
    ))
}

fn compact(path: &Path, cap: usize) -> io::Result<usize> {
    let log = fs::read_to_string(path)?;
    let boundary = log
        .bytes()
        .take(cap / 4)
        .rposition(|byte| byte == b'\n')
        .map_or(0, |at| at + 1);
    let header = log.find('\n').map_or(0, |at| at + 1);
    let head = log
        .split_inclusive('\n')
        .scan(0, |at, line| {
            let start = *at;
            *at += line.len();
            Some((start, line))
        })
        .find(|(_, line)| record(line).is_some_and(|(_, _, omitted)| omitted))
        .map_or(boundary, |(at, _)| at.min(boundary))
        .max(header);
    let cutoff = log.len().saturating_sub(cap / 4);
    let tail = log
        .bytes()
        .enumerate()
        .skip(cutoff)
        .find_map(|(at, byte)| (byte == b'\n').then_some(at + 1))
        .unwrap_or(log.len());
    let kept_tail = log.get(tail..).unwrap_or_default();
    let last_omitted = log[..tail]
        .lines()
        .next_back()
        .and_then(record)
        .map_or(0, |(seq, _, _)| seq);
    let kept = format!(
        "{}{last_omitted:016x}!\t{OMITTED}\n{kept_tail}",
        &log[..head]
    );
    let temp = path.with_extension("new");
    fs::write(&temp, &kept)?;
    fs::rename(temp, path)?;
    Ok(kept.len())
}

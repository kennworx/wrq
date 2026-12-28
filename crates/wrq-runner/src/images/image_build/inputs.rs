//! Resolved Compose and declared base-image build inputs.
//! Fingerprints uploaded sources and constructs isolated engine build commands.

use super::{
    fs, io, BTreeMap, BTreeSet, BuildQuota, Command, ContainerJob, Deserialize, Digest, Duration,
    Error, Path, PathBuf, Result, Sha256,
};

/// Resolved local build inputs, with an identity independent of the requesting job.
#[derive(Debug)]
pub struct BuildInputs {
    pub(super) key: String,
    pub(super) base: Option<(String, String)>,
    pub(super) alias_project: Option<String>,
    pub(super) tree: PathBuf,
    pub(super) context: PathBuf,
    pub(super) dockerfile: PathBuf,
    pub(super) options: Vec<String>,
    pub(super) uses: BuildUses,
}

#[derive(Clone, Debug, Default)]
pub(super) struct BuildUses {
    pub(super) source: Option<(String, String)>,
    pub(super) service_images: BTreeSet<String>,
}

#[derive(Deserialize)]
pub(super) struct ComposeBuild {
    pub(super) context: PathBuf,
    #[serde(default = "default_dockerfile")]
    pub(super) dockerfile: PathBuf,
    #[serde(default)]
    pub(super) args: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub(super) labels: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) extra_hosts: Vec<String>,
    pub(super) target: Option<String>,
    pub(super) network: Option<String>,
    pub(super) isolation: Option<String>,
    #[serde(default)]
    pub(super) no_cache: bool,
    #[serde(default)]
    pub(super) pull: bool,
    #[serde(flatten)]
    pub(super) unsupported: BTreeMap<String, serde_json::Value>,
}

impl ComposeBuild {
    pub(super) fn options(&self) -> Result<Vec<String>> {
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

pub(super) fn default_dockerfile() -> PathBuf {
    "Dockerfile".into()
}

#[derive(Deserialize)]
pub(super) struct ComposeService {
    pub(super) build: Option<ComposeBuild>,
    pub(super) image: Option<String>,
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

    pub(super) fn from_compose(tree: &Path, build: ComposeBuild) -> Result<Self> {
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

    pub(super) fn keep_source(&self, directory: &Path) -> Result<tempfile::TempDir> {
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
    pub(super) fn command(&self, quota: &BuildQuota, instance: &str, tree: &Path) -> Command {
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
pub(super) fn ignore_controls(dockerfile: &Path) -> [PathBuf; 3] {
    let mut specific = dockerfile.as_os_str().to_os_string();
    specific.push(".dockerignore");
    [
        ".dockerignore".into(),
        ".containerignore".into(),
        specific.into(),
    ]
}

pub(super) fn read_recipe(root: &Path, path: &Path, ignored: &[PathBuf]) -> io::Result<String> {
    literal_path(root, path, ignored)?;
    fs::read_to_string(root.join(path))
}

pub(super) fn literal_path(root: &Path, path: &Path, ignored: &[PathBuf]) -> io::Result<()> {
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

pub(super) fn fingerprint(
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

pub(super) fn component(hash: &mut Sha256, bytes: &[u8]) {
    hash.update(bytes.len().to_le_bytes());
    hash.update(bytes);
}

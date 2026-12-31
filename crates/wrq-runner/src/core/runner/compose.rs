//! Compose preparation, commands and declared resources.
//! Resolves and stamps overrides, installs model files and creates persistent volumes.

use super::{
    detailed_mark, docker, fs, now, phase_mark, relative, Attempt, BTreeMap, BTreeSet, Compose,
    Error, ModelStart, Path, PathBuf, Result, Round, RunRequest, Runner, UnixMillis, COMPONENT_JOB,
    LABEL_COMPONENT, LABEL_MANAGED,
};

impl Runner {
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

    pub(super) fn install_files(&self, id: &str, files: &[(PathBuf, String)]) -> Result<()> {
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

    pub(super) fn install_tla(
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
            phase_mark(
                &attempt.id,
                "compose_client_spawn_begin",
                crate::clock::now_unix(),
            );
            phase_mark(
                &attempt.id,
                "compose_client_spawn_end",
                crate::clock::now_unix(),
            );
        }
        let output = engine.compose(&args, &envs, std::time::Duration::from_secs(600))?;
        if action.first() == Some(&"create") {
            phase_mark(
                &attempt.id,
                "compose_client_wait_end",
                crate::clock::now_unix(),
            );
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

    pub(super) fn resolved_start_config(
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

    pub(super) fn inspect_with_context(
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

    pub(super) fn create_volumes(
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
}

pub(super) fn load_compose(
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

pub(super) fn apply_images(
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

pub(super) fn write_compose_files(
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

#[expect(
    clippy::indexing_slicing,
    reason = "the override generator always creates mappings and labels here"
)]
pub(crate) fn stamp(
    doc: &mut serde_norway::Value,
    started: UnixMillis,
    project_name: &str,
    instance: &str,
    container_labels: &[(&str, &str)],
) {
    let started = started.as_millis().to_string();
    for section in ["services", "networks", "volumes"] {
        if let Some(serde_norway::Value::Mapping(entries)) = doc.get_mut(section) {
            for (name, entry) in entries {
                if section == "volumes"
                    && entry.get("external").and_then(serde_norway::Value::as_bool) == Some(true)
                {
                    continue;
                }
                entry["labels"]["wrq.created"] = started.clone().into();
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
                service["build"]["labels"]["wrq.image.created"] = started.clone().into();
                service["build"]["labels"]["wrq.created"] = started.clone().into();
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

pub(super) fn sanitize_volume_segment(raw: &str) -> String {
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
pub(super) fn persistent(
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

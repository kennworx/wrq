//! Container and model attempt startup.
//! Validates the request and creates the attempt under its identity and volume locks.

use super::{
    apply_images, boot_id, check_outputs, compose_override, docker, fs, io, load_compose, lock,
    millis, persistent, phase_mark, relative, stamp, valid_id, write_compose_files, Attempt,
    BTreeMap, BTreeSet, Compose, Duration, Error, ModelStart, OverrideRequest, Path, PathBuf,
    Phase, PlacementPreparation, ResourceUse, Result, RunRequest, Runner, StartMode, UnixMillis,
    VolumeIdentity,
};

impl Runner {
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

    pub(super) fn start_inner(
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
    pub(super) fn start_locked(
        &self,
        request: RunRequest<'_>,
        tla: Option<&ModelStart<'_>>,
        (files, forgejo, untimed): (&[(PathBuf, String)], bool, bool),
        images: Option<&crate::PreparedImages>,
        mode: StartMode,
        mark: impl FnOnce() -> io::Result<()>,
    ) -> Result<Attempt> {
        let leased = self.live_placement_deadline(request.id)?.is_some();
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
        phase_mark(request.id, "runner_start", crate::clock::now_unix());
        if self.expired_path(request.id).try_exists()? {
            return Err(Error::Invalid(
                "job id was already used by an expired attempt".into(),
            ));
        }
        check_outputs(&request.job.outputs)?;
        relative(&request.job.compose)?;
        phase_mark(
            request.id,
            "compose_prepare_begin",
            crate::clock::now_unix(),
        );
        let tree = fs::canonicalize(request.tree)?;
        let dir = self.directory(request.id);
        let (compose_path, compose) = load_compose(&request, &tree, &dir, tla)?;
        self.validate_scratch_names(&request, &compose)?;
        phase_mark(request.id, "project_claim_begin", crate::clock::now_unix());
        let prepared = images.filter(|images| !images.keys.is_empty());
        let project_name = prepared.map_or_else(
            || self.project_name(request.id),
            |images| Ok(images.project.clone()),
        )?;
        phase_mark(request.id, "project_claim_end", crate::clock::now_unix());
        let (mut doc, logging, started) =
            self.start_override(&request, &compose, &project_name, tla, prepared)?;
        let scratch_volumes = self.scratch_volume_override(&request, &project_name, &mut doc);
        let scratch_dir = scratch_volumes
            .first()
            .and_then(|path| path.parent())
            .map(Path::to_path_buf);
        phase_mark(request.id, "override_write_begin", crate::clock::now_unix());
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
            started_ms: if prepare_only { 0 } else { started.as_millis() },
            ended_ms: None,
            timeout_ms: millis(attempt_timeout(
                &request,
                self.config.timeout_cap,
                tla.is_some() || forgejo,
                untimed,
            )),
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
        phase_mark(request.id, "override_write_end", crate::clock::now_unix());
        phase_mark(request.id, "compose_prepare_end", crate::clock::now_unix());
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
            phase_mark(
                &attempt.id,
                "resolved_config_begin",
                crate::clock::now_unix(),
            );
            let config = self.resolved_start_config(
                &attempt,
                &started,
                leased || prepare_only,
                foreign_tools,
            )?;
            phase_mark(&attempt.id, "resolved_config_end", crate::clock::now_unix());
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
            phase_mark(
                &attempt.id,
                "create_volumes_begin",
                crate::clock::now_unix(),
            );
            self.create_volumes(&request, &attempt, &config, tools)?;
            phase_mark(&attempt.id, "create_volumes_end", crate::clock::now_unix());
            if let Some(mark) = mark {
                mark()?;
            }
            phase_mark(
                &attempt.id,
                "compose_create_begin",
                crate::clock::now_unix(),
            );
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
            let created = crate::clock::now_unix();
            phase_mark(&attempt.id, "compose_create_end", created);
            phase_mark(
                &attempt.id,
                "create_inspect_begin",
                crate::clock::now_unix(),
            );
            let containers = self.inspect_with_context(&attempt.id, Some(&attempt.id))?;
            phase_mark(&attempt.id, "create_inspect_end", crate::clock::now_unix());
            self.save_create_result(
                &mut attempt,
                &containers,
                prepared.is_none().then_some(&compose),
            )?;
            // A retry's roster cannot account for image use during the failed first call.
            if let Some(scope) = receipt_scope.filter(|_| single_create) {
                self.capture_create_image_use(scope, &attempt, &started, &containers, created);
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

    pub(super) fn start_volume_locks<'a>(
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

    pub(super) fn pull_cold_placement_images(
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

    pub(super) fn start_override(
        &self,
        request: &RunRequest<'_>,
        compose: &Compose,
        project_name: &str,
        tla: Option<&ModelStart<'_>>,
        prepared: Option<&crate::PreparedImages>,
    ) -> Result<(serde_norway::Value, crate::job_logs::Logging, UnixMillis)> {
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
        let started = crate::clock::now_unix();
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

    pub(super) fn save_create_result(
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
}

fn attempt_timeout(
    request: &RunRequest<'_>,
    cap: Duration,
    use_declared: bool,
    untimed: bool,
) -> Duration {
    if untimed {
        crate::model::MAX_ATTEMPT_DURATION
    } else if use_declared {
        request.job.timeout
    } else {
        request.job.timeout_under(cap)
    }
}

pub(super) fn record_created_containers(attempt: &mut Attempt, containers: &[docker::Container]) {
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

//! Applies forge polls to the durable queue and records handle identities.
//! Provisions each new CI job before changing the ledger, with deferred-intake recovery.
#[cfg(test)]
use crate::forge_adapter::Forgejo;
use crate::forge_adapter::{ForgeAdapter, Pin, Provisioned, WaitingJob};
use crate::forgejo_job::COMPOSE_FILE;
use crate::{store_archive, CiHandle, Job, Manager, Store};
use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::collections::HashSet;
use std::time::Duration;
use wrq_core::UnixMillis;
use wrq_runner::Phase;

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

impl<S: Store> Manager<S> {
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
        self.apply_named_ci_poll::<Forgejo>(
            None,
            waiting,
            complete,
            UnixMillis::from_millis(now),
            Duration::from_millis(forget_after_ms),
        )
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
        now: UnixMillis,
        forget_after: Duration,
    ) -> Result<Option<anyhow::Error>> {
        self.state.assign_legacy_ci();
        if waiting.is_empty()
            && self.state.ci_handles.is_empty()
            && (!complete
                || self
                    .deferred_intake
                    .as_ref()
                    .is_none_or(|pending| pending.forgejo_handle.is_none()))
        {
            return Ok(None);
        }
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
        let mut changed = false;
        if complete {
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
                        if self.defer_intake(&mut error, now.as_millis(), || {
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
                                        UnixMillis::from_millis(now),
                                        forget_after,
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
            let stale = now.saturating_duration_since(UnixMillis::from_millis(known.last_seen_ms))
                >= forget_after;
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

    /// A saved launch request is not permission to keep using a revoked device.
    /// Withdraw it like an omitted job so a later authorized poll can replace it.
    pub(crate) fn withdraw_revoked_kvm_jobs(
        &mut self,
        revoked: Vec<String>,
        now: UnixMillis,
    ) -> Result<()> {
        for id in revoked {
            self.withdraw_omitted_ci_job(&id, now)?;
            self.unsaved = true;
            self.urgent_unsaved = true;
        }
        Ok(())
    }

    fn withdraw_omitted_ci_job(&mut self, id: &str, now: UnixMillis) -> Result<()> {
        self.cancel(id, now.as_millis())?;
        self.state
            .jobs
            .get_mut(id)
            .expect("cancelled job")
            .forgejo_poll_withdrawn = true;
        Ok(())
    }

    fn forgejo_handle_needs_placement(&mut self, handle: &str, now: UnixMillis) -> bool {
        let Some(known) = self.state.ci_handles.get_mut(handle) else {
            return true;
        };
        // This refresh is intentionally in memory until a durable change requires a save.
        known.last_seen_ms = now.as_millis();
        known.poll_withdrawn || withdrawn(self.state.jobs.get(&known.job))
    }

    fn commit_deferred_ci<A: ForgeAdapter>(
        &mut self,
        forge_name: Option<&str>,
        waiting: &[(String, WaitingJob); 1],
        now: UnixMillis,
        forget_after: Duration,
    ) -> Result<crate::Response> {
        let before = self.state.clone();
        let flags = (self.unsaved, self.urgent_unsaved);
        let result = self
            .apply_named_ci_poll::<A>(forge_name, waiting, false, now, forget_after)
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
        now: UnixMillis,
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
            mut launch,
            github_launch,
            gitlab_launch,
            gitea_launch,
        } = provisioned;
        let existing = self.state.jobs.get(&id);
        if existing.is_none() || withdrawn(existing) {
            if self.state.pool.is_none() {
                crate::image_fence::intake(self, true)?;
            }
            // The archive is content-addressed. Concurrent launches must not share a
            // writable Compose file, socket mount or runner claim record.
            let compose = format!("# {id}\n{compose}");
            let tree = store_archive(&self.root, &tree_archive(&compose)?, self.limits)?;
            let snapshot = match &mut launch {
                Some(launch) => launch.freeze_registration(&self.root)?,
                None => None,
            };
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
                    volumes: github_launch
                        .iter()
                        .flat_map(crate::github_launch::GithubCiRequest::cache_mounts)
                        .map(|(key, _)| crate::pool_config::volume_id(&source, &key))
                        .collect(),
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
                submitted_ms: now.as_millis(),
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
            if let Some(mut snapshot) = snapshot {
                snapshot.disable_cleanup(true);
            }
        }
        self.state.ci_handles.insert(
            handle.to_owned(),
            CiHandle {
                job: id,
                last_seen_ms: now.as_millis(),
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

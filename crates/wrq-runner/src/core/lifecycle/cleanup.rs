//! Owned attempt resources and declared outputs.
//! Removes verified resources and copied engine state while retaining logs and results.

use super::{
    boot_id, directory_bytes, docker, fs, phase_mark, watch_teardown, Attempt, Container, Docker,
    Path, Phase, Result, Runner, VolumeRemoval, COPY_STILL_RUNNING, TEARDOWN_WARNING_SECS,
};

impl Runner {
    pub(crate) fn cleanup(&self, attempt: &mut Attempt) -> Result<()> {
        self.waiters.finish(&attempt.id);
        self.stop_container_api_proxy(&attempt.id);
        if attempt.cleaned {
            self.queue_cpu_quota_removal(&attempt.id)?;
            return self.cleanup_with(&docker::Local, attempt);
        }
        self.cleaning_attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(attempt.id.clone());
        if !self.quota_removals.due(&attempt.id) {
            return Ok(());
        }
        phase_mark(&attempt.id, "teardown_begin", crate::clock::now_unix());
        let id = attempt.id.clone();
        let started = std::time::Instant::now();
        let result = watch_teardown(
            "cleanup",
            &id,
            std::time::Duration::from_secs(TEARDOWN_WARNING_SECS),
            |message| eprintln!("wrq: {message}"),
            || {
                if self
                    .placement_settlement_times(&id)
                    .is_ok_and(|grant| grant.is_some())
                {
                    docker::with_read_deadline(
                        crate::placement_expiry::SETTLEMENT_CLEANUP_BOUND,
                        || self.cleanup_with(&docker::Local, attempt),
                    )
                } else {
                    self.cleanup_with(&docker::Local, attempt)
                }
            },
        );
        eprintln!(
            "wrq: attempt {id}: teardown step cleanup elapsed_ms={} cleaned={}",
            started.elapsed().as_millis(),
            attempt.cleaned
        );
        if result.is_ok() && attempt.cleaned {
            self.cleaning_attempts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&attempt.id);
            phase_mark(&attempt.id, "teardown_end", crate::clock::now_unix());
            self.queue_cpu_quota_removal(&attempt.id)?;
        }
        result
    }

    pub(crate) fn remove_job_image(&self, daemon: &dyn Docker, id: &str) -> Result<bool> {
        let names = self.configured_images()?;
        if !names.is_empty() {
            let protected =
                docker::with_inventory_batch(self.config().image_inspect_batch, || {
                    docker::configured_image_references(&names)
                })?;
            let output = match daemon.inspect("image", id) {
                Ok(output) => output,
                Err(error) if docker::object_missing("image", id, &error) => return Ok(true),
                Err(error) => return Err(error),
            };
            let images = docker::parse_image_inspection(&output.to_string())?;
            if images.iter().any(|image| image.configured(&protected)) {
                return Ok(false);
            }
        }
        daemon.remove_image(id, &self.image_claims())
    }

    /// Remove the job's own resources: those whose inspected labels carry this runner's id, the
    /// job's id and the host, never a declared persistent volume, and an image only when this attempt
    /// built it; then what its processes made, labelled `wrq.ci.run=<job id>` ([`docker::made_by_job`]).
    /// Whatever else the listing returned is left alone.
    pub(crate) fn cleanup_with(&self, daemon: &dyn Docker, attempt: &mut Attempt) -> Result<()> {
        // Losing the Compose client does not stop Docker. As with direct lent create,
        // a changed host boot is required when the create result was never recorded.
        if attempt.placement_preparation.is_some() && !attempt.prepared_create_settled {
            if attempt.boot_id == boot_id()? {
                return Ok(());
            }
            attempt.prepared_create_settled = true;
        }
        self.oom.forget(&self.directory(&attempt.id));
        self.drop_engine_state(attempt)?;
        if attempt.cleaned {
            return Ok(());
        }
        self.cleanup_ci_tasks(attempt)?;
        self.record_log_bytes(attempt)?;
        if !self.remove_attempt_objects(daemon, attempt)? {
            return Ok(());
        }
        self.job_logs.release(&attempt.id)?;
        if let Some(path) = &attempt.scratch_dir {
            let root = path
                .parent()
                .and_then(std::path::Path::parent)
                .and_then(std::path::Path::parent)
                .ok_or_else(|| crate::Error::Invalid("invalid saved scratch directory".into()))?;
            if root
                .join(&self.instance)
                .join(&attempt.project_name)
                .join(&attempt.id)
                != *path
            {
                return Err(crate::Error::Invalid(
                    "invalid saved scratch directory".into(),
                ));
            }
            if self.config.scratch_dir.as_deref() == Some(root) {
                if let Some(scratch) = &self.scratch {
                    scratch.release(&attempt.project_name, &attempt.id)?;
                }
            } else {
                crate::ScratchDirs::new(root, &self.instance)?
                    .release(&attempt.project_name, &attempt.id)?;
            }
        }
        let remaining = docker::owned_ids(
            daemon,
            "image",
            &self.instance,
            &attempt.host,
            Some(&attempt.id),
        )?;
        attempt.built_images.retain(|id| remaining.contains(id));
        // Lease settlement still includes the quota slice. Other attempts publish Docker
        // cleanup now and retire the slice independently, using its saved marker.
        if self.has_cpu_quota_marker(&attempt.id)?
            && (attempt.placement_preparation.is_some() || self.has_placement_grant(&attempt.id)?)
            && !self.remove_cpu_quota(&attempt.id)?
        {
            return Ok(());
        }
        self.release_prepared_claim(attempt)?;
        self.publish_cleaned(attempt)
    }

    pub(super) fn publish_cleaned(&self, attempt: &mut Attempt) -> Result<()> {
        attempt.cleaned = true;
        attempt.written_bytes = self.sampled.update_writes(attempt);
        if let Err(error) = self.save(attempt) {
            attempt.cleaned = false;
            return Err(error);
        }
        self.sampled.finish(&attempt.id);
        Ok(())
    }

    pub(super) fn record_log_bytes(&self, attempt: &mut Attempt) -> Result<()> {
        if let Some(bytes) = attempt
            .log_bytes
            .map_or_else(|| self.job_logs.bytes(&attempt.id), |_| Ok(None))
            .unwrap_or_else(|error| {
                attempt
                    .diagnostics
                    .push(format!("engine log size unavailable: {error}"));
                None
            })
        {
            // Persist before the engine's removal can unlink the files.
            attempt.log_bytes = Some(bytes);
            self.save(attempt)?;
        }
        Ok(())
    }

    /// Tear down owned containers, networks, and non-persistent volumes for a missing attempt
    /// record (`runner-cancel` when `attempts.sqlite` has no row). Never removes
    /// persistent volumes (`wrq.persistent=true`) or images. Returns `Ok(false)` when a volume
    /// removal is deferred and must be retried.
    pub fn cleanup_recordless(&self, id: &str) -> Result<bool> {
        self.cleanup_recordless_with(&docker::Local, id)
    }

    pub(crate) fn cleanup_recordless_with(&self, daemon: &dyn Docker, id: &str) -> Result<bool> {
        crate::runner::valid_id(id)?;
        self.waiters.finish(id);
        self.stop_container_api_proxy(id);
        self.oom.forget(&self.directory(id));
        let (instance, host, job) = (&self.instance, &self.config.host, Some(id));
        for kind in ["container", "network", "volume"] {
            for (object_id, labels) in docker::owned_objects(daemon, kind, instance, host, job)? {
                if kind == "volume"
                    && labels
                        .get("wrq.persistent")
                        .is_some_and(|value| value == "true")
                {
                    continue;
                }
                if kind == "volume" {
                    if self.remove_named_volume(daemon, &object_id, |current| {
                        Ok(docker::labels_of("volume", current) == labels)
                    })? == VolumeRemoval::Deferred
                    {
                        return Ok(false);
                    }
                } else {
                    daemon.remove(kind, &object_id)?;
                }
            }
        }
        if !self.remove_job_made_objects(daemon, id)? {
            return Ok(false);
        }
        self.job_logs.release(id)?;
        self.sampled.finish(id);
        Ok(true)
    }

    // False means a volume is still present and must not lose its backing directory.
    pub(super) fn remove_attempt_objects(
        &self,
        daemon: &dyn Docker,
        attempt: &mut Attempt,
    ) -> Result<bool> {
        let (instance, host, job) = (&self.instance, &attempt.host, Some(attempt.id.as_str()));
        for kind in ["container", "network", "volume", "image"] {
            for (id, labels) in docker::owned_objects(daemon, kind, instance, host, job)? {
                if kind == "volume"
                    && labels
                        .get("wrq.persistent")
                        .is_some_and(|value| value == "true")
                {
                    continue;
                }
                if kind == "image" {
                    if attempt.built_images.contains(&id) && self.remove_job_image(daemon, &id)? {
                        attempt.diagnostics.push(format!("removed image {id}"));
                        attempt.built_images.retain(|image| image != &id);
                    }
                } else if kind == "volume" {
                    if self.remove_named_volume(daemon, &id, |current| {
                        Ok(docker::labels_of("volume", current) == labels)
                    })? == VolumeRemoval::Deferred
                    {
                        return Ok(false);
                    }
                } else {
                    daemon.remove(kind, &id)?;
                }
            }
        }
        self.remove_job_made_objects(daemon, &attempt.id)
    }

    // What the job's own processes made (a CI job's tests) is not this runner's: containers first.
    pub(super) fn remove_job_made_objects(&self, daemon: &dyn Docker, id: &str) -> Result<bool> {
        for kind in ["container", "network", "volume"] {
            for object_id in docker::made_by_job(daemon, kind, id)? {
                if kind == "volume" {
                    if self.remove_named_volume(daemon, &object_id, |current| {
                        Ok(docker::job_made(&docker::labels_of("volume", current), id))
                    })? == VolumeRemoval::Deferred
                    {
                        return Ok(false);
                    }
                } else {
                    daemon.remove(kind, &object_id)?;
                }
            }
        }
        Ok(true)
    }

    /// An ended model check keeps the small files of its copied state directory (engine log,
    /// facts, series) and drops the engine's own directories: a checkpoint to resume from was
    /// published apart from them, so they only hold the disk. Repeating this is harmless, which
    /// lets maintenance catch an attempt that ended before this ran.
    pub(super) fn drop_engine_state(&self, attempt: &Attempt) -> Result<()> {
        if attempt.expectation.is_none() || attempt.phase != Phase::Ended {
            return Ok(());
        }
        if attempt
            .diagnostics
            .iter()
            .any(|item| item.contains(COPY_STILL_RUNNING))
        {
            return Ok(());
        }
        let state = self.directory(&attempt.id).join("outputs/state");
        let entries = match fs::read_dir(&state) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }

    pub(in crate::core) fn outputs(&self, attempt: &Attempt, main: &Container) -> Result<()> {
        let root = self.directory(&attempt.id).join("outputs");
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        for path in &attempt.outputs {
            let target = root.join(path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let working = Path::new("/").join(main.config.working_dir.trim_start_matches('/'));
            let source_path = working.join(path);
            let source = format!("{}:{}", main.id, source_path.display());
            let args = docker::words(&["cp", &source, &target.to_string_lossy()]);
            if source_path == Path::new("/job/state") {
                let mut over_limit = || {
                    let bytes = if target.is_dir() {
                        directory_bytes(&target)?
                    } else {
                        match fs::metadata(&target) {
                            Ok(metadata) => metadata.len(),
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
                            Err(error) => return Err(error),
                        }
                    };
                    Ok(bytes > self.config.state_copy_max_bytes)
                };
                phase_mark(&attempt.id, "state_copy_begin", crate::clock::now_unix());
                let copied = if attempt.expectation.is_some() {
                    crate::state_select::copy_with_delays(
                        &source,
                        &root,
                        self.config.state_copy_max_bytes,
                        self.config.state_copy_timeout,
                        self.config.state_copy_retry_delays,
                    )
                } else {
                    docker::command_reaped(
                        &args,
                        self.config.state_copy_timeout,
                        self.config.state_copy_poll,
                        &mut over_limit,
                    )
                    .map(|_| ())
                };
                phase_mark(&attempt.id, "state_copy_end", crate::clock::now_unix());
                match copied {
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::TimedOut | std::io::ErrorKind::FileTooLarge
                        ) =>
                    {
                        let unreaped = matches!(error.get_ref(), Some(cause) if cause.is::<crate::bounded::Unreaped>() || cause.downcast_ref::<crate::bounded::OverLimit>().is_some_and(|limit| limit.unreaped));
                        if !unreaped {
                            if target.is_dir() {
                                fs::remove_dir_all(&target)?;
                            } else if target.exists() {
                                fs::remove_file(&target)?;
                            }
                        }
                        let limit = self.config.state_copy_max_bytes / (1024 * 1024 * 1024);
                        let secs = self.config.state_copy_timeout.as_secs();
                        let reason = if error.kind() == std::io::ErrorKind::FileTooLarge {
                            format!("over {limit} GiB")
                        } else {
                            format!("over the {secs} s limit")
                        };
                        return Err(crate::Error::Docker(format!(
                            "state not kept: {reason}{}",
                            if unreaped {
                                "; copy process still running; partial state retained"
                            } else {
                                ""
                            }
                        )));
                    }
                    Err(error) => return Err(error.into()),
                    Ok(_) => {}
                }
            } else {
                docker::command(&args)?;
            }
        }
        Ok(())
    }
}

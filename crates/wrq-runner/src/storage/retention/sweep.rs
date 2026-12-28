//! Owned orphan resource and scratch cleanup.
//! Checks current attempt and resource identities before removing anything from the engine.

use super::{
    covered, docker, fs, lock, millis, now, orphan, read_set, write, Attempt, BTreeMap, BTreeSet,
    Docker, IoContext, Phase, Result, Runner, VolumeRemoval, Write,
};

impl Runner {
    #[cfg(test)]
    pub(crate) fn sweep_with(&self, daemon: &dyn Docker, attempts: &[Attempt]) -> Result<()> {
        self.sweep_protected(daemon, attempts, &BTreeSet::new(), |_| {})
    }

    pub(super) fn sweep_protected(
        &self,
        daemon: &dyn Docker,
        attempts: &[Attempt],
        projects: &BTreeSet<String>,
        mut stage: impl FnMut(&'static str),
    ) -> Result<()> {
        let retired = read_set(&self.root, "retired-attempts.json")?;
        let mut active = self.sweep_active(attempts, &retired)?;
        active.extend(projects.iter().cloned());
        let mut live_logs = active.clone();
        live_logs.extend(attempts.iter().filter(|a| !a.cleaned).map(|a| a.id.clone()));
        let active: BTreeSet<&str> = active.iter().map(String::as_str).collect();
        let ended: BTreeMap<&str, u64> = attempts
            .iter()
            .filter_map(|attempt| Some((attempt.id.as_str(), attempt.ended_ms?)))
            .collect();
        let mut scratch_safe = true;
        for (kind, inventory, sweep) in [
            ("container", "container inventory", "orphan container sweep"),
            ("network", "network inventory", "orphan network sweep"),
            ("volume", "volume inventory", "orphan volume sweep"),
            ("image", "image inventory", "orphan image sweep"),
        ] {
            let objects =
                docker::owned_objects(daemon, kind, &self.instance, &self.config.host, None)?;
            stage(inventory);
            if kind == "image" {
                self.forget_missing_images(attempts, &objects)?;
            }
            for (id, mut labels) in objects {
                if !task_creation_time(daemon, kind, &id, &mut labels)? {
                    continue;
                }
                let Some(job) = labels.get("wrq.job").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                let at = now();
                let grace = millis(self.config.orphan_grace);
                if !orphan(Some(&labels), &active, &ended, at, grace) {
                    if kind == "container" {
                        live_logs.insert(job.into());
                    }
                    continue;
                }
                if crate::runner::valid_id(job).is_err() {
                    continue;
                }
                let identity = self.attempt_locks.get(job)?;
                let _attempt = lock(&identity)?;
                let current = self.sweep_attempt(job)?;
                if current.as_ref().is_some_and(|a| {
                    (!retired.contains(job) && a.phase != Phase::Ended)
                        || a.ended_ms.is_some_and(|end| at.saturating_sub(end) < grace)
                }) {
                    continue;
                }
                let removed = match kind {
                    "image" => {
                        let recorded = attempts
                            .iter()
                            .any(|a| a.id == job && a.built_images.contains(&id));
                        self.sweep_job_image(daemon, &id, job, current, recorded)?
                    }
                    "volume" => {
                        let removal = self.remove_named_volume(daemon, &id, |current| {
                            Ok(docker::labels_of("volume", current) == labels)
                        })?;
                        scratch_safe &= removal != VolumeRemoval::Deferred;
                        removal == VolumeRemoval::Removed
                    }
                    _ => {
                        daemon.remove(kind, &id)?;
                        true
                    }
                };
                if removed {
                    eprintln!("wrq: removed orphan {kind} {id}");
                }
            }
            stage(sweep);
        }
        self.job_logs.sweep(|id| {
            if !live_logs.contains(id) {
                let identity = self.attempt_locks.get(id)?;
                let _attempt = lock(&identity)?;
                if self
                    .sweep_attempt(id)?
                    .is_none_or(|a| a.phase == Phase::Ended && a.cleaned)
                {
                    self.job_logs.release(id)?;
                }
            }
            Ok(())
        })?;
        // A deferred volume may still expose scratch without a saved attempt naming its path.
        if scratch_safe {
            self.sweep_orphan_scratch(attempts)?;
            stage("orphan logs and scratch sweep");
        } else {
            stage("orphan logs sweep (scratch deferred)");
        }
        Ok(())
    }

    pub(super) fn sweep_orphan_scratch(&self, attempts: &[Attempt]) -> std::io::Result<()> {
        if let Some(scratch) = &self.scratch {
            let live = attempts
                .iter()
                .filter(|attempt| attempt.phase != Phase::Ended || !attempt.cleaned)
                .filter(|attempt| attempt.scratch_dir.is_some())
                .map(|attempt| (attempt.project_name.clone(), attempt.id.clone()))
                .collect();
            scratch.sweep(&live)?;
        }
        Ok(())
    }

    pub(super) fn forget_missing_images(
        &self,
        attempts: &[Attempt],
        objects: &[(String, serde_json::Value)],
    ) -> Result<()> {
        for attempt in attempts
            .iter()
            .filter(|a| a.phase == Phase::Ended && !a.built_images.is_empty())
        {
            let identity = self.attempt_locks.get(&attempt.id)?;
            let _attempt = lock(&identity)?;
            let Some(mut current) = self
                .sweep_attempt(&attempt.id)?
                .filter(|a| a.phase == Phase::Ended)
            else {
                continue;
            };
            let before = current.built_images.len();
            current.built_images.retain(|id| {
                !attempt.built_images.contains(id) || objects.iter().any(|(owned, _)| owned == id)
            });
            if current.built_images.len() != before {
                self.save(&current)?;
            }
        }
        Ok(())
    }

    pub(super) fn sweep_job_image(
        &self,
        daemon: &dyn Docker,
        id: &str,
        job: &str,
        mut attempt: Option<Attempt>,
        recorded: bool,
    ) -> Result<bool> {
        if let Some(attempt) = attempt
            .as_mut()
            .filter(|a| recorded && a.built_images.iter().any(|image| image == id))
        {
            if !self.remove_job_image(daemon, id)? {
                return Ok(false);
            }
            attempt.diagnostics.push(format!("removed image {id}"));
            attempt.built_images.retain(|image| image != id);
            self.save(attempt)?;
            return Ok(true);
        }
        let message = format!("image {id} for job {job}: ambiguous, left in place");
        eprintln!("wrq: {message}");
        let path = self.root.join("sweep.log");
        writeln!(
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .at("open sweep log", &path)?,
            "{message}"
        )
        .at("write sweep log", &path)?;
        if let Some(mut attempt) = attempt.filter(|a| !a.diagnostics.contains(&message)) {
            attempt.diagnostics.push(message);
            self.save(&attempt)?;
        }
        Ok(false)
    }

    pub(crate) fn remove_named_volume(
        &self,
        daemon: &dyn Docker,
        name: &str,
        matches: impl FnOnce(&serde_json::Value) -> Result<bool>,
    ) -> Result<VolumeRemoval> {
        let identity = self.volume_locks.get(name)?;
        let _volume = write(&identity)?;
        // Volumes have no immutable ID. Recheck the current owner under the name fence.
        let inspected = match daemon.inspect("volume", name) {
            Ok(inspected) => inspected,
            Err(error) if docker::object_missing("volume", name, &error) => {
                return Ok(VolumeRemoval::Skipped);
            }
            Err(error) => return Err(error),
        };
        if !matches(&inspected)? {
            return Ok(VolumeRemoval::Skipped);
        }
        if self.volume_locks.reserved(name)? {
            return Ok(VolumeRemoval::Deferred);
        }
        match daemon.remove("volume", name) {
            Ok(()) => Ok(VolumeRemoval::Removed),
            Err(error) if docker::volume_in_use(name, &error) => Ok(VolumeRemoval::Deferred),
            Err(error) => {
                self.volume_locks.reserve(name)?;
                Err(error)
            }
        }
    }

    pub(super) fn sweep_attempt(&self, id: &str) -> Result<Option<Attempt>> {
        match self.checked_attempt(id) {
            Err(crate::Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(None)
            }
            result => result.map(Some),
        }
    }

    // The caller holds this attempt's lock. Never act on a path or a record for another ID.
    pub(super) fn checked_attempt(&self, id: &str) -> Result<Attempt> {
        let directory = self.directory(id);
        if let Ok(meta) = fs::symlink_metadata(&directory) {
            if meta.is_symlink() {
                return Err(crate::Error::Invalid(format!(
                    "{} is a symlink",
                    directory.display()
                )));
            }
            if !meta.is_dir() {
                return Err(crate::Error::Invalid(format!(
                    "read attempt state {}: not a directory",
                    directory.display()
                )));
            }
        }
        let attempt = self.attempt(id)?;
        if attempt.id != id {
            return Err(crate::Error::Invalid(format!(
                "{}: mismatched attempt id",
                directory.display()
            )));
        }
        Ok(attempt)
    }

    pub(super) fn sweep_active(
        &self,
        attempts: &[Attempt],
        retired: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>> {
        let mut active: BTreeSet<String> = attempts
            .iter()
            .filter(|a| a.phase != Phase::Ended)
            .map(|a| a.id.clone())
            .collect();
        let live = read_set(&self.root, "live-attempts.json")?;
        let mut accepted = read_set(&self.root, "accepted-attempts.json")?;
        // An accepted start the snapshot covers but does not list, with no state of its own, is
        // an unknown job like any other: only the orphan grace period then decides its resources.
        let listed = read_set(&self.root, "checkpoint-references.json")?;
        let unknown = covered(&self.root, &self.instance)?;
        accepted.retain(|id| {
            !(unknown.contains(id)
                && !live.contains(id)
                && !listed.contains(id)
                && !self.has_attempt(id).unwrap_or(false))
        });
        active.extend(live);
        active.extend(accepted);
        active.retain(|id| !retired.contains(id));
        Ok(active)
    }
}

/// Use the daemon's creation time for CI tasks without a wrq.created label. A vanished
/// container is skipped, but other inspection errors still fail the sweep.
pub(super) fn task_creation_time(
    daemon: &dyn Docker,
    kind: &str,
    id: &str,
    labels: &mut serde_json::Value,
) -> Result<bool> {
    if kind != "container"
        || labels
            .get("wrq.component")
            .and_then(serde_json::Value::as_str)
            != Some("ci-task")
        || !labels
            .get("wrq.created")
            .is_none_or(serde_json::Value::is_null)
    {
        return Ok(true);
    }
    let inspected = match daemon.inspect(kind, id) {
        Ok(inspected) => inspected,
        Err(error) if docker::object_missing(kind, id, &error) => return Ok(false),
        Err(error) => return Err(error),
    };
    if let Some(created) = inspected
        .pointer("/0/Created")
        .and_then(serde_json::Value::as_str)
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .and_then(|time| u64::try_from(time.timestamp_millis()).ok())
    {
        if let Some(map) = labels.as_object_mut() {
            map.insert("wrq.created".into(), created.to_string().into());
        }
    }
    Ok(true)
}

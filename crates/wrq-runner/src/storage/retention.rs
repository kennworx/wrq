//! Age-based retention evicts only coordinator-confirmed finished attempts. The orphan sweep removes
//! only the labelled resources of this runner (its instance id and its host) and never declared
//! persistent volumes. A resource of another runner, or one without a runner label, is not its to
//! remove, even when it shares the host name.

mod sweep;

use crate::{
    docker::{self, Docker},
    identity_locks::{lock, write},
    model::{Attempt, Phase},
    runner::{millis, now, IoContext, Result, Runner},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    process::Command,
    time::Duration,
};
use wrq_core::UnixMillis;

pub(crate) const UNREADABLE_EVIDENCE: &str = "unreadable-error.sqlite";

pub(crate) fn symlink_report_due(
    faults: &mut BTreeMap<std::path::PathBuf, std::time::Instant>,
    path: &std::path::Path,
    now: std::time::Instant,
) -> bool {
    if faults
        .get(path)
        .is_some_and(|last| now.duration_since(*last) < std::time::Duration::from_secs(60))
    {
        return false;
    }
    faults.insert(path.to_path_buf(), now);
    true
}

/// Recovery action for an attempt whose files cannot be read.
#[derive(Debug, PartialEq, Eq)]
pub enum UnreadableAttemptAction {
    /// Keep its reservation until its containers are confirmed absent.
    KeepRunningWithFault {
        /// Path of the unreadable file.
        path: std::path::PathBuf,
    },
    /// Settle the attempt as an error after its containers are confirmed absent.
    SettleError {
        /// Path of the unreadable file.
        path: std::path::PathBuf,
    },
}

/// Classify unreadable attempt recovery conservatively when Docker cannot confirm presence.
#[must_use]
pub fn classify_unreadable_attempt<E>(
    container_present: std::result::Result<bool, E>,
    path: std::path::PathBuf,
) -> UnreadableAttemptAction {
    if matches!(container_present, Ok(false)) {
        UnreadableAttemptAction::SettleError { path }
    } else {
        UnreadableAttemptAction::KeepRunningWithFault { path }
    }
}

pub(crate) enum ListedAttempt {
    Readable(Box<Attempt>),
    Unreadable {
        id: String,
        path: std::path::PathBuf,
        error: String,
    },
    Quarantined(std::path::PathBuf),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum VolumeRemoval {
    Removed,
    Skipped,
    // The current volume is still present. Teardown must retry instead of claiming cleanup.
    Deferred,
}

pub(crate) fn quarantine_origin(name: &str) -> Option<&str> {
    let (origin, suffix) = name.rsplit_once(".unreadable")?;
    (suffix.is_empty()
        || suffix
            .strip_prefix('.')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
    .then_some(origin)
}

pub(crate) struct Startup<'a> {
    pub(crate) running: &'a BTreeSet<String>,
    pub(crate) withdraw_freezes: &'a BTreeSet<String>,
    pub(crate) parallelism: std::num::NonZeroUsize,
    pub(crate) checked: &'a (dyn Fn() + Sync),
}

impl Runner {
    /// Recover saved attempts, sweep labelled orphans after their grace period, then evict old
    /// results. The service calls this on startup (via `new`) and every few minutes thereafter.
    pub fn maintain(&self) -> Result<()> {
        self.maintain_inner(
            || self.sample_device_writes(),
            None,
            &BTreeSet::new(),
            None,
            |_| {},
            |_| {},
        )
    }

    /// Run startup maintenance, checking ledger attempts in parallel and delivering settlements
    /// in the same order as serial maintenance. `checked` runs after each ledger attempt check.
    /// Withdraw the listed freeze intents before polling those attempts.
    pub fn maintain_recovering(
        &self,
        running: &BTreeSet<String>,
        withdraw_freezes: &BTreeSet<String>,
        parallelism: std::num::NonZeroUsize,
        checked: impl Fn() + Sync,
        settled: impl FnMut(&Attempt),
    ) -> Result<()> {
        self.maintain_inner(
            || self.sample_device_writes(),
            None,
            &BTreeSet::new(),
            Some(Startup {
                running,
                withdraw_freezes,
                parallelism,
                checked: &checked,
            }),
            settled,
            |_| {},
        )
    }

    /// Maintain the runner with the coordinator's queued build keys protected. Unknown keys
    /// (initial resolution in flight) defer shared image eviction until the next pass.
    pub fn maintain_with_builds(
        &self,
        protected: Option<&BTreeSet<String>>,
        projects: &BTreeSet<String>,
    ) -> Result<()> {
        self.maintain_with_builds_observed(protected, projects, |_| {})
    }

    /// Report the completed stages of a maintenance pass to the combined service.
    pub fn maintain_with_builds_observed(
        &self,
        protected: Option<&BTreeSet<String>>,
        projects: &BTreeSet<String>,
        stage: impl FnMut(&'static str),
    ) -> Result<()> {
        self.maintain_inner(
            || self.sample_device_writes(),
            protected,
            projects,
            None,
            |_| {},
            stage,
        )
    }

    #[cfg(test)]
    pub(crate) fn maintain_with(&self, sample: impl FnOnce()) -> Result<()> {
        self.maintain_inner(sample, None, &BTreeSet::new(), None, |_| {}, |_| {})
    }

    fn maintain_inner(
        &self,
        sample: impl FnOnce(),
        protected: Option<&BTreeSet<String>>,
        projects: &BTreeSet<String>,
        startup: Option<Startup<'_>>,
        settled: impl FnMut(&Attempt),
        mut stage: impl FnMut(&'static str),
    ) -> Result<()> {
        sample();
        stage("device sampling");
        // Each attempt is polled and read alone and only its facts are kept: its log is most of
        // its bytes, and a pass that held every attempt's log took the memory of all of them.
        let mut attempts = Vec::new();
        let mut unreadable = false;
        for entry in self.list_attempts(startup, settled)? {
            match entry {
                ListedAttempt::Readable(attempt) => attempts.push(*attempt),
                ListedAttempt::Unreadable { id, path, error } => {
                    if path != self.root.join("attempts.sqlite") {
                        unreadable = true;
                        continue;
                    }
                    match self.quarantine_unreadable(&id, &path, &error) {
                        Ok(true) => {}
                        Ok(false) => unreadable = true,
                        Err(error) => {
                            eprintln!(
                                "wrq: cannot quarantine attempt {id}: {error}; sweep skipped"
                            );
                            unreadable = true;
                        }
                    }
                }
                ListedAttempt::Quarantined(path) => {
                    eprintln!("wrq: quarantined attempt at {}", path.display());
                }
            }
        }
        stage("attempt recovery");
        if unreadable {
            return Ok(());
        }
        self.prune_container_api_proxies(&attempts)?;
        stage("CI socket prune");
        self.sweep_protected(&docker::Local, &attempts, projects, &mut stage)?;
        self.builds.expire(
            self.config.build_retention_age,
            self.config.disk_floor,
            || self.free_disk(),
            |key| {
                protected.map_or(Ok(false), |keys| {
                    let configured = self.configured_images()?;
                    docker::with_inventory_batch(self.config().image_inspect_batch, || {
                        self.builds.evict_image(key, keys, &configured)
                    })
                })
            },
        )?;
        stage("shared image expiry");
        Ok(())
    }

    /// Expire a locally settled attempt under the combined service's live coordinator check.
    /// The caller must serialize the entire call with submission and attempt writes.
    pub fn prune_attempt(
        &self,
        id: &str,
        now_ms: u64,
        confirmed: impl Fn() -> bool,
    ) -> Result<Option<u64>> {
        crate::runner::valid_id(id)?;
        let identity = self.attempt_locks.get(id)?;
        let Ok(_attempt) = identity.try_lock() else {
            return Ok(None);
        };
        let directory = self.directory(id);
        let Some(mut facts) = self.prunable_attempt(id, UnixMillis::from_millis(now_ms))? else {
            return Ok(None);
        };
        let bytes = crate::disk::storage_bytes(&directory)?;
        if !confirmed() {
            return Ok(None);
        }
        let was_expired = crate::expired::contains(&self.root, id)?;
        if facts.forgejo_cleanup.is_some() && facts.forgejo_task.is_none() {
            // Preserve a task identified only by its first output records before deleting them.
            facts = self.attempt(id)?;
            facts.remember_forgejo_task();
        }
        crate::expired::save(&self.root, &facts)?;
        if !confirmed() {
            if !was_expired {
                crate::expired::withdraw(&self.root, id)?;
            }
            return Ok(None);
        }
        if directory.exists() {
            fs::remove_dir_all(&directory).at("remove expired attempt", &directory)?;
        }
        self.delete_attempt_db(id);
        Ok(Some(bytes))
    }

    fn prunable_attempt(&self, id: &str, now: UnixMillis) -> Result<Option<Attempt>> {
        if !self.has_attempt(id).unwrap_or(false) {
            return Ok(None);
        }
        let facts = self.attempt_facts(id)?;
        if facts.host != self.config.host
            || !evict(
                &facts,
                now,
                Duration::from_millis(millis(self.config.retention_age)),
            )
            || self.has_cpu_quota_marker(id)?
            || self.lent_create_pending(id)?
            || facts
                .diagnostics
                .iter()
                .any(|item| item.contains(crate::lifecycle::COPY_STILL_RUNNING))
        {
            return Ok(None);
        }
        Ok(Some(facts))
    }

    fn quarantine_unreadable(&self, id: &str, path: &std::path::Path, error: &str) -> Result<bool> {
        let identity = self.attempt_locks.get(id)?;
        let _attempt = lock(&identity)?;
        let directory = self.directory(id);
        let dir_exists = match fs::symlink_metadata(&directory) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Ok(false);
                }
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error).at("inspect unreadable attempt", &directory)?,
        };
        if self.attempt(id).is_ok() {
            return Ok(false);
        }
        let present = self.resources(id).map(|ids| !ids.is_empty());
        if !matches!(
            classify_unreadable_attempt(present, path.to_path_buf()),
            UnreadableAttemptAction::SettleError { .. }
        ) {
            return Ok(false);
        }
        if !dir_exists {
            fs::create_dir(&directory).at("create unreadable attempt directory", &directory)?;
        }
        let sidecar = directory.join(UNREADABLE_EVIDENCE);
        if fs::symlink_metadata(&sidecar).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Ok(false);
        }
        let path = path
            .to_str()
            .ok_or_else(|| crate::Error::Invalid("non-UTF-8 unreadable attempt path".into()))?;
        crate::snapshot_db::publish(&sidecar, |db| {
            db.execute_batch(
                "CREATE TABLE unreadable_attempt (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    path TEXT NOT NULL,
                    error TEXT NOT NULL,
                    observed_at_ms INTEGER NOT NULL CHECK (observed_at_ms >= 0)
                ) STRICT;",
            )?;
            db.execute(
                "INSERT INTO unreadable_attempt (id, path, error, observed_at_ms) VALUES (1, ?1, ?2, ?3)",
                rusqlite::params![path, error, now().cast_signed()],
            )?;
            Ok(())
        })
        .at("publish unreadable attempt evidence", &sidecar)?;
        let mut target = self.root.join(format!("{id}.unreadable"));
        let mut suffix = 1_u64;
        loop {
            match fs::symlink_metadata(&target) {
                Ok(_) => {
                    target = self.root.join(format!("{id}.unreadable.{suffix}"));
                    suffix += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(error.into()),
            }
        }
        fs::rename(&directory, &target).at("quarantine unreadable attempt", &directory)?;
        self.delete_attempt_db(id);
        fs::File::open(&self.root)
            .at("open runner directory", &self.root)?
            .sync_all()
            .at("sync runner directory", &self.root)?;
        Ok(true)
    }

    /// Read attempts individually; never sweep when any observation could not be made safely.
    pub(crate) fn list_attempts(
        &self,
        startup: Option<Startup<'_>>,
        settled: impl FnMut(&Attempt),
    ) -> Result<Vec<ListedAttempt>> {
        let ids = self.attempt_ids()?;
        self.list_attempts_from(ids, startup, settled, |id, path, error| {
            let directory = self.directory(id);
            if error.contains("is a symlink") {
                let now = std::time::Instant::now();
                if let Ok(mut faults) = self.symlink_faults.lock() {
                    if !symlink_report_due(&mut faults, path, now) {
                        return;
                    }
                }
            }
            eprintln!("wrq: sweep skipped: attempt {id} unreadable at {}: {error}; repair or remove {} to resume the sweep", path.display(), directory.display());
        })
    }

    pub(crate) fn list_attempts_from(
        &self,
        ids: Vec<String>,
        startup: Option<Startup<'_>>,
        mut settled: impl FnMut(&Attempt),
        mut report: impl FnMut(&str, &std::path::Path, &str),
    ) -> Result<Vec<ListedAttempt>> {
        let mut attempts = Vec::new();
        let mut consume = |entry: Result<ListedAttempt>| {
            let entry = match entry? {
                ListedAttempt::Readable(attempt) => {
                    if attempt.phase == Phase::Ended && attempt.cleaned {
                        settled(&attempt);
                    }
                    ListedAttempt::Readable(Box::new(attempt.without_output()))
                }
                entry => {
                    if let ListedAttempt::Unreadable { id, path, error } = &entry {
                        report(id, path, error);
                    }
                    entry
                }
            };
            attempts.push(entry);
            Ok(())
        };
        if let Some(startup) = startup {
            self.check_startup(&ids, &startup, consume)?;
        } else {
            for id in ids {
                consume(self.check_attempt(&id, false, false))?;
            }
        }
        Ok(attempts)
    }

    fn check_startup(
        &self,
        mut ids: &[String],
        startup: &Startup<'_>,
        mut consume: impl FnMut(Result<ListedAttempt>) -> Result<()>,
    ) -> Result<()> {
        // Missing attempt directories still go through the coordinator's normal fallback.
        let present: BTreeSet<_> = ids.iter().collect();
        for _ in startup.running.iter().filter(|id| !present.contains(id)) {
            (startup.checked)();
        }
        while !ids.is_empty() {
            let end = ids
                .iter()
                .enumerate()
                .filter(|(_, id)| startup.running.contains(*id))
                .nth(startup.parallelism.get() - 1)
                .map_or(ids.len(), |(index, _)| index + 1);
            let (batch, rest) = ids.split_at(end);
            std::thread::scope(|scope| {
                let pending: Vec<_> = batch
                    .iter()
                    .map(|id| {
                        startup.running.contains(id).then(|| {
                            let docker_progress = docker::PROGRESS.with_borrow(Clone::clone);
                            let builder =
                                std::thread::Builder::new().name("attempt-recover".into());
                            let recover = builder.spawn_scoped(scope, move || {
                                let result = docker::track_docker_progress(docker_progress, || {
                                    self.check_attempt(
                                        id,
                                        true,
                                        startup.withdraw_freezes.contains(id),
                                    )
                                });
                                (startup.checked)();
                                result
                            });
                            recover.expect("spawn attempt recovery")
                        })
                    })
                    .collect();
                for (id, task) in batch.iter().zip(pending) {
                    consume(task.map_or_else(
                        || self.check_attempt(id, false, false),
                        |task| {
                            task.join()
                                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                        },
                    ))?;
                }
                Ok::<(), crate::Error>(())
            })?;
            ids = rest;
        }
        Ok(())
    }

    fn check_attempt(
        &self,
        id: &str,
        scoped: bool,
        withdraw_freeze: bool,
    ) -> Result<ListedAttempt> {
        let identity = self.attempt_locks.get(id)?;
        let _attempt = lock(&identity)?;
        let directory = self.directory(id);
        if fs::symlink_metadata(&directory).is_ok_and(|metadata| metadata.file_type().is_symlink())
        {
            let target = fs::read_link(&directory).map_or_else(
                |error| format!("target unavailable: {error}"),
                |target| target.display().to_string(),
            );
            let error = format!("{} is a symlink to {target}", directory.display());
            return Ok(ListedAttempt::Unreadable {
                id: id.to_owned(),
                path: directory,
                error,
            });
        }
        if let Ok(mut faults) = self.symlink_faults.lock() {
            faults.remove(&directory);
        }
        if quarantine_origin(id).is_some() {
            return Ok(ListedAttempt::Quarantined(directory));
        }
        crate::runner::valid_id(id)?;
        let state = self.checked_attempt(id);
        let state_unreadable = state.is_err();
        let polled = state.and_then(|mut attempt| {
            // Startup settlement for a tracked job needs the full poll result, including logs.
            if !scoped && attempt.phase == Phase::Ended && attempt.cleaned {
                self.cleanup(&mut attempt)?;
                return Ok(attempt);
            }
            if withdraw_freeze {
                self.set_frozen(id, false)?;
            }
            if scoped {
                let round = crate::Round::recovery(&self.instance, &self.config.host, id);
                self.poll_in(id, &round)
            } else {
                self.poll(id)
            }
        });
        match polled {
            Ok(attempt) => {
                if let Err(error) = self.recover_container_api_proxy(&attempt) {
                    eprintln!("wrq: job {id}: cannot recover Forgejo filtering socket: {error}");
                }
                Ok(ListedAttempt::Readable(Box::new(attempt)))
            }
            Err(error)
                if state_unreadable
                    || matches!(error, crate::Error::Io(_) | crate::Error::Json(_)) =>
            {
                let path = if state_unreadable && !matches!(error, crate::Error::Invalid(_)) {
                    self.root.join("attempts.sqlite")
                } else {
                    directory
                };
                Ok(ListedAttempt::Unreadable {
                    id: id.to_owned(),
                    path,
                    error: error.to_string(),
                })
            }
            Err(error) => Err(error),
        }
    }

    /// The ids of the saved attempts, without reading any of them.
    fn attempt_ids(&self) -> Result<Vec<String>> {
        let mut seen = BTreeSet::new();
        if let Ok(db_ids) = self.list_attempt_ids() {
            seen.extend(db_ids);
        }
        for entry in fs::read_dir(&self.root).at("list attempt directory", &self.root)? {
            let entry = entry.at("read attempt directory entry", &self.root)?;
            let kind = entry
                .file_type()
                .at("inspect attempt directory entry", &entry.path())?;
            let name = entry.file_name();
            let id = name.to_string_lossy();
            if (kind.is_dir() || kind.is_symlink())
                && !matches!(
                    id.as_ref(),
                    "checkpoints" | "image-builds" | crate::container_api_proxy::PLACEMENTS
                )
                && quarantine_origin(&id) != Some(crate::container_api_proxy::PLACEMENTS)
            {
                seen.insert(id.into_owned());
            }
        }
        Ok(seen.into_iter().collect())
    }

    fn free_disk(&self) -> Result<u64> {
        let output = Command::new("timeout")
            .args(["-k", "10", "600", "df", "-Pk"])
            .arg(&self.root)
            .output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        available_disk(&text, output.status.success())
    }
}

pub(crate) fn available_disk(text: &str, success: bool) -> Result<u64> {
    crate::disk::parse_df(text, success).map(|space| space.free_bytes)
}

pub(crate) fn evict(attempt: &Attempt, now: UnixMillis, age: Duration) -> bool {
    matches!(attempt.phase, Phase::Ended | Phase::Paused)
        && attempt.cleaned
        && attempt.built_images.is_empty()
        && attempt
            .ended_at()
            .is_some_and(|ended| now >= ended && now.saturating_duration_since(ended) >= age)
}

/// The labels name exactly this runner's instance id and host.
pub(crate) fn owned(labels: Option<&serde_json::Value>, instance: &str, host: &str) -> bool {
    labels.is_some_and(|labels| labels["wrq.runner"] == instance && labels["wrq.host"] == host)
}

/// Whether an object with `labels` is an orphan to sweep: its job is not `active`, and the grace
/// has passed since the later of its creation and its job's end (`ended`, by job). A job unknown
/// here was last seen when the object was made. Never a persistent volume.
pub(crate) fn orphan(
    labels: Option<&serde_json::Value>,
    active: &BTreeSet<&str>,
    ended: &BTreeMap<&str, UnixMillis>,
    now: UnixMillis,
    grace: Duration,
) -> bool {
    let Some(labels) = labels else {
        return false;
    };
    if labels["wrq.persistent"] == "true" {
        return false;
    }
    let Some(job) = labels["wrq.job"].as_str() else {
        return false;
    };
    let created = labels["wrq.created"]
        .as_str()
        .and_then(|s| s.parse::<u64>().ok())
        .map(UnixMillis::from_millis);
    let seen = created.map(|created| created.max(ended.get(job).copied().unwrap_or_default()));
    !active.contains(job) && seen.is_some_and(|seen| now.saturating_duration_since(seen) >= grace)
}

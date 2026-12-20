//! Durable coalescing and replay of runner version builds.
use crate::{Job, SqliteStore, Trigger};
use anyhow::{ensure, Result};
use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, io::ErrorKind, path::Path};
use wrq_runner::Phase;

pub(crate) const PREFIX: &str = "runner-version-";

/// Fixed arguments and provenance of a trusted build request.
#[derive(Clone, Serialize, Deserialize)]
pub struct VersionBuild {
    repository: String,
    branch: String,
    commit: String,
    version: String,
    trigger: Trigger,
}

impl VersionBuild {
    /// Validate the identity and credential-free repository URL before persisting the request.
    pub fn new(
        repository: &str,
        branch: &str,
        commit: &str,
        version: &str,
        trigger: Trigger,
    ) -> Result<Self> {
        let url = url::Url::parse(repository)
            .map_err(|_| anyhow::anyhow!("invalid build repository URL"))?;
        let local_fixture =
            cfg!(test) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
        ensure!(
            (url.scheme() == "https" || local_fixture)
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "build repository must be HTTPS without credentials"
        );
        ensure!(
            commit.len() == 40
                && commit
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "invalid build commit"
        );
        ensure!(
            version_time(version, commit).is_some(),
            "invalid build version"
        );
        Ok(Self {
            repository: repository.into(),
            branch: branch.into(),
            commit: commit.into(),
            version: version.into(),
            trigger,
        })
    }

    /// The four credential-free arguments of the candidate job, in declaration order.
    #[must_use]
    pub fn args(&self) -> [&str; 4] {
        [&self.repository, &self.branch, &self.commit, &self.version]
    }

    /// Expected version directory name.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Full 40-character lowercase hexadecimal commit SHA.
    #[must_use]
    pub(crate) fn commit(&self) -> &str {
        &self.commit
    }
}

fn version_time(version: &str, commit: &str) -> Option<u64> {
    let mut parts = version.split('-');
    let release = parts.next()?;
    let hash = parts.next()?;
    let stamp = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let time = wrq_core::parse_utc_stamp(stamp)?;
    (hash.len() == 7
        && commit.starts_with(hash)
        && release.split('.').count() == 3
        && release
            .split('.')
            .all(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())))
    .then_some(time)
}

pub(crate) fn job_id(version: &str) -> String {
    format!("{PREFIX}{:x}", Sha256::digest(version.as_bytes()))
}

/// The coordinator's trusted builder interface. There is no wire request for it.
pub trait VersionBuilder {
    /// Return the job for this stable identity, starting it only if not already accepted.
    /// A successful submission must be durable before returning; retries must be idempotent.
    /// The service adapter must drive this interface off the coordinator's main loop.
    fn ensure_job(&mut self, id: &str, build: &VersionBuild) -> Result<Job>;
}

#[derive(Default, Serialize, Deserialize)]
struct Slots {
    active: Option<VersionBuild>,
    pending: Option<VersionBuild>,
    #[serde(default)]
    automatic: crate::autoupdate::Automatic,
    #[serde(default)]
    superseded: std::collections::VecDeque<String>,
}

/// Durable queue with serialized request and promotion writes.
pub struct VersionBuildQueue<'a> {
    store: &'a SqliteStore,
    root: &'a Path,
}

impl<'a> VersionBuildQueue<'a> {
    /// Access the durable build queue in this ledger and its state directory.
    #[must_use]
    pub fn new(store: &'a SqliteStore, root: &'a Path) -> Self {
        Self { store, root }
    }

    /// Return an existing build identity or remember the latest distinct request.
    pub fn request(&self, request: VersionBuild) -> Result<String> {
        self.request_version(request)
            .map(|version| job_id(&version))
    }

    pub(crate) fn request_version(&self, request: VersionBuild) -> Result<String> {
        self.request_with_policy(request, None)
    }

    pub(crate) fn request_with_policy(
        &self,
        request: VersionBuild,
        config: Option<&wrq_core::UpdateConfig>,
    ) -> Result<String> {
        let tx = self.write_transaction()?;
        let mut slots = self.slots()?;
        if let Some(config) = config {
            if slots.automatic.settle(self, self.store)? {
                self.save(&slots)?;
            }
            if !self.can_request(&slots, &request.commit, config)? {
                tx.commit()?;
                return Ok(request.version);
            }
        }
        for existing in [&slots.active, &slots.pending].into_iter().flatten() {
            if existing.commit == request.commit {
                return Ok(existing.version().to_owned());
            }
        }
        if let Some(version) = self.published(&request.commit)? {
            return Ok(version);
        }
        let version = request.version().to_owned();
        if slots.superseded.contains(&version)
            || self.store.runner_version(&version)?.is_some()
            || self.publication_conflict(&job_id(&version))?.is_some()
        {
            tx.commit()?;
            return Ok(version);
        }
        if let Some(config) = config {
            slots.automatic.target = Some(version.clone());
            slots.automatic.policy = crate::autoupdate::policy(config).map(str::to_owned);
        }
        if slots.active.is_some() {
            if let Some(old) = slots.pending.replace(request) {
                slots.superseded.push_back(old.version);
                if slots.superseded.len() > 200 {
                    slots.superseded.pop_front();
                }
            }
        } else {
            slots.active = Some(request);
        }
        self.save(&slots)?;
        tx.commit()?;
        Ok(version)
    }

    pub(crate) fn can_autobuild(
        &self,
        commit: &str,
        config: &wrq_core::UpdateConfig,
    ) -> Result<bool> {
        self.can_request(&self.slots()?, commit, config)
    }

    fn can_request(
        &self,
        slots: &Slots,
        commit: &str,
        config: &wrq_core::UpdateConfig,
    ) -> Result<bool> {
        if slots
            .automatic
            .status(config.autoupdate_max_failures.get())
            .is_some()
            || slots.active.is_some()
            || self.published(commit)?.is_some()
        {
            return Ok(false);
        }
        match slots.automatic.authorized_target(config) {
            None => Ok(true),
            Some(version) => Ok(self.store.runner_version(version)?.is_none_or(|record| {
                record
                    .ledger_schema
                    .is_some_and(|schema| schema != crate::LEDGER_SCHEMA)
            })),
        }
    }

    pub(crate) fn automatic(&self) -> Result<crate::autoupdate::Automatic> {
        Ok(self.slots()?.automatic)
    }

    pub(crate) fn settle_automatic(&self) -> Result<crate::autoupdate::Automatic> {
        let tx = self.write_transaction()?;
        let mut slots = self.slots()?;
        if slots.automatic.settle(self, self.store)? {
            self.save(&slots)?;
            tx.commit()?;
        }
        Ok(slots.automatic)
    }

    pub(crate) fn fail_automatic(&self, target: &str, reason: &str) -> Result<()> {
        self.change_automatic(|state| {
            if state.target.as_deref() == Some(target) {
                state.fail(reason);
            }
            Ok(())
        })
    }

    pub(crate) fn reset_automatic(&self, forget_target: bool) -> Result<()> {
        self.change_automatic(|state| {
            state.settle(self, self.store)?;
            state.reset(forget_target);
            Ok(())
        })
    }

    fn change_automatic(
        &self,
        change: impl FnOnce(&mut crate::autoupdate::Automatic) -> Result<()>,
    ) -> Result<()> {
        let tx = self.write_transaction()?;
        let mut slots = self.slots()?;
        change(&mut slots.automatic)?;
        self.save(&slots)?;
        Ok(tx.commit()?)
    }

    pub(crate) fn staged(&self, version: &str) -> Result<bool> {
        let Some(commit) = wrq_core::version_commit(version) else {
            return Ok(false);
        };
        if !commit
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || version_time(version, commit).is_none()
        {
            return Ok(false);
        }
        let path = self.root.join("versions").join(version);
        Ok(fs::read_to_string(path.join(crate::switch::FAILED))
            .is_ok_and(|marker| marker == "staged: not yet applied\n")
            && crate::version_history::complete_version(&path, version)?)
    }

    pub(crate) fn superseded(&self, version: &str) -> Result<bool> {
        Ok(self.slots()?.superseded.iter().any(|old| old == version))
    }

    pub(crate) fn builds(&self) -> Result<Vec<(String, String)>> {
        let slots = self.slots()?;
        Ok([slots.active, slots.pending]
            .into_iter()
            .flatten()
            .map(|build| (build.version.clone(), job_id(build.version())))
            .collect())
    }

    /// Drop orphan candidates, then settle the active request against its durable job outcome.
    /// A successful publication or recorded artifact failure permits the next request to advance.
    pub fn reconcile(&self, builder: &mut impl VersionBuilder) -> Result<()> {
        let slots = self.slots()?;
        let active_id = slots.active.as_ref().map(|build| job_id(build.version()));
        self.remove_orphans(active_id.as_deref())?;
        let Some((build, id)) = slots.active.as_ref().zip(active_id) else {
            return Ok(());
        };
        let result = match builder.ensure_job(&id, build) {
            Ok(job) => {
                ensure!(job.id == id, "builder returned a different job identity");
                if job.phase != Phase::Ended {
                    return Ok(());
                }
                crate::finish_candidate(
                    self.store,
                    self.root,
                    &job,
                    build.version(),
                    &build.commit,
                    build.trigger,
                )
                .map(|_| ())
            }
            Err(error) if error.is::<crate::version_build_service::SourceFailure>() => {
                return self.promote(&id, |tx| self.record_source_failure(tx, build, &error));
            }
            Err(error) => Err(error),
        };
        self.promote(&id, |_| result)
    }

    fn record_source_failure(
        &self,
        tx: &Transaction<'_>,
        build: &VersionBuild,
        error: &anyhow::Error,
    ) -> Result<()> {
        let target = self.root.join("versions").join(build.version());
        if target.symlink_metadata().is_ok() {
            return Err(crate::version_history::PublicationConflict(error.to_string()).into());
        }
        crate::version_history::keep_source_failure(
            tx,
            &crate::VersionRecord {
                version: build.version.clone(),
                commit: Some(build.commit.clone()),
                trigger: Some(build.trigger),
                build_outcome: Some(wrq_runner::Outcome::Error(error.to_string())),
                build_failure: Some(error.to_string()),
                build_finished_ms: Some(crate::service::now()),
                ..crate::VersionRecord::default()
            },
        )
    }

    fn promote(&self, id: &str, settle: impl FnOnce(&Transaction<'_>) -> Result<()>) -> Result<()> {
        let tx = self.write_transaction()?;
        if let Err(error) = settle(&tx) {
            if !error.is::<crate::version_history::PublicationConflict>() {
                return Err(error);
            }
            tx.execute("INSERT INTO runner_version_conflicts VALUES (?1, ?2) ON CONFLICT(job_id) DO UPDATE SET reason = excluded.reason", (id, error.to_string()))?;
        }
        let mut slots = self.slots()?;
        slots.active = slots.pending.take();
        self.save(&slots)?;
        tx.commit()?;
        self.remove_orphans(
            slots
                .active
                .as_ref()
                .map(|next| job_id(next.version()))
                .as_deref(),
        )
    }

    /// Read the terminal conflict for a build whose version could not be published.
    pub fn publication_conflict(&self, job_id: &str) -> Result<Option<String>> {
        Ok(self
            .store
            .version_build_db()
            .query_row(
                "SELECT reason FROM runner_version_conflicts WHERE job_id = ?1",
                [job_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    fn write_transaction(&self) -> Result<rusqlite::Transaction<'_>> {
        Ok(rusqlite::Transaction::new_unchecked(
            self.store.version_build_db(),
            rusqlite::TransactionBehavior::Immediate,
        )?)
    }

    fn slots(&self) -> Result<Slots> {
        let json = self
            .store
            .version_build_db()
            .query_row(
                "SELECT json FROM runner_version_queue WHERE id = 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        Ok(json
            .map(|json| serde_json::from_str(&json))
            .transpose()?
            .unwrap_or_default())
    }

    fn save(&self, slots: &Slots) -> Result<()> {
        self.store.version_build_db().execute(
            "INSERT INTO runner_version_queue VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET json = excluded.json",
            [serde_json::to_string(slots)?],
        )?;
        Ok(())
    }

    fn published(&self, commit: &str) -> Result<Option<String>> {
        let entries = match fs::read_dir(self.root.join("versions")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        // History retention and version directory retention are independent.
        let mut latest = None::<(u64, String)>;
        for entry in entries {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if let Some(time) = version_time(&name, commit) {
                if crate::version_history::complete_version(&entry.path(), &name)? {
                    latest = latest.max(Some((time, name)));
                }
            }
        }
        Ok(latest.map(|(_, version)| version))
    }

    fn remove_orphans(&self, active_id: Option<&str>) -> Result<()> {
        for entry in fs::read_dir(self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_prefix("candidate-"))
            else {
                continue;
            };
            if id
                .strip_prefix(PREFIX)
                .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
                && Some(id) != active_id
                && entry.file_type()?.is_dir()
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(())
    }
}

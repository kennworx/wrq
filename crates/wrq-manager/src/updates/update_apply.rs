//! Preparation and durable settlement for explicit runner switches.
#[cfg(test)]
#[path = "tests/update_public_tests.rs"]
pub(crate) mod public_tests;
#[cfg(test)]
#[path = "tests/update_apply_tests.rs"]
pub(crate) mod tests;

use crate::{switch, switch_check, version_history, Manager, SqliteStore, Store, VersionRecord};
use anyhow::{ensure, Context, Result};
use fs2::FileExt;
use rusqlite::{params, Connection};
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Arc,
};
use wrq_runner::snapshot_db;

const BOOTSTRAP: &str = "the running version is only in the image; bootstrap it with `just runner-deploy` first, then apply";

/// A validated staged runner version with a completed pre-switch backup. Prepare this off the
/// coordinator loop, then hand it back on the loop with [`PreparedApply::schedule`].
pub struct PreparedApply {
    root: PathBuf,
    current: String,
    target: String,
    backup: PathBuf,
    rollback: bool,
}

impl PreparedApply {
    /// Check both versions and back up the ledger without scheduling a switch or changing markers.
    ///
    /// # Errors
    /// Refuses invalid, incomplete or incompatible versions, an unconfirmed schema change, or a
    /// failed backup. An image-only current version gets a diagnostic in version history.
    pub fn prepare(root: &Path, requested: Option<&str>, confirm_schema: bool) -> Result<Self> {
        Self::from_current(root, switch::running_version(), requested, confirm_schema)
    }

    fn from_current(
        root: &Path,
        current: String,
        requested: Option<&str>,
        confirm_schema: bool,
    ) -> Result<Self> {
        let store = SqliteStore::open_version_build(&root.join("state.sqlite"))?;
        let current_dir = root.join("versions").join(&current);
        if !wrq_core::is_runner_version(&current)
            || !version_history::complete_version(&current_dir, &current)?
        {
            let mut record = store
                .runner_version(&current)?
                .unwrap_or_else(|| VersionRecord {
                    version: current.clone(),
                    ..VersionRecord::default()
                });
            record.apply_failure = Some(BOOTSTRAP.into());
            store.record_runner_version(&record)?;
            anyhow::bail!(BOOTSTRAP);
        }
        let installed = switch_check::checked_facts(root, &current)?;
        let running = crate::Facts::of_this_build();
        ensure!(
            installed.protocol == running.protocol
                && installed.ledger_schema == running.ledger_schema,
            "current volume version disagrees with the running build"
        );
        let target = match requested {
            Some(target) => target.to_owned(),
            None => latest(root)?.context("no staged runner version")?,
        };
        ensure!(
            target != current && wrq_core::is_runner_version(&target),
            "invalid target runner version {target}"
        );
        let directory = root.join("versions").join(&target);
        ensure!(
            version_history::complete_version(&directory, &target)?,
            "version {target} is incomplete"
        );
        ensure!(
            version_history::is_staged(&directory),
            "version {target} is not staged"
        );
        let facts = switch_check::checked_facts(root, &target)?;
        ensure!(
            facts.ledger_schema == crate::LEDGER_SCHEMA || confirm_schema,
            "version {target} is schema-changing; apply requires explicit schema confirmation"
        );
        switch_check::require_live_switch(root, &target, &facts)?;
        Self::backed_up(root, current, target, false)
    }

    pub(crate) fn rollback(root: &Path) -> Result<Self> {
        ensure!(crate::handover::supervised() && std::env::var_os(crate::HANDOVER_ROLLBACK).as_deref() == Some("1".as_ref()),
            "manual rollback requires launcher support; restart the unit under the updated launcher");
        let current = switch::running_version();
        let store = rollback_store(root)?;
        let target = store
            .runner_version(&current)?
            .and_then(|record| record.replaces)
            .context("the running version has no recorded predecessor")?;
        ensure!(target != current, "cannot roll back to the running version");
        let facts = switch_check::checked_facts(root, &target)
            .map_err(|error| anyhow::anyhow!("rollback refused: {error:#}"))?;
        ensure!(
            facts.ledger_schema == crate::LEDGER_SCHEMA,
            "rollback refused: version {target} requires ledger schema {}, the ledger is at {}",
            facts.ledger_schema,
            crate::LEDGER_SCHEMA
        );
        switch_check::require_live_switch(root, &target, &facts)?;
        check_destination(root, &target, true)?;
        Self::backed_up(root, current, target, true)
    }

    fn backed_up(root: &Path, current: String, target: String, rollback: bool) -> Result<Self> {
        let backup = backup(
            root,
            &current,
            wrq_core::UnixMillis::from_millis(crate::service::now()),
        )?;
        Ok(Self {
            root: root.into(),
            current,
            target,
            backup,
            rollback,
        })
    }

    pub(crate) fn target(&self) -> &str {
        &self.target
    }

    /// Hand the checked version to the existing in-place switch at a quiet point.
    ///
    /// # Errors
    /// Refuses a stale preparation, recovery, a competing switch, an active Forgejo
    /// one-job, or image or admission work.
    pub fn schedule<S: Store>(
        self,
        coordinator: &mut Manager<S>,
        runner: &wrq_runner::Runner,
    ) -> Result<()> {
        self.schedule_from(coordinator, runner, &switch::running_version())
    }

    pub(crate) fn quiet<'a, S: Store>(
        c: &'a Manager<S>,
        runner: &wrq_runner::Runner,
    ) -> Result<std::sync::RwLockWriteGuard<'a, ()>> {
        ensure!(
            c.recovering.is_none() && c.switching_to.is_none(),
            "runner is recovering or switching"
        );
        ensure!(
            c.base_prune_apply.strong_count() == 0 && c.job_image_apply.strong_count() == 0,
            "cannot switch while image prune apply is in flight"
        );
        // A probe can register a build before returning; check probes first, on the
        // same coordinator loop that dispatches them.
        ensure!(
            !c.image_checks.probing() && !runner.builds.in_flight(),
            "cannot switch while an image build is in flight or being prepared"
        );
        ensure!(
            Arc::strong_count(&c.dispatched_starts) == 1,
            "cannot switch while a dispatched start is in flight"
        );
        c.admission_lock
            .try_write()
            .ok()
            .context("cannot switch while admission or maintenance is in flight")
    }

    pub(crate) fn switch_quiet<'a, S: Store>(
        c: &'a Manager<S>,
        runner: &wrq_runner::Runner,
    ) -> Result<std::sync::RwLockWriteGuard<'a, ()>> {
        let quiet = Self::quiet(c, runner)?;
        for job in c.state.jobs.values() {
            if let Some(source) = &job.forgejo {
                if matches!(
                    job.phase,
                    wrq_runner::Phase::Running | wrq_runner::Phase::Stopping
                ) {
                    let kind = job.ci_kind_label();
                    anyhow::bail!(
                        "cannot switch while {kind} {} {}/{} is active",
                        job.id,
                        source.project,
                        job.name
                    );
                }
            }
        }
        Ok(quiet)
    }

    fn schedule_from<S: Store>(
        self,
        c: &mut Manager<S>,
        runner: &wrq_runner::Runner,
        running: &str,
    ) -> Result<()> {
        ensure!(
            self.root == c.root && self.current == running && c.state.pool.is_none(),
            "apply preparation does not match this runner"
        );
        let quiet = Self::switch_quiet(c, runner)?;
        check_destination(&self.root, &self.target, self.rollback)?;
        let backup_guard = backup_lock(&self.root.join("ledger-backups"))?;
        FileExt::try_lock_shared(&backup_guard).context("ledger backup rotation is in progress")?;
        ensure!(
            self.backup.join("state.sqlite").is_file(),
            "the prepared ledger backup was rotated; prepare again"
        );
        let ledger = &c.state.ledger;
        ensure!(
            !c.root.join(ROLLBACK_INTENT).try_exists()?
                && !c.root.join(SWITCH_INTENT).try_exists()?,
            "an update switch is awaiting settlement"
        );
        let apply = OpenApply {
            previous: self.current,
            target: self.target.clone(),
            schema: crate::LEDGER_SCHEMA,
            interrupted: false,
            admitted: ledger
                .running()
                .iter()
                .chain(ledger.frozen())
                .map(|job| job.id.to_string())
                .collect(),
        };
        let intent = if self.rollback {
            ROLLBACK_INTENT
        } else {
            SWITCH_INTENT
        };
        snapshot_db::publish_noclobber(&c.root.join(intent), |db| apply.write(db))?;
        drop(quiet);
        c.switch_backup_guard = Some(backup_guard);
        c.switching_to = Some(self.target);
        Ok(())
    }
}

fn rollback_store(root: &Path) -> Result<SqliteStore> {
    SqliteStore::open_version_build(&root.join("state.sqlite"))
        .map_err(|error| anyhow::anyhow!("rollback refused: {error:#}"))
}

const SWITCH_INTENT: &str = "update-switch.sqlite";
const ROLLBACK_INTENT: &str = "update-rollback.sqlite";
const OPERATOR_ROLLBACK: &str = "requested by operator via update rollback";

/// Settle manual rollback at authenticated launcher readiness, or before reselection.
/// # Errors
/// Reports invalid intent, unreadable state, or an outcome that could not be persisted.
pub fn settle_manual_rollback(root: &Path, ready: Option<&str>) -> Result<()> {
    let path = root.join(ROLLBACK_INTENT);
    let Some(mut intent) = OpenApply::read_at(&path)? else {
        return Ok(());
    };
    crate::version_directory(root, &intent.previous)?;
    crate::version_directory(root, &intent.target)?;
    let _lock = ready
        .is_none()
        .then(|| crate::service::lock_state(root))
        .transpose()?;
    let marker = switch::binary_of(root, &intent.previous).with_file_name(switch::FAILED);
    let recorded = fs::read_to_string(marker).is_ok_and(|text| text.trim() == OPERATOR_ROLLBACK);
    let target_ready = !intent.interrupted && ready == Some(intent.target.as_str());
    let failure = if target_ready || recorded {
        if !recorded {
            persist_failure(root, &intent.previous, OPERATOR_ROLLBACK)?;
        }
        None
    } else if let Some(reason) = intent.failure(root)? {
        Some(reason)
    } else {
        if !intent.interrupted {
            if ready.is_some() {
                return Ok(());
            }
            intent.interrupted = true;
            snapshot_db::publish(&path, |db| intent.write(db))?;
        }
        Some("runner restarted before the switch completed".into())
    };
    record_rollback(root, &intent.previous, failure.as_deref())?;
    fs::remove_file(path)?;
    Ok(File::open(root)?.sync_all()?)
}

fn record_rollback(root: &Path, source: &str, failure: Option<&str>) -> Result<()> {
    let store = SqliteStore::open_version_build(&root.join("state.sqlite"))?;
    let db = store.version_build_db();
    db.busy_timeout(std::time::Duration::ZERO)?;
    let mut record = store.runner_version(source)?.context("missing source")?;
    record.settled_ms = Some(crate::service::now());
    if let Some(reason) = failure {
        record.apply_failure = Some(format!("operator rollback did not complete: {reason}"));
    } else {
        record.applied_outcome = crate::AppliedOutcome::RolledBack(OPERATOR_ROLLBACK.into());
        record.apply_failure = None;
        record.ended_ms = record.settled_ms;
    }
    store.record_runner_version(&record)
}

fn check_destination(root: &Path, target: &str, rollback: bool) -> Result<()> {
    let binary = switch::binary_of(root, target);
    if rollback {
        ensure!(
            binary.is_file() && !binary.with_file_name(switch::FAILED).try_exists()?,
            "rollback version {target} is missing or marked failed"
        );
    } else {
        ensure!(
            version_history::is_staged(&binary.with_file_name(".")),
            "version {target} is no longer staged"
        );
    }
    Ok(())
}

/// Settle an open apply before the launcher starts a version other than its target. The next
/// service may not understand the intent. A selected target still owns its health check.
/// Returns true if selection must restart because the intent was closed and the target marked failed.
///
/// # Errors
/// Refuses if the state lock is held, settlement fails, or rollback is incompatible with the
/// committed ledger schema. Does not open the ledger for migration or restore a backup.
pub fn settle_apply_before_launch(root: &Path, selected: &str) -> Result<bool> {
    if !root.join(SWITCH_INTENT).try_exists()? {
        return Ok(false);
    }
    let _lock = crate::service::lock_state(root)?;
    Ok(OpenApply::recover(root, selected)?.is_none())
}

/// Settle a booted apply target's early exit using the launcher's observed failure reason.
/// Append the snapshot disposition even if the target already recorded its own diagnosis.
/// Returns false for an ordinary startup failure with no matching apply.
///
/// # Errors
/// Refuses if the state lock is held, settlement fails, or rollback is schema-incompatible.
pub fn settle_apply_startup_failure(
    root: &Path,
    target: &str,
    reason: &str,
    snapshot_disposition: &str,
    published: bool,
) -> Result<bool> {
    if !root.join(SWITCH_INTENT).try_exists()? {
        return Ok(false);
    }
    let _lock = crate::service::lock_state(root)?;
    let Some(open) = OpenApply::for_target(root, target)? else {
        return Ok(false);
    };
    crate::version_directory(root, target)?;
    settle_failed_apply_with_disposition(
        root,
        &open.previous,
        target,
        reason,
        snapshot_disposition,
        published,
    )
}

/// Settle an open apply before exec back; the previous executable may not know about it.
/// Returns false for an ordinary reload with no matching apply.
pub(crate) fn settle_failed_apply(
    root: &Path,
    previous: &str,
    target: &str,
    reason: &str,
) -> Result<bool> {
    settle_failed_apply_with_disposition(root, previous, target, reason, "", false)
}

fn settle_failed_apply_with_disposition(
    root: &Path,
    previous: &str,
    target: &str,
    reason: &str,
    snapshot_disposition: &str,
    published: bool,
) -> Result<bool> {
    let Some(open) = OpenApply::for_switch(root, previous, target)? else {
        return Ok(false);
    };

    let mut reason = open.failure(root)?.unwrap_or_else(|| reason.into());
    if !reason.ends_with(snapshot_disposition) {
        reason.push_str(snapshot_disposition);
    }
    persist_failure(root, target, &reason)?;
    let store = rollback_store(root)?;
    let mut record = store
        .runner_version(target)?
        .unwrap_or_else(|| VersionRecord {
            version: target.into(),
            ..VersionRecord::default()
        });
    record.replaces = Some(previous.into());
    record.settled_ms = Some(crate::service::now());
    if crate::LEDGER_SCHEMA != open.schema {
        let refusal = format!(
            "rollback refused: ledger schema {} does not match predecessor schema {}; health check: {reason}",
            crate::LEDGER_SCHEMA, open.schema
        );
        record.apply_failure = Some(refusal.clone());
        store.record_runner_version(&record)?;
        close_apply(root)?;
        if published {
            return Ok(true);
        }
        anyhow::bail!(refusal);
    }
    record.applied_outcome = crate::AppliedOutcome::RolledBack(reason.into());
    record.apply_failure = None;
    record.ended_ms = Some(crate::service::now());
    store.record_runner_version(&record)?;

    close_apply(root)?;
    Ok(true)
}

/// Publish the terminal failure for this open intent before touching SQLite.
pub(crate) fn persist_failure(root: &Path, target: &str, reason: &str) -> Result<()> {
    use std::io::Write as _;
    let binary = switch::binary_of(root, target);
    let directory = binary.with_file_name(".");
    let mut temp = tempfile::NamedTempFile::new_in(&directory)?;
    writeln!(temp, "{reason}")?;
    temp.as_file().sync_all()?;
    temp.persist(binary.with_file_name(switch::FAILED))?;
    Ok(File::open(directory)?.sync_all()?)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OpenApply {
    previous: String,
    target: String,
    schema: u32,
    interrupted: bool,
    admitted: Vec<String>,
}

impl OpenApply {
    fn write(&self, db: &Connection) -> rusqlite::Result<()> {
        db.execute_batch("CREATE TABLE intent(
            id INTEGER PRIMARY KEY CHECK(id=1), previous TEXT NOT NULL, target TEXT NOT NULL,
            ledger_schema INTEGER NOT NULL, interrupted INTEGER NOT NULL CHECK(interrupted IN (0,1)),
            admitted_count INTEGER NOT NULL CHECK(admitted_count >= 0)
        ) STRICT;
        CREATE TABLE admitted(
            position INTEGER PRIMARY KEY CHECK(position >= 0), job_id TEXT NOT NULL UNIQUE
        ) STRICT")?;
        db.execute(
            "INSERT INTO intent VALUES(1,?,?,?,?,?)",
            params![
                self.previous,
                self.target,
                self.schema,
                self.interrupted,
                self.admitted.len()
            ],
        )?;
        let mut stmt = db.prepare("INSERT INTO admitted VALUES(?,?)")?;
        for (position, id) in self.admitted.iter().enumerate() {
            stmt.execute(params![position, id])?;
        }
        Ok(())
    }

    pub(crate) fn read(root: &Path) -> Result<Option<Self>> {
        Self::read_at(&root.join(SWITCH_INTENT))
    }

    fn read_at(path: &Path) -> Result<Option<Self>> {
        let db = match snapshot_db::open(path) {
            Ok(db) => db,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let (mut apply, count) = db.query_row(
            "SELECT previous, target, ledger_schema, interrupted, admitted_count FROM intent WHERE id=1",
            [],
            |row| Ok((Self {
                previous: row.get(0)?,
                target: row.get(1)?,
                schema: row.get(2)?,
                interrupted: row.get(3)?,
                admitted: Vec::new(),
            }, row.get::<_,usize>(4)?))
        )?;
        ensure!(
            crate::volume_version_name(&apply.previous)
                && crate::volume_version_name(&apply.target),
            "invalid update intent version"
        );
        let mut stmt = db.prepare("SELECT position, job_id FROM admitted ORDER BY position")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            ensure!(
                row.get::<_, usize>(0)? == apply.admitted.len(),
                "incomplete admitted job list"
            );
            apply.admitted.push(row.get(1)?);
        }
        ensure!(
            apply.admitted.len() == count,
            "incomplete admitted job list"
        );
        Ok(Some(apply))
    }

    fn for_switch(root: &Path, previous: &str, target: &str) -> Result<Option<Self>> {
        Ok(Self::read(root)?.filter(|open| open.previous == previous && open.target == target))
    }

    pub(crate) fn protected(root: &Path) -> Result<Option<Self>> {
        Ok(Self::read(root)?.or(Self::read_at(&root.join(ROLLBACK_INTENT))?))
    }

    pub(crate) fn protects(&self, version: &str) -> bool {
        self.target == version || self.previous == version
    }

    pub(crate) fn armed(&self, root: &Path) -> crate::switch_guard::Armed {
        crate::switch_guard::Armed {
            previous: switch::binary_of(root, &self.previous),
            version: self.previous.clone(),
        }
    }

    pub(crate) fn for_target(root: &Path, running: &str) -> Result<Option<Self>> {
        Ok(Self::read(root)?.filter(|open| open.target == running))
    }

    // If the target starts, resume the health check. Otherwise the switch was interrupted
    // or the launcher fell back: record rollback with the recorded failure or restart reason.
    pub(crate) fn recover(root: &Path, running: &str) -> Result<Option<Self>> {
        let Some(open) = Self::read(root)? else {
            return Ok(None);
        };
        crate::version_directory(root, &open.target)?;
        if open.target == running {
            if let Some(reason) = open.failure(root)? {
                anyhow::bail!("{reason}");
            }
            return Ok(Some(open));
        }
        settle_failed_apply(
            root,
            &open.previous,
            &open.target,
            "runner restarted before the switch completed",
        )?;
        Ok(None)
    }

    fn failure(&self, root: &Path) -> Result<Option<String>> {
        let marker = switch::binary_of(root, &self.target).with_file_name(switch::FAILED);
        match fs::read_to_string(marker) {
            Ok(text) => Ok((!text.starts_with("staged:")).then(|| text.trim().to_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn activate(root: &Path, previous: &str, target: &str) -> Result<()> {
        if Self::for_switch(root, previous, target)?.is_some() {
            let binary = switch::binary_of(root, target);
            fs::remove_file(binary.with_file_name(switch::FAILED))?;
            File::open(binary.with_file_name("."))?.sync_all()?;
        }
        Ok(())
    }

    pub(crate) fn check_recovery(&self, c: &Manager<SqliteStore>) -> Result<()> {
        for id in &self.admitted {
            ensure!(
                c.state.jobs.get(id).is_some_and(survived),
                "admitted Job {id} was lost during reconciliation"
            );
        }
        Ok(())
    }

    pub(crate) fn confirm_health(&self, c: &mut Manager<SqliteStore>) -> Result<()> {
        self.check_recovery(c)?;
        let status = c.handle(&crate::Request::new("status"), crate::service::now())?;
        ensure!(
            status.code == 0 && c.recovering.is_none(),
            "runner status is not ready"
        );
        let store = SqliteStore::open_version_build(&c.root.join("state.sqlite"))?;
        let mut record = store
            .runner_version(&self.target)?
            .unwrap_or_else(|| VersionRecord {
                version: self.target.clone(),
                ..VersionRecord::default()
            });
        record.replaces = Some(self.previous.clone());
        record.applied_outcome = crate::AppliedOutcome::Applied;
        record.applied_ms = Some(crate::service::now());
        record.ended_ms = None;
        record.apply_failure = None;
        let directory = c.root.join("versions").join(&self.target);
        if version_history::is_staged(&directory) {
            fs::remove_file(directory.join(switch::FAILED))?;
            File::open(&directory)?.sync_all()?;
        }
        crate::Startup::publish(&c.root, "service up", None)
            .context("cannot publish startup readiness")?;
        store.record_runner_version(&record)?;
        close_apply(&c.root)
    }
}

fn survived(job: &crate::Job) -> bool {
    job.phase != wrq_runner::Phase::Queued
        && job.fault.is_none()
        && job.pause_kind() != Some(wrq_runner::PauseKind::Interrupted)
        && !matches!(&job.outcome, Some(wrq_runner::Outcome::Error(reason)) if [wrq_runner::RUNNER_STOP, wrq_runner::HOST_RESTART].contains(&reason.as_str()))
}

fn close_apply(root: &Path) -> Result<()> {
    fs::remove_file(root.join(SWITCH_INTENT))?;
    Ok(File::open(root)?.sync_all()?)
}

pub(crate) fn latest(root: &Path) -> Result<Option<String>> {
    let entries = fs::read_dir(root.join("versions"))?.collect::<std::io::Result<Vec<_>>>()?;
    Ok(entries
        .into_iter()
        .filter(|entry| version_history::is_staged(&entry.path()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| wrq_core::is_runner_version(name))
        .max_by_key(|name| switch::order(name)))
}

fn backup_lock(dir: &Path) -> Result<File> {
    Ok(File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("rotation.lock"))?)
}

fn backup(root: &Path, current: &str, now: wrq_core::UnixMillis) -> Result<PathBuf> {
    let dir = root.join("ledger-backups");
    fs::create_dir_all(&dir)?;
    let guard = backup_lock(&dir)?;
    FileExt::lock_exclusive(&guard)?;
    let temp = tempfile::tempdir_in(&dir)?;
    let db = SqliteStore::open_version_build(&root.join("state.sqlite"))?;
    let dest = temp.path().join("state.sqlite");
    db.version_build_db().execute(
        "VACUUM INTO ?1",
        [dest.to_str().context("invalid backup path")?],
    )?;
    File::open(&dest)?.sync_all()?;
    File::open(temp.path())?.sync_all()?;
    let mut backups = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if let Some(sequence) = backup_sequence(&entry.file_name()) {
            backups.push((sequence, entry.path()));
        }
    }
    backups.sort_unstable();
    // The directory prefix is a sequence seeded from the clock, not a timestamp.
    let seed = now.as_millis();
    let sequence = backups
        .last()
        .map_or(seed, |(previous, _)| seed.max(previous.saturating_add(1)));
    let published = dir.join(format!("{sequence:020}-{current}"));
    fs::rename(temp.path(), &published)?;
    for (_, old) in backups.iter().rev().skip(2) {
        fs::remove_dir_all(old)?;
    }
    File::open(dir)?.sync_all()?;
    File::open(root)?.sync_all()?;
    Ok(published)
}

fn backup_sequence(name: &std::ffi::OsStr) -> Option<u64> {
    let (sequence, version) = name.to_str()?.split_once('-')?;
    if sequence.len() != 20 || !wrq_core::is_runner_version(version) {
        return None;
    }
    sequence.parse().ok()
}

//! Durable runner version history in the coordinator's ledger database.
#![allow(
    missing_docs,
    reason = "the version record documents its fields together"
)]

use anyhow::{ensure, Result};
use rusqlite::{params, types::ValueRef, Connection, Row};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};
use wrq_runner::{Outcome, Pause, PauseKind, Phase};

const KEEP: u32 = 200;

/// What initiated a runner version build.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// The automatic update policy.
    Autoupdate,
    /// An explicit operator request.
    Person,
    /// An API request.
    Api,
}

impl Trigger {
    pub(crate) const fn db_name(self) -> &'static str {
        match self {
            Self::Autoupdate => "autoupdate",
            Self::Person => "person",
            Self::Api => "api",
        }
    }

    pub(crate) fn from_db_name(name: &str) -> Result<Self> {
        match name {
            "autoupdate" => Ok(Self::Autoupdate),
            "person" => Ok(Self::Person),
            "api" => Ok(Self::Api),
            _ => anyhow::bail!("unknown runner version trigger {name}"),
        }
    }
}

/// How a runner version's application ended.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppliedOutcome {
    /// The inventory cannot establish whether this version ever ran.
    Unknown,
    /// A newly built version has not been applied.
    #[default]
    NeverApplied,
    /// The version ran successfully.
    Applied,
    /// The previous version was restored, with the reason.
    RolledBack(String),
}

/// A durable history row. Missing fields are unknown or not yet recorded; times are Unix milliseconds.
#[derive(Default, Serialize, Deserialize)]
pub struct VersionRecord {
    pub version: String,
    pub commit: Option<String>,
    pub trigger: Option<Trigger>,
    pub job_id: Option<String>,
    pub build_started_ms: Option<u64>,
    pub build_finished_ms: Option<u64>,
    pub build_outcome: Option<Outcome>,
    pub build_failure: Option<String>,
    pub binary_sha256: Option<String>,
    pub ledger_schema: Option<u32>,
    pub schema_changing: Option<bool>,
    pub applied_ms: Option<u64>,
    pub replaces: Option<String>,
    pub applied_outcome: AppliedOutcome,
    pub ended_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apply_failure: Option<String>,
}

/// Read one record without looking at the filesystem.
pub(crate) fn get(db: &Connection, version: &str) -> Result<Option<VersionRecord>> {
    let mut stmt = db.prepare_cached("SELECT * FROM runner_versions WHERE version = ?1")?;
    let mut rows = stmt.query([version])?;
    rows.next()?.map(read_record).transpose()
}

fn optional_text<'a>(row: &'a Row<'_>, name: &str) -> Result<Option<&'a str>> {
    match row.get_ref(name)? {
        ValueRef::Null => Ok(None),
        value => Ok(Some(value.as_str()?)),
    }
}

fn read_build_outcome(row: &Row<'_>) -> Result<Option<Outcome>> {
    Ok(match optional_text(row, "build_outcome")? {
        None => None,
        Some("passed") => Some(Outcome::Passed),
        Some("unexpected") => Some(Outcome::Unexpected),
        Some("failed") => Some(Outcome::Failed(row.get("build_exit_code")?)),
        Some("oom") => Some(Outcome::Oom),
        Some("timeout") => Some(Outcome::Timeout),
        Some("cancelled") => Some(Outcome::Cancelled),
        Some("paused") => {
            let kind = match row.get_ref("build_pause_kind")?.as_str()? {
                "requested" => PauseKind::Requested,
                "cap" => PauseKind::Cap,
                "interrupted" => PauseKind::Interrupted,
                "resume_failed" => PauseKind::ResumeFailed,
                kind => anyhow::bail!("unknown runner version build pause kind {kind}"),
            };
            Some(Outcome::Paused(Pause::new(
                kind,
                row.get::<_, String>("build_outcome_detail")?,
            )))
        }
        Some("error") => Some(Outcome::Error(row.get("build_outcome_detail")?)),
        Some(kind) => anyhow::bail!("unknown runner version build outcome {kind}"),
    })
}

fn read_applied_outcome(row: &Row<'_>) -> Result<AppliedOutcome> {
    Ok(match row.get_ref("applied_outcome")?.as_str()? {
        "unknown" => AppliedOutcome::Unknown,
        "never_applied" => AppliedOutcome::NeverApplied,
        "applied" => AppliedOutcome::Applied,
        "rolled_back" => AppliedOutcome::RolledBack(row.get("rollback_reason")?),
        kind => anyhow::bail!("unknown runner version applied outcome {kind}"),
    })
}

pub(crate) fn read_record(row: &Row<'_>) -> Result<VersionRecord> {
    let trigger = optional_text(row, "trigger")?
        .map(Trigger::from_db_name)
        .transpose()?;
    let time = |name| -> rusqlite::Result<_> {
        Ok(row.get::<_, Option<i64>>(name)?.map(|value| value as u64))
    };
    Ok(VersionRecord {
        version: row.get("version")?,
        commit: row.get("commit_id")?,
        trigger,
        job_id: row.get("job_id")?,
        build_started_ms: time("build_started_ms")?,
        build_finished_ms: time("build_finished_ms")?,
        build_outcome: read_build_outcome(row)?,
        build_failure: row.get("build_failure")?,
        binary_sha256: row.get("binary_sha256")?,
        ledger_schema: row.get("ledger_schema")?,
        schema_changing: row.get("schema_changing")?,
        applied_ms: time("applied_ms")?,
        replaces: row.get("replaces")?,
        applied_outcome: read_applied_outcome(row)?,
        ended_ms: time("ended_ms")?,
        settled_ms: time("settled_ms")?,
        apply_failure: row.get("apply_failure")?,
    })
}

fn insert(db: &Connection, record: &VersionRecord, replace: bool) -> Result<usize> {
    let trigger = record.trigger.map(Trigger::db_name);
    let (build_outcome, exit_code, pause_kind, detail) = match &record.build_outcome {
        None => (None, None, None, None),
        Some(Outcome::Passed) => (Some("passed"), None, None, None),
        Some(Outcome::Unexpected) => (Some("unexpected"), None, None, None),
        Some(Outcome::Failed(code)) => (Some("failed"), Some(*code), None, None),
        Some(Outcome::Oom) => (Some("oom"), None, None, None),
        Some(Outcome::Timeout) => (Some("timeout"), None, None, None),
        Some(Outcome::Cancelled) => (Some("cancelled"), None, None, None),
        Some(Outcome::Paused(pause)) => (
            Some("paused"),
            None,
            Some(pause.kind.name()),
            Some(pause.text.as_str()),
        ),
        Some(Outcome::Error(error)) => (Some("error"), None, None, Some(error.as_str())),
    };
    let (applied_outcome, rollback_reason) = match &record.applied_outcome {
        AppliedOutcome::Unknown => ("unknown", None),
        AppliedOutcome::NeverApplied => ("never_applied", None),
        AppliedOutcome::Applied => ("applied", None),
        AppliedOutcome::RolledBack(reason) => ("rolled_back", Some(reason.as_str())),
    };
    // INTEGER is signed; preserve all bits of the unsigned millisecond values.
    let time = |value: u64| value as i64;
    let mut stmt = db.prepare_cached(
        "INSERT INTO runner_versions (
            version, commit_id, trigger, job_id, build_started_ms, build_finished_ms,
            build_outcome, build_exit_code, build_pause_kind, build_outcome_detail, build_failure,
            binary_sha256, ledger_schema, schema_changing, applied_ms, replaces, applied_outcome,
            rollback_reason, ended_ms, settled_ms, apply_failure
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21
         ) ON CONFLICT(version) DO UPDATE SET
            commit_id = excluded.commit_id, trigger = excluded.trigger, job_id = excluded.job_id,
            build_started_ms = excluded.build_started_ms, build_finished_ms = excluded.build_finished_ms,
            build_outcome = excluded.build_outcome, build_exit_code = excluded.build_exit_code,
            build_pause_kind = excluded.build_pause_kind, build_outcome_detail = excluded.build_outcome_detail,
            build_failure = excluded.build_failure, binary_sha256 = excluded.binary_sha256,
            ledger_schema = excluded.ledger_schema, schema_changing = excluded.schema_changing,
            applied_ms = excluded.applied_ms, replaces = excluded.replaces,
            applied_outcome = excluded.applied_outcome, rollback_reason = excluded.rollback_reason,
            ended_ms = excluded.ended_ms, settled_ms = excluded.settled_ms, apply_failure = excluded.apply_failure
         WHERE ?22",
    )?;
    Ok(stmt.execute(params![
        record.version,
        record.commit,
        trigger,
        record.job_id,
        record.build_started_ms.map(time),
        record.build_finished_ms.map(time),
        build_outcome,
        exit_code,
        pause_kind,
        detail,
        record.build_failure,
        record.binary_sha256,
        record.ledger_schema,
        record.schema_changing,
        record.applied_ms.map(time),
        record.replaces,
        applied_outcome,
        rollback_reason,
        record.ended_ms.map(time),
        record.settled_ms.map(time),
        record.apply_failure,
        replace,
    ])?)
}

pub(crate) fn keep(db: &Connection, record: &VersionRecord) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    insert(&tx, record, true)?;
    trim(&tx)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn keep_source_failure(
    tx: &rusqlite::Transaction<'_>,
    record: &VersionRecord,
) -> Result<()> {
    ensure!(
        insert(tx, record, false)? == 1,
        PublicationConflict(record.build_failure.clone().unwrap_or_default())
    );
    trim(tx)
}

fn trim(db: &Connection) -> Result<()> {
    db.execute(
        "DELETE FROM runner_versions WHERE rowid IN
        (SELECT rowid FROM runner_versions ORDER BY (version = ?2) DESC, rowid DESC LIMIT -1 OFFSET ?1)",
        (KEEP, crate::switch::running_version()),
    )?;
    Ok(())
}

/// The manifest identifies the artifact. It is never executed here; the switch checks it later.
#[derive(Deserialize)]
struct Manifest {
    version: String,
    #[serde(flatten)]
    facts: crate::Facts,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct PublicationConflict(pub(crate) String);

/// Record a terminal build and atomically place its validated output as a staged version.
/// The trusted caller supplies the same build identity when it resumes after a restart.
pub fn finish_candidate(
    store: &crate::SqliteStore,
    root: &Path,
    job: &crate::Job,
    version: &str,
    commit: &str,
    trigger: Trigger,
) -> Result<VersionRecord> {
    ensure!(job.phase == Phase::Ended, "the build job has not ended");
    crate::manager::valid_id(&job.id)?;
    ensure!(
        !version.is_empty()
            && !matches!(version, "." | "..")
            && version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')),
        "invalid runner version"
    );
    let target = root.join("versions").join(version);
    if fs::symlink_metadata(&target).is_ok() {
        return published_record(store, &target, job, version, commit);
    }
    let mut record = VersionRecord {
        version: version.into(),
        commit: Some(commit.into()),
        trigger: Some(trigger),
        job_id: Some(job.id.clone()),
        build_started_ms: job.attempt.as_ref().map(|attempt| attempt.started_ms),
        build_finished_ms: job.ended_ms,
        build_outcome: job.outcome.clone(),
        ..VersionRecord::default()
    };
    if job.outcome == Some(Outcome::Passed) {
        if !collect(root, &job.id, &mut record)? {
            let reason = "incomplete or mismatched runner version candidate".to_owned();
            record.build_outcome = Some(Outcome::Error(reason.clone()));
            record.build_failure = Some(reason);
        }
    } else {
        record.build_failure = Some(
            job.fault
                .clone()
                .unwrap_or_else(|| format!("{:?}", job.outcome)),
        );
    }
    store.record_runner_version(&record)?;
    if record.binary_sha256.is_some() {
        let candidate = root.join(format!("candidate-{}", job.id));
        mark_staged(&candidate)?;
        fs::create_dir_all(root.join("versions"))?;
        fs::rename(candidate, target)?;
    }
    Ok(record)
}

fn published_record(
    store: &crate::SqliteStore,
    target: &Path,
    job: &crate::Job,
    version: &str,
    commit: &str,
) -> Result<VersionRecord> {
    let record = store.runner_version(version)?.filter(|record| {
        record.job_id.as_deref() == Some(&job.id) && record.commit.as_deref() == Some(commit)
    });
    let Some(record) = record else {
        return Err(PublicationConflict(format!(
            "runner version {version} already exists for a different build"
        ))
        .into());
    };
    if candidate_manifest(target, version)?.is_none()
        || record.binary_sha256.as_deref() != Some(binary_checksum(target.join("wrq"))?.as_str())
    {
        return Err(PublicationConflict(format!(
            "published runner version {version} does not match its record"
        ))
        .into());
    }
    Ok(record)
}

const STAGED_MARKER: &str = "staged: not yet applied\n";

pub(crate) fn is_staged(directory: &Path) -> bool {
    fs::read_to_string(directory.join(crate::switch::FAILED))
        .is_ok_and(|marker| marker == STAGED_MARKER)
}

fn mark_staged(candidate: &Path) -> Result<()> {
    let marker = candidate.join(crate::switch::FAILED);
    // The directory is private to the build until rename. Do not follow a marker symlink.
    if fs::symlink_metadata(&marker).is_ok() {
        fs::remove_file(&marker)?;
    }
    fs::write(marker, STAGED_MARKER)?;
    Ok(())
}

fn collect(root: &Path, id: &str, record: &mut VersionRecord) -> Result<bool> {
    let source = root.join("attempts").join(id).join("outputs/candidate");
    let candidate = root.join(format!("candidate-{id}"));
    let path = if candidate.is_dir() {
        &candidate
    } else {
        &source
    };
    let Some(manifest) = candidate_manifest(path, &record.version)? else {
        return Ok(false);
    };
    let checksum = binary_checksum(path.join("wrq"))?;
    if path == &source {
        fs::rename(path, &candidate)?;
    }
    record.binary_sha256 = Some(checksum);
    record.ledger_schema = Some(manifest.facts.ledger_schema);
    record.schema_changing = Some(manifest.facts.ledger_schema != crate::LEDGER_SCHEMA);
    Ok(true)
}

pub(crate) fn complete_version(path: &Path, version: &str) -> Result<bool> {
    Ok(candidate_manifest(path, version)?.is_some())
}

fn candidate_manifest(path: &Path, version: &str) -> Result<Option<Manifest>> {
    match read_candidate_manifest(path, version) {
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::NotADirectory
                    | std::io::ErrorKind::InvalidData
            ) =>
        {
            Ok(None)
        }
        other => Ok(other?),
    }
}

fn read_candidate_manifest(path: &Path, version: &str) -> std::io::Result<Option<Manifest>> {
    let binary = fs::symlink_metadata(path.join("wrq"))?;
    if !fs::symlink_metadata(path)?.is_dir()
        || !binary.is_file()
        || binary.permissions().mode() & 0o111 == 0
        || !fs::symlink_metadata(path.join("ui"))?.is_dir()
        || !fs::symlink_metadata(path.join("ui/index.html"))?.is_file()
    {
        return Ok(None);
    }
    let manifest = path.join("manifest.toml");
    if !fs::symlink_metadata(&manifest)?.is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(manifest)?;
    Ok(toml::from_str::<Manifest>(&text)
        .ok()
        .filter(|manifest| manifest.version == version))
}

fn binary_checksum(binary: impl AsRef<Path>) -> Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(binary)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn create_schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE runner_versions (
            version TEXT PRIMARY KEY,
            commit_id TEXT,
            trigger TEXT CHECK (trigger IN ('autoupdate', 'person', 'api')),
            job_id TEXT,
            build_started_ms INTEGER,
            build_finished_ms INTEGER,
            build_outcome TEXT CHECK (build_outcome IN (
                'passed', 'unexpected', 'failed', 'oom', 'timeout', 'cancelled', 'paused', 'error'
            )),
            build_exit_code INTEGER,
            build_pause_kind TEXT CHECK (build_pause_kind IN ('requested', 'cap', 'interrupted', 'resume_failed')),
            build_outcome_detail TEXT,
            build_failure TEXT,
            binary_sha256 TEXT,
            ledger_schema INTEGER,
            schema_changing INTEGER CHECK (schema_changing IN (0, 1)),
            applied_ms INTEGER,
            replaces TEXT,
            applied_outcome TEXT NOT NULL CHECK (applied_outcome IN ('unknown', 'never_applied', 'applied', 'rolled_back')),
            rollback_reason TEXT,
            ended_ms INTEGER,
            settled_ms INTEGER,
            apply_failure TEXT
         ) STRICT;
         CREATE TABLE runner_version_inventory (id INTEGER PRIMARY KEY CHECK (id = 1)) STRICT;",
    )?;
    crate::version_build::create_schema(db)
}

/// Import the volume inventory once. Neither the trigger nor the build or apply history of
/// directories placed before this feature is known.
pub(crate) fn import(db: &Connection, root: &Path, running: &str) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    if tx.execute(
        "INSERT OR IGNORE INTO runner_version_inventory VALUES (1)",
        [],
    )? == 0
    {
        return Ok(());
    }
    let mut versions = crate::version_inventory::list(root)?;
    versions.truncate(KEEP as usize);
    for version in versions.into_iter().rev() {
        let record = VersionRecord {
            applied_outcome: if version.version == running {
                AppliedOutcome::Applied
            } else {
                AppliedOutcome::Unknown
            },
            version: version.version,
            ledger_schema: version.ledger_schema,
            schema_changing: version
                .ledger_schema
                .map(|schema| schema != crate::LEDGER_SCHEMA),
            ..VersionRecord::default()
        };
        insert(&tx, &record, true)?;
    }
    tx.commit()?;
    Ok(())
}

//! Durable runner version history in the coordinator's ledger database.
#![allow(
    missing_docs,
    reason = "the version record documents its fields together"
)]

use anyhow::{ensure, Result};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};
use wrq_runner::{Outcome, Phase};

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
    db.query_row(
        "SELECT json FROM runner_versions WHERE version = ?1",
        [version],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(|json| serde_json::from_str(&json).map_err(Into::into))
    .transpose()
}

fn insert(db: &Connection, record: &VersionRecord) -> Result<()> {
    db.execute(
        "INSERT INTO runner_versions(version, json) VALUES (?1, ?2)
         ON CONFLICT(version) DO UPDATE SET json = excluded.json",
        (&record.version, serde_json::to_string(record)?),
    )?;
    Ok(())
}

pub(crate) fn keep(db: &Connection, record: &VersionRecord) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    insert(&tx, record)?;
    trim(&tx)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn keep_source_failure(
    tx: &rusqlite::Transaction<'_>,
    record: &VersionRecord,
) -> Result<()> {
    anyhow::ensure!(tx.execute(
        "INSERT INTO runner_versions(version, json) VALUES (?1, ?2) ON CONFLICT(version) DO NOTHING",
        (&record.version, serde_json::to_string(record)?),
    )? == 1, PublicationConflict(record.build_failure.clone().unwrap_or_default()));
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
    crate::coordinator::valid_id(&job.id)?;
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

pub(crate) fn migrate(db: &Connection) -> Result<()> {
    let version: u32 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < 4 {
        let tx = db.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE runner_versions (version TEXT PRIMARY KEY, json TEXT NOT NULL);
             CREATE TABLE runner_version_inventory (id INTEGER PRIMARY KEY CHECK (id = 1));
             PRAGMA user_version = 4;",
        )?;
        tx.commit()?;
    }
    Ok(())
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
        insert(&tx, &record)?;
    }
    tx.commit()?;
    Ok(())
}

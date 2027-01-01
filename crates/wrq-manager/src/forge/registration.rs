//! Exclusively lend a persistent GitHub or Gitea identity to one admitted attempt.
//! Publish ownership before handing out credentials. Missing delivery, claim or stop
//! evidence leaves the identity leased; neither a restart nor a timeout releases it.

use super::{bootstrap, registration_store as store};
use crate::{forgejo_job::SecretBytes, Job};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, TransactionBehavior};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// An API error is not evidence that a replacement is needed.
pub(crate) enum Availability {
    Ready,
    Busy,
    Retired,
}

#[path = "gitea_identity.rs"]
pub(super) mod gitea;
#[path = "github_identity.rs"]
pub(super) mod github;

const SCHEMA: &str = include_str!("registration.sql");

pub(super) enum Identity {
    Github(Box<github::Runner>),
    Gitea(gitea::Runner),
}

impl Identity {
    fn identity(&self) -> (u64, &str) {
        match self {
            Self::Github(runner) => runner.identity(),
            Self::Gitea(runner) => (runner.id, &runner.name),
        }
    }

    fn insert(&self, db: &Connection, entry: i64) -> Result<()> {
        match self {
            Self::Github(runner) => runner.insert(db, entry),
            Self::Gitea(runner) => runner.insert(db, entry),
        }
    }

    pub(super) fn secret(&self) -> Result<SecretBytes> {
        match self {
            Self::Github(runner) => runner.secret(),
            Self::Gitea(runner) => runner.secret(),
        }
    }
}

/// Non-secret claim evidence. Keep it after release for a repeated settlement read.
pub(crate) struct Receipt {
    pub(crate) runner_id: u64,
    pub(crate) name: String,
    attempt: String,
    nonce: String,
    key: String,
    dir: PathBuf,
}

pub(crate) fn enabled(job: &Job) -> bool {
    job.github_ci
        .as_ref()
        .is_some_and(|ci| ci.reuse_registration)
        || job
            .gitea_ci
            .as_ref()
            .is_some_and(|ci| ci.config.reuse_registration)
}

fn key(job: &Job) -> Result<String> {
    let mut digest = Sha256::new();
    let labels = if let Some(ci) = &job.github_ci {
        serde_json::to_writer(
            &mut digest,
            &(
                "github",
                &ci.forge_name,
                &ci.api_url,
                &ci.scope_prefix,
                ci.runner_group_id,
                &ci.repository,
                &ci.image,
            ),
        )?;
        &ci.labels
    } else {
        let ci = job
            .gitea_ci
            .as_ref()
            .context("missing Gitea launch request")?;
        serde_json::to_writer(
            &mut digest,
            &(
                "gitea",
                &ci.forge_name,
                &ci.api_url,
                &ci.repository,
                &ci.config.image,
                &ci.config.job_image,
            ),
        )?;
        &ci.labels
    };
    if labels.is_sorted_by(|left, right| left < right) {
        serde_json::to_writer(&mut digest, labels)?;
    } else {
        let mut sorted: Vec<_> = labels.iter().collect();
        sorted.sort_unstable();
        sorted.dedup();
        serde_json::to_writer(&mut digest, &sorted)?;
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn root(job: &Job) -> Option<&Path> {
    job.tree.parent().and_then(Path::parent)
}

/// The per-key lock spans remote validation or creation, not the job's execution.
/// Do not hold a SQLite transaction while the forge is responding.
pub(super) fn acquire(
    job: &Job,
    mut validate: impl FnMut(u64, &str) -> Result<Availability>,
    create: impl FnOnce(&str) -> Result<Identity>,
) -> Result<SecretBytes> {
    bootstrap::reserve(job)?;
    let root = root(job).context("missing manager state directory")?;
    let dir = root.join("registration-leases");
    let key = key(job)?;
    let _guard = store::lock(&dir, &key)?;
    let mut db = store::open(&dir, SCHEMA)?;
    let idle = {
        let mut query = db.prepare(
            "SELECT id,runner_id,name FROM registration WHERE pool_key=? AND state='idle' ORDER BY id",
        )?;
        let rows = query.query_map([&key], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?.cast_unsigned(),
                row.get::<_, String>(2)?,
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut retired = Vec::new();
    let mut selected = None;
    for (entry, id, name) in idle {
        match validate(id, &name)? {
            Availability::Ready => {
                selected = Some((entry, id, name));
                break;
            }
            // A heartbeat can still say busy after a verified completion.
            Availability::Busy => {}
            Availability::Retired => retired.push(entry),
        }
    }
    let (entry, identity) = if let Some((entry, id, name)) = selected {
        let identity = if job.github_ci.is_some() {
            Identity::Github(Box::new(github::Runner::load(&db, entry, id, name)?))
        } else {
            Identity::Gitea(gitea::Runner::load(&db, entry, id, name)?)
        };
        (Some(entry), identity)
    } else {
        let name = format!("wrq-{}", Uuid::new_v4());
        let identity = create(&name)?;
        let (id, actual) = identity.identity();
        ensure!(
            id != 0
                && actual == name
                && matches!(identity, Identity::Github(_)) == job.github_ci.is_some(),
            "invalid runner registration"
        );
        (None, identity)
    };
    let (runner_id, name) = identity.identity();
    let attempt = job.attempt_id();
    let nonce = Uuid::new_v4().to_string();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for retired in retired {
        ensure!(
            tx.execute(
                "DELETE FROM registration WHERE id=? AND pool_key=? AND state='idle'",
                params![retired, key]
            )? == 1,
            "runner ownership changed"
        );
    }
    if let Some(entry) = entry {
        ensure!(
            tx.execute(
                "UPDATE registration SET state='leased',attempt=?,nonce=?
             WHERE id=? AND pool_key=? AND runner_id=? AND name=? AND state='idle'",
                params![attempt, nonce, entry, key, runner_id.cast_signed(), name]
            )? == 1,
            "runner ownership changed"
        );
    } else {
        ensure!(
            tx.execute(
                "INSERT INTO registration(pool_key,runner_id,name,state,attempt,nonce)
             VALUES (?,?,?,'leased',?,?) ON CONFLICT(pool_key,runner_id) DO NOTHING",
                params![key, runner_id.cast_signed(), name, attempt, nonce]
            )? == 1,
            "forge returned an already leased runner ID"
        );
        identity.insert(&tx, tx.last_insert_rowid())?;
    }
    tx.commit()?;
    // Also persist the directory entry if another process won the mkdir race.
    File::open(root)?.sync_all()?;
    bootstrap::record(job, runner_id, Some((name, &key, &nonce)))?;
    identity.secret()
}

pub(crate) fn receipt(job: &Job) -> Option<Receipt> {
    let key = key(job).ok()?;
    let (runner_id, name, nonce) = bootstrap::lease(job, &key)?;
    Uuid::try_parse(&nonce).ok()?;
    Some(Receipt {
        runner_id,
        name,
        key,
        nonce,
        attempt: job.attempt_id(),
        dir: root(job)?.join("registration-leases"),
    })
}

impl Receipt {
    /// A replay after a crash can observe an idle, retired or already re-leased runner.
    /// Only the exact original lease may become idle.
    pub(crate) fn release(&self) -> Result<()> {
        let _guard = store::lock(&self.dir, &self.key)?;
        let db = store::open(&self.dir, SCHEMA)?;
        db.execute(
            "UPDATE registration SET state='idle',attempt=NULL,nonce=NULL
             WHERE pool_key=? AND runner_id=? AND name=? AND state='leased' AND attempt=? AND nonce=?",
            params![self.key, self.runner_id.cast_signed(), self.name, self.attempt, self.nonce],
        )?;
        Ok(())
    }
}

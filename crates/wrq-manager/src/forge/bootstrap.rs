//! Prepares admitted CI launches on the manager and transfers only runner credentials.
//! Keep claim evidence on the manager across restarts, outside the uploaded archive.

use super::registration;
use crate::{
    forgejo_job::SecretBytes, gitea, github_launch, gitlab_launch, runner_transport::RunnerRequest,
    Job,
};
use anyhow::{Context, Result};
use rusqlite::params;
use std::path::PathBuf;
use wrq_runner::snapshot_db;

pub(crate) fn path(job: &Job) -> PathBuf {
    job.tree
        .join(format!("wrq-registration-{}.sqlite", job.attempt_id()))
}

fn forge(job: &Job) -> &'static str {
    if job.github_ci.is_some() {
        "github"
    } else {
        "gitea"
    }
}

/// Fence a non-idempotent registration even if the manager loses the POST reply.
/// Only the winner can fill the reserved row, and a lost reservation cannot be recreated.
pub(crate) fn reserve(job: &Job) -> Result<()> {
    snapshot_db::publish_noclobber(&path(job), |db| {
        db.execute_batch(
            "CREATE TABLE claim (
                attempt TEXT PRIMARY KEY, forge TEXT NOT NULL,
                runner_id INTEGER CHECK (runner_id <> 0),
                runner_name TEXT, pool_key TEXT, lease_nonce TEXT,
                CHECK ((runner_name IS NULL AND pool_key IS NULL AND lease_nonce IS NULL)
                    OR (runner_id IS NOT NULL AND runner_name IS NOT NULL
                        AND pool_key IS NOT NULL AND lease_nonce IS NOT NULL))
            ) STRICT;",
        )?;
        db.execute(
            "INSERT INTO claim(attempt,forge) VALUES (?,?)",
            params![job.attempt_id(), forge(job)],
        )?;
        Ok(())
    })
    .context("cannot reserve CI registration")
}

/// Publish only the identity needed to verify the claim, never a credential.
pub(crate) fn record(job: &Job, id: u64, lease: Option<(&str, &str, &str)>) -> Result<()> {
    let (name, key, nonce) = match lease {
        Some((name, key, nonce)) => (Some(name), Some(key), Some(nonce)),
        None => (None, None, None),
    };
    snapshot_db::update(&path(job), |db| {
        let changed = db.execute(
            "UPDATE claim SET runner_id=?, runner_name=?, pool_key=?, lease_nonce=?
             WHERE attempt=? AND forge=? AND runner_id IS NULL",
            params![
                id.cast_signed(),
                name,
                key,
                nonce,
                job.attempt_id(),
                forge(job)
            ],
        )?;
        if changed != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(())
    })?;
    Ok(())
}

pub(crate) fn recorded(job: &Job) -> Option<u64> {
    snapshot_db::load(&path(job), |db| {
        db.query_row(
            "SELECT runner_id FROM claim WHERE attempt=? AND forge=? AND runner_id <> 0
             AND runner_name IS NULL AND pool_key IS NULL AND lease_nonce IS NULL",
            params![job.attempt_id(), forge(job)],
            |row| Ok(row.get::<_, i64>(0)?.cast_unsigned()),
        )
    })
    .ok()
}

pub(super) fn lease(job: &Job, key: &str) -> Option<(u64, String, String)> {
    snapshot_db::load(&path(job), |db| {
        db.query_row(
            "SELECT runner_id,runner_name,lease_nonce FROM claim
             WHERE attempt=? AND forge=? AND pool_key=? AND runner_id <> 0",
            params![job.attempt_id(), forge(job), key],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?.cast_unsigned(),
                    row.get(1)?,
                    row.get(2)?,
                ))
            },
        )
    })
    .ok()
}

/// Called only on a private execution copy after the admission was committed.
pub(crate) fn prepare(job: &mut Job) -> Result<()> {
    if job.github_ci.is_some() {
        github_launch::prepare(job)?;
    } else if job.gitlab_ci.is_some() {
        gitlab_launch::prepare(job)?;
    } else if job.gitea_ci.is_some() {
        gitea::launch::prepare(job)?;
    }
    Ok(())
}

/// Only for a proven non-start. An ambiguous transport failure is not a refusal.
pub(crate) fn failed_start(job: &Job) {
    if registration::enabled(job) {
        if let Some(receipt) = registration::receipt(job) {
            if let Err(error) = receipt.release() {
                eprintln!(
                    "wrq: cannot release unstarted runner {}: {error}",
                    receipt.runner_id
                );
            }
        }
    } else if job.github_ci.is_some() {
        github_launch::cleanup_failed_start(job);
    } else if job.gitea_ci.is_some() {
        gitea::launch::cleanup_failed_start(job);
    }
}

fn fields(job: &mut Job) -> Option<(&mut PathBuf, &mut Option<SecretBytes>)> {
    if let Some(ci) = &mut job.github_ci {
        Some((&mut ci.token_file, &mut ci.bootstrap))
    } else if let Some(ci) = &mut job.gitlab_ci {
        Some((&mut ci.token_file, &mut ci.bootstrap))
    } else {
        job.gitea_ci
            .as_mut()
            .map(|ci| (&mut ci.token_file, &mut ci.bootstrap))
    }
}

/// Older hosts do not implement `--once`. They must see a missing bootstrap,
/// not an ordinary runner file carrying a long-lived credential.
pub(crate) fn attach(request: &mut RunnerRequest) -> PathBuf {
    let job = request.job.as_mut().expect("start carries execution");
    let (path, secret) = strip(job);
    if registration::enabled(job) {
        request.leased_bootstrap = secret;
    } else {
        request.forge_bootstrap = secret;
    }
    path
}

pub(crate) fn receive(job: &mut Job, request: &RunnerRequest) {
    let secret = if registration::enabled(job) {
        &request.leased_bootstrap
    } else {
        &request.forge_bootstrap
    };
    restore(job, PathBuf::new(), secret.clone());
}

/// An old runner must fail closed instead of opening a local API token by name.
pub(crate) fn strip(job: &mut Job) -> (PathBuf, Option<SecretBytes>) {
    if let Some(ci) = &mut job.gitea_ci {
        ci.config.token_file.clear();
    }
    fields(job).map_or_else(Default::default, |(path, secret)| {
        (std::mem::take(path), secret.take())
    })
}

pub(crate) fn restore(job: &mut Job, path: PathBuf, secret: Option<SecretBytes>) {
    if let Some(ci) = &mut job.gitea_ci {
        ci.config.token_file.clone_from(&path);
    }
    if let Some((file, bootstrap)) = fields(job) {
        *file = path;
        *bootstrap = secret;
    }
}

/// Failures here precede every remote call, so no attempt can own the reservation.
#[derive(Debug, thiserror::Error)]
#[error("CI launch preparation failed: {0}")]
pub(crate) struct NotSent(pub(crate) anyhow::Error);

//! Prepares admitted CI launches on the manager and transfers only runner credentials.
//! Keep claim evidence on the manager across restarts, outside the uploaded archive.

use super::registration;
use crate::{
    forgejo_job::SecretBytes, gitea, github_launch, gitlab_launch, runner_transport::RunnerRequest,
    Job,
};
use anyhow::{Context, Result};
use std::{fs::File, path::PathBuf};

pub(crate) fn path(job: &Job) -> PathBuf {
    job.tree
        .join(format!("wrq-registration-{}", job.attempt_id()))
}

/// Fence a non-idempotent registration even if the manager loses the POST reply.
pub(crate) fn reserve(job: &Job) -> Result<()> {
    File::create_new(path(job))
        .context("cannot reserve CI registration")?
        .sync_all()?;
    File::open(&job.tree)?.sync_all()?;
    Ok(())
}

/// Publish only the identity needed to verify the claim, never a credential.
pub(crate) fn record(job: &Job, value: &impl serde::Serialize) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(&job.tree)?;
    serde_json::to_writer(&mut file, value)?;
    file.as_file().sync_all()?;
    file.persist(path(job))?;
    File::open(&job.tree)?.sync_all()?;
    Ok(())
}

pub(crate) fn recorded<T: serde::de::DeserializeOwned>(job: &Job) -> Option<T> {
    serde_json::from_reader(File::open(path(job)).ok()?).ok()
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

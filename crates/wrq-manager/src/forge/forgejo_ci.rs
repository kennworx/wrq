//! CI waiting-job lookup and the interfaces for intake, metadata and launch preparation.
//! Polls verify that credentials stay unchanged across the complete scope lookup.
mod intake;
mod metadata;
mod preparation;

use crate::forge_adapter::Waiting;
use crate::forgejo::{instance_jobs_polled, waiting_jobs_polled};
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::path::Path;
use wrq_core::{ForgejoConfig, ForgejoScope};

#[cfg(test)]
pub(crate) use crate::forge_adapter::FORGET_AFTER_MS;
#[cfg(test)]
pub(super) use metadata::record_run_trigger;
#[cfg(test)]
pub(crate) use metadata::{observe_log_project, resolve, resolve_observed, CiPoller};
pub(crate) use metadata::{observe_log_result, NamedPollers};
#[cfg(test)]
pub(crate) use preparation::{prepare, Prepared};
pub(crate) use preparation::{prepare_with_source, resolve_registration};

/// Every waiting job of the configured scope, before filtering by job label. A request that
/// fails fails the poll.
pub(crate) fn poll_all(config: &ForgejoConfig) -> Result<(Waiting, bool)> {
    let token = crate::forgejo::read_token(Path::new(&config.token_file))?;
    let registration = poll_registration(config)?;
    let waiting = match config.scope {
        ForgejoScope::Instance => poll_instance(config)?,
        ForgejoScope::Repositories => poll_repositories(config)?,
    };
    anyhow::ensure!(
        token == crate::forgejo::read_token(Path::new(&config.token_file))?
            && registration == poll_registration(config)?,
        "Forgejo credentials changed during poll"
    );
    Ok(waiting)
}

/// With a runner-local reference the coordinator has only the poll token.
pub(crate) fn poll_registration(config: &ForgejoConfig) -> Result<Option<Vec<u8>>> {
    if config.registration_secret.is_some() {
        return Ok(None);
    }
    std::fs::read(&config.registration_file)
        .context("cannot read Forgejo registration during poll")
        .map(Some)
}

/// One request per listed repository.
fn poll_repositories(config: &ForgejoConfig) -> Result<(Waiting, bool)> {
    let none = HashSet::new();
    let mut waiting = Vec::new();
    let mut complete = true;
    for repository in &config.repositories {
        let (jobs, page_complete) = waiting_jobs_polled(
            &config.api_url,
            repository,
            Path::new(&config.token_file),
            &none,
        )
        .with_context(|| format!("repository {repository}"))?;
        waiting.extend(jobs.into_iter().map(|job| (repository.clone(), job)));
        complete &= page_complete;
    }
    Ok((waiting, complete))
}

/// The instance scope: one request to the admin route. A job names its repository by id only, so
/// its source is `repo-<id>`.
fn poll_instance(config: &ForgejoConfig) -> Result<(Waiting, bool)> {
    let (jobs, complete) = instance_jobs_polled(
        &config.api_url,
        Path::new(&config.token_file),
        &HashSet::new(),
    )?;
    Ok((
        jobs.into_iter()
            .map(|job| (format!("repo-{}", job.repo_id), job))
            .collect(),
        complete,
    ))
}

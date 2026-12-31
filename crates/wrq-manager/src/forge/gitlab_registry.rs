//! Manager-only GitLab project registrations. Each exact tag set has its own file lock
//! and private, atomically replaced record. Persist a unique description before creating
//! a runner so an interrupted request can be reconciled without knowing its token.

use super::registration_store::{self, lock, save};
use std::{fs::File, path::Path, time::Duration};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    gitlab::api::{self, GitlabRunnerToken, RunnerApi},
    gitlab_launch::GitlabCiRequest,
};

// Borrow strings when saving and own them when reading. Keep serialization of runner
// credentials private to this module; the API token is never part of either state.
#[derive(Serialize, Deserialize)]
struct Record<S> {
    key: S,
    description: S,
    state: State<S>,
}

#[derive(Serialize, Deserialize)]
enum State<S> {
    Intent,
    Ready { runner_id: u64, token: S },
}

/// Acquire a project registration for an admitted job. The lock spans lookup, any
/// remote changes and publication, not the subsequent one-job runner execution.
pub(crate) fn acquire(
    root: &Path,
    ci: &GitlabCiRequest,
    api_token: &str,
) -> Result<GitlabRunnerToken> {
    let mut tags = std::borrow::Cow::Borrowed(ci.labels.as_slice());
    if !tags.is_sorted_by(|left, right| left < right) {
        tags.to_mut().sort_unstable();
        tags.to_mut().dedup();
    }
    let base = ci.api_url.trim_end_matches('/');
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &(&ci.forge_name, base, ci.project_id, &tags))?;
    let key = format!("{:x}", digest.finalize());
    let dir = root.join("gitlab-runners");
    let _lock = lock(&dir, &key).context("lock GitLab registration")?;
    let path = dir.join(format!("{key}.json"));
    let api = RunnerApi::new(base, api_token);
    let description = match load(&path, &key)? {
        Some(Record {
            description,
            state: State::Ready { runner_id, token },
            ..
        }) => {
            if api.check_scope(runner_id, &description, ci.project_id, &tags)? {
                // The registry verifies under its own stable system ID, never a job's claim ID.
                if api.verify(runner_id, &token, &format!("r_{key:.12}"))? {
                    return Ok(GitlabRunnerToken { runner_id, token });
                }
                return publish(&path, &key, &description, api.reset(runner_id)?);
            }
            new_intent(&path, &key)?
        }
        Some(Record {
            description,
            state: State::Intent,
            ..
        }) => {
            // GitLab has no idempotency key. This assumes a completed POST is visible
            // in the project list. A late commit after an empty list can leave an extra
            // runner. If ambiguous, stop until an operator removes confirmed duplicates.
            if let Some(id) = api::find_runner(base, api_token, ci.project_id, &description)? {
                ensure!(
                    api.check_scope(id, &description, ci.project_id, &tags)?,
                    "GitLab runner disappeared during reconciliation"
                );
                return publish(&path, &key, &description, api.reset(id)?);
            }
            // A prior save may have failed between rename and directory sync.
            File::open(&dir)?.sync_all()?;
            description
        }
        None => new_intent(&path, &key)?,
    };
    // Persist the directory entry even if another registration won the mkdir race.
    File::open(root)?.sync_all()?;
    let created = api::create_runner(
        base,
        api_token,
        ci.project_id,
        &description,
        &tags,
        Duration::from_secs(ci.ci_cap_secs),
    )?;
    let id = created.runner_id;
    match publish(&path, &key, &description, created) {
        Ok(runner) => Ok(runner),
        Err(error) => {
            // Only a new registration is ours to undo. A failed reset save is retried
            // through the previous intent or stale credential, never by deleting it.
            if !matches!(api::delete_runner(base, api_token, id), Ok(true)) {
                return Err(error.context("GitLab registration rollback unconfirmed"));
            }
            Err(error)
        }
    }
}

fn load(path: &Path, key: &str) -> Result<Option<Record<String>>> {
    let Some(record) = registration_store::load::<Record<String>>(path)? else {
        return Ok(None);
    };
    ensure!(record.key == key, "GitLab registration key mismatch");
    ensure!(
        record
            .description
            .strip_prefix("wrq-")
            .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok()),
        "invalid GitLab registration description"
    );
    Ok(Some(record))
}

fn new_intent(path: &Path, key: &str) -> Result<String> {
    let description = format!("wrq-{}", uuid::Uuid::new_v4());
    save(
        path,
        &Record {
            key,
            description: &description,
            state: State::Intent,
        },
    )?;
    Ok(description)
}

fn publish(
    path: &Path,
    key: &str,
    description: &str,
    runner: GitlabRunnerToken,
) -> Result<GitlabRunnerToken> {
    let state = State::Ready {
        runner_id: runner.runner_id,
        token: runner.token.as_str(),
    };
    save(
        path,
        &Record {
            key,
            description,
            state,
        },
    )
    .context("save GitLab runner credentials")?;
    Ok(runner)
}

//! Manager-only GitLab project registrations. Each exact tag set has its own lock and
//! keyed row. Persist a unique description before creating a runner so an interrupted
//! request can be reconciled without knowing its token.

use super::registration_store;
use std::{fs::File, path::Path, time::Duration};

use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::{
    gitlab::api::{self, GitlabRunnerToken, RunnerApi},
    gitlab_launch::GitlabCiRequest,
};

const SCHEMA: &str = "
CREATE TABLE gitlab_registration (
    pool_key TEXT PRIMARY KEY,
    description TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL,
    runner_id INTEGER,
    token TEXT,
    CHECK ((state='intent' AND runner_id IS NULL AND token IS NULL)
        OR (state='ready' AND runner_id IS NOT NULL AND runner_id <> 0
            AND token IS NOT NULL AND length(trim(token)) > 0))
) STRICT;";

struct Record {
    description: String,
    runner: Option<GitlabRunnerToken>,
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
    let _lock = registration_store::lock(&dir, &key).context("lock GitLab registration")?;
    let db = registration_store::open(&dir, SCHEMA)?;
    let api = RunnerApi::new(base, api_token);
    let description = match load(&db, &key)? {
        Some(Record {
            description,
            runner: Some(GitlabRunnerToken { runner_id, token }),
        }) => {
            if api.check_scope(runner_id, &description, ci.project_id, &tags)? {
                // The registry verifies under its own stable system ID, never a job's claim ID.
                if api.verify(runner_id, &token, &format!("r_{key:.12}"))? {
                    return Ok(GitlabRunnerToken { runner_id, token });
                }
                return publish(&db, &key, &description, api.reset(runner_id)?);
            }
            new_intent(&db, &key)?
        }
        Some(Record {
            description,
            runner: None,
        }) => {
            // GitLab has no idempotency key. This assumes a completed POST is visible
            // in the project list. A late commit after an empty list can leave an extra
            // runner. If ambiguous, stop until an operator removes confirmed duplicates.
            if let Some(id) = api::find_runner(base, api_token, ci.project_id, &description)? {
                ensure!(
                    api.check_scope(id, &description, ci.project_id, &tags)?,
                    "GitLab runner disappeared during reconciliation"
                );
                return publish(&db, &key, &description, api.reset(id)?);
            }
            description
        }
        None => new_intent(&db, &key)?,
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
    match publish(&db, &key, &description, created) {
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

fn load(db: &Connection, key: &str) -> Result<Option<Record>> {
    let record = db
        .query_row(
            "SELECT description, state, runner_id, token FROM gitlab_registration WHERE pool_key=?",
            [key],
            |row| {
                let runner = match row.get_ref(1)?.as_str()? {
                    "intent" => None,
                    "ready" => Some(GitlabRunnerToken {
                        runner_id: row.get::<_, i64>(2)?.cast_unsigned(),
                        token: row.get(3)?,
                    }),
                    _ => return Err(rusqlite::Error::InvalidQuery),
                };
                Ok(Record {
                    description: row.get(0)?,
                    runner,
                })
            },
        )
        .optional()
        .map_err(|_| anyhow::anyhow!("invalid GitLab registration"))?;
    if let Some(record) = &record {
        ensure!(
            record
                .description
                .strip_prefix("wrq-")
                .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok()),
            "invalid GitLab registration description"
        );
    }
    Ok(record)
}

fn new_intent(db: &Connection, key: &str) -> Result<String> {
    let description = format!("wrq-{}", uuid::Uuid::new_v4());
    db.execute(
        "INSERT INTO gitlab_registration(pool_key,description,state) VALUES (?,?,'intent')
         ON CONFLICT(pool_key) DO UPDATE SET description=excluded.description,
             state='intent',runner_id=NULL,token=NULL",
        [key, &description],
    )?;
    Ok(description)
}

fn publish(
    db: &Connection,
    key: &str,
    description: &str,
    runner: GitlabRunnerToken,
) -> Result<GitlabRunnerToken> {
    ensure!(
        db.execute(
            "UPDATE gitlab_registration SET state='ready',runner_id=?,token=?
             WHERE pool_key=? AND description=?",
            params![
                runner.runner_id.cast_signed(),
                runner.token,
                key,
                description
            ],
        )
        .is_ok_and(|changed| changed == 1),
        "save GitLab runner credentials"
    );
    Ok(runner)
}

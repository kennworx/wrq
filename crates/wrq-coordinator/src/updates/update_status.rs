//! Report durable build decisions separately from the ledger's Job outcome.
use crate::{update_apply::PreparedApply, version_build::job_id, SqliteStore, VersionBuildQueue};
use anyhow::Result;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{mpsc, Weak},
};

pub(crate) type SwitchRequest = (PreparedApply, mpsc::SyncSender<Result<()>>, Weak<()>);

impl crate::http::ContextData {
    pub(crate) fn update_status<T: serde::de::DeserializeOwned>(
        &self,
        version: Option<&str>,
    ) -> Result<T> {
        let snapshot = self
            .host_snapshot
            .load_full()
            .filter(|state| state.pool.is_none())
            .ok_or_else(|| anyhow::anyhow!("updates require the combined runner"))?;
        let mut value = read(&self.root, version, &snapshot.client_jobs)?;
        if version.is_none() {
            let current = crate::switch::running_version();
            value["current"] = json!(&current);
            value["held"] = json!(crate::update::held(&self.root)?);
            let config = snapshot.ledger.config().update.as_ref();
            value["configured"] = json!(config.is_some());
            value["running_ms"] = json!(crate::own_usage().map(|usage| usage.running_ms));
            value["autoupdate"] = json!(config.is_some_and(|config| config.autoupdate));
            if let Some(status) = crate::autoupdate::status(&self.root, config)? {
                value["autoupdate_status"] = json!(status);
            }
            value["current_built_ms"] = json!(option_env!("WRQ_BUILD_EPOCH")
                .filter(|_| current == crate::switch::built_version())
                .and_then(|epoch| epoch.parse::<u64>().ok()?.checked_mul(1000)));
            value["check"] = json!(config
                .and_then(|config| self.update_checks.latest(config))
                .map(|result| result.to_string()));
        }
        Ok(serde_json::from_value(value)?)
    }

    pub(crate) fn update_command(
        &self,
        input: wrq_api::types::UpdateRequest,
        sending: Weak<()>,
    ) -> Result<wrq_api::types::UpdateReply> {
        use anyhow::Context;
        let snapshot = self
            .host_snapshot
            .load_full()
            .filter(|state| state.pool.is_none())
            .context("updates require the combined runner")?;
        let config = || {
            snapshot
                .ledger
                .config()
                .update
                .as_ref()
                .context("runner [update] is not configured")
        };
        let run = || {
            self.update_checks
                .run(config()?, &crate::switch::running_version())
        };
        let _action = if matches!(
            input.verb.as_str(),
            "hold" | "unhold" | "apply" | "rollback"
        ) {
            Some(
                self.update_checks
                    .action
                    .lock()
                    .ok()
                    .context("update policy unavailable")?,
            )
        } else {
            None
        };
        let reset = |forget_target| {
            let store = crate::autoupdate::open(&self.root)?;
            VersionBuildQueue::new(&store, &self.root).reset_automatic(forget_target)
        };
        let mut version = None;
        let message = match input.verb.as_str() {
            "check" => run()?.to_string(),
            "hold" | "unhold" => {
                let hold = input.verb == "hold";
                if !hold {
                    reset(false)?;
                }
                crate::update::set_hold(&self.root, hold)?;
                if hold {
                    "automatic updates held"
                } else {
                    "automatic updates released"
                }
                .into()
            }
            "build" => {
                let _permit = self
                    .update_checks
                    .build
                    .try_lock()
                    .ok()
                    .context("update build lookup already in progress")?;
                let checked = if input.commit.is_none() {
                    run()?
                } else {
                    crate::update_check::Check::UpToDate
                };
                let commit = crate::update::select_commit(
                    input.commit.as_deref(),
                    &checked,
                    input.allow_unverified.unwrap_or(false),
                )?;
                anyhow::ensure!(
                    input
                        .expected_commit
                        .as_deref()
                        .is_none_or(|expected| expected == commit),
                    "the checked head changed; check again before updating"
                );
                let release =
                    crate::update_check::candidate_release(config()?, commit).map_err(|error| {
                        anyhow::anyhow!(
                            "cannot read workspace package version for {commit}: {error}"
                        )
                    })?;
                let name = crate::update::request_build(&self.root, config()?, commit, &release)?;
                let message = format!("runner version build: {name}");
                version = Some(name);
                message
            }
            "apply" | "rollback" => {
                let prepared = if input.verb == "apply" {
                    PreparedApply::prepare(
                        &self.root,
                        input.version.as_deref(),
                        input.confirm_schema.unwrap_or(false),
                    )?
                } else {
                    PreparedApply::rollback(&self.root)?
                };
                version = Some(prepared.target().to_owned());
                self.schedule_update(prepared, sending)?;
                if input.verb == "apply" {
                    if let Err(error) = reset(true) {
                        eprintln!("wrq: cannot reset automatic updates: {error:#}");
                    }
                }
                format!(
                    "{} scheduled; check `wrq update status` for the outcome",
                    input.verb
                )
            }
            _ => anyhow::bail!("unknown update verb"),
        };
        Ok(wrq_api::types::UpdateReply { message, version })
    }

    fn schedule_update(&self, prepared: PreparedApply, sending: Weak<()>) -> Result<()> {
        let (reply, receive) = mpsc::sync_channel(1);
        self.update_switch
            .try_send((prepared, reply, sending))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => {
                    anyhow::anyhow!("an update switch is already queued")
                }
                mpsc::TrySendError::Disconnected(_) => anyhow::anyhow!("runner is stopping"),
            })?;
        let _sent = self.wake.send(());
        receive
            .recv()
            .map_err(|_| anyhow::anyhow!("runner stopped before replying; check update status"))?
    }
}

pub(crate) fn read(
    root: &Path,
    version: Option<&str>,
    jobs: &[std::sync::Arc<crate::Job>],
) -> Result<Value> {
    let store = SqliteStore::open_version_build(&root.join("state.sqlite"))?;
    let db = store.version_build_db();
    let _snapshot = db.unchecked_transaction()?;
    let queue = VersionBuildQueue::new(&store, root);
    let slots = queue.builds()?;
    if let Some(version) = version {
        return progress(&store, &queue, &slots, version, jobs);
    }
    let mut query = db.prepare(
        "SELECT json FROM runner_versions ORDER BY
        MAX(COALESCE(json_extract(json, '$.settled_ms'), 0),
            COALESCE(json_extract(json, '$.applied_ms'), 0),
            COALESCE(json_extract(json, '$.ended_ms'), 0),
            COALESCE(json_extract(json, '$.build_finished_ms'), 0)) DESC, rowid DESC LIMIT 10",
    )?;
    let history = query
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|row| Ok(serde_json::from_str::<Value>(&row?)?))
        .collect::<Result<Vec<_>>>()?;
    let builds = slots
        .iter()
        .map(|(version, _)| progress(&store, &queue, &slots, version, jobs))
        .collect::<Result<Vec<_>>>()?;
    let latest_failed = db
        .query_row(
            "SELECT version, json_extract(json, '$.build_failure') IS NOT NULL
         FROM runner_versions WHERE json_extract(json, '$.build_finished_ms') IS NOT NULL
         ORDER BY json_extract(json, '$.build_finished_ms') DESC, version DESC LIMIT 1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?;
    let latest_failed_build = latest_failed
        .filter(|(_, failed)| *failed)
        .map(|(version, _)| progress(&store, &queue, &slots, &version, jobs))
        .transpose()?;
    Ok(json!({"history": history, "builds": builds, "latest_failed_build": latest_failed_build}))
}

fn progress(
    store: &SqliteStore,
    queue: &VersionBuildQueue<'_>,
    slots: &[(String, String)],
    version: &str,
    jobs: &[std::sync::Arc<crate::Job>],
) -> Result<Value> {
    let id = job_id(version);
    let record = store.runner_version(version)?;
    let detail = queue
        .publication_conflict(&id)?
        .or_else(|| record.as_ref()?.build_failure.clone());
    let job = jobs.iter().find(|job| job.id == id);
    let state = if queue.staged(version)? {
        json!("staged")
    } else if detail.is_some() {
        json!("failed")
    } else if slots.iter().any(|(name, _)| name == version) {
        job.map_or_else(
            || json!("pending"),
            |job| {
                if job.outcome == Some(wrq_runner::Outcome::Passed) {
                    json!("passed")
                } else {
                    json!(job.phase)
                }
            },
        )
    } else if record.is_some() {
        json!("recorded")
    } else if queue.superseded(version)? {
        json!("superseded")
    } else {
        json!("unknown")
    };
    let started = job
        .and_then(|job| job.attempt.as_ref().map(|attempt| attempt.started_ms))
        .or_else(|| record.as_ref()?.build_started_ms);
    let elapsed = started.map(|start| {
        let end = record
            .as_ref()
            .and_then(|record| record.build_finished_ms)
            .or_else(|| job.and_then(|job| job.ended_ms))
            .unwrap_or_else(crate::service::now);
        end.saturating_sub(start)
    });
    let schema_changing = record
        .as_ref()
        .and_then(|record| record.ledger_schema)
        .map(|schema| schema != crate::LEDGER_SCHEMA);
    Ok(
        json!({"version": version, "job_id": id, "state": state, "detail": detail,
        "elapsed_ms": elapsed, "schema_changing": schema_changing, "has_job": job.is_some()}),
    )
}

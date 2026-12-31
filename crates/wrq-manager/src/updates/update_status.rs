//! Report durable build decisions separately from the ledger's Job outcome.
use crate::{update_apply::PreparedApply, version_build::job_id, SqliteStore, VersionBuildQueue};
use anyhow::Result;
use rusqlite::OptionalExtension;
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{mpsc, Weak},
};

#[cfg(test)]
#[path = "tests/update_status_tests.rs"]
mod tests;

pub(crate) type SwitchRequest = (PreparedApply, mpsc::SyncSender<Result<()>>, Weak<()>);

impl crate::http::ContextData {
    pub(crate) fn update_status<T: serde::de::DeserializeOwned>(
        &self,
        version: Option<&str>,
    ) -> Result<T> {
        let snapshot = self
            .host_snapshot
            .load_full()
            .ok_or_else(|| anyhow::anyhow!("coordinator state not ready"))?;
        let mut value = read(&self.root, version, &snapshot.client_jobs)?;
        if version.is_none() {
            let current = crate::switch::running_version();
            value["current"] = json!(&current);
            value["held"] = json!(crate::update::held(&self.root)?);
            let config = snapshot
                .pool
                .as_ref()
                .and_then(|pool| pool.update.as_ref())
                .or_else(|| snapshot.ledger.config().update.as_ref());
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
            if let Some(pool) = &snapshot.pool {
                let mut hosts = vec![json!({
                    "host": self.host,
                    "role": "coordinator",
                    "version": current,
                    "available": true,
                })];
                for (name, host) in &pool.hosts {
                    hosts.push(json!({
                        "host": name,
                        "role": "runner",
                        "version": pool.runner_versions.get(name),
                        "available": host.available,
                    }));
                }
                value["hosts"] = json!(hosts);
            }
            if let Some(pending) = self
                .pending_restart
                .lock()
                .ok()
                .and_then(|guard| guard.clone())
            {
                value["restart"] = json!({
                    "state": if pending.restarting { "restarting" } else { "draining" },
                    "running_jobs": crate::fleet_restart::snapshot_running_jobs(&snapshot),
                    "reason": pending.reason,
                    "target_version": pending.target_version,
                });
            }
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
            .context("coordinator state not ready")?;
        let _action = matches!(
            input.verb.as_str(),
            "hold" | "unhold" | "apply" | "rollback" | "restart" | "cancel-restart"
        )
        .then(|| {
            self.update_checks
                .action
                .lock()
                .ok()
                .context("update policy unavailable")
        })
        .transpose()?;
        if matches!(input.verb.as_str(), "restart" | "cancel-restart") {
            return self.handle_restart_command(&input.verb, sending);
        }
        let config = snapshot
            .pool
            .as_ref()
            .and_then(|pool| pool.update.as_ref())
            .or_else(|| snapshot.ledger.config().update.as_ref());
        match input.verb.as_str() {
            "check" => {
                let cfg = config.context("runner [update] is not configured")?;
                let message = self
                    .update_checks
                    .run(cfg, &crate::switch::running_version())?
                    .to_string();
                Ok(wrq_api::types::UpdateReply {
                    message,
                    version: None,
                })
            }
            "hold" | "unhold" => self.handle_hold_command(input.verb == "hold"),
            "build" => self.handle_build_command(&input, &snapshot, config),
            "apply" | "rollback" => self.handle_apply_command(&input, &snapshot, config, sending),
            _ => anyhow::bail!("unknown update verb"),
        }
    }

    fn handle_restart_command(
        &self,
        verb: &str,
        sending: Weak<()>,
    ) -> Result<wrq_api::types::UpdateReply> {
        let action = if verb == "restart" {
            crate::fleet_restart::FleetAction::Restart {
                reason: "graceful restart".into(),
                target_version: None,
                reply_guard: sending,
            }
        } else {
            crate::fleet_restart::FleetAction::CancelRestart
        };
        let message = self.send_fleet_action(action)?;
        Ok(wrq_api::types::UpdateReply {
            message,
            version: None,
        })
    }

    fn reset_automatic(&self, forget_target: bool) -> Result<()> {
        let store = crate::autoupdate::open(&self.root)?;
        VersionBuildQueue::new(&store, &self.root).reset_automatic(forget_target)
    }

    fn handle_hold_command(&self, hold: bool) -> Result<wrq_api::types::UpdateReply> {
        if !hold {
            self.reset_automatic(false)?;
        }
        crate::update::set_hold(&self.root, hold)?;
        let message = if hold {
            "automatic updates held"
        } else {
            "automatic updates released"
        };
        Ok(wrq_api::types::UpdateReply {
            message: message.into(),
            version: None,
        })
    }

    fn handle_build_command(
        &self,
        input: &wrq_api::types::UpdateRequest,
        snapshot: &crate::jobs::ListSnapshot,
        config: Option<&wrq_core::UpdateConfig>,
    ) -> Result<wrq_api::types::UpdateReply> {
        use anyhow::Context;
        let cfg = config.context("runner [update] is not configured")?;
        let _permit = self
            .update_checks
            .build
            .try_lock()
            .ok()
            .context("update build lookup already in progress")?;
        let checked = if input.commit.is_none() {
            self.update_checks
                .run(cfg, &crate::switch::running_version())?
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
        let release = crate::update_check::candidate_release(cfg, commit).map_err(|error| {
            anyhow::anyhow!("cannot read workspace package version for {commit}: {error}")
        })?;
        let (name, message) = if let Some(pool) = &snapshot.pool {
            let name =
                crate::fleet_restart::stage_pool_release(&self.root, cfg, commit, &release, pool)?;
            let message = format!("staged release: {name}");
            (name, message)
        } else {
            let name = crate::update::request_build(&self.root, cfg, commit, &release)?;
            let message = format!("runner version build: {name}");
            (name, message)
        };
        Ok(wrq_api::types::UpdateReply {
            message,
            version: Some(name),
        })
    }

    fn handle_apply_command(
        &self,
        input: &wrq_api::types::UpdateRequest,
        snapshot: &crate::jobs::ListSnapshot,
        config: Option<&wrq_core::UpdateConfig>,
        sending: Weak<()>,
    ) -> Result<wrq_api::types::UpdateReply> {
        if let Some(pool) = &snapshot.pool {
            return self.handle_pool_apply(input, pool, config, sending);
        }
        let prepared = if input.verb == "apply" {
            PreparedApply::prepare(
                &self.root,
                input.version.as_deref(),
                input.confirm_schema.unwrap_or(false),
            )?
        } else {
            PreparedApply::rollback(&self.root)?
        };
        let target = prepared.target().to_owned();
        self.schedule_update(prepared, sending)?;
        if input.verb == "apply" {
            if let Err(error) = self.reset_automatic(true) {
                eprintln!("wrq: cannot reset automatic updates: {error:#}");
            }
        }
        Ok(wrq_api::types::UpdateReply {
            message: format!(
                "{} scheduled; check `wrq update status` for the outcome",
                input.verb
            ),
            version: Some(target),
        })
    }

    fn handle_pool_apply(
        &self,
        input: &wrq_api::types::UpdateRequest,
        pool: &wrq_core::Pool,
        config: Option<&wrq_core::UpdateConfig>,
        sending: Weak<()>,
    ) -> Result<wrq_api::types::UpdateReply> {
        use anyhow::Context;
        let cfg = config.context("runner [update] is not configured")?;
        anyhow::ensure!(
            input.verb == "apply",
            "rollback in pool mode is not supported; re-stage the desired release or restart the container image"
        );
        let remotes = self
            .pool_remotes
            .lock()
            .map_err(|_| anyhow::anyhow!("pool remotes lock poisoned"))?
            .clone();
        let (target, skipped) = crate::fleet_restart::prepare_pool_apply(
            &self.root,
            cfg,
            input.version.as_deref(),
            pool,
            &remotes,
            &self.pending_restart,
        )?;
        let mut message = self.send_fleet_action(crate::fleet_restart::FleetAction::Restart {
            reason: format!("updating fleet to {target}"),
            target_version: Some(target.clone()),
            reply_guard: sending,
        })?;
        if !skipped.is_empty() {
            message.push_str(&format!(" (skipped offline: {})", skipped.join(", ")));
        }
        if let Err(error) = self.reset_automatic(true) {
            eprintln!("wrq: cannot reset automatic updates: {error:#}");
        }
        Ok(wrq_api::types::UpdateReply {
            message,
            version: Some(target),
        })
    }

    fn send_fleet_action(&self, action: crate::fleet_restart::FleetAction) -> Result<String> {
        let (reply, receive) = mpsc::sync_channel(1);
        self.fleet_action
            .try_send((action, reply))
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => {
                    anyhow::anyhow!("a restart request is already queued")
                }
                mpsc::TrySendError::Disconnected(_) => anyhow::anyhow!("coordinator is stopping"),
            })?;
        let _sent = self.wake.send(());
        receive
            .recv()
            .map_err(|_| anyhow::anyhow!("coordinator stopped before replying"))?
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
    // Flip the stored timestamp's sign bit to sort its unsigned magnitude as an INTEGER.
    let mut query = db.prepare(
        "SELECT v.* FROM runner_versions v
         ORDER BY (
            SELECT MAX((ms | -9223372036854775808) - (ms & -9223372036854775808))
            FROM (SELECT v.settled_ms AS ms
                  UNION ALL SELECT v.applied_ms
                  UNION ALL SELECT v.ended_ms
                  UNION ALL SELECT v.build_finished_ms
                  UNION ALL SELECT 0)
         ) DESC, v.rowid DESC LIMIT 10",
    )?;
    let mut rows = query.query([])?;
    let mut history = Vec::new();
    while let Some(row) = rows.next()? {
        history.push(crate::version_history::read_record(row)?);
    }
    let builds = slots
        .iter()
        .map(|(version, _)| progress(&store, &queue, &slots, version, jobs))
        .collect::<Result<Vec<_>>>()?;
    let latest_failed = db
        .query_row(
            "SELECT version, build_failure IS NOT NULL
             FROM runner_versions WHERE build_finished_ms IS NOT NULL
             ORDER BY (build_finished_ms < 0) DESC, build_finished_ms DESC, version DESC LIMIT 1",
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
        .or_else(|| record.as_ref()?.build_started_ms)
        .map(wrq_core::UnixMillis::from_millis);
    let elapsed = started.map(|start| {
        let end = record
            .as_ref()
            .and_then(|record| record.build_finished_ms)
            .or_else(|| job.and_then(|job| job.ended_ms))
            .unwrap_or_else(crate::service::now);
        wrq_core::UnixMillis::from_millis(end).saturating_duration_since(start)
    });
    let schema_changing = record
        .as_ref()
        .and_then(|record| record.ledger_schema)
        .map(|schema| schema != crate::LEDGER_SCHEMA);
    Ok(
        json!({"version": version, "job_id": id, "state": state, "detail": detail,
        "elapsed_ms": elapsed.map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
        "schema_changing": schema_changing, "has_job": job.is_some()}),
    )
}

//! Rebuild an ended HTTP client list row from its typed projection.
#![expect(
    clippy::indexing_slicing,
    reason = "field assignment is on JSON objects built here"
)]

use anyhow::{Context as _, Result};
use rusqlite::{Connection, Row};
use serde_json::{json, Value};
use wrq_api::types::ClientJobSummary;

use crate::{
    ended_read::{text_items, unsigned, wire_time, wire_time_column},
    jobs::ListSnapshot,
    ForgeSource, Source,
};

pub(crate) fn read(
    db: &Connection,
    snapshot: &ListSnapshot,
    request: &crate::Request,
    id: &str,
) -> Result<ClientJobSummary> {
    let mut stmt = db.prepare_cached(
        "SELECT id,name,project,worktree,source_agent,branch,source_repository,source_owner,
          forge,forge_name,forge_repo_id,forge_run_id,forge_project,forge_commit,forge_run,forge_ref,
          forge_run_url,forge_title,forge_workflow_id,forge_actor,forge_event,forge_resolved_repository,
          outcome,exit_code,outcome_error,pause_kind,pause_text,submitted_ms,actual_ended_ms,selected_host,
          admitted_cpus,admitted_memory_mib,admitted_cap_secs,admitted_disk_cap_mib,cpu_rounded_from,
          cpu_rounding,pool_size,pool_lent,main_service,image_build_warning,priority,held,frozen,pause_requested,
          attempt_started_ms,attempt_ended_ms,attempt_last_output_ms,attempt_written_bytes,attempt_scratch_dir,
          attempt_number,attempt_lines,has_progress,progress_waiting_for,progress_position,contact,contact_since_ms,
          grace_left_secs,written_bytes,log_bytes,archive_sha256,source_tree_sha256 FROM ended_jobs WHERE id=?1",
    )?;
    let mut rows = stmt.query([id])?;
    let row = rows.next()?.context("projected ended job is absent")?;
    encode(db, row, snapshot, request, id)
}

fn encode(
    db: &Connection,
    row: &Row<'_>,
    snapshot: &ListSnapshot,
    request: &crate::Request,
    id: &str,
) -> Result<ClientJobSummary> {
    let text = |name| row.get::<_, Option<String>>(name);
    let selected_host = text("selected_host")?;
    let host_state = selected_host.as_deref().and_then(|host| {
        snapshot.pool.as_ref().map_or(Some("up"), |pool| {
            pool.host_state(host).map(wrq_core::HostState::name)
        })
    });
    let submitted = unsigned(row, "submitted_ms")?.context("missing submission time")?;
    let (name, source) = scoped_source(db, row, request.worktree.as_deref(), id, submitted)?;
    let attempt_number = unsigned(row, "attempt_number")?.context("missing attempt number")?;
    let admitted = admission(row)?;
    let attempt = attempt(row, attempt_number)?;
    let outcome = outcome(row)?;
    let forge = forge(row)?;
    let services = text_items(db, id, "privileged_service")?;
    let progress = row.get::<_, bool>("has_progress")?.then(|| -> Result<Value> {
        Ok(json!({"waiting_for":text("progress_waiting_for")?,"position":unsigned(row,"progress_position")?,"tla":null}))
    }).transpose()?;
    let contact = match row.get::<_, String>("contact")?.as_str() {
        "lost_contact" => json!(wrq_core::JobContact::LostContact {
            since_ms: unsigned(row, "contact_since_ms")?.context("missing contact time")?
        }),
        "host_lost" => json!(wrq_core::JobContact::HostLost),
        _ => json!(wrq_core::JobContact::Running),
    };
    let mut value = json!({
        "id":id, "name":name, "source":source, "phase":"Ended", "outcome":outcome,
        "forgejo":snapshot.forge_names.source(forge.as_ref(),request.id.is_some()),
        "submitted_at":wire_time(submitted)?, "ended_at":wire_time_column(row,"actual_ended_ms")?, "host":selected_host, "host_state":host_state,
        "admitted":admitted, "privileged_services":services, "attempt":attempt,
        "main_service":request.id.as_ref().map(|_| row.get::<_, String>("main_service")).transpose()?,
        "image_build_warning":text("image_build_warning")?, "priority":row.get::<_, Option<i32>>("priority")?,
        "held":text("held")?,"frozen":row.get::<_, bool>("frozen")?, "pause_requested":row.get::<_, bool>("pause_requested")?,
        "progress":progress, "contact":contact,"grace_left_secs":unsigned(row,"grace_left_secs")?,
    });
    if attempt_number > 0 {
        let lines = if attempt.is_some() {
            unsigned(row, "attempt_lines")?
        } else {
            Some(0)
        };
        value["attempt_number"] = json!(attempt_number);
        value["attempts"] = json!(attempts(db, id)?);
        if let Some(lines) = lines {
            value["attempt_lines"] = json!(lines);
        }
    }
    let mut encoded: ClientJobSummary = serde_json::from_value(value)?;
    encoded.archive_sha256 = text("archive_sha256")?;
    encoded.source_tree_sha256 = text("source_tree_sha256")?;
    encoded.written_bytes = unsigned(row, "written_bytes")?
        .map(i64::try_from)
        .transpose()?
        .map(Some);
    encoded.log_bytes = unsigned(row, "log_bytes")?;
    Ok(encoded)
}

fn scoped_source(
    db: &Connection,
    row: &Row<'_>,
    scope: Option<&str>,
    id: &str,
    submitted: u64,
) -> Result<(String, Source)> {
    let name = row.get("name")?;
    let source = source(row)?;
    let Some(scope) = scope else {
        return Ok((name, source));
    };
    let mut statement = db.prepare_cached(
        "SELECT name,worktree,project,agent,branch,repository FROM ended_job_references WHERE job_id=?1 AND worktree=?2
         ORDER BY coalesce(submitted_ms,?3) DESC,position DESC LIMIT 1",
    )?;
    let mut rows = statement.query(rusqlite::params![
        id,
        scope,
        crate::ended_projection::integer(submitted)
    ])?;
    let Some(reference) = rows.next()? else {
        return Ok((name, source));
    };
    Ok((
        reference.get("name")?,
        Source {
            project: reference.get("project")?,
            worktree: reference.get("worktree")?,
            agent: reference.get("agent")?,
            branch: reference.get("branch")?,
            repository: reference.get("repository")?,
            owner: source.owner,
        },
    ))
}

pub(crate) fn source(row: &Row<'_>) -> Result<Source> {
    Ok(Source {
        project: row.get("project")?,
        worktree: row.get("worktree")?,
        agent: row.get("source_agent")?,
        branch: row.get("branch")?,
        repository: row.get("source_repository")?,
        owner: row.get("source_owner")?,
    })
}

pub(crate) fn forge(row: &Row<'_>) -> Result<Option<ForgeSource>> {
    let Some(forge) = row.get("forge")? else {
        return Ok(None);
    };
    Ok(Some(ForgeSource {
        forge,
        forge_name: row.get("forge_name")?,
        repo_id: unsigned(row, "forge_repo_id")?.context("missing Forge repository id")?,
        run_id: unsigned(row, "forge_run_id")?.context("missing Forge run id")?,
        project: row.get("forge_project")?,
        commit: row.get("forge_commit")?,
        run: unsigned(row, "forge_run")?,
        r#ref: row.get("forge_ref")?,
        branch: None,
        branch_checked: false,
        run_url: row.get("forge_run_url")?,
        title: row.get("forge_title")?,
        workflow_id: row.get("forge_workflow_id")?,
        actor: row.get("forge_actor")?,
        event: row.get("forge_event")?,
        resolved_repository: row.get("forge_resolved_repository")?,
    }))
}

pub(super) fn admission(row: &Row<'_>) -> Result<Option<crate::Admitted>> {
    let Some(cpus) = row.get("admitted_cpus")? else {
        return Ok(None);
    };
    Ok(Some(crate::Admitted {
        cpus,
        memory_mib: unsigned(row, "admitted_memory_mib")?.context("missing admitted memory")?,
        cap_secs: unsigned(row, "admitted_cap_secs")?,
        disk_cap_mib: unsigned(row, "admitted_disk_cap_mib")?,
        pool_size: row.get("pool_size")?,
        pool_lent: row.get("pool_lent")?,
        cpu_rounded_from: row.get("cpu_rounded_from")?,
        cpu_rounding: row.get("cpu_rounding")?,
    }))
}

pub(super) fn outcome(row: &Row<'_>) -> Result<Value> {
    let name: Option<String> = row.get("outcome")?;
    Ok(match name.as_deref() {
        None => Value::Null,
        Some("passed") => json!("Passed"),
        Some("unexpected") => json!("Unexpected"),
        Some("failed") => json!({"Failed":row.get::<_,i32>("exit_code")?}),
        Some("oom") => json!("Oom"),
        Some("timeout") => json!("Timeout"),
        Some("cancelled") => json!("Cancelled"),
        Some("paused") => {
            json!({"Paused":{"kind":row.get::<_,String>("pause_kind")?,"text":row.get::<_,String>("pause_text")?}})
        }
        Some("error") => json!({"Error":row.get::<_,String>("outcome_error")?}),
        Some(other) => anyhow::bail!("unknown projected outcome {other}"),
    })
}

fn attempt(row: &Row<'_>, number: u64) -> Result<Option<Value>> {
    let Some(start) = unsigned(row, "attempt_started_ms")? else {
        return Ok(None);
    };
    let mut value = json!({
        "last_output_at":wire_time_column(row,"attempt_last_output_ms")?,"written_bytes":unsigned(row,"attempt_written_bytes")?,
        "scratch_dir":row.get::<_, Option<String>>("attempt_scratch_dir")?,
    });
    if number > 0 {
        value["started_at"] = json!(wire_time(start)?);
        value["ended_at"] = json!(wire_time_column(row, "attempt_ended_ms")?);
    }
    Ok(Some(value))
}

pub(super) fn attempts(db: &Connection, id: &str) -> Result<Vec<Value>> {
    let mut stmt = db.prepare_cached("SELECT attempt,exit_code,signal,signal_name,oom_killed,error,reason,ran_s,started_ms,ended_ms,waited_s
        FROM ended_job_attempts WHERE job_id=?1 ORDER BY position")?;
    let mut rows = stmt.query([id])?;
    let mut attempts = Vec::new();
    while let Some(row) = rows.next()? {
        let signal = match row.get::<_, String>("signal")?.as_str() {
            "none" => json!("None"),
            "unknown" => json!("Unknown"),
            "named" => json!({"Named":row.get::<_, String>("signal_name")?}),
            other => anyhow::bail!("unknown projected signal {other}"),
        };
        let reason = match row.get::<_, String>("reason")?.as_str() {
            "exited" => "Exited",
            "cap" => "Cap",
            "paused" => "Paused",
            "stopped_by_wrq" => "StoppedByWrq",
            "cancelled" => "Cancelled",
            "recovered" => "Recovered",
            other => anyhow::bail!("unknown projected attempt reason {other}"),
        };
        attempts.push(json!({
            "attempt":row.get::<_,u32>("attempt")?,"exit_code":row.get::<_,Option<i64>>("exit_code")?,
            "signal":signal,"oom_killed":row.get::<_,bool>("oom_killed")?,"error":row.get::<_,Option<String>>("error")?,
            "reason":reason,"ran_s":unsigned(row,"ran_s")?,
            "started_at":wire_time_column(row,"started_ms")?,"ended_at":wire_time_column(row,"ended_ms")?,"waited_s":unsigned(row,"waited_s")?,
        }));
    }
    Ok(attempts)
}

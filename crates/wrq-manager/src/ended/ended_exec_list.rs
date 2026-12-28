//! Reconstruct projected fields of an ended exec-list job. This is not yet a wire response.

use crate::{
    ended_client_list::{admission, attempts, forge, outcome, source},
    ended_read::{text_items, unsigned},
    jobs::ListSnapshot,
    Job, JobReference, Request, Resume, Source,
};
use anyhow::{Context as _, Result};
use rusqlite::{Connection, Row};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use wrq_runner::ContainerMemory;

/// A candidate for parity checks, not an exact representation of the legacy job.
pub(crate) struct ProjectedJob {
    job: Job,
    pub(crate) metered: bool,
}

impl ProjectedJob {
    /// Serialize the candidate for whole-job comparison, not as a serving response.
    pub(crate) fn comparison_value(&self) -> Result<Value> {
        Ok(serde_json::to_value(&self.job)?)
    }
}

/// Return a candidate only for rows ready in every required projection. The caller keeps the
/// parent and ordered child reads in the same SQLite read transaction.
pub(crate) fn read(
    db: &Connection,
    snapshot: &ListSnapshot,
    request: &Request,
    id: &str,
) -> Result<Option<ProjectedJob>> {
    let mut stmt = db.prepare_cached(
        "SELECT id,name,project,worktree,source_agent,branch,source_repository,source_owner,
          forge,forge_name,forge_repo_id,forge_run_id,forge_project,forge_commit,forge_run,forge_ref,
          forge_branch,forge_branch_checked,forge_run_url,forge_title,forge_workflow_id,forge_actor,
          forge_event,forge_resolved_repository,outcome,exit_code,outcome_error,pause_kind,pause_text,
          admitted_cpus,cpu_rounded_from,cpu_rounding,pool_size,pool_lent,admitted_memory_mib,
          admitted_cap_secs,admitted_disk_cap_mib,submitted_ms,actual_ended_ms,selected_host,
          attempt_lines,attempt_number,has_platforms,main_service,tree,
          written_bytes,log_bytes,fault,image_build_warning,manager_note,priority,held,frozen,
          pause_requested,grace_left_secs,prior_running_ms,lease_expired,contact,contact_since_ms,
          meter_cpu_ms,meter_mem_mib_ms,meter_used_at_ms,meter_noted_ms,metered,
          checkpoint_cpus,checkpoint_attempt,checkpoint_recovery_cpus,checkpoint_fingerprint,
          checkpoint_bytes,has_resume,resume_size,resume_timeout_secs,resume_memory_mib,
          has_progress,progress_position,progress_waiting_for,attempt_started_ms,attempt_host,
          attempt_scratch_dir,attempt_timeout_ms,attempt_ended_ms,attempt_memory_limit,
          attempt_last_output_ms,attempt_log_lines,peak_cpu_millis,attempt_written_bytes,
          attempt_container_count,attempt_overload_freeze,freeze_since_ms,freeze_total_ms,
          freeze_last_unfreeze_ms,freeze_control_revision,
          attempt_frozen,attempt_runner_instance,attempt_pause_requested,attempt_oom_reason,
          run_id,run_started_ms,run_paused_ms,run_spec_hash,run_config_hash,
          archive_sha256,source_tree_sha256
         FROM ended_jobs WHERE id=?1 AND projection_sha256 IS NOT NULL
         AND projection_v11_sha256 IS NOT NULL AND projection_v12_sha256 IS NOT NULL
         AND projection_v13_sha256 IS NOT NULL AND projection_v14_sha256 IS NOT NULL
         AND projection_v15_sha256 IS NOT NULL AND projection_v16_sha256 IS NOT NULL
         AND projection_v17_sha256 IS NOT NULL AND projection_v18_sha256 IS NOT NULL
         AND projection_v19_sha256 IS NOT NULL AND projection_v20_sha256 IS NOT NULL
         AND projection_v21_sha256 IS NOT NULL",
    )?;
    let mut rows = stmt.query([id])?;
    rows.next()?
        .map(|row| build(db, snapshot, request, row))
        .transpose()
}

fn build(
    db: &Connection,
    snapshot: &ListSnapshot,
    request: &Request,
    row: &Row<'_>,
) -> Result<ProjectedJob> {
    let id: String = row.get("id")?;
    let references = references(db, &id)?;
    let submitted = required(row, "submitted_ms")?;
    let (name, source) = scoped_source(row, &references, request, submitted)?;
    let host: Option<String> = row.get("selected_host")?;
    let host_state = host.as_deref().and_then(|host| {
        snapshot.pool.as_ref().map_or(Some("up"), |pool| {
            pool.host_state(host).map(wrq_core::HostState::name)
        })
    });
    let mut forgejo = forge(row)?;
    if let Some(forge) = &mut forgejo {
        forge.branch = row.get("forge_branch")?;
        forge.branch_checked = row.get("forge_branch_checked")?;
    }
    let submission = json!({
        "id":id, "name":name, "source":source, "references":references,
        "phase":"Ended", "job_file":"", "lease_until":0, "attempt":null,
        "args":args(db, &id)?, "cpu_ids":cpu_ids(db, &id)?,
        "tree":row.get::<_, String>("tree")?, "submitted_ms":submitted,
        "ended_ms":unsigned(row,"actual_ended_ms")?, "host":host, "host_state":host_state,
        "forgejo":forgejo, "outcome":outcome(row)?, "admitted":admission(row)?,
    });
    let mut job: Job = serde_json::from_value(submission)?;
    job.archive_sha256 = row.get("archive_sha256")?;
    job.source_tree_sha256 = row.get("source_tree_sha256")?;
    finish(db, row, request, &id, &mut job)?;
    Ok(ProjectedJob {
        job,
        metered: row.get("metered")?,
    })
}

fn cpu_ids(db: &Connection, id: &str) -> Result<Vec<u32>> {
    let mut stmt = db
        .prepare_cached("SELECT cpu_id FROM ended_job_cpu_ids WHERE job_id=?1 ORDER BY position")?;
    let rows = stmt.query_map([id], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn finish(
    db: &Connection,
    row: &Row<'_>,
    request: &Request,
    id: &str,
    job: &mut Job,
) -> Result<()> {
    job.attempt = attempt(db, row, id)?;
    job.attempt_lines = unsigned(row, "attempt_lines")?;
    job.attempt_number = required(row, "attempt_number")?;
    job.attempts = serde_json::from_value(Value::Array(attempts(db, id)?))?;
    if row.get::<_, bool>("has_platforms")? {
        job.platforms = Some(text_items(db, id, "platform")?);
    }
    job.privileged_services = text_items(db, id, "privileged_service")?;
    if request.verb == "ls" && request.id.is_some() {
        job.main_service = Some(row.get("main_service")?);
    }
    job.fault = row.get("fault")?;
    job.image_build_warning = row.get("image_build_warning")?;
    job.manager_note = row.get("manager_note")?;
    job.priority = row.get("priority")?;
    job.held = row.get("held")?;
    job.frozen = row.get("frozen")?;
    job.pause_requested = row.get("pause_requested")?;
    job.written_bytes = unsigned(row, "written_bytes")?;
    job.log_bytes = unsigned(row, "log_bytes")?;
    job.grace_left_secs = unsigned(row, "grace_left_secs")?;
    job.prior_running_ms = required(row, "prior_running_ms")?;
    job.lease_expired = row.get("lease_expired")?;
    job.contact = contact(row)?;
    job.meter = meter(db, row, id)?;
    job.run = run(row)?;
    restore_model_and_progress(row, job)
}

fn run(row: &Row<'_>) -> Result<crate::history::RunTrack> {
    let Some(id) = row.get("run_id")? else {
        return Ok(crate::history::RunTrack::default());
    };
    Ok(crate::history::RunTrack {
        id,
        started_ms: unsigned(row, "run_started_ms")?,
        paused_ms: required(row, "run_paused_ms")?,
        spec_hash: row.get("run_spec_hash")?,
        config_hash: row.get("run_config_hash")?,
        resumed_ms: None,
    })
}

fn meter(db: &Connection, row: &Row<'_>, id: &str) -> Result<crate::meter::Meter> {
    Ok(crate::meter::Meter {
        cpu_ms: required(row, "meter_cpu_ms")?,
        mem_mib_ms: required(row, "meter_mem_mib_ms")?,
        used_at_ms: required(row, "meter_used_at_ms")?,
        noted_ms: required(row, "meter_noted_ms")?,
        waits: waits(db, id)?,
    })
}

fn checkpoint(row: &Row<'_>) -> Result<Option<wrq_runner::Checkpoint>> {
    let Some(attempt) = row.get("checkpoint_attempt")? else {
        return Ok(None);
    };
    Ok(Some(wrq_runner::Checkpoint {
        attempt,
        recovery: wrq_runner::Recovery {
            cpus: row.get("checkpoint_recovery_cpus")?,
            fingerprint: unsigned(row, "checkpoint_fingerprint")?,
        },
    }))
}

fn restore_model_and_progress(row: &Row<'_>, job: &mut Job) -> Result<()> {
    job.checkpoint = checkpoint(row)?;
    job.checkpoint_bytes = unsigned(row, "checkpoint_bytes")?;
    job.checkpoint_workers = row.get("checkpoint_cpus")?;
    if row.get::<_, bool>("has_resume")? {
        let size = row
            .get::<_, Option<String>>("resume_size")?
            .map(|name| {
                wrq_core::Size::ALL
                    .into_iter()
                    .find(|size| size.name() == name)
                    .context("invalid retained resume size")
            })
            .transpose()?;
        job.resume = Some(Resume {
            size,
            timeout_secs: unsigned(row, "resume_timeout_secs")?,
            memory_mib: unsigned(row, "resume_memory_mib")?,
        });
    }
    if row.get::<_, bool>("has_progress")? {
        job.progress = Some(crate::Progress {
            position: unsigned(row, "progress_position")?,
            waiting_for: row.get("progress_waiting_for")?,
            ..crate::Progress::default()
        });
    }
    Ok(())
}

fn required(row: &Row<'_>, name: &str) -> Result<u64> {
    unsigned(row, name)?.with_context(|| format!("missing projected {name}"))
}

fn args(db: &Connection, id: &str) -> Result<Vec<String>> {
    let mut stmt =
        db.prepare_cached("SELECT value FROM ended_job_args WHERE job_id=?1 ORDER BY position")?;
    let rows = stmt.query_map([id], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn scoped_source(
    row: &Row<'_>,
    references: &[JobReference],
    request: &Request,
    submitted: u64,
) -> Result<(String, Source)> {
    let source = source(row)?;
    if let Some(reference) = references
        .iter()
        .filter(|r| request.worktree.as_deref() == Some(r.source.worktree.as_str()))
        .max_by_key(|r| r.submitted_ms.unwrap_or(submitted))
    {
        Ok((
            reference.name.clone(),
            source.with_reference(&reference.source),
        ))
    } else {
        Ok((row.get("name")?, source))
    }
}

fn references(db: &Connection, id: &str) -> Result<Vec<JobReference>> {
    let mut stmt = db.prepare_cached(
        "SELECT name,submitted_ms,project,worktree,agent,branch,repository,owner
         FROM ended_job_references WHERE job_id=?1 ORDER BY position",
    )?;
    let mut rows = stmt.query([id])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        items.push(JobReference {
            name: row.get("name")?,
            submitted_ms: unsigned(row, "submitted_ms")?,
            source: Source {
                project: row.get("project")?,
                worktree: row.get("worktree")?,
                agent: row.get("agent")?,
                branch: row.get("branch")?,
                repository: row.get("repository")?,
                owner: row.get("owner")?,
            },
        });
    }
    Ok(items)
}

fn contact(row: &Row<'_>) -> Result<wrq_core::JobContact> {
    Ok(match row.get::<_, String>("contact")?.as_str() {
        "lost_contact" => wrq_core::JobContact::LostContact {
            since_ms: required(row, "contact_since_ms")?,
        },
        "host_lost" => wrq_core::JobContact::HostLost,
        _ => wrq_core::JobContact::Running,
    })
}

fn waits(db: &Connection, id: &str) -> Result<Vec<crate::meter::Wait>> {
    let mut stmt = db.prepare_cached(
        "SELECT from_ms,to_ms,memory FROM ended_job_waits WHERE job_id=?1 ORDER BY position",
    )?;
    let mut rows = stmt.query([id])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        items.push(crate::meter::Wait {
            from_ms: required(row, "from_ms")?,
            to_ms: required(row, "to_ms")?,
            memory: row.get("memory")?,
        });
    }
    Ok(items)
}

fn detail_containers(
    db: &Connection,
    id: &str,
) -> Result<BTreeMap<i64, BTreeMap<String, ContainerMemory>>> {
    let mut stmt = db.prepare_cached(
        "SELECT position,container_key,anon_mib,file_mib,active_file_mib,current_mib,container_name
         FROM ended_job_series_containers WHERE job_id=?1",
    )?;
    let mut rows = stmt.query([id])?;
    let mut samples = BTreeMap::<_, BTreeMap<_, _>>::new();
    while let Some(row) = rows.next()? {
        samples.entry(row.get("position")?).or_default().insert(
            row.get("container_key")?,
            ContainerMemory {
                anon_mib: required(row, "anon_mib")?,
                file_mib: required(row, "file_mib")?,
                active_file_mib: required(row, "active_file_mib")?,
                current_mib: required(row, "current_mib")?,
                container_name: row.get("container_name")?,
            },
        );
    }
    Ok(samples)
}

fn detail_series(db: &Connection, id: &str) -> Result<Vec<crate::model::ResourceSample>> {
    let mut containers = detail_containers(db, id)?;
    let mut stmt = db.prepare_cached(
        "SELECT position,timestamp_ms,cpu_millis,memory FROM ended_job_cpu_series
         WHERE job_id=?1 AND kind='detail' ORDER BY position",
    )?;
    let mut rows = stmt.query([id])?;
    let mut points = Vec::new();
    while let Some(row) = rows.next()? {
        points.push(crate::model::ResourceSample {
            timestamp_ms: required(row, "timestamp_ms")?,
            cpu_millis: required(row, "cpu_millis")?,
            memory: required(row, "memory")?,
            containers: containers.remove(&row.get("position")?).unwrap_or_default(),
        });
    }
    Ok(points)
}

fn attempt(db: &Connection, row: &Row<'_>, id: &str) -> Result<Option<crate::AttemptStatus>> {
    let Some(started_ms) = unsigned(row, "attempt_started_ms")? else {
        return Ok(None);
    };
    Ok(Some(crate::AttemptStatus {
        host: row.get("attempt_host")?,
        started_ms,
        scratch_dir: row
            .get::<_, Option<String>>("attempt_scratch_dir")?
            .map(Into::into),
        timeout_ms: unsigned(row, "attempt_timeout_ms")?,
        ended_ms: unsigned(row, "attempt_ended_ms")?,
        memory_limit: required(row, "attempt_memory_limit")?,
        last_output_ms: unsigned(row, "attempt_last_output_ms")?,
        log_lines: unsigned(row, "attempt_log_lines")?,
        diagnostics: text_items(db, id, "diagnostic")?,
        usage: wrq_runner::ResourceUse {
            peak_cpu_millis: required(row, "peak_cpu_millis")?,
            written_bytes: unsigned(row, "attempt_written_bytes")?,
            container_count: unsigned(row, "attempt_container_count")?
                .map(usize::try_from)
                .transpose()?,
            ..wrq_runner::ResourceUse::default()
        },
        overload_freeze: overload_freeze(row)?,
        steps: steps(db, id)?,
        series: detail_series(db, id)?,
        frozen: row.get("attempt_frozen")?,
        runner_instance: row.get("attempt_runner_instance")?,
        pause_requested: row.get("attempt_pause_requested")?,
        oom_reason: row.get("attempt_oom_reason")?,
        // These fields are absent from storage, not proof that the legacy attempt had no data.
        level_series: Vec::new(),
        level_sequence: 0,
        facts: None,
        cpu_history: crate::model::CpuHistory::default(),
    }))
}

fn steps(db: &Connection, id: &str) -> Result<Vec<wrq_runner::Step>> {
    let mut stmt = db.prepare_cached(
        "SELECT timestamp_ms,depth,name,status FROM ended_job_steps
         WHERE job_id=?1 ORDER BY position",
    )?;
    let mut rows = stmt.query([id])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        items.push(wrq_runner::Step {
            timestamp_ms: required(row, "timestamp_ms")?,
            depth: row.get("depth")?,
            name: row.get("name")?,
            status: row.get("status")?,
        });
    }
    Ok(items)
}

fn overload_freeze(row: &Row<'_>) -> Result<Option<wrq_runner::FreezeTime>> {
    if !row.get::<_, bool>("attempt_overload_freeze")? {
        return Ok(None);
    }
    Ok(Some(wrq_runner::FreezeTime {
        since_ms: unsigned(row, "freeze_since_ms")?,
        total_ms: required(row, "freeze_total_ms")?,
        last_unfreeze_ms: unsigned(row, "freeze_last_unfreeze_ms")?,
        control_revision: unsigned(row, "freeze_control_revision")?,
        // Runner telemetry is outside the freeze facts projected here.
        observed_elapsed_ms: None,
    }))
}

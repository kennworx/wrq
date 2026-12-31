//! Typed facts for ended jobs. Config- and clock-dependent values remain read-time decisions.

use crate::{http_views, Job};
use anyhow::Result;
use rusqlite::{params, types::Value, Connection};
use wrq_runner::{Outcome, Signal};

// Keep the schema and its bindings together: adding a column here always gives it a value.
macro_rules! parent_fields {
    (|$job:ident| { $($setup:tt)* }
        $($column:ident $ty:ident = $value:expr,)*) => {
        pub(super) fn create_schema(db: &Connection) -> Result<()> {
            db.execute_batch(concat!("CREATE TABLE ended_jobs (id TEXT PRIMARY KEY NOT NULL",
                $(",", stringify!($column), " ", stringify!($ty),)*
                ");", include_str!("ended_jobs.sql"), include_str!("ended_projection.sql")))?;
            Ok(())
        }

        fn write_parent(db: &Connection, $job: &Job) -> Result<()> {
            $($setup)*
            db.prepare_cached(concat!("INSERT INTO ended_jobs (id",
                $(",", stringify!($column),)* ") VALUES (?1", $(",$", stringify!($column),)* ")"))?
                .execute(params![$job.id, $($value,)*])?;
            Ok(())
        }
    };
}

parent_fields! {
    |job| {
        let file = wrq_core::JobFile::parse_saved(&job.job_file).ok();
        let file = file.as_ref();
        let container = file.and_then(|file| file.job(&job.name).ok());
        let resources = container.map(|container| &container.resources);
        let tla = file.and_then(|file| file.tla(&job.name).ok().flatten());
        let quint = file.and_then(|file| file.quint(&job.name).ok().flatten());
        let attempt = job.attempt.as_ref();
        let grant = job.admitted.as_ref();
        let forge = job.forgejo.as_ref();
        let resume = job.resume.as_ref();
        let progress = job.progress.as_ref();
        let (exit, error, pause) = outcome_details(job.outcome.as_ref());
        let clock = attempt.and_then(|a| a.overload_freeze.as_ref());
        let checkpoint = job.checkpoint.as_ref();
        let (contact, contact_since_ms) = contact(job.contact);
    }
    project TEXT = job.source.project,
    name TEXT = job.name,
    kind TEXT = file.and_then(|file| file.kind(&job.name).ok()).map_or("unknown", wrq_core::Kind::as_str),
    outcome TEXT = job.outcome.as_ref().map(http_views::outcome),
    ended_ms INTEGER = summary_integer(stats_end(job)),
    host TEXT = attempt.map(|a| &a.host).or(job.host.as_ref()),
    cpus INTEGER = grant.map(|a| a.cpus)
        .or_else(|| u32::try_from(job.cpu_ids.len()).ok().filter(|&count| count > 0))
        .or_else(|| resources.map(|r| r.cpus)),
    memory_bytes INTEGER = grant.map(|a| a.memory_mib.saturating_mul(1 << 20))
        .or_else(|| attempt.map(|a| a.memory_limit).filter(|&limit| limit > 0))
        .or_else(|| resources.map(|r| r.memory.bytes())).map(summary_integer),
    branch TEXT = job.source.branch,
    worktree TEXT = job.source.worktree,
    tree TEXT = job.tree.to_str(),
    meter_used_at_ms INTEGER = integer(job.meter.used_at_ms),
    meter_noted_ms INTEGER = integer(job.meter.noted_ms),
    freeze_since_ms INTEGER = clock.and_then(|f| f.since_ms).map(integer),
    freeze_total_ms INTEGER = clock.map(|f| integer(f.total_ms)),
    freeze_last_unfreeze_ms INTEGER = clock.and_then(|f| f.last_unfreeze_ms).map(integer),
    freeze_control_revision INTEGER = clock.and_then(|f| f.control_revision).map(integer),
    attempt_frozen INTEGER = attempt.map(|a| a.frozen),
    attempt_runner_instance TEXT = attempt.and_then(|a| a.runner_instance.as_deref()),
    attempt_pause_requested INTEGER = attempt.map(|a| a.pause_requested),
    attempt_oom_reason TEXT = attempt.and_then(|a| a.oom_reason.as_deref()),
    run_id TEXT = job.run.id,
    run_started_ms INTEGER = job.run.started_ms.map(integer),
    run_paused_ms INTEGER = integer(job.run.paused_ms),
    run_spec_hash TEXT = job.run.spec_hash,
    run_config_hash TEXT = job.run.config_hash,
    checkpoint_attempt TEXT = checkpoint.map(|c| &c.attempt),
    checkpoint_recovery_cpus INTEGER = checkpoint.map(|c| c.recovery.cpus),
    checkpoint_fingerprint INTEGER = checkpoint.and_then(|c| c.recovery.fingerprint).map(integer),
    checkpoint_bytes INTEGER = job.checkpoint_bytes.map(integer),
    has_resume INTEGER = resume.is_some(),
    resume_size TEXT = resume.and_then(|r| r.size).map(wrq_core::Size::name),
    archive_sha256 TEXT = job.archive_sha256,
    source_tree_sha256 TEXT = job.source_tree_sha256,
    submitted_ms INTEGER = integer(job.submitted_ms),
    actual_ended_ms INTEGER = job.ended_ms.map(integer),
    cursor_ms INTEGER = integer(job.ended_ms.unwrap_or(job.submitted_ms)),
    stats_end_ms INTEGER = integer(stats_end(job)),
    selected_host TEXT = job.host,
    exit_code INTEGER = exit,
    outcome_error TEXT = error,
    pause_kind TEXT = pause.map(|pause| pause.kind.name()),
    pause_text TEXT = pause.map(|pause| &pause.text),
    counted_outcome TEXT = job.outcome.as_ref().map(http_views::outcome_counted),
    source_agent TEXT = job.source.agent,
    source_owner TEXT = job.source.owner,
    source_repository TEXT = job.source.repository,
    forge TEXT = forge.map(|f| &f.forge),
    forge_name TEXT = forge.and_then(|f| f.forge_name.as_ref()),
    forge_repo_id INTEGER = forge.map(|f| integer(f.repo_id)),
    forge_run_id INTEGER = forge.map(|f| integer(f.run_id)),
    forge_project TEXT = forge.map(|f| &f.project),
    forge_commit TEXT = forge.and_then(|f| f.commit.as_ref()),
    forge_run INTEGER = forge.and_then(|f| f.run).map(integer),
    forge_ref TEXT = forge.and_then(|f| f.r#ref.as_ref()),
    forge_branch TEXT = forge.and_then(|f| f.branch.as_ref()),
    forge_branch_checked INTEGER = forge.map(|f| f.branch_checked),
    forge_run_url TEXT = forge.and_then(|f| f.run_url.as_ref()),
    forge_title TEXT = forge.and_then(|f| f.title.as_ref()),
    forge_workflow_id TEXT = forge.and_then(|f| f.workflow_id.as_ref()),
    forge_actor TEXT = forge.and_then(|f| f.actor.as_ref()),
    forge_event TEXT = forge.and_then(|f| f.event.as_ref()),
    forge_resolved_repository INTEGER = forge.map(|f| f.resolved_repository),
    is_ci INTEGER = job.is_ci(),
    ci_uses_registration_secret INTEGER = crate::forge_adapter::Forgejo::uses_registration_secret(job),
    admitted_cpus INTEGER = grant.map(|a| a.cpus),
    admitted_memory_mib INTEGER = grant.map(|a| integer(a.memory_mib)),
    admitted_cap_secs INTEGER = grant.and_then(|a| a.cap_secs).map(integer),
    admitted_disk_cap_mib INTEGER = grant.and_then(|a| a.disk_cap_mib).map(integer),
    cpu_rounded_from INTEGER = grant.and_then(|a| a.cpu_rounded_from),
    cpu_rounding TEXT = grant.and_then(|a| a.cpu_rounding.as_ref()),
    pool_size INTEGER = grant.and_then(|a| a.pool_size),
    pool_lent INTEGER = grant.map(|a| a.pool_lent),
    declared_cpus INTEGER = container.map(|c| c.resources.cpus),
    declared_memory_bytes INTEGER = container.map(|c| integer(c.resources.memory.bytes())),
    declared_priority INTEGER = container.and_then(|c| c.priority).or_else(|| tla.and_then(|t| t.priority)).or_else(|| quint.and_then(|q| q.priority)).and_then(|p| i32::try_from(p).ok()),
    model_spec TEXT = tla.map(|t| t.spec.as_str()).or_else(|| quint.map(|q| q.module.as_str())),
    model_size TEXT = tla.map(|t| http_views::tla_size(job, t)).or_else(|| quint.map(|q| http_views::quint_size(job, q))).map(wrq_core::Size::name),
    checkpoint_cpus INTEGER = job.tlc_checkpoint_cpus().ok().flatten(),
    resume_memory_mib INTEGER = resume.and_then(|r| r.memory_mib).map(integer),
    resume_timeout_secs INTEGER = resume.and_then(|r| r.timeout_secs).map(integer),
    expected TEXT = http_views::expected_text(job, quint),
    main_service TEXT = container.filter(|c| !c.sidecars.is_empty()).map_or("", |c| c.service.as_str()),
    has_platforms INTEGER = job.platforms.is_some(),
    priority INTEGER = job.priority,
    held TEXT = job.held,
    frozen INTEGER = job.frozen,
    pause_requested INTEGER = job.pause_requested,
    contact TEXT = contact,
    contact_since_ms INTEGER = contact_since_ms.map(integer),
    grace_left_secs INTEGER = job.grace_left_secs.map(integer),
    image_build_warning TEXT = job.image_build_warning,
    has_progress INTEGER = progress.is_some(),
    progress_waiting_for TEXT = progress.and_then(|p| p.waiting_for.as_ref()),
    progress_position INTEGER = progress.and_then(|p| p.position).map(integer),
    fault TEXT = job.fault,
    manager_note TEXT = job.manager_note,
    lease_expired INTEGER = job.lease_expired,
    written_bytes INTEGER = job.written_bytes.map(integer),
    log_bytes INTEGER = job.log_bytes.map(integer),
    attempt_number INTEGER = integer(job.attempt_number),
    attempt_lines INTEGER = job.attempt_lines.map(integer),
    attempt_host TEXT = attempt.map(|a| &a.host),
    attempt_started_ms INTEGER = attempt.map(|a| integer(a.started_ms)),
    attempt_ended_ms INTEGER = attempt.and_then(|a| a.ended_ms).map(integer),
    attempt_timeout_ms INTEGER = attempt.and_then(|a| a.timeout_ms).map(integer),
    attempt_last_output_ms INTEGER = attempt.and_then(|a| a.last_output_at).map(|at| integer(at.as_millis())),
    attempt_scratch_dir TEXT = attempt.and_then(|a| a.scratch_dir.as_ref()).and_then(|p| p.to_str()),
    attempt_written_bytes INTEGER = attempt.and_then(|a| a.usage.written_bytes).map(integer),
    attempt_memory_limit INTEGER = attempt.map(|a| integer(a.memory_limit)),
    attempt_container_count INTEGER = attempt.and_then(|a| a.usage.container_count).map(|n| integer(n as u64)),
    attempt_log_lines INTEGER = attempt.and_then(|a| a.log_lines).map(integer),
    attempt_overload_freeze INTEGER = attempt.is_some_and(|a| a.overload_freeze.is_some()),
    peak_memory_bytes INTEGER = attempt.map(peak_memory),
    peak_cpu_millis INTEGER = attempt.map(|a| integer(a.usage.peak_cpu_millis)),
    prior_running_ms INTEGER = integer(job.prior_running_ms),
    first_attempt INTEGER = job.attempt_number == 0 && job.run.started_ms.is_none(),
    meter_cpu_ms INTEGER = integer(job.meter.cpu_ms),
    meter_mem_mib_ms INTEGER = integer(job.meter.mem_mib_ms),
    metered INTEGER = job.meter.used_at_ms != 0,
}

fn stats_end(job: &Job) -> u64 {
    job.ended_ms
        .or_else(|| job.attempt.as_ref().and_then(|a| a.ended_ms))
        .unwrap_or(job.submitted_ms)
}

// Summary indexes retain their signed range.
fn summary_integer(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

// Ordinary values are SQLite integers. A larger unsigned value sorts after them, encoded as
// big-endian bytes so it neither rounds through REAL nor loses a sentinel or a saturated meter.
pub(super) fn integer(n: u64) -> Value {
    i64::try_from(n).map_or_else(|_| Value::Blob(n.to_be_bytes().into()), Value::Integer)
}

fn outcome_details(
    outcome: Option<&Outcome>,
) -> (Option<i32>, Option<&str>, Option<&wrq_runner::Pause>) {
    match outcome {
        Some(Outcome::Failed(code)) => (Some(*code), None, None),
        Some(Outcome::Error(error)) => (None, Some(error), None),
        Some(Outcome::Paused(pause)) => (None, None, Some(pause)),
        _ => (None, None, None),
    }
}

fn contact(contact: wrq_core::JobContact) -> (&'static str, Option<u64>) {
    use wrq_core::JobContact::{HostLost, LostContact, Running};
    match contact {
        Running => ("running", None),
        LostContact { since_ms } => ("lost_contact", Some(since_ms)),
        HostLost => ("host_lost", None),
    }
}

fn peak_memory(attempt: &crate::AttemptStatus) -> Value {
    integer(
        attempt
            .level_series
            .iter()
            .filter_map(|level| level.resources.memory_peak)
            .max()
            .unwrap_or(0)
            .max(attempt.usage.peak_memory),
    )
}

pub(super) fn write(db: &Connection, job: &Job) -> Result<()> {
    // Delete first so a replaced job cannot retain old ordered children.
    db.prepare_cached("DELETE FROM ended_jobs WHERE id=?")?
        .execute([&job.id])?;
    write_parent(db, job)?;
    db.prepare_cached("INSERT INTO ended_job_keys VALUES(?,?,?,?,?)")?
        .execute(params![
            job.id,
            integer(job.ended_ms.unwrap_or(job.submitted_ms)),
            job.source.worktree,
            integer(stats_end(job)),
            job.outcome.as_ref().map(http_views::outcome_counted),
        ])?;
    write_steps(db, job)?;
    write_series_containers(db, job)?;
    write_children(db, job)
}

fn write_steps(db: &Connection, job: &Job) -> Result<()> {
    if let Some(attempt) = &job.attempt {
        let mut insert = db.prepare_cached("INSERT INTO ended_job_steps VALUES(?,?,?,?,?,?)")?;
        for (position, step) in attempt.steps.iter().enumerate() {
            insert.execute(params![
                job.id,
                i64::try_from(position)?,
                integer(step.timestamp_ms),
                step.depth,
                step.name,
                step.status,
            ])?;
        }
    }
    Ok(())
}

fn write_series_containers(db: &Connection, job: &Job) -> Result<()> {
    if let Some(attempt) = &job.attempt {
        let mut insert =
            db.prepare_cached("INSERT INTO ended_job_series_containers VALUES(?,?,?,?,?,?,?,?)")?;
        for (position, sample) in attempt.series.iter().enumerate() {
            let position = i64::try_from(position)?;
            for (key, memory) in &sample.containers {
                insert.execute(params![
                    job.id,
                    position,
                    key,
                    integer(memory.anon_mib),
                    integer(memory.file_mib),
                    integer(memory.active_file_mib),
                    integer(memory.current_mib),
                    memory.container_name,
                ])?;
            }
        }
    }
    Ok(())
}

fn write_children(db: &Connection, job: &Job) -> Result<()> {
    write_attempts(db, job)?;
    write_references(db, job)?;
    write_lists(db, job)?;
    write_series(db, job)?;
    let mut args = db.prepare_cached("INSERT INTO ended_job_args VALUES(?,?,?)")?;
    for (position, value) in job.args.iter().enumerate() {
        args.execute(params![job.id, i64::try_from(position)?, value])?;
    }
    let mut wait = db.prepare_cached("INSERT INTO ended_job_waits VALUES(?,?,?,?,?)")?;
    for (position, span) in job.meter.waits.iter().enumerate() {
        wait.execute(params![
            job.id,
            i64::try_from(position)?,
            integer(span.from_ms),
            integer(span.to_ms),
            span.memory
        ])?;
    }
    Ok(())
}

fn write_attempts(db: &Connection, job: &Job) -> Result<()> {
    let mut insert =
        db.prepare_cached("INSERT INTO ended_job_attempts VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")?;
    for (position, end) in job.attempts.iter().enumerate() {
        let (signal, name) = match &end.signal {
            Signal::Named(name) => ("named", Some(name)),
            Signal::None => ("none", None),
            Signal::Unknown => ("unknown", None),
        };
        let reason = match end.reason {
            wrq_runner::EndReason::Exited => "exited",
            wrq_runner::EndReason::Cap => "cap",
            wrq_runner::EndReason::Paused => "paused",
            wrq_runner::EndReason::StoppedByWrq => "stopped_by_wrq",
            wrq_runner::EndReason::Cancelled => "cancelled",
            wrq_runner::EndReason::Recovered => "recovered",
        };
        insert.execute(params![
            job.id,
            i64::try_from(position)?,
            end.attempt,
            end.exit_code,
            signal,
            name,
            end.oom_killed,
            end.error,
            reason,
            integer(end.ran_s),
            end.started_at.map(|at| integer(at.as_millis())),
            end.ended_at.map(|at| integer(at.as_millis())),
            end.waited_s.map(integer)
        ])?;
    }
    Ok(())
}

fn write_references(db: &Connection, job: &Job) -> Result<()> {
    let mut insert =
        db.prepare_cached("INSERT INTO ended_job_references VALUES(?,?,?,?,?,?,?,?,?,?)")?;
    for (position, reference) in job.references.iter().enumerate() {
        let s = &reference.source;
        insert.execute(params![
            job.id,
            i64::try_from(position)?,
            s.worktree,
            reference.name,
            reference.submitted_ms.map(integer),
            s.project,
            s.agent,
            s.branch,
            s.repository,
            s.owner
        ])?;
    }
    Ok(())
}

fn write_lists(db: &Connection, job: &Job) -> Result<()> {
    let mut cpus = db.prepare_cached("INSERT INTO ended_job_cpu_ids VALUES(?,?,?)")?;
    for (position, cpu) in job.cpu_ids.iter().enumerate() {
        cpus.execute(params![job.id, i64::try_from(position)?, cpu])?;
    }
    let mut text = db.prepare_cached("INSERT INTO ended_job_text_items VALUES(?,?,?,?)")?;
    let diagnostics = job
        .attempt
        .as_ref()
        .map_or(&[][..], |a| a.diagnostics.as_slice());
    for (kind, items) in [
        ("platform", job.platforms.as_deref().unwrap_or_default()),
        ("privileged_service", job.privileged_services.as_slice()),
        ("diagnostic", diagnostics),
    ] {
        for (position, item) in items.iter().enumerate() {
            text.execute(params![job.id, kind, i64::try_from(position)?, item])?;
        }
    }
    Ok(())
}

fn write_series(db: &Connection, job: &Job) -> Result<()> {
    let Some(attempt) = &job.attempt else {
        return Ok(());
    };
    let history = attempt
        .cpu_history
        .points
        .iter()
        .enumerate()
        .map(|(i, &(ms, cpu))| ("history", i, ms, cpu, None));
    let detail = attempt.series.iter().enumerate().map(|(i, sample)| {
        (
            "detail",
            i,
            sample.timestamp_ms,
            sample.cpu_millis,
            Some(integer(sample.memory)),
        )
    });
    let mut insert = db.prepare_cached("INSERT INTO ended_job_cpu_series VALUES(?,?,?,?,?,?)")?;
    for (kind, position, ms, cpu, memory) in history.chain(detail) {
        insert.execute(params![
            job.id,
            kind,
            i64::try_from(position)?,
            integer(ms),
            integer(cpu),
            memory
        ])?;
    }
    Ok(())
}

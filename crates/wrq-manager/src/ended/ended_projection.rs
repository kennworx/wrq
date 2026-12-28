//! Typed facts for ended jobs. Config- and clock-dependent values remain read-time decisions.
//! Later schema pieces retain their own readiness checksums.

use crate::{history::RunTrack, http_views, EndedJobSummary, Job};
use anyhow::Result;
use rusqlite::{params, types::Value, Connection};
use wrq_core::JobFile;
use wrq_runner::{Outcome, Signal};

// Keep the schema and its bindings together: adding a column here always gives it a value.
macro_rules! parent_fields {
    (|$job:ident, $file:ident, $sha:ident| { $($setup:tt)* }
        $($column:ident $ty:ident = $value:expr,)*) => {
        pub(super) fn migrate(db: &Connection) -> Result<()> {
            db.execute_batch(concat!($("ALTER TABLE ended_jobs ADD COLUMN ",
                stringify!($column), " ", stringify!($ty), ";",)*
                include_str!("ended_projection.sql")))?;
            Ok(())
        }

        fn write_parent(db: &Connection, $job: &Job, $file: Option<&JobFile>,
                        summary: &EndedJobSummary, json: &str, $sha: &[u8]) -> Result<bool> {
            $($setup)*
            let updated = db.prepare_cached(concat!("UPDATE ended_jobs SET ",
                $(stringify!($column), "=?,",)*
                "tree=?,projection_v11_sha256=?,projection_sha256=?,project=?,name=?,kind=?,",
                "outcome=?,ended_ms=?,host=?,cpus=?,memory_bytes=?,branch=?,worktree=?,",
                "meter_used_at_ms=?,meter_noted_ms=?,projection_v12_sha256=? ",
                "WHERE id=? AND projection_v11_sha256 IS NULL AND json=?"))?
                // A PathBuf decoded from the saved JSON is already valid UTF-8. Keep its exact spelling.
                .execute(params![$($value,)* $job.tree.to_str(), $sha, $sha, summary.project, summary.name, summary.kind,
                    summary.outcome, summary_integer(summary.ended_ms), summary.host, summary.cpus,
                    summary.memory_bytes.map(summary_integer), summary.branch, summary.worktree,
                    integer($job.meter.used_at_ms), integer($job.meter.noted_ms), $sha, $job.id, json])?;
            Ok(updated != 0)
        }
    };
}

parent_fields! {
    |job, file, sha| {
        let container = file.and_then(|file| file.job(&job.name).ok());
        let tla = file.and_then(|file| file.tla(&job.name).ok().flatten());
        let quint = file.and_then(|file| file.quint(&job.name).ok().flatten());
        let attempt = job.attempt.as_ref();
        let grant = job.admitted.as_ref();
        let forge = job.forgejo.as_ref();
        let resume = job.resume.as_ref();
        let progress = job.progress.as_ref();
        let (exit, error, pause) = outcome_details(job.outcome.as_ref());
    }
    submitted_ms INTEGER = integer(job.submitted_ms),
    actual_ended_ms INTEGER = job.ended_ms.map(integer),
    cursor_ms INTEGER = integer(job.ended_ms.unwrap_or(job.submitted_ms)),
    stats_end_ms INTEGER = integer(job.ended_ms.or_else(|| attempt.and_then(|a| a.ended_ms)).unwrap_or(job.submitted_ms)),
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
    contact TEXT = contact(job.contact).0,
    contact_since_ms INTEGER = contact(job.contact).1.map(integer),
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
    attempt_last_output_ms INTEGER = attempt.and_then(|a| a.last_output_ms).map(integer),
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

// Schema 9 already caps overflowing unsigned quantities in its summary indexes.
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

pub(crate) fn write(
    db: &Connection,
    job: &Job,
    file: Option<&JobFile>,
    summary: &EndedJobSummary,
    json: &str,
    sha: &[u8],
    run: Option<&RunTrack>,
) -> Result<bool> {
    let older_written = if write_parent(db, job, file, summary, json, sha)? {
        write_children(db, job)?;
        true
    } else {
        write_meter(db, job, json, sha)?
    };
    let freeze_written = write_freeze(db, job, json, sha)?;
    let steps_written = write_steps(db, job, json, sha)?;
    let memory_written = write_series_memory(db, job, json, sha)?;
    let containers_written = write_series_containers(db, job, json, sha)?;
    let status_written = write_attempt_status(db, job, json, sha)?;
    let run_written = write_run(db, &job.id, json, sha, run)?;
    let checkpoint_written = write_checkpoint(db, job, json, sha)?;
    let resume_written = write_resume(db, job, json, sha)?;
    let receipt_written = write_source_receipt(db, job, json, sha)?;
    Ok(receipt_written
        || resume_written
        || checkpoint_written
        || run_written
        || status_written
        || containers_written
        || memory_written
        || steps_written
        || freeze_written
        || older_written)
}

// Like the earlier projections, this marker and its child rows commit together.
fn write_steps(db: &Connection, job: &Job, json: &str, sha: &[u8]) -> Result<bool> {
    let written = db
        .prepare_cached(
            "UPDATE ended_jobs SET projection_v14_sha256=?
             WHERE id=? AND json=? AND projection_v14_sha256 IS NULL
             AND projection_sha256 IS NOT NULL AND projection_v11_sha256 IS NOT NULL
             AND projection_v12_sha256 IS NOT NULL AND projection_v13_sha256 IS NOT NULL",
        )?
        .execute(params![sha, job.id, json])?;
    if written == 0 {
        return Ok(false);
    }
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
    Ok(true)
}

const MARK_SERIES_MEMORY: &str = "UPDATE ended_jobs SET projection_v15_sha256=?
     WHERE id=? AND json=? AND projection_v15_sha256 IS NULL
     AND projection_sha256 IS NOT NULL AND projection_v11_sha256 IS NOT NULL
     AND projection_v12_sha256 IS NOT NULL AND projection_v13_sha256 IS NOT NULL
     AND projection_v14_sha256 IS NOT NULL";
const UPDATE_SERIES_MEMORY: &str = "UPDATE ended_job_cpu_series SET memory=?
     WHERE job_id=? AND kind='detail' AND position=?";

// The base projection already owns the ordered rows and their cleanup on invalidation.
fn write_series_memory(db: &Connection, job: &Job, json: &str, sha: &[u8]) -> Result<bool> {
    let written = db
        .prepare_cached(MARK_SERIES_MEMORY)?
        .execute(params![sha, job.id, json])?;
    if written == 0 {
        return Ok(false);
    }
    if let Some(attempt) = &job.attempt {
        let mut update = db.prepare_cached(UPDATE_SERIES_MEMORY)?;
        for (position, sample) in attempt.series.iter().enumerate() {
            let position = i64::try_from(position)?;
            update.execute(params![integer(sample.memory), job.id, position])?;
        }
    }
    Ok(true)
}

const MARK_SERIES_CONTAINERS: &str = "UPDATE ended_jobs SET projection_v16_sha256=?
     WHERE id=? AND json=? AND projection_v16_sha256 IS NULL
     AND projection_v15_sha256 IS NOT NULL";

fn write_series_containers(db: &Connection, job: &Job, json: &str, sha: &[u8]) -> Result<bool> {
    let written = db
        .prepare_cached(MARK_SERIES_CONTAINERS)?
        .execute(params![sha, job.id, json])?;
    if written == 0 {
        return Ok(false);
    }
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
    Ok(true)
}

fn write_attempt_status(db: &Connection, job: &Job, json: &str, sha: &[u8]) -> Result<bool> {
    let attempt = job.attempt.as_ref();
    let written = db
        .prepare_cached(
            "UPDATE ended_jobs SET attempt_frozen=?,attempt_runner_instance=?,
             attempt_pause_requested=?,attempt_oom_reason=?,projection_v17_sha256=?
             WHERE id=? AND json=? AND projection_v17_sha256 IS NULL
             AND projection_v16_sha256 IS NOT NULL",
        )?
        .execute(params![
            attempt.map(|a| a.frozen),
            attempt.and_then(|a| a.runner_instance.as_deref()),
            attempt.map(|a| a.pause_requested),
            attempt.and_then(|a| a.oom_reason.as_deref()),
            sha,
            job.id,
            json,
        ])?;
    Ok(written != 0)
}

fn write_run(
    db: &Connection,
    id: &str,
    json: &str,
    sha: &[u8],
    run: Option<&RunTrack>,
) -> Result<bool> {
    // A NULL id preserves absence; an explicitly saved empty id is still text.
    let written = db
        .prepare_cached(
            "UPDATE ended_jobs SET run_id=?,run_started_ms=?,run_paused_ms=?,
             run_spec_hash=?,run_config_hash=?,projection_v18_sha256=?
             WHERE id=? AND json=? AND projection_v18_sha256 IS NULL
             AND projection_v17_sha256 IS NOT NULL",
        )?
        .execute(params![
            run.map(|r| &r.id),
            run.and_then(|r| r.started_ms).map(integer),
            run.map(|r| integer(r.paused_ms)),
            run.and_then(|r| r.spec_hash.as_deref()),
            run.and_then(|r| r.config_hash.as_deref()),
            sha,
            id,
            json,
        ])?;
    Ok(written != 0)
}

fn write_checkpoint(db: &Connection, job: &Job, json: &str, sha: &[u8]) -> Result<bool> {
    let checkpoint = job.checkpoint.as_ref();
    let written = db
        .prepare_cached(
            "UPDATE ended_jobs SET checkpoint_attempt=?,checkpoint_recovery_cpus=?,
             checkpoint_fingerprint=?,checkpoint_bytes=?,projection_v19_sha256=?
             WHERE id=? AND json=? AND projection_v19_sha256 IS NULL
             AND projection_v18_sha256 IS NOT NULL",
        )?
        .execute(params![
            checkpoint.map(|c| &c.attempt),
            checkpoint.map(|c| c.recovery.cpus),
            checkpoint.and_then(|c| c.recovery.fingerprint).map(integer),
            job.checkpoint_bytes.map(integer),
            sha,
            job.id,
            json,
        ])?;
    Ok(written != 0)
}

fn write_resume(db: &Connection, job: &Job, json: &str, sha: &[u8]) -> Result<bool> {
    let size = job.resume.as_ref().and_then(|r| r.size);
    let written = db
        .prepare_cached(
            "UPDATE ended_jobs SET has_resume=?,resume_size=?,projection_v20_sha256=?
             WHERE id=? AND json=? AND projection_v20_sha256 IS NULL
             AND projection_v19_sha256 IS NOT NULL",
        )?
        .execute(params![
            job.resume.is_some(),
            size.map(wrq_core::Size::name),
            sha,
            job.id,
            json
        ])?;
    Ok(written != 0)
}

fn write_source_receipt(db: &Connection, job: &Job, json: &str, sha: &[u8]) -> Result<bool> {
    let written = db
        .prepare_cached(
            "UPDATE ended_jobs SET archive_sha256=?,source_tree_sha256=?,projection_v21_sha256=?
             WHERE id=? AND json=? AND projection_v21_sha256 IS NULL
             AND projection_v20_sha256 IS NOT NULL",
        )?
        .execute(params![
            job.archive_sha256,
            job.source_tree_sha256,
            sha,
            job.id,
            json
        ])?;
    Ok(written != 0)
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

// A schema-11-ready row needs no rewrite of older facts or their children.
const UPDATE_METER: &str =
    "UPDATE ended_jobs SET meter_used_at_ms=?1,meter_noted_ms=?2,projection_v12_sha256=?3
     WHERE id=?4 AND json=?5 AND projection_v12_sha256 IS NULL
     AND projection_sha256 IS NOT NULL AND projection_v11_sha256 IS NOT NULL";

fn write_meter(db: &Connection, job: &Job, json: &str, sha: &[u8]) -> Result<bool> {
    let used_at = integer(job.meter.used_at_ms);
    let noted = integer(job.meter.noted_ms);
    let mut update = db.prepare_cached(UPDATE_METER)?;
    let written = update.execute(params![used_at, noted, sha, job.id, json])?;
    Ok(written != 0)
}

fn write_freeze(db: &Connection, job: &Job, json: &str, sha: &[u8]) -> Result<bool> {
    let clock = job
        .attempt
        .as_ref()
        .and_then(|a| a.overload_freeze.as_ref());
    let written = db
        .prepare_cached(
            "UPDATE ended_jobs SET freeze_since_ms=?,freeze_total_ms=?,freeze_last_unfreeze_ms=?,
         freeze_control_revision=?,projection_v13_sha256=?
         WHERE id=? AND json=? AND projection_v13_sha256 IS NULL
         AND projection_sha256 IS NOT NULL AND projection_v11_sha256 IS NOT NULL
         AND projection_v12_sha256 IS NOT NULL",
        )?
        .execute(params![
            clock.and_then(|f| f.since_ms).map(integer),
            clock.map(|f| integer(f.total_ms)),
            clock.and_then(|f| f.last_unfreeze_ms).map(integer),
            clock.and_then(|f| f.control_revision).map(integer),
            sha,
            job.id,
            json,
        ])?;
    Ok(written != 0)
}

fn write_attempts(db: &Connection, job: &Job) -> Result<()> {
    let mut attempts = job.attempts.clone();
    let mut legacy =
        db.prepare_cached("SELECT json FROM attempt_ends WHERE job=? ORDER BY attempt")?;
    for row in legacy.query_map([&job.id], |row| row.get::<_, String>(0))? {
        let end: wrq_runner::AttemptEnd = serde_json::from_str(&row?)?;
        if let Err(index) = attempts.binary_search_by_key(&end.attempt, |row| row.attempt) {
            attempts.insert(index, end);
        }
    }
    let mut insert =
        db.prepare_cached("INSERT INTO ended_job_attempts VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")?;
    for (position, end) in attempts.iter().enumerate() {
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
            end.started_at.map(integer),
            end.ended_at.map(integer),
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
        .map(|(i, &(ms, cpu))| ("history", i, ms, cpu));
    let detail = attempt
        .series
        .iter()
        .enumerate()
        .map(|(i, sample)| ("detail", i, sample.timestamp_ms, sample.cpu_millis));
    let mut insert = db.prepare_cached(
        "INSERT INTO ended_job_cpu_series(job_id,kind,position,timestamp_ms,cpu_millis)
         VALUES(?,?,?,?,?)",
    )?;
    for (kind, position, ms, cpu) in history.chain(detail) {
        let position = i64::try_from(position)?;
        insert.execute(params![job.id, kind, position, integer(ms), integer(cpu)])?;
    }
    Ok(())
}

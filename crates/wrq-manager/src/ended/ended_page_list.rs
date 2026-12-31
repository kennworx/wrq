//! Rebuild the page's compact ended record from schema 10, without selecting the payload.

use anyhow::{Context as _, Result};
use rusqlite::{Connection, Row};
use serde_json::Value;
use std::time::Duration;
use wrq_core::{JobId, JobKind, Ledger, MemoryCap, Size, UnixMillis};

use super::{forge_view, gib, job_notes, lease_expiry_note, CommonListRecord, ModelListFields};
use crate::{
    ended_client_list::{forge, source},
    ended_read::{text_items, unsigned},
    jobs::{ListSnapshot, ModelConfig},
};

pub(crate) fn read(
    db: &Connection,
    snapshot: &ListSnapshot,
    id: &str,
    now: u64,
) -> Result<CommonListRecord> {
    let mut select = db.prepare_cached(
        "SELECT name,kind,project,worktree,source_agent,branch,source_repository,source_owner,
         forge,forge_name,forge_repo_id,forge_run_id,forge_project,forge_commit,forge_run,forge_ref,
         forge_run_url,forge_title,forge_workflow_id,forge_actor,forge_event,forge_resolved_repository,
         outcome,exit_code,outcome_error,submitted_ms,actual_ended_ms,selected_host,host,priority,
         declared_priority,declared_cpus,declared_memory_bytes,admitted_cpus,admitted_memory_mib,
         admitted_cap_secs,pool_size,pool_lent,cpu_rounding,has_platforms,held,pause_requested,
         lease_expired,fault,image_build_warning,manager_note,expected,is_ci,ci_uses_registration_secret,
         model_spec,model_size,checkpoint_cpus,resume_memory_mib,resume_timeout_secs,written_bytes,
         attempt_number,attempt_started_ms,attempt_ended_ms,attempt_timeout_ms,attempt_memory_limit,
         attempt_container_count,attempt_log_lines,attempt_overload_freeze,archive_sha256,
         source_tree_sha256 FROM ended_jobs WHERE id=?1"
    )?;
    let mut rows = select.query([id])?;
    let row = rows.next()?.context("missing projected ended job")?;
    encode(db, row, snapshot, id, now)
}

struct DisplayFacts {
    kind: String,
    job_kind: JobKind,
    limits: Limits,
    model: Option<ModelListFields>,
    model_config: Option<ModelConfig>,
    selected_host: Option<String>,
    recorded_forge_name: Option<String>,
    forgejo: Option<Value>,
    note: Option<String>,
    cpu_ids: Vec<u32>,
}

fn display_facts(
    db: &Connection,
    row: &Row<'_>,
    snapshot: &ListSnapshot,
    id: &str,
    now: u64,
) -> Result<DisplayFacts> {
    let kind: String = row.get("kind")?;
    let job_kind = match kind.as_str() {
        "container" => JobKind::Container,
        "tla" => JobKind::Tla,
        "quint" => JobKind::Quint,
        _ => anyhow::bail!("invalid ended job kind: {kind}"),
    };
    let key = JobId::new(id);
    let selected_host: Option<String> = row.get("selected_host")?;
    let container_ledger = snapshot
        .selected_pool_ledger(selected_host.as_deref())
        .or_else(|| snapshot.pool.is_none().then_some(&snapshot.ledger));
    let grant_cpus: Option<u32> = row.get("admitted_cpus")?;
    let (limits, model, model_config) = match job_kind {
        JobKind::Container => (
            container_limits(row, snapshot, &key, container_ledger)?,
            None,
            None,
        ),
        JobKind::Tla | JobKind::Quint => model_limits(row, id, grant_cpus)?,
    };
    let forge = forge(row)?;
    let recorded_forge_name = forge.as_ref().and_then(|source| source.forge_name.clone());
    let freeze = freeze_note(
        row,
        snapshot,
        container_ledger,
        &key,
        recorded_forge_name.as_deref(),
        now,
    )?;
    let note = stored_note(db, row, id, freeze.as_deref())?;
    let cpu_ids = cpu_ids(db, id)?;
    Ok(DisplayFacts {
        kind,
        job_kind,
        limits,
        model,
        model_config,
        selected_host,
        recorded_forge_name,
        forgejo: forge.as_ref().map(forge_view),
        note,
        cpu_ids,
    })
}

fn source_receipt(row: &Row<'_>) -> Result<(Option<String>, Option<String>)> {
    Ok((row.get("archive_sha256")?, row.get("source_tree_sha256")?))
}

fn encode(
    db: &Connection,
    row: &Row<'_>,
    snapshot: &ListSnapshot,
    id: &str,
    now: u64,
) -> Result<CommonListRecord> {
    let DisplayFacts {
        kind,
        job_kind,
        limits,
        model,
        model_config,
        selected_host,
        recorded_forge_name,
        forgejo,
        note,
        cpu_ids,
    } = display_facts(db, row, snapshot, id, now)?;
    let attempt_start = unsigned(row, "attempt_started_ms")?.map(UnixMillis::from_millis);
    let attempt_end = unsigned(row, "attempt_ended_ms")?.map(UnixMillis::from_millis);
    let counted = unsigned(row, "attempt_log_lines")?;
    let attempt = unsigned(row, "attempt_number")?.context("missing attempt number")?;
    let platforms = row
        .get::<_, bool>("has_platforms")?
        .then(|| text_items(db, id, "platform"))
        .transpose()?;
    let (archive_sha256, source_tree_sha256) = source_receipt(row)?;
    Ok(CommonListRecord {
        id: id.to_owned(),
        name: row.get("name")?,
        kind,
        state: "ended".into(),
        hold: row.get("held")?,
        pause_requested: row.get("pause_requested")?,
        stopping_s: None,
        build_waiting: None,
        pause: Value::Null,
        next_steps: None,
        outcome: row.get("outcome")?,
        priority: row
            .get::<_, Option<i32>>("priority")?
            .or(row.get("declared_priority")?)
            .unwrap_or(job_kind.default_priority()),
        source: source(row)?,
        forgejo,
        recorded_forge_name,
        host: None,
        cpus: limits.cpus,
        platforms,
        cpu_ids,
        cpu_series: Vec::new(),
        cpu_reading_reason: None,
        cpu_reading_partial: false,
        cleaning_up: false,
        pool_size: row.get("pool_size")?,
        pool_lent: row.get::<_, Option<bool>>("pool_lent")?.unwrap_or_default(),
        mem_gib: gib(limits.memory),
        written_bytes: unsigned(row, "written_bytes")?,
        memory_note: limits.note,
        cpu_rounding: row.get("cpu_rounding")?,
        queued_s_ago: 0,
        cap_s: limits.cap,
        enforced_cap_s: None,
        observed_cap_s: unsigned(row, "attempt_timeout_ms")?
            .map(|ms| Duration::from_millis(ms).as_secs()),
        lines: counted.unwrap_or_default(),
        live: false,
        container_count: unsigned(row, "attempt_container_count")?
            .map(usize::try_from)
            .transpose()?,
        exit_code: row.get("exit_code")?,
        expected: row.get("expected")?,
        note,
        submitted_at: wrq_core::UnixMillis::from_millis(
            unsigned(row, "submitted_ms")?.context("missing submission time")?,
        ),
        ended_ms: unsigned(row, "actual_ended_ms")?.or(attempt_end.map(UnixMillis::as_millis)),
        archive_sha256,
        source_tree_sha256,
        model,
        attempt_times: attempt_start.map(|start| (start, attempt_end)),
        unstarted_container_memory: limits.unstarted,
        selected_host,
        display_host: row.get("host")?,
        model_config,
        stopping_at: None,
        cap_running: None,
        log: counted
            .is_none()
            .then_some((attempt, attempt_start.is_some())),
        detail: None,
    })
}

fn stored_note(
    db: &Connection,
    row: &Row<'_>,
    id: &str,
    freeze: Option<&str>,
) -> Result<Option<String>> {
    Ok(job_notes(
        [
            row.get_ref("outcome_error")?.as_str_or_null()?,
            lease_expiry_note(row.get("lease_expired")?),
            row.get_ref("fault")?.as_str_or_null()?,
            row.get_ref("image_build_warning")?.as_str_or_null()?,
            row.get_ref("manager_note")?.as_str_or_null()?,
            freeze,
        ],
        &text_items(db, id, "diagnostic")?,
    ))
}

fn cpu_ids(db: &Connection, id: &str) -> Result<Vec<u32>> {
    let mut select =
        db.prepare_cached("SELECT cpu_id FROM ended_job_cpu_ids WHERE job_id=? ORDER BY position")?;
    let rows = select.query_map([id], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

struct Limits {
    cpus: u32,
    memory: u64,
    unstarted: Option<u64>,
    cap: Option<u64>,
    note: Option<String>,
}

fn container_limits(
    row: &Row<'_>,
    snapshot: &ListSnapshot,
    id: &JobId,
    ledger: Option<&Ledger>,
) -> Result<Limits> {
    let declared = unsigned(row, "declared_memory_bytes")?.context("missing declared memory")?;
    let attempt = unsigned(row, "attempt_memory_limit")?;
    let admitted = unsigned(row, "admitted_memory_mib")?;
    let pool_size: Option<u32> = row.get("pool_size")?;
    let declared_mib = declared.div_ceil(1 << 20);
    let queued_tmpfs = snapshot.pool.as_ref().map_or_else(
        || snapshot.ledger.queued_tmpfs_memory_mib(id),
        |pool| pool.queued_tmpfs_memory_mib(id),
    );
    let cap = if let Some(cap_mib) = attempt.map(|bytes| bytes.div_ceil(1 << 20)).or(admitted) {
        (declared_mib > cap_mib).then_some(MemoryCap {
            declared_mib,
            cap_mib,
            pool_alternative_mib: None,
            exclusive_cpu: admitted.map(|_| pool_size.is_none()),
        })
    } else if queued_tmpfs.is_none() {
        ledger.and_then(|ledger| ledger.preview_container_cap(id, declared_mib))
    } else {
        None
    };
    let memory = attempt
        .filter(|&bytes| bytes != 0)
        .or_else(|| {
            admitted
                .or(queued_tmpfs)
                .map(|mib| mib.saturating_mul(1 << 20))
        })
        .unwrap_or_else(|| cap.map_or(declared, |cap| cap.cap_mib << 20));
    Ok(Limits {
        cpus: row.get("declared_cpus")?,
        memory,
        unstarted: (attempt.is_none() && admitted.is_none() && queued_tmpfs.is_none())
            .then_some(declared),
        cap: None,
        note: cap.map(|cap| cap.to_string()),
    })
}

fn model_limits(
    row: &Row<'_>,
    id: &str,
    grant_cpus: Option<u32>,
) -> Result<(Limits, Option<ModelListFields>, Option<ModelConfig>)> {
    let name: String = row.get("model_size")?;
    let size = Size::ALL
        .into_iter()
        .find(|size| size.name() == name)
        .context("invalid model size")?;
    let checkpoint_cpus: Option<u32> = row.get("checkpoint_cpus")?;
    let model_config = if grant_cpus.is_none() {
        Some(ModelConfig {
            size,
            checkpoint_cpus,
            memory_mib: unsigned(row, "resume_memory_mib")?,
            timeout_secs: unsigned(row, "resume_timeout_secs")?,
        })
    } else {
        None
    };
    // The shared renderer fills unadmitted figures from the current config.
    let (memory, cap, note) = if grant_cpus.is_some() {
        (
            unsigned(row, "admitted_memory_mib")?
                .context("missing admitted memory")?
                .saturating_mul(1 << 20),
            unsigned(row, "admitted_cap_secs")?,
            None,
        )
    } else {
        (
            0,
            None,
            unsigned(row, "attempt_started_ms")?
                .map(|_| "not recorded at admission; shown from the current config".into()),
        )
    };
    let cpus = grant_cpus.unwrap_or_default();
    Ok((
        Limits {
            cpus,
            memory,
            unstarted: None,
            cap,
            note,
        },
        Some(ModelListFields {
            spec: row.get("model_spec")?,
            size: name,
            cache_id: id.to_owned(),
            workers: checkpoint_cpus.unwrap_or(cpus),
            checkpoint_workers: checkpoint_cpus,
        }),
        model_config,
    ))
}

fn freeze_note(
    row: &Row<'_>,
    snapshot: &ListSnapshot,
    ledger: Option<&Ledger>,
    id: &JobId,
    forge: Option<&str>,
    now: u64,
) -> Result<Option<String>> {
    use std::fmt::Write as _;
    let Some(ledger) = ledger else {
        return Ok(None);
    };
    let mut note = ledger.load_freeze_reason(id, now).unwrap_or_default();
    if row.get::<_, bool>("is_ci")?
        && (!note.is_empty() || row.get::<_, bool>("attempt_overload_freeze")?)
    {
        let cap = if row.get::<_, bool>("ci_uses_registration_secret")? {
            let config = crate::forge_adapter::Forgejo::ci_host_config(
                snapshot.pool.as_ref(),
                &snapshot.ledger,
            );
            config.and_then(|(config, _)| {
                let name = forge
                    .or_else(|| snapshot.legacy_ci.name())
                    .or_else(|| crate::forge_adapter::single_forge_name(config))?;
                config
                    .forges
                    .get(name)
                    .map(|forge| forge.freeze_cap_secs().get())
            })
        } else {
            None
        }
        .unwrap_or_else(|| ledger.config().ci_freeze_cap_secs_for(forge));
        if !note.is_empty() {
            note.push_str("; ");
        }
        let forge_label = match row.get::<_, Option<String>>("forge")?.as_deref() {
            Some("github") => "GitHub's",
            Some("gitlab") => "GitLab's",
            Some("gitea") => "Gitea's",
            _ => "Forgejo's",
        };
        write!(
            note,
            "CI load freeze limited to {cap} s per attempt; {forge_label} timeout keeps running"
        )?;
    }
    Ok((!note.is_empty()).then_some(note))
}

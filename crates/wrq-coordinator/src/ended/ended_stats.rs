//! Stats uses the published job view for live and dirty records and one SQLite read
//! snapshot for both ready and pending ended records.

use super::{cpu_count, CiProjects, CiSource, Finished, StatsChoices, StatsInput, Window};
use crate::{ended_read, http_views::gib, jobs::ListSnapshot, meter::Wait, Job, State};
use anyhow::{Context as _, Result};
use rusqlite::{Connection, Row};
use std::{collections::BTreeSet, time::Duration};
use wrq_core::Size;

const READY: &str = "SELECT e.id,kind,name,project,forge,forge_name,forge_repo_id,forge_project,
    forge_resolved_repository,submitted_ms,k.stats_end_ms,k.counted_outcome,model_size,
    declared_cpus,declared_memory_bytes,selected_host,admitted_cpus,admitted_memory_mib,
    admitted_cap_secs,checkpoint_cpus,resume_memory_mib,attempt_started_ms,attempt_ended_ms,
    attempt_memory_limit,peak_memory_bytes,peak_cpu_millis,prior_running_ms,first_attempt,
    metered,meter_cpu_ms,meter_mem_mib_ms
    FROM ended_job_keys k CROSS JOIN ended_jobs e ON e.id=k.job_id WHERE k.cursor_ms IS NOT NULL";

struct Member {
    submitted: u64,
    kind: Option<String>,
    project: String,
    ci: Option<CiSource>,
    finished: Option<Finished>,
}

impl Member {
    fn legacy(state: &State, job: &Job, host: &str, kind: Option<String>) -> Result<Self> {
        Ok(Self {
            submitted: job.submitted_ms,
            kind,
            project: job.source.project.clone(),
            ci: job.forgejo.as_ref().map(CiSource::from),
            finished: Finished::of(state, job, host)?,
        })
    }

    fn typed(snapshot: &ListSnapshot, row: &Row<'_>, since: u64) -> Result<Self> {
        let submitted = required(row, "submitted_ms")?;
        let kind: String = row.get("kind")?;
        Ok(Self {
            submitted,
            finished: finished(snapshot, row, since, submitted, &kind)?,
            kind: (kind != "unknown").then_some(kind),
            project: row.get("project")?,
            ci: ci_source(row)?,
        })
    }
}

fn required(row: &Row<'_>, column: &str) -> Result<u64> {
    ended_read::unsigned(row, column)?.with_context(|| format!("missing Stats column {column}"))
}

fn ci_source(row: &Row<'_>) -> Result<Option<CiSource>> {
    let Some(forge) = row.get("forge")? else {
        return Ok(None);
    };
    Ok(Some(CiSource {
        forge,
        forge_name: row.get("forge_name")?,
        repo_id: required(row, "forge_repo_id")?,
        project: row.get("forge_project")?,
        resolved: row.get("forge_resolved_repository")?,
    }))
}

fn model_limits(
    snapshot: &ListSnapshot,
    row: &Row<'_>,
    size: Size,
) -> Result<(u32, u64, Option<u64>)> {
    if let Some(cpus) = row.get("admitted_cpus")? {
        return Ok((
            cpus,
            required(row, "admitted_memory_mib")?,
            ended_read::unsigned(row, "admitted_cap_secs")?,
        ));
    }
    let host: Option<String> = row.get("selected_host")?;
    let ledger = snapshot
        .selected_pool_ledger(host.as_deref())
        .unwrap_or(&snapshot.ledger);
    let config = ledger.config().size(size);
    Ok((
        row.get::<_, Option<u32>>("checkpoint_cpus")?
            .unwrap_or(config.cpus),
        ended_read::unsigned(row, "resume_memory_mib")?.unwrap_or(config.memory_mib),
        Some(config.time_cap_secs),
    ))
}

fn declaration(
    snapshot: &ListSnapshot,
    row: &Row<'_>,
    kind: &str,
) -> Result<(String, u32, u64, Option<u64>)> {
    if kind == "container" {
        let declared = required(row, "declared_memory_bytes")?;
        // Match the recorded cap, not the page's display of the exact attempt bytes.
        let cap_mib = required(row, "attempt_memory_limit")?.div_ceil(1 << 20);
        let memory = if cap_mib < declared.div_ceil(1 << 20) {
            cap_mib << 20
        } else {
            declared
        };
        return Ok((kind.into(), row.get("declared_cpus")?, memory, None));
    }
    let name: String = row
        .get::<_, Option<String>>("model_size")?
        .context("missing Stats model size")?;
    let size = Size::ALL
        .into_iter()
        .find(|size| size.name() == name)
        .context("invalid Stats model size")?;
    let (cpus, memory, cap) = model_limits(snapshot, row, size)?;
    Ok((name, cpus, memory.saturating_mul(1 << 20), cap))
}

fn finished(
    snapshot: &ListSnapshot,
    row: &Row<'_>,
    since: u64,
    submitted: u64,
    kind: &str,
) -> Result<Option<Finished>> {
    let Some(started) = ended_read::unsigned(row, "attempt_started_ms")? else {
        return Ok(None);
    };
    let Some(outcome) = row.get("counted_outcome")? else {
        return Ok(None);
    };
    // The legacy reader validates every retained run before filtering by time.
    anyhow::ensure!(
        kind != "unknown",
        "invalid saved declaration for ended job {}",
        row.get_ref("id")?.as_str()?
    );
    let ended = required(row, "stats_end_ms")?;
    if ended < since {
        return Ok(None);
    }
    let (size, cpus, memory, cap_s) = declaration(snapshot, row, kind)?;
    let seconds = |ms| Duration::from_millis(ms).as_secs_f64();
    let stopped = ended_read::unsigned(row, "attempt_ended_ms")?.unwrap_or(started);
    Ok(Some(Finished {
        id: row.get("id")?,
        name: row.get("name")?,
        kind: kind.into(),
        size,
        project: row.get("project")?,
        forge_name: None,
        outcome,
        ended_ms: ended,
        declared_gib: gib(memory),
        cpus,
        cap_s,
        peak_gib: gib(required(row, "peak_memory_bytes")?),
        peak_cpus: seconds(required(row, "peak_cpu_millis")?),
        running_s: seconds(
            required(row, "prior_running_ms")?.saturating_add(stopped.saturating_sub(started)),
        ),
        wait_s: row
            .get::<_, bool>("first_attempt")?
            .then(|| seconds(started.saturating_sub(submitted))),
        metered: row.get("metered")?,
        used_cpu_s: seconds(required(row, "meter_cpu_ms")?),
        used_gib_s: seconds(required(row, "meter_mem_mib_ms")?) / 1024.0,
    }))
}

/// Read the input and choices together so neither can observe a different backfill state.
pub(crate) fn read(
    db: &Connection,
    snapshot: &ListSnapshot,
    window: Window,
    now: u64,
) -> Result<(StatsInput, StatsChoices)> {
    let tx = db.unchecked_transaction()?;
    let state = snapshot.page_state();
    let since = window.since(now);
    let mut members = Vec::new();
    let mut waits = Vec::new();
    let mut shadowed = BTreeSet::new();
    for job in snapshot.http_jobs() {
        shadowed.insert(job.id.as_str());
        let kind = snapshot
            .jobs
            .get(&job.id)
            .and_then(|record| record.as_ref().as_ref().ok())
            .map(|record| record.kind.clone());
        members.push(Member::legacy(&state, job, &snapshot.host, kind)?);
        waits.extend(job.meter.waits.iter().cloned());
    }
    for id in ended_read::pending(&tx)? {
        if !shadowed.contains(id.as_str()) {
            let job = ended_read::legacy(&tx, &id)?;
            let kind = wrq_core::JobFile::parse_saved(&job.job_file)
                .and_then(|file| file.kind(&job.name))
                .ok()
                .map(|kind| kind.as_str().into());
            members.push(Member::legacy(&state, &job, &snapshot.host, kind)?);
            waits.extend(job.meter.waits);
        }
    }
    read_ready(&tx, snapshot, since, &shadowed, &mut members)?;
    read_waits(&tx, since, &shadowed, &mut waits)?;
    tx.commit()?;
    Ok(assemble(
        snapshot,
        members,
        waits,
        cpu_count(&state),
        since,
        now,
    ))
}

fn read_ready(
    db: &Connection,
    snapshot: &ListSnapshot,
    since: u64,
    shadowed: &BTreeSet<&str>,
    members: &mut Vec<Member>,
) -> Result<()> {
    let mut select = db.prepare_cached(READY)?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        if !shadowed.contains(row.get_ref("id")?.as_str()?) {
            members.push(Member::typed(snapshot, row, since)?);
        }
    }
    Ok(())
}

fn read_waits(
    db: &Connection,
    since: u64,
    shadowed: &BTreeSet<&str>,
    waits: &mut Vec<Wait>,
) -> Result<()> {
    let mut select = db.prepare_cached("SELECT w.job_id,from_ms,to_ms,memory FROM ended_job_waits w
         CROSS JOIN ended_job_keys k ON k.job_id=w.job_id WHERE w.to_ms>? AND k.cursor_ms IS NOT NULL")?;
    let mut rows = select.query([crate::ended_projection::integer(since)])?;
    while let Some(row) = rows.next()? {
        if !shadowed.contains(row.get_ref("job_id")?.as_str()?) {
            waits.push(Wait {
                from_ms: required(row, "from_ms")?,
                to_ms: required(row, "to_ms")?,
                memory: row.get("memory")?,
            });
        }
    }
    Ok(())
}

fn assemble(
    snapshot: &ListSnapshot,
    mut members: Vec<Member>,
    waits: Vec<Wait>,
    cpus: usize,
    since: u64,
    now: u64,
) -> (StatsInput, StatsChoices) {
    let forges = &snapshot.forge_names;
    let sources: Vec<_> = members.iter_mut().map(|row| row.ci.take()).collect();
    let ci = CiProjects::collect(
        forges,
        members
            .iter()
            .zip(&sources)
            .filter_map(|(row, source)| Some((row.submitted, source.as_ref()?))),
    );
    let mut choices = StatsChoices::default();
    let mut in_window = Vec::new();
    let mut first = None;
    // Keep the same ordering as the old job map for ties and floating-point totals.
    for (row, source) in members.into_iter().zip(&sources) {
        first = Some(first.map_or(row.submitted, |ms: u64| ms.min(row.submitted)));
        let project = source
            .as_ref()
            .map_or_else(|| row.project, |source| ci.project(source));
        if let Some(kind) = row.kind {
            choices.insert(project.clone(), kind);
        }
        if let Some(mut run) = row.finished.filter(|run| run.ended_ms >= since) {
            run.project = project;
            run.forge_name = source
                .as_ref()
                .and_then(|source| forges.visible(source.forge_name.as_deref(), false))
                .map(str::to_owned);
            in_window.push(run);
        }
    }
    in_window.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    (
        StatsInput {
            in_window,
            waits,
            first: first.unwrap_or(now),
            cpus,
            now,
        },
        choices,
    )
}

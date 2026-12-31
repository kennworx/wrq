//! Replace an attempt's facts and child collections within the caller's write transaction.
//! The parent metadata remains live for incremental log writes.

use super::{
    end_reason, path_text, pause_kind, placement, size, stamp, Table, Unsigned, BUILT_IMAGES,
    CLEANUP, CLEANUP_CONTAINERS, CLEANUP_VOLUMES, CPU_IDS, CURSORS, DEVICES, DIAGNOSTICS, END, ENV,
    FACTS, GENERATIONS, IDENTITIES, LEVELS, MEMORY, OUTCOMES, OUTPUTS, PLATFORMS, PRESSURE,
    RUNNING_IDS, SAMPLES, SEEN, STEPS, SUPERVISOR, SUPERVISOR_ERRORS, USAGE_WRITES, WRITES,
};
use crate::{
    model::{Attempt, Outcome, Signal},
    LevelRecord, RunnerFact,
};
use rusqlite::{params, Connection};
use wrq_core::Expectation;

fn write_list<T>(
    db: &Connection,
    id: &str,
    table: &Table,
    items: &[T],
    write: impl Fn(&Table, &Connection, &str, Unsigned, &T) -> rusqlite::Result<()>,
) -> rusqlite::Result<()> {
    for (idx, item) in items.iter().enumerate() {
        write(table, db, id, size(idx), item)?;
    }
    Ok(())
}

fn write_texts(db: &Connection, id: &str, table: &Table, items: &[String]) -> rusqlite::Result<()> {
    write_list(db, id, table, items, |table, db, id, idx, item| {
        table.put(db, params![id, idx, item])
    })
}

pub(in super::super) fn write(db: &Connection, a: &Attempt) -> rusqlite::Result<()> {
    db.execute("DELETE FROM attempt_facts WHERE attempt_id = ?1", [&a.id])?;
    write_facts(db, a)?;
    write_outcomes(db, a)?;
    write_supervisor(db, a)?;
    write_containers(db, a)?;
    write_usage(db, a)?;
    write_log_positions(db, a)
}

fn write_facts(db: &Connection, a: &Attempt) -> rusqlite::Result<()> {
    let id = a.id.as_str();
    let claim = a.prepared_claim.as_ref();
    let task = a.forgejo_task.as_ref();
    let checkpoint = a.checkpoint.as_ref();
    let (expectation, property) = match a.expectation.as_ref() {
        None => (None, None),
        Some(Expectation::Pass) => (Some("Pass"), None),
        Some(Expectation::Fail(property)) => (Some("Fail"), Some(property)),
    };
    let usage = &a.usage;
    let freeze = &a.overload_freeze;
    FACTS.put(
        db,
        params![
            id,
            a.host,
            a.project_name,
            a.scratch_dir.as_deref().map(path_text).transpose()?,
            path_text(&a.tree)?,
            path_text(&a.compose)?,
            a.service,
            a.main_container_id,
            a.main_container_name,
            a.source_project,
            a.source_worktree,
            a.launched_in_tests_pool,
            Unsigned(a.memory_limit),
            a.placement_preparation.map(placement::encode),
            a.placement_prepare_until_ms.map(stamp),
            Unsigned(a.started_ms),
            a.ended_ms.map(Unsigned),
            Unsigned(a.timeout_ms),
            a.boot_id,
            a.cap_stop_requested_ms.map(stamp),
            a.sent_stop_signal,
            a.frozen,
            freeze.since_ms.map(Unsigned),
            Unsigned(freeze.total_ms),
            freeze.last_unfreeze_ms.map(Unsigned),
            freeze.control_revision.map(Unsigned),
            freeze.observed_elapsed_ms.map(Unsigned),
            a.freeze_intent.map(|intent| intent.frozen),
            a.freeze_intent.map(|intent| stamp(intent.at_ms)),
            a.pause_requested,
            a.runner_stopped,
            a.oom_reason,
            claim.map(|c| &c.instance),
            claim.map(|c| Unsigned(c.number)),
            a.prepared_create_settled,
            a.written_bytes.map(Unsigned),
            a.log_bytes.map(Unsigned),
            a.last_output_ms.map(Unsigned),
            a.truncated_lines.map(Unsigned),
            Unsigned(a.next_log_sequence),
            Unsigned(a.omitted),
            task.map(|(id, _)| Unsigned(*id)),
            task.map(|(_, repo)| repo),
            checkpoint.map(|c| &c.attempt),
            checkpoint.map(|c| c.recovery.cpus),
            checkpoint.and_then(|c| c.recovery.fingerprint.map(Unsigned)),
            a.checkpoint_bytes.map(Unsigned),
            expectation,
            property,
            a.platforms.is_some(),
            a.container_identities.is_some(),
            usage.running_container_ids.is_some(),
            Unsigned(usage.cpu_millis),
            usage.cpu_sampled_at_ms.map(Unsigned),
            usage.cpu_reading_reason,
            usage.cpu_reading_partial,
            Unsigned(usage.peak_cpu_millis),
            Unsigned(usage.memory),
            Unsigned(usage.peak_memory),
            usage.written_bytes.map(Unsigned),
            usage.container_count.map(size),
        ],
    )
}

fn write_outcomes(db: &Connection, a: &Attempt) -> rusqlite::Result<()> {
    let id = a.id.as_str();
    if let Some(end) = &a.end {
        let (kind, name) = match &end.signal {
            Signal::None => ("None", None),
            Signal::Unknown => ("Unknown", None),
            Signal::Named(name) => ("Named", Some(name)),
        };
        END.put(
            db,
            params![
                id,
                end.attempt,
                end.exit_code,
                kind,
                name,
                end.oom_killed,
                end.error,
                end_reason::encode(end.reason),
                Unsigned(end.ran_s),
                end.started_at.map(stamp),
                end.ended_at.map(stamp),
                end.waited_s.map(Unsigned)
            ],
        )?;
    }
    for (slot, outcome) in [(0, a.outcome.as_ref()), (1, a.stop_reason.as_ref())] {
        if let Some(outcome) = outcome {
            let (kind, code, text, pause) = match outcome {
                Outcome::Passed => ("Passed", None, None, None),
                Outcome::Unexpected => ("Unexpected", None, None, None),
                Outcome::Failed(code) => ("Failed", Some(*code), None, None),
                Outcome::Oom => ("Oom", None, None, None),
                Outcome::Timeout => ("Timeout", None, None, None),
                Outcome::Cancelled => ("Cancelled", None, None, None),
                Outcome::Paused(pause) => (
                    "Paused",
                    None,
                    Some(&pause.text),
                    Some(pause_kind::encode(pause.kind)),
                ),
                Outcome::Error(error) => ("Error", None, Some(error), None),
            };
            OUTCOMES.put(db, params![id, slot, kind, code, text, pause])?;
        }
    }
    Ok(())
}

fn write_supervisor(db: &Connection, a: &Attempt) -> rusqlite::Result<()> {
    let id = a.id.as_str();
    if let Some(facts) = &a.facts {
        let probe = facts.tla.probe.as_ref();
        let counts = facts.tla.counts;
        SUPERVISOR.put(
            db,
            params![
                id,
                facts.output_truncated,
                facts.exit_status,
                facts.signal,
                Unsigned(facts.elapsed_ms),
                facts.cap_exhausted,
                facts.cap_reason,
                facts.pause_kind.map(pause_kind::encode),
                facts.simulate_capped,
                probe.map(|p| Unsigned(p.queue_percent)),
                probe.and_then(|p| p.growth_percent.map(Unsigned)),
                probe.map(|p| p.expanding),
                counts.map(|c| Unsigned(c.depth)),
                counts.map(|c| Unsigned(c.generated)),
                counts.map(|c| Unsigned(c.distinct)),
                counts.map(|c| Unsigned(c.queue)),
                facts.tla.out_of_memory,
                facts.tla.checkpoint.as_deref().map(path_text).transpose()?,
            ],
        )?;
        write_texts(db, id, &SUPERVISOR_ERRORS, &facts.tla.errors)?;
    }
    for (idx, RunnerFact::Level { sequence, record }) in a.level_facts.iter().enumerate() {
        write_level(db, id, false, idx, Some(*sequence), record)?;
    }
    for (idx, record) in a.level_series.iter().enumerate() {
        write_level(db, id, true, idx, None, record)?;
    }
    Ok(())
}

fn write_containers(db: &Connection, a: &Attempt) -> rusqlite::Result<()> {
    let id = a.id.as_str();
    if let Some(cleanup) = &a.forgejo_cleanup {
        CLEANUP.put(
            db,
            params![
                id,
                cleanup.prepared,
                cleanup.reported,
                cleanup.claim_refused,
                cleanup.no_task_reported
            ],
        )?;
        write_texts(db, id, &CLEANUP_CONTAINERS, &cleanup.containers)?;
        write_list(
            db,
            id,
            &CLEANUP_VOLUMES,
            &cleanup.volumes,
            |table, db, id, idx, v| {
                table.put(
                    db,
                    params![
                        id,
                        idx,
                        v.name,
                        v.created_at,
                        v.container,
                        v.removable,
                        v.removed
                    ],
                )
            },
        )?;
    }
    if let Some(platforms) = &a.platforms {
        write_texts(db, id, &PLATFORMS, platforms)?;
    }
    for (name, value) in a.env.values() {
        ENV.put(db, params![id, name, value])?;
    }
    if let Some(identities) = &a.container_identities {
        write_list(
            db,
            id,
            &IDENTITIES,
            identities,
            |table, db, id, idx, identity| {
                table.put(db, params![id, idx, identity.id, identity.name])
            },
        )?;
    }
    write_list(db, id, &CPU_IDS, &a.cpu_ids, |table, db, id, idx, cpu| {
        table.put(db, params![id, idx, cpu])
    })?;
    write_list(db, id, &OUTPUTS, &a.outputs, |table, db, id, idx, path| {
        table.put(db, params![id, idx, path_text(path)?])
    })?;
    write_texts(db, id, &BUILT_IMAGES, &a.built_images)
}

fn write_usage(db: &Connection, a: &Attempt) -> rusqlite::Result<()> {
    let id = a.id.as_str();
    let usage = &a.usage;
    for (container, counters) in &a.write_counters.0 {
        WRITES.put(db, params![id, container, counters.name])?;
        for (device, bytes) in &counters.devices {
            DEVICES.put(db, params![id, container, device, Unsigned(*bytes)])?;
        }
    }
    for (name, bytes) in &usage.container_written_bytes {
        USAGE_WRITES.put(db, params![id, name, Unsigned(*bytes)])?;
    }
    for (idx, sample) in usage.samples.iter().enumerate() {
        SAMPLES.put(
            db,
            params![
                id,
                size(idx),
                sample.container_id,
                sample.job_id,
                sample.service,
                sample.kind,
                sample.pool,
                Unsigned(sample.ts_ms),
                Unsigned(sample.cpu_usage),
                Unsigned(sample.memory_usage),
                sample.usage_usec.map(Unsigned),
                sample.throttled_usec.map(Unsigned),
                sample.cpu_pressure_usec.map(Unsigned),
                sample.memory_peak.map(Unsigned),
                sample.cpu_max.map(Unsigned),
                sample.memory_max.map(Unsigned),
                sample.reading_count.map(Unsigned),
                sample.interval_ms.map(Unsigned),
                sample.final_sample,
            ],
        )?;
        for (pressure_idx, pressure) in sample.host_cpu_pressure.iter().enumerate() {
            PRESSURE.put(
                db,
                params![
                    id,
                    size(idx),
                    size(pressure_idx),
                    Unsigned(pressure.start_ms),
                    Unsigned(pressure.end_ms),
                    pressure.share_ppm
                ],
            )?;
        }
    }
    if let Some(containers) = &usage.running_container_ids {
        write_texts(db, id, &RUNNING_IDS, containers)?;
    }
    for (name, memory) in &usage.containers {
        MEMORY.put(
            db,
            params![
                id,
                name,
                Unsigned(memory.anon_mib),
                Unsigned(memory.file_mib),
                Unsigned(memory.active_file_mib),
                Unsigned(memory.current_mib),
                memory.container_name
            ],
        )?;
    }
    Ok(())
}

fn write_log_positions(db: &Connection, a: &Attempt) -> rusqlite::Result<()> {
    let id = a.id.as_str();
    write_list(db, id, &STEPS, &a.steps, |table, db, id, idx, step| {
        table.put(
            db,
            params![
                id,
                idx,
                Unsigned(step.timestamp_ms),
                step.depth,
                step.name,
                step.status
            ],
        )
    })?;
    write_texts(db, id, &DIAGNOSTICS, &a.diagnostics)?;
    for (name, [out, err]) in &a.seen {
        SEEN.put(db, params![id, name, size(*out), size(*err)])?;
    }
    for (name, [out, err]) in &a.log_cursors {
        CURSORS.put(
            db,
            params![
                id,
                name,
                Unsigned(out.last_ms),
                size(out.count_at_last_ms),
                Unsigned(err.last_ms),
                size(err.count_at_last_ms)
            ],
        )?;
    }
    for (name, (device, inode)) in &a.log_generations {
        GENERATIONS.put(db, params![id, name, Unsigned(*device), Unsigned(*inode)])?;
    }
    Ok(())
}

fn write_level(
    db: &Connection,
    id: &str,
    series: bool,
    idx: usize,
    sequence: Option<u64>,
    r: &LevelRecord,
) -> rusqlite::Result<()> {
    let c = r.counts;
    let b = r.level_baseline;
    let resources = &r.resources;
    LEVELS.put(
        db,
        params![
            id,
            series,
            size(idx),
            sequence.map(Unsigned),
            r.kind,
            Unsigned(r.from_depth),
            Unsigned(r.to_depth),
            Unsigned(r.size),
            Unsigned(c.depth),
            Unsigned(c.generated),
            Unsigned(c.distinct),
            Unsigned(c.queue),
            Unsigned(b.depth),
            Unsigned(b.generated),
            Unsigned(b.distinct),
            Unsigned(b.queue),
            r.counts_known,
            Unsigned(r.running_ms),
            Unsigned(r.resolution_ms),
            r.coarse,
            r.merged,
            Unsigned(r.resumes),
            Unsigned(r.wall_ms),
            resources.memory_current.map(Unsigned),
            resources.memory_peak.map(Unsigned),
            resources.engine_rss.map(Unsigned),
            resources.engine_accounted.map(Unsigned),
            Unsigned(resources.disk_bytes),
            resources.disk_incomplete
        ],
    )
}

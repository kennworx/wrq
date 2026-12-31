//! Reconstruct an attempt and its child rows from a single SQLite snapshot.

use super::{
    end_reason, invalid, opt_u, pause_kind, phase, placement, read_size, read_stamp, u,
    BUILT_IMAGES, CLEANUP, CLEANUP_CONTAINERS, CLEANUP_VOLUMES, CPU_IDS, CURSORS, DEVICES,
    DIAGNOSTICS, END, ENV, FACTS, GENERATIONS, IDENTITIES, LEVELS, MEMORY, OUTCOMES, OUTPUTS,
    PLATFORMS, PRESSURE, RUNNING_IDS, SAMPLES, SEEN, STEPS, SUPERVISOR, SUPERVISOR_ERRORS,
    USAGE_WRITES, WRITES,
};
use crate::{
    logs::{LogCursor, Step},
    model::{
        Attempt, AttemptEnd, CiTaskCleanup, CiTaskVolume, ContainerIdentity, FreezeIntent,
        FreezeTime, HostPressureSegment, Outcome, ResourceUse, Signal, WireSample,
    },
    Checkpoint, ClaimToken, ContainerMemory, Counts, ExecFacts, LevelRecord, LevelResources, Pause,
    Probe, Recovery, RunnerFact, TlaFacts,
};
use rusqlite::{Connection, OptionalExtension, Row};
use std::path::PathBuf;
use wrq_core::Expectation;

fn optional_text<T>(
    row: &Row<'_>,
    column: &str,
    decode: fn(&str) -> rusqlite::Result<T>,
) -> rusqlite::Result<Option<T>> {
    row.get_ref(column)?
        .as_str_or_null()?
        .map(decode)
        .transpose()
}

fn read_path(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<PathBuf>> {
    Ok(row.get::<_, Option<String>>(column)?.map(PathBuf::from))
}

pub(in super::super) fn read(
    db: &Connection,
    id: &str,
    include_running: bool,
) -> rusqlite::Result<Option<Attempt>> {
    let Some((phase, cleaned)) = db
        .query_row(
            "SELECT phase, cleaned FROM attempts WHERE id = ?1",
            [id],
            |row| Ok((phase::decode(row.get_ref(0)?.as_str()?)?, row.get(1)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    FACTS.one(db, id, |r| {
        let mut a = Attempt {
            id: id.into(),
            phase,
            cleaned,
            forgejo_cleanup: None,
            forgejo_task: opt_u(r, "forgejo_task_id")?
                .map(|task| Ok::<_, rusqlite::Error>((task, r.get("forgejo_task_repo")?)))
                .transpose()?,
            checkpoint: r
                .get::<_, Option<String>>("checkpoint_attempt")?
                .map(|attempt| {
                    Ok::<_, rusqlite::Error>(Checkpoint {
                        attempt,
                        recovery: Recovery {
                            cpus: r.get("checkpoint_cpus")?,
                            fingerprint: opt_u(r, "checkpoint_fingerprint")?,
                        },
                    })
                })
                .transpose()?,
            checkpoint_bytes: opt_u(r, "checkpoint_bytes")?,
            expectation: match r.get_ref("expectation")?.as_str_or_null()? {
                None => None,
                Some("Pass") => Some(Expectation::Pass),
                Some("Fail") => Some(Expectation::Fail(r.get("expectation_property")?)),
                _ => return Err(invalid("expectation")),
            },
            facts: None,
            level_facts: Vec::new(),
            level_series: Vec::new(),
            platforms: None,
            host: r.get("host")?,
            project_name: r.get("project_name")?,
            scratch_dir: read_path(r, "scratch_dir")?,
            tree: PathBuf::from(r.get::<_, String>("tree")?),
            compose: PathBuf::from(r.get::<_, String>("compose")?),
            env: ENV
                .each(db, id, |r| Ok((r.get("name")?, r.get("value")?)))?
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>()
                .into(),
            service: r.get("service")?,
            main_container_id: r.get("main_container_id")?,
            main_container_name: r.get("main_container_name")?,
            container_identities: None,
            source_project: r.get("source_project")?,
            source_worktree: r.get("source_worktree")?,
            cpu_ids: CPU_IDS.each(db, id, |r| r.get("cpu_id"))?,
            launched_in_tests_pool: r.get("launched_in_tests_pool")?,
            memory_limit: u(r, "memory_limit")?,
            placement_preparation: optional_text(r, "placement_preparation", placement::decode)?,
            placement_prepare_until_ms: read_stamp(r, "placement_prepare_until_ms")?,
            outcome: None,
            end: END.one(db, id, read_end)?,
            started_ms: u(r, "started_ms")?,
            ended_ms: opt_u(r, "ended_ms")?,
            timeout_ms: u(r, "timeout_ms")?,
            boot_id: r.get("boot_id")?,
            outputs: OUTPUTS.each(db, id, |r| Ok(PathBuf::from(r.get::<_, String>("path")?)))?,
            stop_reason: None,
            cap_stop_requested_ms: read_stamp(r, "cap_stop_requested_ms")?,
            sent_stop_signal: r.get("sent_stop_signal")?,
            frozen: r.get("frozen")?,
            overload_freeze: FreezeTime {
                since_ms: opt_u(r, "freeze_since_ms")?,
                total_ms: u(r, "freeze_total_ms")?,
                last_unfreeze_ms: opt_u(r, "last_unfreeze_ms")?,
                control_revision: opt_u(r, "freeze_control_revision")?,
                observed_elapsed_ms: opt_u(r, "freeze_observed_elapsed_ms")?,
            },
            observed_instance: None,
            freeze_intent: read_stamp(r, "freeze_intent_at_ms")?
                .map(|at_ms| {
                    Ok::<_, rusqlite::Error>(FreezeIntent {
                        frozen: r.get("freeze_intent_frozen")?,
                        at_ms,
                    })
                })
                .transpose()?,
            unfreeze_ack: false,
            pause_requested: r.get("pause_requested")?,
            runner_stopped: r.get("runner_stopped")?,
            oom_reason: r.get("oom_reason")?,
            built_images: BUILT_IMAGES.each(db, id, |r| r.get("image"))?,
            prepared_claim: r
                .get::<_, Option<String>>("claim_instance")?
                .map(|instance| {
                    Ok::<_, rusqlite::Error>(ClaimToken {
                        instance,
                        number: u(r, "claim_number")?,
                    })
                })
                .transpose()?,
            prepared_create_settled: r.get("prepared_create_settled")?,
            written_bytes: opt_u(r, "written_bytes")?,
            write_counters: read_write_counters(db, id)?,
            log_bytes: opt_u(r, "log_bytes")?,
            usage: ResourceUse {
                cpu_millis: u(r, "cpu_millis")?,
                cpu_sampled_at_ms: opt_u(r, "cpu_sampled_at_ms")?,
                cpu_reading_reason: r.get("cpu_reading_reason")?,
                cpu_reading_partial: r.get("cpu_reading_partial")?,
                peak_cpu_millis: u(r, "peak_cpu_millis")?,
                memory: u(r, "memory")?,
                peak_memory: u(r, "peak_memory")?,
                written_bytes: opt_u(r, "usage_written_bytes")?,
                container_written_bytes: USAGE_WRITES
                    .each(db, id, |r| Ok((r.get("name")?, u(r, "bytes")?)))?
                    .into_iter()
                    .collect(),
                samples: read_samples(db, id)?,
                container_count: opt_u(r, "container_count")?
                    .map(|n| read_size(n, "container_count"))
                    .transpose()?,
                running_container_ids: None,
                containers: MEMORY
                    .each(db, id, |r| {
                        Ok((
                            r.get("name")?,
                            ContainerMemory {
                                anon_mib: u(r, "anon_mib")?,
                                file_mib: u(r, "file_mib")?,
                                active_file_mib: u(r, "active_file_mib")?,
                                current_mib: u(r, "current_mib")?,
                                container_name: r.get("container_name")?,
                            },
                        ))
                    })?
                    .into_iter()
                    .collect(),
            },
            last_output_ms: opt_u(r, "last_output_ms")?,
            steps: STEPS.each(db, id, |r| {
                Ok(Step {
                    timestamp_ms: u(r, "timestamp_ms")?,
                    depth: r.get("depth")?,
                    name: r.get("name")?,
                    status: r.get("status")?,
                })
            })?,
            diagnostics: DIAGNOSTICS.each(db, id, |r| r.get("text"))?,
            log: Vec::new(),
            next_log_sequence: u(r, "next_log_sequence")?,
            truncated_lines: opt_u(r, "truncated_lines")?,
            omitted: u(r, "omitted")?,
            seen: SEEN
                .each(db, id, |r| {
                    Ok((
                        r.get("name")?,
                        [
                            read_size(u(r, "stdout_count")?, "stdout_count")?,
                            read_size(u(r, "stderr_count")?, "stderr_count")?,
                        ],
                    ))
                })?
                .into_iter()
                .collect(),
            log_cursors: CURSORS
                .each(db, id, |r| {
                    Ok((
                        r.get("name")?,
                        [
                            LogCursor {
                                last_ms: u(r, "stdout_last_ms")?,
                                count_at_last_ms: read_size(u(r, "stdout_count")?, "stdout_count")?,
                            },
                            LogCursor {
                                last_ms: u(r, "stderr_last_ms")?,
                                count_at_last_ms: read_size(u(r, "stderr_count")?, "stderr_count")?,
                            },
                        ],
                    ))
                })?
                .into_iter()
                .collect(),
            log_generations: GENERATIONS
                .each(db, id, |r| {
                    Ok((r.get("name")?, (u(r, "device")?, u(r, "inode")?)))
                })?
                .into_iter()
                .collect(),
        };
        if r.get("has_platforms")? {
            a.platforms = Some(PLATFORMS.each(db, id, |r| r.get("platform"))?);
        }
        if r.get("has_container_identities")? {
            a.container_identities = Some(IDENTITIES.each(db, id, |r| {
                Ok(ContainerIdentity {
                    id: r.get("container_id")?,
                    name: r.get("name")?,
                })
            })?);
        }
        if include_running && r.get("has_running_container_ids")? {
            a.usage.running_container_ids =
                Some(RUNNING_IDS.each(db, id, |r| r.get("container_id"))?);
        }
        a.forgejo_cleanup = CLEANUP.one(db, id, |r| {
            Ok(CiTaskCleanup {
                prepared: r.get("prepared")?,
                reported: r.get("reported")?,
                claim_refused: r.get("claim_refused")?,
                no_task_reported: r.get("no_task_reported")?,
                containers: CLEANUP_CONTAINERS.each(db, id, |r| r.get("container"))?,
                volumes: CLEANUP_VOLUMES.each(db, id, |r| {
                    Ok(CiTaskVolume {
                        name: r.get("name")?,
                        created_at: r.get("created_at")?,
                        container: r.get("container")?,
                        removable: r.get("removable")?,
                        removed: r.get("removed")?,
                    })
                })?,
            })
        })?;
        for (slot, outcome) in OUTCOMES.each(db, id, read_outcome)? {
            match slot {
                0 => a.outcome = Some(outcome),
                1 => a.stop_reason = Some(outcome),
                _ => return Err(invalid("outcome slot")),
            }
        }
        a.facts = SUPERVISOR.one(db, id, |r| read_supervisor(db, id, r))?;
        let mut levels = db.prepare_cached(LEVELS.select)?;
        let mut rows = levels.query([id])?;
        while let Some(row) = rows.next()? {
            let record = read_level(row)?;
            if row.get("series")? {
                a.level_series.push(record);
            } else {
                a.level_facts.push(RunnerFact::Level {
                    sequence: u(row, "sequence")?,
                    record,
                });
            }
        }
        Ok(a)
    })
}

fn read_end(r: &Row<'_>) -> rusqlite::Result<AttemptEnd> {
    Ok(AttemptEnd {
        attempt: r.get("attempt_number")?,
        exit_code: r.get("exit_code")?,
        signal: match r.get_ref("signal_kind")?.as_str()? {
            "None" => Signal::None,
            "Unknown" => Signal::Unknown,
            "Named" => Signal::Named(r.get("signal_name")?),
            _ => return Err(invalid("signal")),
        },
        oom_killed: r.get("oom_killed")?,
        error: r.get("error")?,
        reason: end_reason::decode(r.get_ref("reason")?.as_str()?)?,
        ran_s: u(r, "ran_s")?,
        started_at: read_stamp(r, "started_at_ms")?,
        ended_at: read_stamp(r, "ended_at_ms")?,
        waited_s: opt_u(r, "waited_s")?,
    })
}

fn read_outcome(r: &Row<'_>) -> rusqlite::Result<(i64, Outcome)> {
    let outcome = match r.get_ref("kind")?.as_str()? {
        "Passed" => Outcome::Passed,
        "Unexpected" => Outcome::Unexpected,
        "Failed" => Outcome::Failed(r.get("exit_code")?),
        "Oom" => Outcome::Oom,
        "Timeout" => Outcome::Timeout,
        "Cancelled" => Outcome::Cancelled,
        "Paused" => Outcome::Paused(Pause {
            kind: pause_kind::decode(r.get_ref("pause_kind")?.as_str()?)?,
            text: r.get("text")?,
        }),
        "Error" => Outcome::Error(r.get("text")?),
        _ => return Err(invalid("outcome")),
    };
    Ok((r.get("slot")?, outcome))
}

fn read_supervisor(db: &Connection, id: &str, r: &Row<'_>) -> rusqlite::Result<ExecFacts> {
    Ok(ExecFacts {
        output_truncated: r.get("output_truncated")?,
        exit_status: r.get("exit_status")?,
        signal: r.get("signal")?,
        elapsed_ms: u(r, "elapsed_ms")?,
        cap_exhausted: r.get("cap_exhausted")?,
        cap_reason: r.get("cap_reason")?,
        pause_kind: optional_text(r, "pause_kind", pause_kind::decode)?,
        simulate_capped: r.get("simulate_capped")?,
        tla: TlaFacts {
            probe: opt_u(r, "queue_percent")?
                .map(|queue_percent| {
                    Ok::<_, rusqlite::Error>(Probe {
                        queue_percent,
                        growth_percent: opt_u(r, "growth_percent")?,
                        expanding: r.get("expanding")?,
                    })
                })
                .transpose()?,
            counts: opt_u(r, "depth")?
                .map(|depth| {
                    Ok::<_, rusqlite::Error>(Counts {
                        depth,
                        generated: u(r, "generated")?,
                        distinct: u(r, "distinct_states")?,
                        queue: u(r, "queue")?,
                    })
                })
                .transpose()?,
            errors: SUPERVISOR_ERRORS.each(db, id, |r| r.get("error"))?,
            out_of_memory: r.get("out_of_memory")?,
            checkpoint: read_path(r, "checkpoint")?,
        },
    })
}

fn read_level(r: &Row<'_>) -> rusqlite::Result<LevelRecord> {
    Ok(LevelRecord {
        kind: r.get("kind")?,
        from_depth: u(r, "from_depth")?,
        to_depth: u(r, "to_depth")?,
        size: u(r, "size")?,
        counts: Counts {
            depth: u(r, "depth")?,
            generated: u(r, "generated")?,
            distinct: u(r, "distinct_states")?,
            queue: u(r, "queue")?,
        },
        level_baseline: Counts {
            depth: u(r, "baseline_depth")?,
            generated: u(r, "baseline_generated")?,
            distinct: u(r, "baseline_distinct")?,
            queue: u(r, "baseline_queue")?,
        },
        counts_known: r.get("counts_known")?,
        running_ms: u(r, "running_ms")?,
        resolution_ms: u(r, "resolution_ms")?,
        coarse: r.get("coarse")?,
        merged: r.get("merged")?,
        resumes: u(r, "resumes")?,
        wall_ms: u(r, "wall_ms")?,
        resources: LevelResources {
            memory_current: opt_u(r, "memory_current")?,
            memory_peak: opt_u(r, "memory_peak")?,
            engine_rss: opt_u(r, "engine_rss")?,
            engine_accounted: opt_u(r, "engine_accounted")?,
            disk_bytes: u(r, "disk_bytes")?,
            disk_incomplete: r.get("disk_incomplete")?,
        },
    })
}

fn read_write_counters(db: &Connection, id: &str) -> rusqlite::Result<crate::stats::WrittenBytes> {
    let mut result = crate::stats::WrittenBytes::default();
    let mut containers = db.prepare_cached(WRITES.select)?;
    let mut rows = containers.query([id])?;
    while let Some(row) = rows.next()? {
        result.0.insert(
            row.get("container_id")?,
            crate::stats::ContainerWrites {
                name: row.get("name")?,
                devices: Default::default(),
            },
        );
    }
    let mut devices = db.prepare_cached(DEVICES.select)?;
    let mut rows = devices.query([id])?;
    while let Some(row) = rows.next()? {
        let container = result
            .0
            .get_mut(row.get_ref("container_id")?.as_str()?)
            .ok_or_else(|| invalid("device counter parent"))?;
        container
            .devices
            .insert(row.get("device")?, u(row, "bytes")?);
    }
    Ok(result)
}

fn read_samples(db: &Connection, id: &str) -> rusqlite::Result<Vec<WireSample>> {
    let mut samples = SAMPLES.each(db, id, |r| {
        Ok(WireSample {
            container_id: r.get("container_id")?,
            job_id: r.get("job_id")?,
            service: r.get("service")?,
            kind: r.get("kind")?,
            pool: r.get("pool")?,
            ts_ms: u(r, "ts_ms")?,
            cpu_usage: u(r, "cpu_usage")?,
            memory_usage: u(r, "memory_usage")?,
            usage_usec: opt_u(r, "usage_usec")?,
            throttled_usec: opt_u(r, "throttled_usec")?,
            cpu_pressure_usec: opt_u(r, "cpu_pressure_usec")?,
            host_cpu_pressure: Vec::new(),
            memory_peak: opt_u(r, "memory_peak")?,
            cpu_max: opt_u(r, "cpu_max")?,
            memory_max: opt_u(r, "memory_max")?,
            reading_count: opt_u(r, "reading_count")?,
            interval_ms: opt_u(r, "interval_ms")?,
            final_sample: r.get("final_sample")?,
        })
    })?;
    let mut pressure = db.prepare_cached(PRESSURE.select)?;
    let mut rows = pressure.query([id])?;
    while let Some(row) = rows.next()? {
        samples
            .get_mut(read_size(u(row, "sample_idx")?, "sample_idx")?)
            .ok_or_else(|| invalid("pressure sample parent"))?
            .host_cpu_pressure
            .push(HostPressureSegment {
                start_ms: u(row, "start_ms")?,
                end_ms: u(row, "end_ms")?,
                share_ppm: row.get("share_ppm")?,
            });
    }
    Ok(samples)
}

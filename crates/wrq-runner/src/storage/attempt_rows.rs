//! Typed attempt facts. Log stream metadata and rows live in `attempt_db`.

use crate::{
    model::{EndReason, Phase, PlacementPreparation},
    PauseKind,
};
use rusqlite::{Connection, OptionalExtension, Params, Row, ToSql};
use std::{io, path::Path};
use wrq_core::UnixMillis;

#[path = "attempt_rows/read.rs"]
mod read;
#[path = "attempt_rows/write.rs"]
mod write;

pub(super) use self::{read::read, write::write};

// SQLite has only signed 64-bit integers. Preserve all bits of unsigned facts, keeping
// ordinary nonnegative values identical to their natural SQL representation. These fields
// are not ordered or aggregated in SQL; the separate log query counters retain their format.
#[derive(Clone, Copy)]
struct Unsigned(u64);

impl ToSql for Unsigned {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        Ok(i64::from_ne_bytes(self.0.to_ne_bytes()).into())
    }
}

impl rusqlite::types::FromSql for Unsigned {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        Ok(Self(u64::from_ne_bytes(value.as_i64()?.to_ne_bytes())))
    }
}

fn u(row: &Row<'_>, column: &str) -> rusqlite::Result<u64> {
    Ok(row.get::<_, Unsigned>(column)?.0)
}

fn opt_u(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<u64>> {
    Ok(row.get::<_, Option<Unsigned>>(column)?.map(|value| value.0))
}

fn size(value: usize) -> Unsigned {
    Unsigned(value as u64)
}

fn read_size(value: u64, column: &str) -> rusqlite::Result<usize> {
    usize::try_from(value).map_err(|_| invalid(column))
}

fn invalid(column: &str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        Box::new(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid attempt {column}"),
        )),
    )
}

fn path_text(path: &Path) -> rusqlite::Result<&str> {
    path.to_str().ok_or_else(|| invalid("path: expected UTF-8"))
}

struct Table {
    schema: &'static str,
    insert: &'static str,
    select: &'static str,
}

impl Table {
    fn put(&self, db: &Connection, values: impl Params) -> rusqlite::Result<()> {
        db.prepare_cached(self.insert)?.execute(values)?;
        Ok(())
    }

    fn one<T>(
        &self,
        db: &Connection,
        id: &str,
        read: impl FnOnce(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Option<T>> {
        db.prepare_cached(self.select)?
            .query_row([id], read)
            .optional()
    }

    fn each<T>(
        &self,
        db: &Connection,
        id: &str,
        read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
    ) -> rusqlite::Result<Vec<T>> {
        db.prepare_cached(self.select)?
            .query_map([id], read)?
            .collect()
    }
}

// Declare schema and statement shapes together. Keys containing idx preserve vector order,
// including duplicate values. Map keys identify explicit rows rather than encoded objects.
macro_rules! table {
    ($name:ident = $sql:literal => $parent:literal($parent_key:literal),
        [$($key:ident),*] { $($field:ident $type:ident $($constraint:ident)*),+ $(,)? }) => {
        const $name: Table = Table {
            schema: concat!("CREATE TABLE ", $sql,
                " (attempt_id TEXT NOT NULL REFERENCES ", $parent, "(", $parent_key, ") ON DELETE CASCADE",
                $(", ", stringify!($field), " ", stringify!($type) $(, " ", stringify!($constraint))*),+,
                ", PRIMARY KEY (attempt_id" $(, ", ", stringify!($key))*, ")) STRICT;"),
            insert: concat!("INSERT INTO ", $sql, " (attempt_id" $(, ", ", stringify!($field))+, ") VALUES (?" $(, ", :", stringify!($field))+, ")"),
            select: concat!("SELECT * FROM ", $sql, " WHERE attempt_id = ?1 ORDER BY attempt_id" $(, ", ", stringify!($key))*),
        };
    };
}

table!(FACTS = "attempt_facts" => "attempts"("id"), [] {
    host TEXT NOT NULL, project_name TEXT NOT NULL, scratch_dir TEXT, tree TEXT NOT NULL,
    compose TEXT NOT NULL, service TEXT NOT NULL, main_container_id TEXT, main_container_name TEXT,
    source_project TEXT NOT NULL, source_worktree TEXT NOT NULL, launched_in_tests_pool INTEGER NOT NULL,
    memory_limit INTEGER NOT NULL, placement_preparation TEXT, placement_prepare_until_ms INTEGER,
    started_ms INTEGER NOT NULL, ended_ms INTEGER, timeout_ms INTEGER NOT NULL, boot_id TEXT NOT NULL,
    cap_stop_requested_ms INTEGER, sent_stop_signal TEXT, frozen INTEGER NOT NULL,
    freeze_since_ms INTEGER, freeze_total_ms INTEGER NOT NULL, last_unfreeze_ms INTEGER,
    freeze_control_revision INTEGER, freeze_observed_elapsed_ms INTEGER, freeze_intent_frozen INTEGER,
    freeze_intent_at_ms INTEGER, pause_requested INTEGER NOT NULL, runner_stopped INTEGER NOT NULL,
    oom_reason TEXT, claim_instance TEXT, claim_number INTEGER, prepared_create_settled INTEGER NOT NULL,
    written_bytes INTEGER, log_bytes INTEGER, last_output_ms INTEGER, truncated_lines INTEGER,
    next_log_sequence INTEGER NOT NULL, omitted INTEGER NOT NULL,
    forgejo_task_id INTEGER, forgejo_task_repo TEXT, checkpoint_attempt TEXT, checkpoint_cpus INTEGER,
    checkpoint_fingerprint INTEGER, checkpoint_bytes INTEGER, expectation TEXT, expectation_property TEXT,
    has_platforms INTEGER NOT NULL, has_container_identities INTEGER NOT NULL, has_running_container_ids INTEGER NOT NULL,
    cpu_millis INTEGER NOT NULL, cpu_sampled_at_ms INTEGER, cpu_reading_reason TEXT,
    cpu_reading_partial INTEGER NOT NULL, peak_cpu_millis INTEGER NOT NULL, memory INTEGER NOT NULL,
    peak_memory INTEGER NOT NULL, usage_written_bytes INTEGER, container_count INTEGER,
});
table!(END = "attempt_end" => "attempt_facts"("attempt_id"), [] {
    attempt_number INTEGER NOT NULL, exit_code INTEGER, signal_kind TEXT NOT NULL, signal_name TEXT,
    oom_killed INTEGER NOT NULL, error TEXT, reason TEXT NOT NULL, ran_s INTEGER NOT NULL,
    started_at_ms INTEGER, ended_at_ms INTEGER, waited_s INTEGER,
});
table!(CLEANUP = "attempt_forgejo_cleanup" => "attempt_facts"("attempt_id"), [] {
    prepared INTEGER NOT NULL, reported INTEGER NOT NULL, claim_refused INTEGER NOT NULL, no_task_reported INTEGER,
});
table!(CLEANUP_CONTAINERS = "attempt_forgejo_containers" => "attempt_forgejo_cleanup"("attempt_id"), [idx] {
    idx INTEGER NOT NULL, container TEXT NOT NULL,
});
table!(CLEANUP_VOLUMES = "attempt_forgejo_volumes" => "attempt_forgejo_cleanup"("attempt_id"), [idx] {
    idx INTEGER NOT NULL, name TEXT NOT NULL, created_at TEXT NOT NULL, container TEXT NOT NULL,
    removable INTEGER NOT NULL, removed INTEGER NOT NULL,
});
table!(OUTCOMES = "attempt_outcomes" => "attempt_facts"("attempt_id"), [slot] {
    slot INTEGER NOT NULL, kind TEXT NOT NULL, exit_code INTEGER, text TEXT, pause_kind TEXT,
});
table!(SUPERVISOR = "attempt_supervisor" => "attempt_facts"("attempt_id"), [] {
    output_truncated INTEGER NOT NULL, exit_status INTEGER, signal INTEGER, elapsed_ms INTEGER NOT NULL,
    cap_exhausted INTEGER NOT NULL, cap_reason TEXT, pause_kind TEXT, simulate_capped INTEGER NOT NULL,
    queue_percent INTEGER, growth_percent INTEGER, expanding INTEGER,
    depth INTEGER, generated INTEGER, distinct_states INTEGER, queue INTEGER,
    out_of_memory INTEGER NOT NULL, checkpoint TEXT,
});
table!(SUPERVISOR_ERRORS = "attempt_supervisor_errors" => "attempt_supervisor"("attempt_id"), [idx] {
    idx INTEGER NOT NULL, error TEXT NOT NULL,
});
table!(LEVELS = "attempt_levels" => "attempt_facts"("attempt_id"), [series, idx] {
    series INTEGER NOT NULL, idx INTEGER NOT NULL, sequence INTEGER, kind TEXT NOT NULL,
    from_depth INTEGER NOT NULL, to_depth INTEGER NOT NULL, size INTEGER NOT NULL,
    depth INTEGER NOT NULL, generated INTEGER NOT NULL, distinct_states INTEGER NOT NULL, queue INTEGER NOT NULL,
    baseline_depth INTEGER NOT NULL, baseline_generated INTEGER NOT NULL, baseline_distinct INTEGER NOT NULL,
    baseline_queue INTEGER NOT NULL, counts_known INTEGER NOT NULL, running_ms INTEGER NOT NULL,
    resolution_ms INTEGER NOT NULL, coarse INTEGER NOT NULL, merged INTEGER NOT NULL,
    resumes INTEGER NOT NULL, wall_ms INTEGER NOT NULL, memory_current INTEGER, memory_peak INTEGER,
    engine_rss INTEGER, engine_accounted INTEGER, disk_bytes INTEGER NOT NULL, disk_incomplete INTEGER NOT NULL,
});
table!(PLATFORMS = "attempt_platforms" => "attempt_facts"("attempt_id"), [idx] { idx INTEGER NOT NULL, platform TEXT NOT NULL });
table!(ENV = "attempt_env" => "attempt_facts"("attempt_id"), [name] { name TEXT NOT NULL, value TEXT NOT NULL });
table!(IDENTITIES = "attempt_container_identities" => "attempt_facts"("attempt_id"), [idx] { idx INTEGER NOT NULL, container_id TEXT NOT NULL, name TEXT NOT NULL });
table!(CPU_IDS = "attempt_cpu_ids" => "attempt_facts"("attempt_id"), [idx] { idx INTEGER NOT NULL, cpu_id INTEGER NOT NULL });
table!(OUTPUTS = "attempt_outputs" => "attempt_facts"("attempt_id"), [idx] { idx INTEGER NOT NULL, path TEXT NOT NULL });
table!(BUILT_IMAGES = "attempt_built_images" => "attempt_facts"("attempt_id"), [idx] { idx INTEGER NOT NULL, image TEXT NOT NULL });
table!(WRITES = "attempt_write_containers" => "attempt_facts"("attempt_id"), [container_id] { container_id TEXT NOT NULL, name TEXT NOT NULL });
table!(DEVICES = "attempt_write_devices" => "attempt_facts"("attempt_id"), [container_id, device] { container_id TEXT NOT NULL, device TEXT NOT NULL, bytes INTEGER NOT NULL });
table!(USAGE_WRITES = "attempt_usage_writes" => "attempt_facts"("attempt_id"), [name] { name TEXT NOT NULL, bytes INTEGER NOT NULL });
table!(SAMPLES = "attempt_samples" => "attempt_facts"("attempt_id"), [idx] {
    idx INTEGER NOT NULL, container_id TEXT NOT NULL, job_id TEXT NOT NULL, service TEXT, kind TEXT,
    pool TEXT, ts_ms INTEGER NOT NULL, cpu_usage INTEGER NOT NULL, memory_usage INTEGER NOT NULL,
    usage_usec INTEGER, throttled_usec INTEGER, cpu_pressure_usec INTEGER, memory_peak INTEGER,
    cpu_max INTEGER, memory_max INTEGER, reading_count INTEGER, interval_ms INTEGER, final_sample INTEGER NOT NULL,
});
table!(PRESSURE = "attempt_sample_pressure" => "attempt_facts"("attempt_id"), [sample_idx, idx] {
    sample_idx INTEGER NOT NULL, idx INTEGER NOT NULL, start_ms INTEGER NOT NULL, end_ms INTEGER NOT NULL, share_ppm INTEGER NOT NULL,
});
table!(RUNNING_IDS = "attempt_running_container_ids" => "attempt_facts"("attempt_id"), [idx] { idx INTEGER NOT NULL, container_id TEXT NOT NULL });
table!(MEMORY = "attempt_container_memory" => "attempt_facts"("attempt_id"), [name] {
    name TEXT NOT NULL, anon_mib INTEGER NOT NULL, file_mib INTEGER NOT NULL, active_file_mib INTEGER NOT NULL,
    current_mib INTEGER NOT NULL, container_name TEXT,
});
table!(STEPS = "attempt_steps" => "attempt_facts"("attempt_id"), [idx] { idx INTEGER NOT NULL, timestamp_ms INTEGER NOT NULL, depth INTEGER NOT NULL, name TEXT NOT NULL, status TEXT NOT NULL });
table!(DIAGNOSTICS = "attempt_diagnostics" => "attempt_facts"("attempt_id"), [idx] { idx INTEGER NOT NULL, text TEXT NOT NULL });
table!(SEEN = "attempt_log_seen" => "attempt_facts"("attempt_id"), [name] { name TEXT NOT NULL, stdout_count INTEGER NOT NULL, stderr_count INTEGER NOT NULL });
table!(CURSORS = "attempt_log_cursors" => "attempt_facts"("attempt_id"), [name] { name TEXT NOT NULL, stdout_last_ms INTEGER NOT NULL, stdout_count INTEGER NOT NULL, stderr_last_ms INTEGER NOT NULL, stderr_count INTEGER NOT NULL });
table!(GENERATIONS = "attempt_log_generations" => "attempt_facts"("attempt_id"), [name] { name TEXT NOT NULL, device INTEGER NOT NULL, inode INTEGER NOT NULL });

pub(super) fn create(db: &Connection) -> rusqlite::Result<()> {
    for table in [
        FACTS,
        END,
        CLEANUP,
        CLEANUP_CONTAINERS,
        CLEANUP_VOLUMES,
        OUTCOMES,
        SUPERVISOR,
        SUPERVISOR_ERRORS,
        LEVELS,
        PLATFORMS,
        ENV,
        IDENTITIES,
        CPU_IDS,
        OUTPUTS,
        BUILT_IMAGES,
        WRITES,
        DEVICES,
        USAGE_WRITES,
        SAMPLES,
        PRESSURE,
        RUNNING_IDS,
        MEMORY,
        STEPS,
        DIAGNOSTICS,
        SEEN,
        CURSORS,
        GENERATIONS,
    ] {
        db.execute_batch(table.schema)?;
    }
    Ok(())
}

fn stamp(value: UnixMillis) -> Unsigned {
    Unsigned(value.as_millis())
}

fn read_stamp(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<UnixMillis>> {
    Ok(opt_u(row, column)?.map(UnixMillis::from_millis))
}

macro_rules! enum_text {
    ($module:ident: $ty:ident { $($variant:ident),+ }) => {
        mod $module {
            use super::$ty;
            pub(super) fn encode(value: $ty) -> &'static str {
                match value { $($ty::$variant => stringify!($variant)),+ }
            }
            pub(super) fn decode(value: &str) -> rusqlite::Result<$ty> {
                match value {
                    $(stringify!($variant) => Ok($ty::$variant)),+,
                    _ => Err(super::invalid(stringify!($module))),
                }
            }
        }
    };
}

enum_text!(phase: Phase { Queued, Running, Stopping, Paused, Ended });
enum_text!(placement: PlacementPreparation { Preparing, Prepared });
enum_text!(end_reason: EndReason { Exited, Cap, Paused, StoppedByWrq, Cancelled, Recovered });
enum_text!(pause_kind: PauseKind { Requested, Cap, Interrupted, ResumeFailed });

pub(super) fn phase_name(value: Phase) -> &'static str {
    phase::encode(value)
}

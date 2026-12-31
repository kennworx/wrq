//! Typed history rows shared by the coordinator's SQLite and PostgreSQL stores.
use crate::{HistoryUse, RunEntry, RunKey, Source, StoredRun};
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::sync::LazyLock;
use wrq_runner::{Counts, LevelRecord, LevelResources, Outcome, Pause, PauseKind};

// Keep the declaration, binding and decoding order together. BIGINT retains all 64 bits
// of unsigned counters; only timestamps used for sorting need a separate sign sort key.
macro_rules! fields {
    ($columns:ident, $record:ident, $encode:ident, $decode:ident,
     [$( $ddl:ident = $prefix:literal, $suffix:literal );+ $(;)?],
     |$owner:ident| { $($column:ident: $kind:ident = $value:expr),+ $(,)? }) => {
        pub(crate) const $columns: &str = concat!($(stringify!($column), ", ",)+ "");
        fields!(@ddl [$( $ddl = $prefix, $suffix );+] [$( $column: $kind ),+]);
        pub(crate) fn $encode($owner: &$record) -> impl Iterator<Item = Value<'_>> + Clone {
            [$(Value::$kind($value),)+].into_iter()
        }
        struct $decode {
            $($column: fields!(@rust $kind),)+
        }
        impl $decode {
            fn read(mut row: impl Row, offset: usize) -> Result<Self> {
                let mut columns = offset..;
                Ok(Self { $($column: fields!(@read row, columns.next().unwrap(), $kind),)+ })
            }
        }
    };
    (@ddl [$( $ddl:ident = $prefix:literal, $suffix:literal );+] $fields:tt) => {
        $(fields!(@table $ddl, $prefix, $suffix, $fields);)+
    };
    (@table $ddl:ident, $prefix:literal, $suffix:literal, [$( $column:ident: $kind:ident ),+]) => {
        pub(crate) const $ddl: &str = concat!(
            $prefix, $(stringify!($column), " ", fields!(@type $kind), ", ",)+ $suffix
        );
    };
    (@type text) => { "TEXT NOT NULL" };
    (@type optional_text) => { "TEXT" };
    (@type unsigned) => { "BIGINT NOT NULL" };
    (@type optional_unsigned) => { "BIGINT" };
    (@type signed) => { "INTEGER" };
    (@type flag) => { "SMALLINT NOT NULL" };
    (@rust text) => { String };
    (@rust optional_text) => { Option<String> };
    (@rust unsigned) => { u64 };
    (@rust optional_unsigned) => { Option<u64> };
    (@rust signed) => { Option<i32> };
    (@rust flag) => { bool };
    (@read $row:ident, $i:expr, text) => { $row.text($i)?.context("missing text column")? };
    (@read $row:ident, $i:expr, optional_text) => { $row.text($i)? };
    (@read $row:ident, $i:expr, unsigned) => { $row.integer($i)?.context("missing integer column")? as u64 };
    (@read $row:ident, $i:expr, optional_unsigned) => { $row.integer($i)?.map(|x| x as u64) };
    (@read $row:ident, $i:expr, signed) => { $row.integer($i)?.map(i32::try_from).transpose()? };
    (@read $row:ident, $i:expr, flag) => { $row.integer($i)?.context("missing flag column")? != 0 };
}

fields!(LEVEL_COLUMNS, LevelRecord, level_values, LevelRow, [
    SQLITE_LEVELS = "CREATE TABLE IF NOT EXISTS levels (run TEXT NOT NULL, sequence BIGINT NOT NULL, ", "PRIMARY KEY(run, sequence))";
    SQLITE_SERIES_LEVELS = "CREATE TABLE IF NOT EXISTS run_series_levels (run TEXT NOT NULL REFERENCES run_series(run) ON DELETE CASCADE, ordinal BIGINT NOT NULL, ", "PRIMARY KEY(run, ordinal))";
    PG_LEVELS = "CREATE TABLE IF NOT EXISTS wrq_level_series (run TEXT NOT NULL, sequence BIGINT NOT NULL, ", "PRIMARY KEY(run, sequence))";
    PG_SERIES_LEVELS = "CREATE TABLE IF NOT EXISTS wrq_tla_series_levels (run TEXT NOT NULL REFERENCES wrq_tla_series(run) ON DELETE CASCADE, ordinal BIGINT NOT NULL, ", "PRIMARY KEY(run, ordinal))";
], |r| {
    kind: text = &r.kind,
    from_depth: unsigned = r.from_depth,
    to_depth: unsigned = r.to_depth,
    size: unsigned = r.size,
    count_depth: unsigned = r.counts.depth,
    count_generated: unsigned = r.counts.generated,
    count_distinct: unsigned = r.counts.distinct,
    count_queue: unsigned = r.counts.queue,
    baseline_depth: unsigned = r.level_baseline.depth,
    baseline_generated: unsigned = r.level_baseline.generated,
    baseline_distinct: unsigned = r.level_baseline.distinct,
    baseline_queue: unsigned = r.level_baseline.queue,
    counts_known: flag = r.counts_known,
    running_ms: unsigned = r.running_ms,
    resolution_ms: unsigned = r.resolution_ms,
    coarse: flag = r.coarse,
    merged: flag = r.merged,
    resumes: unsigned = r.resumes,
    wall_ms: unsigned = r.wall_ms,
    memory_current: optional_unsigned = r.resources.memory_current,
    memory_peak: optional_unsigned = r.resources.memory_peak,
    engine_rss: optional_unsigned = r.resources.engine_rss,
    engine_accounted: optional_unsigned = r.resources.engine_accounted,
    disk_bytes: unsigned = r.resources.disk_bytes,
    disk_incomplete: flag = r.resources.disk_incomplete,
});

fields!(RUN_COLUMNS, RunEntry, run_values, RunRow, [
    SQLITE_RUNS = "CREATE TABLE IF NOT EXISTS run_history (", "entry_bytes BIGINT NOT NULL, PRIMARY KEY(run))";
    PG_RUNS = "CREATE TABLE IF NOT EXISTS wrq_tla_runs (", "entry_bytes BIGINT NOT NULL, PRIMARY KEY(run))";
], |r| {
    run: text = &r.run,
    project: text = &r.key.project,
    job: text = &r.key.job,
    configuration: text = &r.key.configuration,
    job_id: text = &r.job_id,
    engine: text = &r.engine,
    identity: text = &r.identity,
    spec_hash: optional_text = r.spec_hash.as_deref(),
    config_hash: optional_text = r.config_hash.as_deref(),
    size: optional_text = r.size.map(wrq_core::Size::name),
    host: text = &r.host,
    source_project: text = &r.source.project,
    source_worktree: text = &r.source.worktree,
    source_agent: optional_text = r.source.agent.as_deref(),
    source_branch: optional_text = r.source.branch.as_deref(),
    source_repository: optional_text = r.source.repository.as_deref(),
    source_owner: optional_text = r.source.owner.as_deref(),
    started_ms: unsigned = r.started_ms,
    ended_ms: unsigned = r.ended_ms,
    outcome: text = outcome_name(&r.outcome),
    exit_code: signed = match &r.outcome { Outcome::Failed(code) => Some(*code), _ => None },
    outcome_text: optional_text = match &r.outcome {
        Outcome::Paused(pause) => Some(&pause.text),
        Outcome::Error(text) => Some(text),
        _ => None,
    },
    pause_kind: optional_text = match &r.outcome { Outcome::Paused(pause) => Some(pause.kind.name()), _ => None },
    complete: flag = r.complete,
    running_ms: unsigned = r.running_ms,
    count_depth: unsigned = r.counts.depth,
    count_generated: unsigned = r.counts.generated,
    count_distinct: unsigned = r.counts.distinct,
    count_queue: unsigned = r.counts.queue,
    peak_memory: unsigned = r.peak_memory,
    peak_disk: unsigned = r.peak_disk,
    written_bytes: optional_unsigned = r.written_bytes,
    paused_ms: unsigned = r.paused_ms,
});

fn outcome_name(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::Passed => "passed",
        Outcome::Unexpected => "unexpected",
        Outcome::Failed(_) => "failed",
        Outcome::Oom => "oom",
        Outcome::Timeout => "timeout",
        Outcome::Cancelled => "cancelled",
        Outcome::Paused(_) => "paused",
        Outcome::Error(_) => "error",
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Value<'a>(Cell<'a>);

#[derive(Clone, Copy)]
enum Cell<'a> {
    Text(&'a str),
    Number(i64, i64),
    Null,
}

impl<'a> Value<'a> {
    pub(crate) fn text(value: &'a str) -> Self {
        Self(Cell::Text(value))
    }

    fn optional_text(value: Option<&'a str>) -> Self {
        value.map_or(Self(Cell::Null), Self::text)
    }

    pub(crate) fn unsigned(value: u64) -> Self {
        Self(Cell::Number(value as i64, 8))
    }

    fn optional_unsigned(value: Option<u64>) -> Self {
        value.map_or(Self(Cell::Null), Self::unsigned)
    }

    fn signed(value: Option<i32>) -> Self {
        Self(value.map_or(Cell::Null, |v| Cell::Number(i64::from(v), 4)))
    }

    fn flag(value: bool) -> Self {
        Self(Cell::Number(i64::from(value), 2))
    }

    // Logical bytes for retention: UTF-8 bytes and the declared widths of integer
    // columns, excluding indexes and database page overhead.
    fn bytes(self) -> i64 {
        match self.0 {
            Cell::Text(text) => text.len() as i64,
            Cell::Number(_, bytes) => bytes,
            Cell::Null => 0,
        }
    }
}

impl From<Value<'_>> for crate::postgres_store::PgParam {
    fn from(value: Value<'_>) -> Self {
        match value.0 {
            Cell::Text(text) => Self::text(text),
            Cell::Number(n, _) => Self::Int(n),
            Cell::Null => Self::Null,
        }
    }
}

impl rusqlite::ToSql for Value<'_> {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        use rusqlite::types::{ToSqlOutput, ValueRef};
        Ok(ToSqlOutput::Borrowed(match self.0 {
            Cell::Text(text) => ValueRef::Text(text.as_bytes()),
            Cell::Number(n, _) => ValueRef::Integer(n),
            Cell::Null => ValueRef::Null,
        }))
    }
}

pub(crate) trait Row {
    fn text(&mut self, index: usize) -> Result<Option<String>>;
    fn integer(&self, index: usize) -> Result<Option<i64>>;
}

impl Row for &rusqlite::Row<'_> {
    fn text(&mut self, index: usize) -> Result<Option<String>> {
        Ok(self.get(index)?)
    }
    fn integer(&self, index: usize) -> Result<Option<i64>> {
        Ok(self.get(index)?)
    }
}

impl Row for Vec<Option<String>> {
    fn text(&mut self, index: usize) -> Result<Option<String>> {
        self.get_mut(index)
            .context("missing text column")?
            .take()
            .map(crate::postgres_store::decode_text)
            .transpose()
    }
    fn integer(&self, index: usize) -> Result<Option<i64>> {
        Ok(self
            .get(index)
            .context("missing integer column")?
            .as_deref()
            .map(str::parse)
            .transpose()?)
    }
}

pub(crate) fn decode_level(row: impl Row, offset: usize) -> Result<LevelRecord> {
    let r = LevelRow::read(row, offset)?;
    Ok(LevelRecord {
        kind: r.kind,
        from_depth: r.from_depth,
        to_depth: r.to_depth,
        size: r.size,
        counts: Counts {
            depth: r.count_depth,
            generated: r.count_generated,
            distinct: r.count_distinct,
            queue: r.count_queue,
        },
        level_baseline: Counts {
            depth: r.baseline_depth,
            generated: r.baseline_generated,
            distinct: r.baseline_distinct,
            queue: r.baseline_queue,
        },
        counts_known: r.counts_known,
        running_ms: r.running_ms,
        resolution_ms: r.resolution_ms,
        coarse: r.coarse,
        merged: r.merged,
        resumes: r.resumes,
        wall_ms: r.wall_ms,
        resources: LevelResources {
            memory_current: r.memory_current,
            memory_peak: r.memory_peak,
            engine_rss: r.engine_rss,
            engine_accounted: r.engine_accounted,
            disk_bytes: r.disk_bytes,
            disk_incomplete: r.disk_incomplete,
        },
    })
}

pub(crate) fn decode_run(row: impl Row) -> Result<RunEntry> {
    let r = RunRow::read(row, 0)?;
    let outcome = match r.outcome.as_str() {
        "passed" => Outcome::Passed,
        "unexpected" => Outcome::Unexpected,
        "failed" => Outcome::Failed(r.exit_code.context("missing failure code")?),
        "oom" => Outcome::Oom,
        "timeout" => Outcome::Timeout,
        "cancelled" => Outcome::Cancelled,
        "error" => Outcome::Error(r.outcome_text.context("missing error text")?),
        "paused" => {
            let kind = match r.pause_kind.as_deref() {
                Some("requested") => PauseKind::Requested,
                Some("cap") => PauseKind::Cap,
                Some("interrupted") => PauseKind::Interrupted,
                Some("resume_failed") => PauseKind::ResumeFailed,
                kind => bail!("invalid pause kind: {kind:?}"),
            };
            Outcome::Paused(Pause::new(
                kind,
                r.outcome_text.context("missing pause text")?,
            ))
        }
        name => bail!("invalid run outcome: {name}"),
    };
    let size = r
        .size
        .map(|name| {
            wrq_core::Size::ALL
                .into_iter()
                .find(|size| size.name() == name)
                .with_context(|| format!("invalid run size: {name}"))
        })
        .transpose()?;
    Ok(RunEntry {
        run: r.run,
        key: RunKey {
            project: r.project,
            job: r.job,
            configuration: r.configuration,
        },
        job_id: r.job_id,
        engine: r.engine,
        identity: r.identity,
        spec_hash: r.spec_hash,
        config_hash: r.config_hash,
        size,
        host: r.host,
        source: Source {
            project: r.source_project,
            worktree: r.source_worktree,
            agent: r.source_agent,
            branch: r.source_branch,
            repository: r.source_repository,
            owner: r.source_owner,
        },
        started_ms: r.started_ms,
        ended_ms: r.ended_ms,
        outcome,
        complete: r.complete,
        running_ms: r.running_ms,
        counts: Counts {
            depth: r.count_depth,
            generated: r.count_generated,
            distinct: r.count_distinct,
            queue: r.count_queue,
        },
        peak_memory: r.peak_memory,
        peak_disk: r.peak_disk,
        written_bytes: r.written_bytes,
        paused_ms: r.paused_ms,
    })
}

pub(crate) fn decode_stored(row: impl Row) -> Result<StoredRun> {
    let offset = RUN_COLUMNS.matches(',').count();
    Ok(StoredRun {
        entry_bytes: row
            .integer(offset)?
            .context("missing entry bytes")?
            .try_into()?,
        series_bytes: row.integer(offset + 1)?.map(u64::try_from).transpose()?,
        entry: decode_run(row)?,
    })
}

pub(crate) fn decode_use(row: impl Row) -> Result<HistoryUse> {
    let count = |index| -> Result<u64> {
        Ok(row
            .integer(index)?
            .context("missing history aggregate")?
            .try_into()?)
    };
    Ok(HistoryUse {
        runs: count(0)?,
        series: count(1)?,
        bytes: count(2)?,
    })
}

pub(crate) fn entry_size(entry: &RunEntry) -> i64 {
    run_values(entry).map(Value::bytes).sum::<i64>() + 8 // entry_bytes
}

pub(crate) fn series_size(run: &str, records: &[LevelRecord]) -> i64 {
    let key_bytes = run.len() as i64 + 8; // (run, ordinal) or (run, series_bytes)
    key_bytes
        + records
            .iter()
            .map(|record| key_bytes + level_values(record).map(Value::bytes).sum::<i64>())
            .sum::<i64>()
}

pub(crate) struct Tables {
    pub save_entry: String,
    pub save_level: String,
    pub append_series_row: String,
    pub list_entries: String,
    pub list_stored: String,
    pub usage: String,
    pub read_series: String,
}

fn insert(table: &str, keys: &str, fields: &str, update: bool) -> String {
    let keys = keys.trim_end_matches(", ");
    let fields = fields.trim_end_matches(", ");
    let columns = format!("{keys}, {fields}");
    let binds = (1..=columns.matches(',').count() + 1)
        .map(|i| format!("${i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut statement = format!("INSERT INTO {table} ({columns}) VALUES ({binds})");
    if update {
        let changes = fields
            .split(", ")
            .map(|column| format!("{column}=excluded.{column}"))
            .collect::<Vec<_>>()
            .join(", ");
        statement.push_str(&format!(" ON CONFLICT ({keys}) DO UPDATE SET {changes}"));
    }
    statement
}

fn tables(history: &str, series: &str, samples: &str, levels: &str, pg: bool) -> Tables {
    let run_fields = RUN_COLUMNS
        .strip_prefix("run, ")
        .expect("run is the first history column");
    let run_columns = RUN_COLUMNS.trim_end_matches(", ");
    let columns = run_columns
        .split(", ")
        .map(|name| format!("h.{name}"))
        .collect::<Vec<_>>()
        .join(", ");
    let list_direction = if pg { "DESC" } else { "ASC" };
    let stored_order = if pg {
        "(h.ended_ms < 0) DESC, h.ended_ms DESC, h.run DESC"
    } else {
        "(h.ended_ms < 0), h.ended_ms, h.run"
    };
    Tables {
        save_entry: insert(history, "run", &format!("{run_fields}entry_bytes"), true),
        save_level: insert(levels, "run, sequence", LEVEL_COLUMNS, true),
        append_series_row: insert(samples, "run, ordinal", LEVEL_COLUMNS, false),
        list_entries: format!("SELECT {run_columns} FROM {history} WHERE project=$1 AND job=$2 AND configuration=$3 ORDER BY (ended_ms < 0) DESC, ended_ms DESC, run {list_direction}"),
        list_stored: format!("SELECT {columns}, h.entry_bytes, s.series_bytes FROM {history} h LEFT JOIN {series} s ON s.run=h.run ORDER BY {stored_order}"),
        usage: format!("SELECT (SELECT COUNT(*) FROM {history}), (SELECT COUNT(*) FROM {series}), (SELECT COALESCE(SUM(entry_bytes), 0) FROM {history}) + (SELECT COALESCE(SUM(series_bytes), 0) FROM {series})"),
        read_series: format!("SELECT {} FROM {series} s LEFT JOIN {samples} l ON l.run=s.run WHERE s.run=$1 ORDER BY l.ordinal", LEVEL_COLUMNS.trim_end_matches(", ")),
    }
}

pub(crate) static SQLITE: LazyLock<Tables> = LazyLock::new(|| {
    tables(
        "run_history",
        "run_series",
        "run_series_levels",
        "levels",
        false,
    )
});
pub(crate) static POSTGRES: LazyLock<Tables> = LazyLock::new(|| {
    tables(
        "wrq_tla_runs",
        "wrq_tla_series",
        "wrq_tla_series_levels",
        "wrq_level_series",
        true,
    )
});

pub(crate) const PG_RUNS_INDEX: &str = "CREATE INDEX IF NOT EXISTS wrq_tla_runs_key ON wrq_tla_runs (project, job, configuration, (ended_ms < 0) DESC, ended_ms DESC, run DESC)";
pub(crate) const PG_SERIES: &str = "CREATE TABLE IF NOT EXISTS wrq_tla_series (run TEXT NOT NULL PRIMARY KEY REFERENCES wrq_tla_runs(run) ON DELETE CASCADE, series_bytes BIGINT NOT NULL)";
pub(crate) const PG_LEVEL_ACK: &str = "CREATE TABLE IF NOT EXISTS wrq_level_ack (
    run TEXT PRIMARY KEY, owner TEXT NOT NULL, last_sequence BIGINT NOT NULL
)";

pub(crate) fn init(db: &Connection) -> Result<()> {
    for ddl in [
        SQLITE_RUNS,
        "CREATE INDEX IF NOT EXISTS run_history_key ON run_history (project, job, configuration, (ended_ms < 0) DESC, ended_ms DESC, run)",
        "CREATE TABLE IF NOT EXISTS run_series (run TEXT NOT NULL PRIMARY KEY REFERENCES run_history(run) ON DELETE CASCADE, series_bytes BIGINT NOT NULL)",
        SQLITE_SERIES_LEVELS,
        SQLITE_LEVELS,
        "CREATE TABLE IF NOT EXISTS level_seen (run TEXT NOT NULL, sequence BIGINT NOT NULL, owner TEXT NOT NULL, PRIMARY KEY(run, sequence))",
        "CREATE INDEX IF NOT EXISTS level_seen_owner ON level_seen(owner, run)",
    ] {
        db.execute_batch(ddl)?;
    }
    Ok(())
}

pub(crate) fn record(tx: &Transaction<'_>, entry: &RunEntry, series: &[LevelRecord]) -> Result<()> {
    tx.execute(
        &SQLITE.save_entry,
        rusqlite::params_from_iter(
            run_values(entry).chain([Value::unsigned(entry_size(entry) as u64)]),
        ),
    )?;
    tx.execute("DELETE FROM run_series WHERE run=?1", [&entry.run])?;
    tx.execute(
        "INSERT INTO run_series (run, series_bytes) VALUES (?1, ?2)",
        params![entry.run, series_size(&entry.run, series)],
    )?;
    let mut insert = tx.prepare_cached(&SQLITE.append_series_row)?;
    for (ordinal, record) in series.iter().enumerate() {
        let key = [Value::text(&entry.run), Value::unsigned(ordinal as u64)];
        insert.execute(rusqlite::params_from_iter(
            key.into_iter().chain(level_values(record)),
        ))?;
    }
    Ok(())
}

pub(crate) fn runs(db: &Connection, key: &RunKey) -> Result<Vec<RunEntry>> {
    let mut query = db.prepare_cached(&SQLITE.list_entries)?;
    let mut rows = query.query(params![key.project, key.job, key.configuration])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(decode_run(row)?);
    }
    Ok(out)
}

pub(crate) fn series(db: &Connection, run: &str) -> Result<Option<Vec<LevelRecord>>> {
    let mut query = db.prepare_cached(&SQLITE.read_series)?;
    let mut rows = query.query([run])?;
    let Some(first) = rows.next()? else {
        return Ok(None);
    };
    if matches!(first.get_ref(0)?, rusqlite::types::ValueRef::Null) {
        return Ok(Some(Vec::new()));
    }
    let mut out = vec![decode_level(first, 0)?];
    while let Some(row) = rows.next()? {
        out.push(decode_level(row, 0)?);
    }
    Ok(Some(out))
}

pub(crate) fn used(db: &Connection) -> Result<HistoryUse> {
    let mut query = db.prepare_cached(&SQLITE.usage)?;
    let mut rows = query.query([])?;
    decode_use(rows.next()?.context("missing history usage")?)
}

pub(crate) fn stored(db: &Connection) -> Result<Vec<StoredRun>> {
    let mut query = db.prepare_cached(&SQLITE.list_stored)?;
    let mut rows = query.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(decode_stored(row)?);
    }
    Ok(out)
}

pub(crate) fn save_level(
    db: &Connection,
    run: &str,
    sequence: i64,
    record: &LevelRecord,
) -> Result<()> {
    db.prepare_cached(&SQLITE.save_level)?
        .execute(rusqlite::params_from_iter(
            [Value::text(run), Value::unsigned(sequence as u64)]
                .into_iter()
                .chain(level_values(record)),
        ))?;
    Ok(())
}

pub(crate) fn exceeds_cap(db: &Connection, run: &str, cap: i64) -> Result<bool> {
    let excess = db
        .query_row(
            "SELECT 1 FROM levels WHERE run=?1 ORDER BY sequence LIMIT 1 OFFSET ?2",
            params![run, cap],
            |_| Ok(()),
        )
        .optional()?;
    Ok(excess.is_some())
}

pub(crate) fn drop(tx: &Transaction<'_>, table: &str, runs: &[String]) -> Result<()> {
    let mut delete = tx.prepare(&format!("DELETE FROM {table} WHERE run=?1"))?;
    for run in runs {
        delete.execute([run])?;
    }
    Ok(())
}

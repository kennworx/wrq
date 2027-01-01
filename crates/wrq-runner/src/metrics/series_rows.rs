//! Ordered level records in the live series and the supervisor's prior-level seed.
//! The attempt store uses the same columns, with attempt and collection keys in front.

use super::{Record, Resources};
use crate::Counts;
use rusqlite::{params, params_from_iter, Connection, Result, Row, ToSql};

pub(crate) fn create(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE levels (
            sequence INTEGER PRIMARY KEY CHECK (sequence > 0), kind TEXT NOT NULL,
            from_depth INTEGER NOT NULL, to_depth INTEGER NOT NULL, size INTEGER NOT NULL,
            depth INTEGER NOT NULL, generated INTEGER NOT NULL, distinct_states INTEGER NOT NULL,
            queue INTEGER NOT NULL, baseline_depth INTEGER NOT NULL, baseline_generated INTEGER NOT NULL,
            baseline_distinct INTEGER NOT NULL, baseline_queue INTEGER NOT NULL,
            counts_known INTEGER NOT NULL CHECK (counts_known IN (0,1)), running_ms INTEGER NOT NULL,
            resolution_ms INTEGER NOT NULL, coarse INTEGER NOT NULL CHECK (coarse IN (0,1)),
            merged INTEGER NOT NULL CHECK (merged IN (0,1)), resumes INTEGER NOT NULL, wall_ms INTEGER NOT NULL,
            memory_current INTEGER, memory_peak INTEGER, engine_rss INTEGER, engine_accounted INTEGER,
            disk_bytes INTEGER NOT NULL, disk_incomplete INTEGER NOT NULL CHECK (disk_incomplete IN (0,1))
        ) STRICT;",
    )
}

pub(crate) fn insert(db: &Connection, sequence: u64, record: &Record) -> Result<()> {
    put(
        db,
        "INSERT INTO levels VALUES (
            :sequence, :kind, :from_depth, :to_depth, :size, :depth, :generated, :distinct_states, :queue,
            :baseline_depth, :baseline_generated, :baseline_distinct, :baseline_queue, :counts_known,
            :running_ms, :resolution_ms, :coarse, :merged, :resumes, :wall_ms, :memory_current,
            :memory_peak, :engine_rss, :engine_accounted, :disk_bytes, :disk_incomplete)",
        params![sequence],
        record,
    )
}

// Like attempt_rows, retain all 64 bits of counters and saturated durations in SQLite INTEGER.
// Only sequence is ordered in SQL, so it uses a checked positive signed integer instead.
pub(crate) fn put(db: &Connection, sql: &str, key: &[&dyn ToSql], r: &Record) -> Result<()> {
    let c = r.counts;
    let b = r.level_baseline;
    let resources = &r.resources;
    let values = params![
        r.kind,
        r.from_depth.cast_signed(),
        r.to_depth.cast_signed(),
        r.size.cast_signed(),
        c.depth.cast_signed(),
        c.generated.cast_signed(),
        c.distinct.cast_signed(),
        c.queue.cast_signed(),
        b.depth.cast_signed(),
        b.generated.cast_signed(),
        b.distinct.cast_signed(),
        b.queue.cast_signed(),
        r.counts_known,
        r.running_ms.cast_signed(),
        r.resolution_ms.cast_signed(),
        r.coarse,
        r.merged,
        r.resumes.cast_signed(),
        r.wall_ms.cast_signed(),
        resources.memory_current.map(u64::cast_signed),
        resources.memory_peak.map(u64::cast_signed),
        resources.engine_rss.map(u64::cast_signed),
        resources.engine_accounted.map(u64::cast_signed),
        resources.disk_bytes.cast_signed(),
        resources.disk_incomplete
    ];
    db.prepare_cached(sql)?
        .execute(params_from_iter(key.iter().chain(values).copied()))?;
    Ok(())
}

pub(crate) fn record(r: &Row<'_>) -> Result<Record> {
    let u = |column: &str| r.get::<_, i64>(column).map(i64::cast_unsigned);
    let optional = |column: &str| {
        r.get::<_, Option<i64>>(column)
            .map(|value| value.map(i64::cast_unsigned))
    };
    Ok(Record {
        kind: r.get("kind")?,
        from_depth: u("from_depth")?,
        to_depth: u("to_depth")?,
        size: u("size")?,
        counts: Counts {
            depth: u("depth")?,
            generated: u("generated")?,
            distinct: u("distinct_states")?,
            queue: u("queue")?,
        },
        level_baseline: Counts {
            depth: u("baseline_depth")?,
            generated: u("baseline_generated")?,
            distinct: u("baseline_distinct")?,
            queue: u("baseline_queue")?,
        },
        counts_known: r.get("counts_known")?,
        running_ms: u("running_ms")?,
        resolution_ms: u("resolution_ms")?,
        coarse: r.get("coarse")?,
        merged: r.get("merged")?,
        resumes: u("resumes")?,
        wall_ms: u("wall_ms")?,
        resources: Resources {
            memory_current: optional("memory_current")?,
            memory_peak: optional("memory_peak")?,
            engine_rss: optional("engine_rss")?,
            engine_accounted: optional("engine_accounted")?,
            disk_bytes: u("disk_bytes")?,
            disk_incomplete: r.get("disk_incomplete")?,
        },
    })
}

fn invalid_sequence() -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Integer,
        "missing or out-of-order series sequence".into(),
    )
}

pub(super) fn append(db: &Connection, sequence: u64, record: &Record) -> Result<()> {
    // Refuse to extend a stale or damaged prefix, even if its final row is still present.
    let complete: bool = db.query_row(
        "SELECT (SELECT count(*) FROM levels) = ?1 AND (SELECT max(sequence) FROM levels) = ?1",
        [sequence - 1],
        |r| r.get(0),
    )?;
    if !complete {
        return Err(invalid_sequence());
    }
    insert(db, sequence, record)
}

pub(super) fn visit(db: &Connection, mut accept: impl FnMut(u64, Record)) -> Result<u64> {
    let mut statement = db.prepare("SELECT * FROM levels ORDER BY sequence")?;
    let mut rows = statement.query([])?;
    let mut count = 0_u64;
    while let Some(row) = rows.next()? {
        count += 1;
        if row.get::<_, i64>("sequence")?.cast_unsigned() != count {
            return Err(invalid_sequence());
        }
        accept(count, record(row)?);
    }
    Ok(count)
}

pub(crate) fn read(db: &Connection) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    visit(db, |_, record| records.push(record))?;
    Ok(records)
}

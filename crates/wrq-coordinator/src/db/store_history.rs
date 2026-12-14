//! The SQLite tables of the run history: an entry per run with its key in columns, and its
//! level series apart, compressed, so listing a key's runs never reads one.
use crate::{HistoryUse, RunEntry, RunKey, StoredRun};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use wrq_runner::LevelRecord;

/// Bring the store to the current schema: version 1 added the run history to stores that
/// had only the queue and its level rows.
pub(crate) fn migrate(db: &Connection) -> Result<()> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version < 1 {
        let tx = db.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE run_history (run TEXT PRIMARY KEY, project TEXT NOT NULL, job TEXT NOT NULL,
                configuration TEXT NOT NULL, ended_ms INTEGER NOT NULL, json TEXT NOT NULL);
            CREATE INDEX run_history_key ON run_history(project, job, configuration, ended_ms);
            CREATE TABLE run_series (run TEXT PRIMARY KEY REFERENCES run_history(run) ON DELETE CASCADE,
                data BLOB NOT NULL);
            PRAGMA user_version = 1;",
        )?;
        tx.commit()?;
    }
    Ok(())
}

const UPSERT_ENTRY: &str = "INSERT INTO run_history(run, project, job, configuration, ended_ms, json) VALUES (?1,?2,?3,?4,?5,?6)
    ON CONFLICT(run) DO UPDATE SET ended_ms=excluded.ended_ms, json=excluded.json";
const UPSERT_SERIES: &str = "INSERT INTO run_series(run, data) VALUES (?1,?2)
    ON CONFLICT(run) DO UPDATE SET data=excluded.data";

pub(crate) fn record(tx: &Transaction<'_>, entry: &RunEntry, series: &[LevelRecord]) -> Result<()> {
    let key = &entry.key;
    let ended = i64::try_from(entry.ended_ms)?;
    let json = serde_json::to_string(entry)?;
    let row = (
        &entry.run,
        &key.project,
        &key.job,
        &key.configuration,
        ended,
        json,
    );
    tx.execute(UPSERT_ENTRY, row)?;
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    serde_json::to_writer(&mut packed, series)?;
    let data = packed.finish()?;
    tx.execute(UPSERT_SERIES, (&entry.run, data))?;
    Ok(())
}

pub(crate) fn runs(db: &Connection, key: &RunKey) -> Result<Vec<RunEntry>> {
    let mut query = db.prepare(
        "SELECT json FROM run_history WHERE project=?1 AND job=?2 AND configuration=?3
         ORDER BY ended_ms DESC, run",
    )?;
    let rows = query.query_map(params![key.project, key.job, key.configuration], |row| {
        row.get::<_, String>(0)
    })?;
    rows.map(|json| Ok(serde_json::from_str(&json?)?)).collect()
}

pub(crate) fn series(db: &Connection, run: &str) -> Result<Option<Vec<LevelRecord>>> {
    let data: Option<Vec<u8>> = db
        .query_row("SELECT data FROM run_series WHERE run=?1", [run], |row| {
            row.get(0)
        })
        .optional()?;
    data.map(|bytes| {
        Ok(serde_json::from_reader(flate2::read::GzDecoder::new(
            bytes.as_slice(),
        ))?)
    })
    .transpose()
}

pub(crate) fn used(db: &Connection) -> Result<HistoryUse> {
    let (runs, series, bytes): (i64, i64, i64) = db.query_row(
        "SELECT (SELECT COUNT(*) FROM run_history), (SELECT COUNT(*) FROM run_series),
            (SELECT COALESCE(SUM(LENGTH(CAST(json AS BLOB))), 0) FROM run_history)
            + (SELECT COALESCE(SUM(LENGTH(data)), 0) FROM run_series)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok(HistoryUse {
        runs: runs.try_into()?,
        series: series.try_into()?,
        bytes: bytes.try_into()?,
    })
}

pub(crate) fn stored(db: &Connection) -> Result<Vec<StoredRun>> {
    let mut query = db.prepare(
        "SELECT h.json, LENGTH(CAST(h.json AS BLOB)), LENGTH(s.data)
         FROM run_history h LEFT JOIN run_series s ON s.run = h.run ORDER BY h.ended_ms, h.run",
    )?;
    let rows = query.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, Option<i64>>(2)?,
        ))
    })?;
    rows.map(|row| {
        let (json, entry_bytes, series_bytes) = row?;
        Ok(StoredRun {
            entry: serde_json::from_str(&json)?,
            entry_bytes: entry_bytes.try_into()?,
            series_bytes: series_bytes.map(u64::try_from).transpose()?,
        })
    })
    .collect()
}

/// Delete the rows of `runs` from `table`, one of the two history tables.
pub(crate) fn drop(tx: &Transaction<'_>, table: &str, runs: &[String]) -> Result<()> {
    let mut delete = tx.prepare(&format!("DELETE FROM {table} WHERE run=?1"))?;
    for run in runs {
        delete.execute([run])?;
    }
    Ok(())
}

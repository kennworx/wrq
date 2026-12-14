//! Read ready and pending ended jobs under one SQLite snapshot.

use std::path::Path;

use anyhow::Result;
use rusqlite::{types::ValueRef, Connection, OpenFlags, Row};

use crate::Job;

pub(crate) fn open(root: &Path) -> Result<Connection> {
    let path = root.join("state.sqlite");
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(Into::into)
}

/// Find pending IDs without referencing the payload. The dirty index covers inserts and edits;
/// the primary-key interval covers the remaining schema-9 rows, which need not have a key yet.
pub(crate) fn pending(db: &Connection) -> Result<Vec<String>> {
    let mut select = db.prepare_cached(
        "SELECT job_id FROM ended_job_keys WHERE cursor_ms IS NULL
         UNION ALL
         SELECT e.id FROM ended_job_scan s CROSS JOIN ended_jobs e
         WHERE e.id >= coalesce(s.after_id,'') AND e.id IS NOT s.after_id AND e.id <= s.last_id
         AND NOT EXISTS (SELECT 1 FROM ended_job_keys k WHERE k.job_id=e.id)",
    )?;
    let ids = select.query_map([], |row| row.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn legacy(db: &Connection, id: &str) -> Result<Job> {
    crate::store::ended_job_in_snapshot(db, id)?
        .ok_or_else(|| anyhow::anyhow!("missing pending ended job {id}"))
}

const SELECT_TEXT_ITEMS: &str =
    "SELECT value FROM ended_job_text_items WHERE job_id=? AND kind=? ORDER BY position";

/// Read a single ordered list from the projection's text child table.
pub(crate) fn text_items(db: &Connection, id: &str, kind: &str) -> Result<Vec<String>> {
    let mut select = db.prepare_cached(SELECT_TEXT_ITEMS)?;
    let rows = select.query_map([id, kind], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Schema 10 writes large unsigned values as ordered big-endian blobs.
pub(crate) fn unsigned(row: &Row<'_>, column: &str) -> Result<Option<u64>> {
    match row.get_ref(column)? {
        ValueRef::Null => Ok(None),
        ValueRef::Integer(n) => Ok(Some(u64::try_from(n)?)),
        ValueRef::Blob(bytes) => Ok(Some(u64::from_be_bytes(bytes.try_into()?))),
        _ => anyhow::bail!("invalid unsigned ended-job column {column}"),
    }
}

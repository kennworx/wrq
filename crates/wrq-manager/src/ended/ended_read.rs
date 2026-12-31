//! Read ended-job views under one SQLite snapshot.

use std::path::Path;

use anyhow::{Context as _, Result};
use rusqlite::{types::ValueRef, Connection, OpenFlags, Row};
use wrq_core::UnixMillis;

pub(crate) fn open(root: &Path) -> Result<Connection> {
    let path = root.join("state.sqlite");
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(Into::into)
}

const SELECT_TEXT_ITEMS: &str =
    "SELECT value FROM ended_job_text_items WHERE job_id=? AND kind=? ORDER BY position";

/// Read a single ordered list from the projection's text child table.
pub(crate) fn text_items(db: &Connection, id: &str, kind: &str) -> Result<Vec<String>> {
    let mut select = db.prepare_cached(SELECT_TEXT_ITEMS)?;
    let rows = select.query_map([id, kind], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn wire_time(ms: u64) -> Result<String> {
    UnixMillis::from_millis(ms)
        .to_utc_text()
        .context("ended timestamp outside the UTC range")
}

pub(super) fn wire_time_column(row: &Row<'_>, column: &str) -> Result<Option<String>> {
    unsigned(row, column)?.map(wire_time).transpose()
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

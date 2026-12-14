//! Durable storage for unsettled volume-name reservations, in the runner state root.
#![allow(
    dead_code,
    reason = "wires only the start reader; write and settlement are wired separately"
)]

use crate::runner::Result;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::{collections::BTreeSet, io, path::Path, time::Duration};

const FILE: &str = "volume-reservations.sqlite";

pub(crate) struct VolumeReservations(Connection);

pub(crate) struct VolumeReservation {
    generation: i64,
    name: String,
    pub(crate) owner_evidence: Value,
    pub(crate) reserved_ms: i64,
}

impl VolumeReservations {
    /// Restore only the names needed by the start fence, without creating or migrating state.
    pub(crate) fn restore_names(root: &Path) -> Result<BTreeSet<String>> {
        let path = root.join(FILE);
        match path.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
            result => result?,
        };
        let read = || -> rusqlite::Result<_> {
            let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            db.busy_timeout(Duration::from_millis(100))?;
            let mut query = db.prepare("SELECT name FROM volume_reservations")?;
            let rows = query.query_map([], |row| row.get(0))?;
            rows.collect()
        };
        read().map_err(|error| {
            io::Error::other(format!(
                "restore volume reservations {}: {error}",
                path.display()
            ))
            .into()
        })
    }

    pub(crate) fn open(root: &Path) -> Result<Self> {
        let db = Connection::open(root.join(FILE))?;
        db.busy_timeout(Duration::from_millis(100))?;
        db.execute_batch(
            "PRAGMA synchronous = FULL;
             CREATE TABLE IF NOT EXISTS volume_reservations (
                 generation INTEGER PRIMARY KEY AUTOINCREMENT,
                 name TEXT NOT NULL UNIQUE,
                 owner_evidence TEXT NOT NULL,
                 reserved_ms INTEGER NOT NULL
             );",
        )?;
        Ok(Self(db))
    }

    /// Recover the current reservation, without expiring it by age.
    pub(crate) fn get(&self, name: &str) -> Result<Option<VolumeReservation>> {
        let row = self
            .0
            .query_row(
                "SELECT generation, owner_evidence, reserved_ms FROM volume_reservations
                 WHERE name = ?1",
                [name],
                |row| Ok((row.get(0)?, row.get::<_, String>(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((generation, evidence, reserved_ms)) = row else {
            return Ok(None);
        };
        Ok(Some(VolumeReservation {
            generation,
            name: name.into(),
            owner_evidence: serde_json::from_str(&evidence)?,
            reserved_ms,
        }))
    }

    /// Commit a new reservation. `None` means the name is already held, even by identical evidence.
    pub(crate) fn reserve(
        &self,
        name: &str,
        owner_evidence: &Value,
        reserved_ms: i64,
    ) -> Result<Option<VolumeReservation>> {
        let inserted = self.0.execute(
            "INSERT INTO volume_reservations (name, owner_evidence, reserved_ms)
             VALUES (?1, ?2, ?3) ON CONFLICT(name) DO NOTHING",
            params![name, serde_json::to_string(owner_evidence)?, reserved_ms],
        )?;
        Ok((inserted == 1).then(|| VolumeReservation {
            generation: self.0.last_insert_rowid(),
            name: name.into(),
            owner_evidence: owner_evidence.clone(),
            reserved_ms,
        }))
    }

    /// Release only the observed reservation. A generation is never reused within this store,
    /// even when the same name, evidence and time are reserved again.
    pub(crate) fn release(&self, reservation: &VolumeReservation) -> Result<bool> {
        Ok(self.0.execute(
            "DELETE FROM volume_reservations WHERE name = ?1 AND generation = ?2",
            params![reservation.name, reservation.generation],
        )? == 1)
    }
}

#[cfg(test)]
#[path = "tests/volume_reservations_tests.rs"]
mod tests;

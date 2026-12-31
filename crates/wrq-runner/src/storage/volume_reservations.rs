//! Durable storage for unsettled volume-name reservations, in the runner state root.
#![allow(
    dead_code,
    reason = "wires only the start reader; write and settlement are wired separately"
)]

use crate::runner::Result;
use rusqlite::{
    config::DbConfig, params, Connection, OpenFlags, OptionalExtension, TransactionBehavior,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
    time::Duration,
};

const FILE: &str = "volume-reservations.sqlite";
const SCHEMA_VERSION: i64 = 1;

pub(crate) struct VolumeReservations(Connection);

pub(crate) struct VolumeReservation {
    generation: i64,
    name: String,
    pub(crate) owner_evidence: VolumeOwnerEvidence,
    pub(crate) reserved_ms: i64,
}

/// Volume inspection evidence used to identify a Docker volume across retries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct VolumeOwnerEvidence {
    pub(crate) created_at: Option<String>,
    pub(crate) labels: Option<BTreeMap<String, String>>,
    pub(crate) options: Option<BTreeMap<String, String>>,
}

fn fresh_schema(db: &Connection, path: &Path, allow_empty: bool) -> Result<bool> {
    let (version, has_schema): (i64, bool) = db.query_row(
        "SELECT user_version, EXISTS(SELECT 1 FROM sqlite_schema) FROM pragma_user_version",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    match (version, has_schema) {
        (SCHEMA_VERSION, true) => Ok(false),
        (0, false) if allow_empty => Ok(true),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, format!(
            "unsupported volume reservation database schema (version {version}) at {}; use a fresh volume reservation database",
            path.display()
        )).into()),
    }
}

impl VolumeReservations {
    pub(crate) fn check_existing_schema(root: &Path) -> Result<()> {
        Self::read_existing(root, |_| Ok(()))
    }

    /// Restore only the names needed by the start fence, without creating or migrating state.
    pub(crate) fn restore_names(root: &Path) -> Result<BTreeSet<String>> {
        Self::read_existing(root, |db| {
            let mut query = db.prepare("SELECT name FROM volume_reservations")?;
            let rows = query.query_map([], |row| row.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    fn read_existing<T: Default>(
        root: &Path,
        read: impl FnOnce(&Connection) -> Result<T>,
    ) -> Result<T> {
        let path = root.join(FILE);
        match path.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
            result => result?,
        };
        let open = || -> Result<T> {
            let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            db.busy_timeout(Duration::from_millis(100))?;
            fresh_schema(&db, &path, false)?;
            read(&db)
        };
        open().map_err(|error| {
            io::Error::other(format!(
                "restore volume reservations {}: {error}",
                path.display()
            ))
            .into()
        })
    }

    pub(crate) fn open(root: &Path) -> Result<Self> {
        let path = root.join(FILE);
        let mut db = Connection::open(&path)?;
        // Closing a rejected writable connection must not checkpoint a legacy WAL.
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
        db.busy_timeout(Duration::from_millis(100))?;
        let fresh = fresh_schema(&db, &path, true)?;
        db.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;
        if fresh {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if fresh_schema(&tx, &path, true)? {
                tx.execute_batch(
                    "CREATE TABLE volume_reservations (
                         generation INTEGER PRIMARY KEY AUTOINCREMENT,
                         name TEXT NOT NULL UNIQUE,
                         reserved_ms INTEGER NOT NULL,
                         created_at TEXT,
                         has_labels INTEGER NOT NULL,
                         has_options INTEGER NOT NULL
                     ) STRICT;
                     CREATE TABLE volume_reservation_evidence (
                         generation INTEGER NOT NULL REFERENCES volume_reservations(generation) ON DELETE CASCADE,
                         kind TEXT NOT NULL CHECK (kind IN ('label', 'option')),
                         name TEXT NOT NULL,
                         value TEXT NOT NULL,
                         PRIMARY KEY (generation, kind, name)
                     ) STRICT;",
                )?;
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            tx.commit()?;
        }
        db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false)?;
        Ok(Self(db))
    }

    /// Recover the current reservation, without expiring it by age.
    pub(crate) fn get(&self, name: &str) -> Result<Option<VolumeReservation>> {
        let tx = self.0.unchecked_transaction()?;
        let row = tx
            .query_row(
                "SELECT generation, reserved_ms, created_at, has_labels, has_options
             FROM volume_reservations WHERE name = ?1",
                [name],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, bool>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((generation, reserved_ms, created_at, has_labels, has_options)) = row else {
            return Ok(None);
        };
        let read_map = |kind| -> rusqlite::Result<BTreeMap<String, String>> {
            let mut query = tx.prepare_cached(
                "SELECT name, value FROM volume_reservation_evidence WHERE generation = ?1 AND kind = ?2",
            )?;
            let rows = query.query_map(params![generation, kind], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
            rows.collect()
        };
        let owner_evidence = VolumeOwnerEvidence {
            created_at,
            labels: has_labels.then(|| read_map("label")).transpose()?,
            options: has_options.then(|| read_map("option")).transpose()?,
        };
        Ok(Some(VolumeReservation {
            generation,
            name: name.into(),
            owner_evidence,
            reserved_ms,
        }))
    }

    /// Commit a new reservation. `None` means the name is already held, even by identical evidence.
    pub(crate) fn reserve(
        &self,
        name: &str,
        owner_evidence: &VolumeOwnerEvidence,
        reserved_ms: i64,
    ) -> Result<Option<VolumeReservation>> {
        let tx = self.0.unchecked_transaction()?;
        let inserted = tx.execute(
            "INSERT INTO volume_reservations (name, reserved_ms, created_at, has_labels, has_options)
             VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(name) DO NOTHING",
            params![name, reserved_ms, owner_evidence.created_at, owner_evidence.labels.is_some(), owner_evidence.options.is_some()],
        )?;
        if inserted == 0 {
            return Ok(None);
        }
        let generation = tx.last_insert_rowid();
        {
            let mut insert = tx.prepare_cached(
                "INSERT INTO volume_reservation_evidence (generation, kind, name, value)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (kind, map) in [
                ("label", &owner_evidence.labels),
                ("option", &owner_evidence.options),
            ] {
                if let Some(map) = map {
                    for (key, value) in map {
                        insert.execute(params![generation, kind, key, value])?;
                    }
                }
            }
        }
        tx.commit()?;
        Ok(Some(VolumeReservation {
            generation,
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

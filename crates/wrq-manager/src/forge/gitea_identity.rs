//! The external runner consumes a `.runner` file. Only render it for dispatch; the
//! manager keeps individual credential fields and the original ordered Docker mappings.

use crate::forgejo_job::SecretBytes;
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
pub(in crate::forge) struct Runner {
    // Connect encodes int64 as a decimal string. The daemon expects a number.
    #[serde(deserialize_with = "runner_id")]
    pub(in crate::forge) id: u64,
    #[serde(skip_deserializing)]
    pub(in crate::forge) address: String,
    pub(in crate::forge) uuid: String,
    pub(in crate::forge) name: String,
    pub(in crate::forge) token: String,
    pub(in crate::forge) labels: Vec<String>,
    #[serde(default)]
    pub(in crate::forge) ephemeral: bool,
}

fn runner_id<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    String::deserialize(deserializer)?
        .parse()
        .map_err(serde::de::Error::custom)
}

impl Runner {
    pub(in crate::forge) fn secret(&self) -> Result<SecretBytes> {
        Ok(SecretBytes(serde_json::to_vec(self)?))
    }

    pub(super) fn insert(&self, db: &Connection, entry: i64) -> Result<()> {
        ensure!(!self.ephemeral, "cannot lease an ephemeral Gitea runner");
        db.execute(
            "INSERT INTO gitea_runner VALUES (?,?,?,?,?)",
            params![
                entry,
                self.address,
                self.uuid,
                self.token,
                self.labels.len()
            ],
        )?;
        let mut insert = db.prepare("INSERT INTO gitea_label VALUES (?,?,?)")?;
        for (position, label) in self.labels.iter().enumerate() {
            insert.execute(params![entry, position, label])?;
        }
        Ok(())
    }

    pub(super) fn load(db: &Connection, entry: i64, id: u64, name: String) -> Result<Self> {
        let (address, uuid, token, count) = db.query_row(
            "SELECT address, uuid, token, label_count FROM gitea_runner WHERE registration=?",
            [entry],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get::<_, usize>(3)?,
                ))
            },
        )?;
        let mut query = db.prepare(
            "SELECT position,label FROM gitea_label WHERE registration=? ORDER BY position",
        )?;
        let mut rows = query.query([entry])?;
        let mut labels = Vec::new();
        while let Some(row) = rows.next()? {
            ensure!(
                row.get::<_, usize>(0)? == labels.len(),
                "invalid Gitea label order"
            );
            labels.push(row.get(1)?);
        }
        ensure!(labels.len() == count, "missing Gitea labels");
        Ok(Self {
            id,
            name,
            address,
            uuid,
            token,
            labels,
            ephemeral: false,
        })
    }
}

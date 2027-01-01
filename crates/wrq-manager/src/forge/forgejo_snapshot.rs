//! Freeze the coordinator's parsed registration outside the ledger. Only render the
//! runner's JSON card or connections YAML when handing it to the executing host.

use super::{Format, Malformed, Registration};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde::Serialize;
use std::{os::unix::fs::PermissionsExt, path::Path};
use wrq_runner::snapshot_db;

const SCHEMA: &str = "
CREATE TABLE forgejo_registration (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    format TEXT NOT NULL CHECK (format IN ('runner','connections')),
    instance TEXT NOT NULL CHECK (length(instance)>0),
    uuid TEXT NOT NULL CHECK (length(uuid)>0),
    token TEXT NOT NULL CHECK (length(token)>0),
    runner_id INTEGER, runner_name TEXT, ephemeral INTEGER CHECK (ephemeral IN (0,1)),
    connection_name TEXT,
    label_count INTEGER NOT NULL CHECK (label_count>=0),
    CHECK ((format='runner' AND connection_name IS NULL) OR
           (format='connections' AND connection_name IS NOT NULL AND runner_id IS NULL
            AND runner_name IS NULL AND ephemeral IS NULL))
) STRICT;
CREATE TABLE forgejo_label (
    position INTEGER PRIMARY KEY CHECK (position>=0),
    label TEXT NOT NULL
) STRICT;
CREATE TABLE forgejo_parse_failure (
    singleton INTEGER PRIMARY KEY CHECK (singleton=1),
    format TEXT NOT NULL CHECK (format IN ('runner','connections')),
    line INTEGER
) STRICT;";

impl Registration {
    pub(in crate::forge) fn publish_snapshot(path: &Path, bytes: &[u8]) -> Result<()> {
        let text = std::str::from_utf8(bytes).context("invalid Forgejo registration encoding")?;
        let format = if text.trim_start().starts_with('{') {
            "runner"
        } else {
            "connections"
        };
        let parsed = Self::parse(text);
        snapshot_db::publish(path, |db| {
            db.execute_batch(SCHEMA)?;
            match parsed {
                Ok(card) => {
                    db.execute(
                        "INSERT INTO forgejo_registration VALUES (1,?,?,?,?,?,?,?,?,?)",
                        params![
                            format,
                            card.instance,
                            card.uuid,
                            card.token,
                            card.runner_id.map(u64::cast_signed),
                            card.runner_name,
                            card.ephemeral,
                            card.connection_name,
                            card.labels.len()
                        ],
                    )?;
                    let mut insert = db.prepare("INSERT INTO forgejo_label VALUES (?,?)")?;
                    for (position, label) in card.labels.iter().enumerate() {
                        insert.execute(params![position, label])?;
                    }
                }
                Err(error) => {
                    // Validation remains a launch failure, not a poll failure. Never save
                    // unparseable input or parser messages containing arbitrary secret data.
                    let line = error.downcast_ref::<Malformed>().map(|error| error.line);
                    db.execute(
                        "INSERT INTO forgejo_parse_failure VALUES (1,?,?)",
                        params![format, line],
                    )?;
                }
            }
            Ok(())
        })?;
        Ok(())
    }

    pub(in crate::forge) fn snapshot_for_runner(path: &Path) -> Result<Vec<u8>> {
        let meta = path
            .symlink_metadata()
            .context("missing Forgejo registration snapshot")?;
        ensure!(
            meta.is_file() && meta.permissions().mode() & 0o7777 == 0o600,
            "the Forgejo registration snapshot must be a regular file with mode 600"
        );
        let db = snapshot_db::open(path)
            .map_err(|_| anyhow::anyhow!("cannot open Forgejo registration snapshot"))?;
        let format = |row: &rusqlite::Row<'_>| match row.get_ref(0)?.as_str()? {
            "runner" => Ok(Format::Runner),
            "connections" => Ok(Format::Connections),
            _ => Err(rusqlite::Error::InvalidQuery),
        };
        let failure = db
            .query_row(
                "SELECT format,line FROM forgejo_parse_failure WHERE singleton=1",
                [],
                |row| Ok((format(row)?, row.get::<_, Option<usize>>(1)?)),
            )
            .optional();
        if let Some((format, line)) =
            failure.map_err(|_| anyhow::anyhow!("invalid Forgejo registration snapshot"))?
        {
            if let Some(line) = line {
                anyhow::bail!(
                    "cannot parse the Forgejo registration snapshot: {}",
                    Malformed { format, line }
                );
            }
            anyhow::bail!("cannot parse the Forgejo registration snapshot");
        }
        let read = || -> rusqlite::Result<Self> {
            let (mut card,count) = db.query_row(
                "SELECT format,instance,uuid,token,runner_id,runner_name,ephemeral,connection_name,label_count
                 FROM forgejo_registration WHERE singleton=1", [], |row| Ok((Self {
                    format: format(row)?, instance:row.get(1)?, uuid:row.get(2)?, token:row.get(3)?,
                    runner_id:row.get::<_,Option<i64>>(4)?.map(i64::cast_unsigned), runner_name:row.get(5)?,
                    ephemeral:row.get(6)?, connection_name:row.get(7)?, labels:Vec::new(),
                },row.get::<_,usize>(8)?)))?;
            let mut query =
                db.prepare("SELECT position,label FROM forgejo_label ORDER BY position")?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                if row.get::<_, usize>(0)? != card.labels.len() {
                    return Err(rusqlite::Error::InvalidQuery);
                }
                card.labels.push(row.get(1)?);
            }
            if card.labels.len() != count {
                return Err(rusqlite::Error::InvalidQuery);
            }
            Ok(card)
        };
        read()
            .map_err(|_| anyhow::anyhow!("invalid Forgejo registration snapshot"))?
            .runner_bytes()
    }

    fn runner_bytes(self) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        struct Card {
            #[serde(skip_serializing_if = "Option::is_none")]
            id: Option<u64>,
            uuid: String,
            #[serde(skip_serializing_if = "Option::is_none")]
            name: Option<String>,
            token: String,
            address: String,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            labels: Vec<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            ephemeral: Option<bool>,
        }
        match self.format {
            Format::Runner => Ok(serde_json::to_vec(&Card {
                id: self.runner_id,
                uuid: self.uuid,
                name: self.runner_name,
                token: self.token,
                address: self.instance,
                labels: self.labels,
                ephemeral: self.ephemeral,
            })?),
            Format::Connections => {
                let name = self
                    .connection_name
                    .context("missing Forgejo connection name")?;
                let config = serde_json::json!({"server":{"connections":{name:{
                    "url":self.instance, "uuid":self.uuid, "token":self.token, "labels":self.labels
                }}}});
                Ok(serde_norway::to_string(&config)?.into_bytes())
            }
        }
    }
}

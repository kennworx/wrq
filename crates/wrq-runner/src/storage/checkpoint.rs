//! Immutable host-local checkpoint snapshots, independent of attempt log retention.
use crate::{
    runner::{valid_id, Result, Runner},
    Attempt, Recovery,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// A complete checkpoint owned by this host. Each resume copies it before starting the engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// Attempt that wrote this snapshot.
    pub attempt: String,
    /// Original TLC recovery parameters.
    pub recovery: Recovery,
}

const METADATA: &str = ".wrq-checkpoint.sqlite";

/// Commit the recovery parameters and known engine time together with the checkpoint files.
struct RecordedCheckpoint {
    checkpoint: Checkpoint,
    facts: Option<crate::ExecFacts>,
}

impl RecordedCheckpoint {
    fn load(path: &Path, id: &str) -> std::io::Result<Self> {
        crate::snapshot_db::load(path, |db| {
            db.query_row(
                "SELECT cpus, fingerprint, has_facts FROM checkpoint WHERE id = 1 AND attempt = ?",
                [id],
                |row| {
                    let recovery = Recovery {
                        cpus: row.get(0)?,
                        fingerprint: row.get::<_, Option<i64>>(1)?.map(i64::cast_unsigned),
                    };
                    let facts = match row.get::<_, i64>(2)? {
                        0 => None,
                        1 => Some(crate::ExecFacts::read_rows(db)?),
                        _ => return Err(rusqlite::Error::InvalidQuery),
                    };
                    Ok(Self {
                        checkpoint: Checkpoint {
                            attempt: id.into(),
                            recovery,
                        },
                        facts,
                    })
                },
            )
        })
    }
}

impl Checkpoint {
    fn publish_metadata(
        &self,
        path: &Path,
        facts: Option<&crate::ExecFacts>,
    ) -> std::io::Result<()> {
        crate::snapshot_db::publish(path, |db| {
            db.execute_batch(
                "CREATE TABLE checkpoint(
                    id INTEGER PRIMARY KEY CHECK(id = 1),
                    attempt TEXT NOT NULL, cpus INTEGER NOT NULL, fingerprint INTEGER,
                    has_facts INTEGER NOT NULL CHECK(has_facts IN (0,1))
                ) STRICT;",
            )?;
            db.execute(
                "INSERT INTO checkpoint VALUES(1, ?, ?, ?, ?)",
                rusqlite::params![
                    self.attempt,
                    self.recovery.cpus,
                    self.recovery.fingerprint.map(u64::cast_signed),
                    facts.is_some()
                ],
            )?;
            if let Some(facts) = facts {
                facts.write_rows(db)?;
            }
            Ok(())
        })
    }
}

impl Runner {
    /// Host-local snapshot directory. The caller must use a checkpoint returned by this runner.
    pub fn checkpoint_directory(&self, checkpoint: &Checkpoint) -> Result<PathBuf> {
        valid_id(&checkpoint.attempt)?;
        Ok(self.root.join("checkpoints").join(&checkpoint.attempt))
    }

    pub(crate) fn keep_checkpoint(
        &self,
        attempt: &mut Attempt,
        outputs_complete: bool,
    ) -> Result<Option<Checkpoint>> {
        if let Some(record) = self.recorded_checkpoint(&attempt.id)? {
            if record.facts.is_some() {
                attempt.facts = record.facts;
            }
            return Ok(Some(record.checkpoint));
        }
        if !outputs_complete {
            return Ok(None);
        }
        let state = self.directory(&attempt.id).join("outputs/state");
        if !state.join("scratch").is_dir() {
            return Ok(None);
        }
        let Some(path) = crate::supervisor::checkpoint(&state)? else {
            return Ok(None);
        };
        let log = fs::read_to_string(state.join("engine.log")).unwrap_or_default();
        if path.parent() == Some(Path::new("scratch"))
            && !log
                .lines()
                .any(|line| line.starts_with("Checkpointing completed"))
        {
            return Ok(None);
        }
        if path == Path::new("recover")
            && !log
                .lines()
                .any(|line| line.starts_with("Recovery completed."))
        {
            return Ok(None);
        }
        let fingerprint = log.lines().find_map(|line| {
            let (_, rest) = line.strip_prefix("Running ")?.split_once(" with fp ")?;
            rest.split(' ').next()?.parse().ok()
        });
        let request = crate::ExecRequest::load(&self.directory(&attempt.id).join("exec.sqlite"))?;
        let cpus = request
            .recovery
            .as_ref()
            .filter(|_| request.engine == wrq_core::Engine::Tlc)
            .map_or(request.cpus, |recovery| recovery.cpus);
        let checkpoint = Checkpoint {
            attempt: attempt.id.clone(),
            recovery: Recovery { cpus, fingerprint },
        };
        self.publish_checkpoint(
            &state.join(path),
            &state,
            &checkpoint,
            attempt.facts.as_ref(),
        )?;
        Ok(Some(checkpoint))
    }

    /// Publish the files and metadata as one durable snapshot.
    fn publish_checkpoint(
        &self,
        source: &Path,
        state: &Path,
        checkpoint: &Checkpoint,
        facts: Option<&crate::ExecFacts>,
    ) -> Result<()> {
        let target = self.checkpoint_directory(checkpoint)?;
        let staging = target.with_extension("new");
        if staging.try_exists()? {
            fs::remove_dir_all(&staging)?;
        }
        copy_checkpoint(source, &staging)?;
        preserve_emitted(state, &staging)?;
        checkpoint.publish_metadata(&staging.join(METADATA), facts)?;
        fs::rename(staging, &target)?;
        self.sync_checkpoints()
    }

    /// Snapshot metadata commits together with its engine files, before attempt settlement.
    fn recorded_checkpoint(&self, id: &str) -> Result<Option<RecordedCheckpoint>> {
        let directory = self.root.join("checkpoints").join(id);
        if !directory.try_exists()? {
            return Ok(None);
        }
        let checkpoint = RecordedCheckpoint::load(&directory.join(METADATA), id)?;
        self.sync_checkpoints()?;
        Ok(Some(checkpoint))
    }

    /// Retry both parent syncs even when publication succeeded before an interrupted settle.
    fn sync_checkpoints(&self) -> Result<()> {
        fs::File::open(self.root.join("checkpoints"))?.sync_all()?;
        fs::File::open(&self.root)?.sync_all()?;
        Ok(())
    }
}

/// The bytes of the regular files under `path`: what a snapshot costs on disk.
pub(crate) fn directory_bytes(path: &Path) -> std::io::Result<u64> {
    let mut bytes = 0;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        bytes += if kind.is_dir() {
            directory_bytes(&entry.path())?
        } else if kind.is_file() {
            entry.metadata()?.len()
        } else {
            0
        };
    }
    Ok(bytes)
}

/// Include the emitted Quint inputs in the same atomic snapshot as the checkpoint.
pub(crate) fn preserve_emitted(state: &Path, snapshot: &Path) -> std::io::Result<()> {
    let emitted = state.join("emit");
    if emitted.is_dir() {
        copy_checkpoint(&emitted, &snapshot.join(".wrq-emit"))?;
    }
    Ok(())
}

/// Copy only regular checkpoint files and directories, syncing before publishing the snapshot.
pub(crate) fn copy_checkpoint(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let to = target.join(entry.file_name());
        if kind.is_dir() {
            copy_checkpoint(&entry.path(), &to)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &to)?;
            fs::File::open(to)?.sync_all()?;
        } else {
            return Err(std::io::Error::other(
                "checkpoint contains a non-regular file",
            ));
        }
    }
    fs::File::open(target)?.sync_all()
}

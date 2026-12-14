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

/// Commit the recovery parameters and known engine time together with the checkpoint files.
#[derive(Serialize, Deserialize)]
struct RecordedCheckpoint {
    checkpoint: Checkpoint,
    facts: Option<crate::ExecFacts>,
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
        let request: crate::ExecRequest =
            serde_json::from_slice(&fs::read(self.directory(&attempt.id).join("exec.json"))?)?;
        let cpus = request
            .recovery
            .as_ref()
            .filter(|_| request.engine == wrq_core::Engine::Tlc)
            .map_or(request.cpus, |recovery| recovery.cpus);
        let checkpoint = Checkpoint {
            attempt: attempt.id.clone(),
            recovery: Recovery { cpus, fingerprint },
        };
        let record = RecordedCheckpoint {
            checkpoint,
            facts: attempt.facts.clone(),
        };
        self.publish_checkpoint(&state.join(path), &state, &record)?;
        Ok(Some(record.checkpoint))
    }

    /// Publish the files and metadata as one durable snapshot.
    fn publish_checkpoint(
        &self,
        source: &Path,
        state: &Path,
        record: &RecordedCheckpoint,
    ) -> Result<()> {
        let target = self.checkpoint_directory(&record.checkpoint)?;
        if !target.is_dir() {
            let staging = target.with_extension("new");
            if staging.exists() {
                fs::remove_dir_all(&staging)?;
            }
            copy_checkpoint(source, &staging)?;
            preserve_emitted(state, &staging)?;
            let metadata = fs::File::create(staging.join(".wrq-checkpoint.json"))?;
            serde_json::to_writer(&metadata, record)?;
            metadata.sync_all()?;
            fs::File::open(&staging)?.sync_all()?;
            fs::rename(staging, &target)?;
        }
        self.sync_checkpoints()
    }

    /// Snapshot metadata commits together with its engine files, before attempt settlement.
    fn recorded_checkpoint(&self, id: &str) -> Result<Option<RecordedCheckpoint>> {
        let path = self
            .root
            .join("checkpoints")
            .join(id)
            .join(".wrq-checkpoint.json");
        if !path.try_exists()? {
            return Ok(None);
        }
        let checkpoint = serde_json::from_slice(&fs::read(path)?)?;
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

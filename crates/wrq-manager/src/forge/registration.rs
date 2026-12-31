//! Exclusively lend a persistent GitHub or Gitea identity to one admitted attempt.
//! Publish ownership before handing out credentials. Missing delivery, claim or stop
//! evidence leaves the identity leased; neither a restart nor a timeout releases it.

use super::{bootstrap, registration_store as store};
use crate::{forgejo_job::SecretBytes, Job};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// An API error is not evidence that a replacement is needed.
pub(crate) enum Availability {
    Ready,
    Busy,
    Retired,
}

#[derive(Serialize, Deserialize)]
struct Pool {
    key: String,
    entries: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    runner_id: u64,
    name: String,
    credential: SecretBytes,
    state: State,
}

// A missing or malformed state must never deserialize as an available identity.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
enum State {
    Idle,
    Leased(Owner),
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
struct Owner {
    attempt: String,
    nonce: String,
}

/// Non-secret claim evidence. Keep it after release for a repeated settlement read.
#[derive(Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub(crate) runner_id: u64,
    pub(crate) name: String,
    owner: Owner,
    key: String,
    #[serde(skip)]
    dir: PathBuf,
}

pub(crate) fn enabled(job: &Job) -> bool {
    job.github_ci
        .as_ref()
        .is_some_and(|ci| ci.reuse_registration)
        || job
            .gitea_ci
            .as_ref()
            .is_some_and(|ci| ci.config.reuse_registration)
}

fn key(job: &Job) -> Result<String> {
    let mut digest = Sha256::new();
    let labels = if let Some(ci) = &job.github_ci {
        serde_json::to_writer(
            &mut digest,
            &(
                "github",
                &ci.forge_name,
                &ci.api_url,
                &ci.scope_prefix,
                ci.runner_group_id,
                &ci.repository,
                &ci.image,
            ),
        )?;
        &ci.labels
    } else {
        let ci = job
            .gitea_ci
            .as_ref()
            .context("missing Gitea launch request")?;
        serde_json::to_writer(
            &mut digest,
            &(
                "gitea",
                &ci.forge_name,
                &ci.api_url,
                &ci.repository,
                &ci.config.image,
                &ci.config.job_image,
            ),
        )?;
        &ci.labels
    };
    if labels.is_sorted_by(|left, right| left < right) {
        serde_json::to_writer(&mut digest, labels)?;
    } else {
        let mut sorted: Vec<_> = labels.iter().collect();
        sorted.sort_unstable();
        sorted.dedup();
        serde_json::to_writer(&mut digest, &sorted)?;
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn root(job: &Job) -> Option<&Path> {
    job.tree.parent().and_then(Path::parent)
}

impl Pool {
    fn open(path: &Path, key: &str) -> Result<Self> {
        let pool = store::load::<Self>(path)?.unwrap_or_else(|| Self {
            key: key.to_owned(),
            entries: Vec::new(),
        });
        ensure!(pool.key == key, "registration pool key mismatch");
        Ok(pool)
    }

    fn select(
        &mut self,
        mut validate: impl FnMut(u64, &str) -> Result<Availability>,
        create: impl FnOnce(&str) -> Result<(u64, SecretBytes)>,
    ) -> Result<usize> {
        let mut index = 0;
        while let Some(entry) = self.entries.get(index) {
            if entry.state != State::Idle {
                index += 1;
                continue;
            }
            match validate(entry.runner_id, &entry.name)? {
                Availability::Ready => return Ok(index),
                // A heartbeat can still say busy after a verified completion.
                Availability::Busy => index += 1,
                Availability::Retired => {
                    self.entries.swap_remove(index);
                }
            }
        }
        let name = format!("wrq-{}", Uuid::new_v4());
        let (runner_id, credential) = create(&name)?;
        ensure!(
            runner_id != 0 && !credential.0.is_empty(),
            "empty registration"
        );
        ensure!(
            self.entries
                .iter()
                .all(|other| other.runner_id != runner_id),
            "forge returned an already leased runner ID"
        );
        self.entries.push(Entry {
            runner_id,
            name,
            credential,
            state: State::Idle,
        });
        Ok(index)
    }
}

/// The per-key lock spans remote validation or creation, not the job's execution.
pub(crate) fn acquire(
    job: &Job,
    validate: impl FnMut(u64, &str) -> Result<Availability>,
    create: impl FnOnce(&str) -> Result<(u64, SecretBytes)>,
) -> Result<SecretBytes> {
    bootstrap::reserve(job)?;
    let root = root(job).context("missing manager state directory")?;
    let dir = root.join("registration-leases");
    let key = key(job)?;
    let _guard = store::lock(&dir, &key)?;
    let path = dir.join(format!("{key}.json"));
    let mut pool = Pool::open(&path, &key)?;
    let index = pool.select(validate, create)?;
    let owner = Owner {
        attempt: job.attempt_id(),
        nonce: Uuid::new_v4().to_string(),
    };
    let entry = pool
        .entries
        .get_mut(index)
        .context("missing selected registration")?;
    let receipt = Receipt {
        runner_id: entry.runner_id,
        name: entry.name.clone(),
        owner: owner.clone(),
        key,
        dir,
    };
    entry.state = State::Leased(owner);
    store::save(&path, &pool)?;
    // Also persist the directory entry if another process won the mkdir race.
    File::open(root)?.sync_all()?;
    bootstrap::record(job, &receipt)?;
    Ok(pool.entries.swap_remove(index).credential)
}

pub(crate) fn receipt(job: &Job) -> Option<Receipt> {
    let mut receipt: Receipt = bootstrap::recorded(job)?;
    if receipt.owner.attempt != job.attempt_id() || receipt.key != key(job).ok()? {
        return None;
    }
    receipt.dir = root(job)?.join("registration-leases");
    Some(receipt)
}

impl Receipt {
    /// A replay after a crash can observe an idle, retired or already re-leased runner.
    /// Only the exact original lease may become idle.
    pub(crate) fn release(&self) -> Result<()> {
        let _guard = store::lock(&self.dir, &self.key)?;
        let path = self.dir.join(format!("{}.json", self.key));
        let mut pool = Pool::open(&path, &self.key)?;
        if let Some(entry) = pool.entries.iter_mut().find(|entry| {
            entry.runner_id == self.runner_id
                && entry.name == self.name
                && matches!(&entry.state, State::Leased(owner) if owner == &self.owner)
        }) {
            entry.state = State::Idle;
            store::save(&path, &pool)?;
        }
        Ok(())
    }
}

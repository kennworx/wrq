//! Durable engine-local records; absence of a terminal reply never releases intake.
use crate::{Coordinator, Store};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use wrq_runner::ImagePrunePreview;

#[derive(Serialize, Deserialize)]
struct Reservation {
    epoch: u64,
    live: bool,
    at_ms: u64,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum State {
    Active,
    Released,
    Ambiguous,
}

#[derive(Serialize, Deserialize)]
struct Batch {
    state: State,
    versions: Vec<String>,
    epoch: u64,
    owner: String,
    at_ms: u64,
    #[serde(default)]
    reported: bool,
}

pub(crate) struct Fence {
    pub(crate) dir: PathBuf,
    _lock: fs::File,
}

impl Fence {
    pub(crate) fn lock() -> Result<Self> {
        let dir = PathBuf::from(
            std::env::var_os("WRQ_IMAGE_FENCE_DIR")
                .context("base image fence directory unavailable")?,
        );
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("lock"))
            .context("base image fence directory unavailable")?;
        file.try_lock().context("base image fence is busy; retry")?;
        Ok(Self { dir, _lock: file })
    }

    pub(crate) fn check_batch(&self) -> Result<()> {
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with("batch-") {
                let batch = read::<Batch>(&entry.path())?.context("missing fence record")?;
                ensure!(batch.state == State::Released, "base image prune fence: cannot establish all image references; retry after the fence ends");
            }
        }
        Ok(())
    }

    pub(crate) fn check_intake(&self) -> Result<()> {
        #[derive(Deserialize)]
        struct Live {
            live: bool,
        }
        self.check_batch()?;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("build-work-") {
                ensure!(
                    !build_work_held(&entry.path())?,
                    "cannot establish settlement of local image builds: held intake reservation {name}; no images removed"
                );
            }
            if name.starts_with("live-") || name.starts_with("pool-") {
                let reservation = read::<Live>(&entry.path())?.context("missing intake record")?;
                ensure!(
                    !reservation.live,
                    "unknown image references: held intake reservation {name} on this engine; no images removed"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn prune(
        &self,
        id: &str,
        epoch: u64,
        versions: &[String],
        remove: impl FnOnce() -> Result<ImagePrunePreview>,
    ) -> Result<ImagePrunePreview> {
        self.check_intake()?;
        crate::coordinator::valid_id(id)?;
        let path = self.dir.join(format!("batch-{id}"));
        ensure!(
            !path.try_exists()?,
            "base image prune batch already exists: {id}"
        );
        let mut batch = Batch {
            state: State::Active,
            versions: versions.to_vec(),
            epoch,
            owner: id.into(),
            at_ms: crate::service::now(),
            reported: false,
        };
        record(&path, &batch)?;
        // A crash while active is equivalent to ambiguity. Arm ambiguity before Docker can act.
        batch.state = State::Ambiguous;
        record(&path, &batch)?;
        let report = remove()?;
        batch.reported = true;
        record(&path, &batch)?;
        Ok(report)
    }

    pub(crate) fn acknowledge(&self, id: &str, epoch: u64, versions: &[String]) -> Result<()> {
        crate::coordinator::valid_id(id)?;
        let path = self.dir.join(format!("batch-{id}"));
        let mut batch = read::<Batch>(&path)?.context("no such base image fence")?;
        ensure!(
            batch.reported && batch.epoch == epoch && batch.versions == versions,
            "base image prune report does not match the fence"
        );
        batch.state = State::Released;
        record(&path, &batch)
    }

    pub(crate) fn reserve(&self, owner: &str, epoch: u64, live: bool) -> Result<()> {
        crate::coordinator::valid_id(owner)?;
        let path = self.dir.join(format!("live-{owner}"));
        let old = read::<Reservation>(&path)?;
        if live {
            self.check_batch()?;
            ensure!(
                old.is_none_or(|old| old.epoch < epoch || (old.epoch == epoch && old.live)),
                "stale intake reservation"
            );
        } else if old.is_some_and(|old| old.epoch != epoch && (old.live || old.epoch > epoch)) {
            return Ok(());
        }
        record(
            &path,
            &Reservation {
                epoch,
                live,
                at_ms: crate::service::now(),
            },
        )
    }

    pub(crate) fn clear(&self, id: &str) -> Result<ImagePrunePreview> {
        crate::coordinator::valid_id(id)?;
        let path = self.dir.join(format!("batch-{id}"));
        let mut batch = read::<Batch>(&path)?.context("no such base image fence")?;
        ensure!(
            batch.state != State::Released,
            "base image fence already released"
        );
        // An active record without its exclusive lock has no completion proof either.
        batch.state = State::Released;
        record(&path, &batch)?;
        Ok(ImagePrunePreview { text: format!("cleared {id}: {}\nVerify the engine has no running removal before clearing a fence.\n", batch.versions.join(", ")), ..Default::default() })
    }
}

fn build_work_held(path: &Path) -> Result<bool> {
    Ok(read::<serde_json::Value>(path)?.is_some_and(|value| {
        value
            .get("cleared_at_ms")
            .and_then(serde_json::Value::as_u64)
            .is_none()
    }))
}

impl Fence {
    pub(crate) fn clear_intake(
        &self,
        id: &str,
        instance: Option<&str>,
    ) -> Result<ImagePrunePreview> {
        crate::coordinator::valid_id(id)?;
        let path = self.dir.join(id);
        if id.starts_with("build-work-") {
            ensure!(
                build_work_held(&path)?,
                "build reservation {id} missing or already cleared"
            );
            let work = fs::File::open(&path)?;
            work.try_lock().context("image build work is in flight")?;
            wrq_runner::check_intake_quiescence()?;
            record(
                &path,
                &serde_json::json!({"cleared_at_ms": crate::service::now()}),
            )?;
        } else {
            crate::runner_image_fence::clear(&path, instance)?;
        }
        Ok(ImagePrunePreview {
            text: format!("cleared image intake reservation {id}\n"),
            ..Default::default()
        })
    }
}

// The queued job can end before its probe or any of its shared builds do.
pub(crate) fn local_build_work() -> Result<Option<(PathBuf, fs::File)>> {
    if !crate::runner_image_fence::enabled() {
        return Ok(None);
    }
    let fence = Fence::lock()?;
    fence.check_batch()?;
    let path = fence
        .dir
        .join(format!("build-work-{}", uuid::Uuid::new_v4().simple()));
    record(&path, &crate::service::now())?;
    let active = fs::File::open(&path)?;
    active.try_lock()?;
    Ok(Some((path, active)))
}

pub(crate) fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn record(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("fence record has no directory")?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, value)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Intake {
    owner: String,
    epoch: u64,
    live: bool,
    releasing: bool,
}

pub(crate) fn intake<S: Store>(coordinator: &Coordinator<S>, admitting: bool) -> Result<()> {
    if admitting {
        coordinator.register_queued_image_intake()?;
    }
    if std::env::var_os("WRQ_IMAGE_FENCE_DIR").is_none() {
        return Ok(());
    }
    if coordinator.state.pool.is_some() {
        ensure!(
            !admitting,
            "pool image intake requires a runner reservation"
        );
        return Ok(());
    }
    let path = coordinator.root.join("image-intake.json");
    let current = read::<Intake>(&path)?;
    if !admitting {
        let Some(mut current) = current else {
            return Ok(());
        };
        if !current.live
            || coordinator
                .state
                .jobs
                .values()
                .any(|job| job.tla.is_none() && job.phase != wrq_runner::Phase::Ended)
        {
            return Ok(());
        }
        current.releasing = true;
        record(&path, &current)?;
        Fence::lock()?.reserve(&current.owner, current.epoch, false)?;
        current.live = false;
        current.releasing = false;
        return record(&path, &current);
    }
    let mut current = current.unwrap_or_else(|| Intake {
        owner: uuid::Uuid::new_v4().simple().to_string(),
        epoch: 0,
        live: false,
        releasing: false,
    });
    ensure!(
        !current.releasing,
        "previous image intake reservation is releasing; retry"
    );
    if !current.live {
        current.epoch = current
            .epoch
            .checked_add(1)
            .context("intake epoch exhausted")?;
        current.live = true;
        record(&path, &current)?;
    }
    Fence::lock()?.reserve(&current.owner, current.epoch, true)
}

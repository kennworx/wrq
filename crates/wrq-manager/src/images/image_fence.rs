//! Durable engine-local records; absence of a terminal reply never releases intake.
use crate::{Manager, Store};
use anyhow::{ensure, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use wrq_runner::{snapshot_db, ImagePrunePreview};

#[path = "fence_journal.rs"]
pub(crate) mod journal;

const ENGINE: &str = "image-fence.sqlite";
const SCHEMA: &str = "
    CREATE TABLE prune_batch (
        id TEXT PRIMARY KEY,
        state TEXT NOT NULL CHECK(state IN ('active', 'ambiguous', 'released')),
        epoch INTEGER NOT NULL,
        at_ms INTEGER NOT NULL,
        reported INTEGER NOT NULL CHECK(reported IN (0,1))
    ) STRICT;
    CREATE INDEX held_batch ON prune_batch(id) WHERE state <> 'released';
    CREATE TABLE prune_version (
        batch TEXT NOT NULL REFERENCES prune_batch(id),
        ordinal INTEGER NOT NULL CHECK(ordinal >= 0),
        version TEXT NOT NULL,
        PRIMARY KEY(batch, ordinal)
    ) STRICT;
    CREATE TABLE local_reservation (
        owner TEXT PRIMARY KEY,
        epoch INTEGER NOT NULL,
        live INTEGER NOT NULL CHECK(live IN (0,1)),
        at_ms INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE pool_reservation (
        token TEXT PRIMARY KEY,
        instance TEXT NOT NULL,
        attempt TEXT NOT NULL,
        live INTEGER NOT NULL CHECK(live IN (0,1)),
        closed INTEGER NOT NULL CHECK(closed IN (0,1)),
        started INTEGER NOT NULL CHECK(started IN (0,1)),
        build_pending INTEGER NOT NULL CHECK(build_pending IN (0,1)),
        cleared_at_ms INTEGER CHECK(cleared_at_ms IS NULL OR (closed AND NOT live))
    ) STRICT;
    CREATE INDEX held_pool ON pool_reservation(token) WHERE live <> 0;
    CREATE TABLE build_work (
        id TEXT PRIMARY KEY,
        at_ms INTEGER NOT NULL,
        cleared_at_ms INTEGER
    ) STRICT;";

pub(crate) struct Fence {
    dir: PathBuf,
    pub(crate) db: Connection,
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
        let db = journal::open(&dir.join(ENGINE), SCHEMA)?;
        Ok(Self {
            dir,
            db,
            _lock: file,
        })
    }

    pub(crate) fn check_batch(&self) -> Result<()> {
        let held: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM prune_batch WHERE state <> 'released')",
            [],
            |row| row.get(0),
        )?;
        ensure!(!held, "base image prune fence: cannot establish all image references; retry after the fence ends");
        Ok(())
    }

    pub(crate) fn check_intake(&self) -> Result<()> {
        self.check_batch()?;
        let work: Option<String> = self
            .db
            .query_row(
                "SELECT id FROM build_work WHERE cleared_at_ms IS NULL LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(name) = work {
            anyhow::bail!("cannot establish settlement of local image builds: held intake reservation {name}; no images removed");
        }
        let held: Option<String> = self
            .db
            .query_row(
                "SELECT 'live-' || owner FROM local_reservation WHERE live <> 0
             UNION ALL SELECT 'pool-' || token FROM pool_reservation WHERE live <> 0 LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(name) = held {
            anyhow::bail!("unknown image references: held intake reservation {name} on this engine; no images removed");
        }
        Ok(())
    }

    fn begin_batch(&self, id: &str, epoch: u64, versions: &[String]) -> Result<()> {
        let tx = self.db.unchecked_transaction()?;
        let inserted = tx.execute(
            "INSERT INTO prune_batch(id,state,epoch,at_ms,reported) VALUES(?1,'active',?2,?3,0)
             ON CONFLICT(id) DO NOTHING",
            params![id, epoch.cast_signed(), crate::service::now().cast_signed()],
        )?;
        ensure!(inserted == 1, "base image prune batch already exists: {id}");
        {
            let mut insert =
                tx.prepare("INSERT INTO prune_version(batch,ordinal,version) VALUES(?1,?2,?3)")?;
            for (ordinal, version) in versions.iter().enumerate() {
                insert.execute(params![id, ordinal, version])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn seed_batch(id: &str, version: &str, state: &str) {
        let fence = Self::lock().unwrap();
        fence.begin_batch(id, 1, &[version.into()]).unwrap();
        fence
            .db
            .execute("UPDATE prune_batch SET state=?2 WHERE id=?1", [id, state])
            .unwrap();
    }

    pub(crate) fn prune(
        &self,
        id: &str,
        epoch: u64,
        versions: &[String],
        remove: impl FnOnce() -> Result<ImagePrunePreview>,
    ) -> Result<ImagePrunePreview> {
        self.check_intake()?;
        crate::manager::valid_id(id)?;
        self.begin_batch(id, epoch, versions)?;
        // A crash while active is equivalent to ambiguity. Arm ambiguity before Docker can act.
        self.db
            .execute("UPDATE prune_batch SET state='ambiguous' WHERE id=?1", [id])?;
        let report = remove()?;
        self.db
            .execute("UPDATE prune_batch SET reported=1 WHERE id=?1", [id])?;
        Ok(report)
    }

    fn versions(&self, id: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .db
            .prepare("SELECT version FROM prune_version WHERE batch=?1 ORDER BY ordinal")?;
        let versions = stmt
            .query_map([id], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(versions)
    }

    pub(crate) fn acknowledge(&self, id: &str, epoch: u64, versions: &[String]) -> Result<()> {
        crate::manager::valid_id(id)?;
        let (reported, saved_epoch): (bool, i64) = self
            .db
            .query_row(
                "SELECT reported,epoch FROM prune_batch WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .context("no such base image fence")?;
        ensure!(
            reported && saved_epoch.cast_unsigned() == epoch && self.versions(id)? == versions,
            "base image prune report does not match the fence"
        );
        self.db
            .execute("UPDATE prune_batch SET state='released' WHERE id=?1", [id])?;
        Ok(())
    }

    pub(crate) fn reserve(&self, owner: &str, epoch: u64, live: bool) -> Result<()> {
        crate::manager::valid_id(owner)?;
        let old = self
            .db
            .query_row(
                "SELECT epoch,live FROM local_reservation WHERE owner=?1",
                [owner],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?.cast_unsigned(),
                        row.get::<_, bool>(1)?,
                    ))
                },
            )
            .optional()?;
        if live {
            self.check_batch()?;
            ensure!(
                old.is_none_or(|(prior, held)| prior < epoch || (prior == epoch && held)),
                "stale intake reservation"
            );
        } else if old.is_some_and(|(prior, held)| prior != epoch && (held || prior > epoch)) {
            return Ok(());
        }
        self.db.execute(
            "INSERT INTO local_reservation(owner,epoch,live,at_ms) VALUES(?1,?2,?3,?4)
             ON CONFLICT(owner) DO UPDATE SET epoch=excluded.epoch, live=excluded.live, at_ms=excluded.at_ms",
            params![owner,epoch.cast_signed(),live,crate::service::now().cast_signed()],
        )?;
        Ok(())
    }

    pub(crate) fn clear(&self, id: &str) -> Result<ImagePrunePreview> {
        crate::manager::valid_id(id)?;
        let released: bool = self
            .db
            .query_row(
                "SELECT state='released' FROM prune_batch WHERE id=?1",
                [id],
                |row| row.get(0),
            )
            .optional()?
            .context("no such base image fence")?;
        ensure!(!released, "base image fence already released");
        let versions = self.versions(id)?;
        // An active record without its exclusive lock has no completion proof either.
        self.db
            .execute("UPDATE prune_batch SET state='released' WHERE id=?1", [id])?;
        Ok(ImagePrunePreview { text: format!("cleared {id}: {}\nVerify the engine has no running removal before clearing a fence.\n", versions.join(", ")), ..Default::default() })
    }

    pub(crate) fn clear_intake(
        &self,
        id: &str,
        instance: Option<&str>,
    ) -> Result<ImagePrunePreview> {
        crate::manager::valid_id(id)?;
        if id.starts_with("build-work-") {
            let held: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM build_work WHERE id=?1 AND cleared_at_ms IS NULL)",
                [id],
                |row| row.get(0),
            )?;
            ensure!(held, "build reservation {id} missing or already cleared");
            let work = fs::File::open(self.dir.join(id))?;
            work.try_lock().context("image build work is in flight")?;
            wrq_runner::check_intake_quiescence()?;
            self.db.execute(
                "UPDATE build_work SET cleared_at_ms=?2 WHERE id=?1",
                params![id, crate::service::now().cast_signed()],
            )?;
        } else {
            crate::runner_image_fence::clear(self, id, instance)?;
        }
        Ok(ImagePrunePreview {
            text: format!("cleared image intake reservation {id}\n"),
            ..Default::default()
        })
    }
}

// A build may outlive the queued job. Its empty lock file only proves liveness; the
// reservation itself remains in the engine database across restarts and lost clients.
pub(crate) fn local_build_work() -> Result<Option<(PathBuf, fs::File)>> {
    if !crate::runner_image_fence::enabled() {
        return Ok(None);
    }
    let fence = Fence::lock()?;
    fence.check_batch()?;
    let id = format!("build-work-{}", uuid::Uuid::new_v4().simple());
    let path = fence.dir.join(&id);
    let active = fs::File::create_new(&path)?;
    active.try_lock()?;
    fs::File::open(&fence.dir)?.sync_all()?;
    fence.db.execute(
        "INSERT INTO build_work(id,at_ms) VALUES(?1,?2)",
        params![id, crate::service::now().cast_signed()],
    )?;
    Ok(Some((path, active)))
}

// Settlement only removes a hold, never admits new work, so it need not acquire the
// engine lock. The caller still owns the per-build lock until the delete commits.
pub(crate) fn retire_build_work(path: &Path) -> Result<()> {
    let dir = path
        .parent()
        .context("missing build reservation directory")?;
    let id = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("missing build reservation id")?;
    let db = journal::existing(&dir.join(ENGINE))?.context("missing engine fence database")?;
    db.execute(
        "DELETE FROM build_work WHERE id=?1 AND cleared_at_ms IS NULL",
        [id],
    )?;
    fs::remove_file(path)?;
    Ok(())
}

struct Intake {
    owner: String,
    epoch: u64,
    live: bool,
    releasing: bool,
}

impl Intake {
    fn load(path: &Path) -> Result<Option<Self>> {
        match snapshot_db::load(path, |db| {
            db.query_row(
                "SELECT owner,epoch,live,releasing FROM intake WHERE singleton=1",
                [],
                |row| {
                    Ok(Self {
                        owner: row.get(0)?,
                        epoch: row.get::<_, i64>(1)?.cast_unsigned(),
                        live: row.get(2)?,
                        releasing: row.get(3)?,
                    })
                },
            )
        }) {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn save(&self, path: &Path) -> Result<()> {
        snapshot_db::publish(path, |db| {
            db.execute_batch(
                "CREATE TABLE intake (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                owner TEXT NOT NULL, epoch INTEGER NOT NULL,
                live INTEGER NOT NULL CHECK(live IN (0,1)),
                releasing INTEGER NOT NULL CHECK(releasing IN (0,1) AND releasing <= live)
            ) STRICT;",
            )?;
            db.execute(
                "INSERT INTO intake(singleton,owner,epoch,live,releasing) VALUES(1,?1,?2,?3,?4)",
                params![
                    self.owner,
                    self.epoch.cast_signed(),
                    self.live,
                    self.releasing
                ],
            )?;
            Ok(())
        })?;
        Ok(())
    }
}

pub(crate) fn intake<S: Store>(coordinator: &Manager<S>, admitting: bool) -> Result<()> {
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
    let path = coordinator.root.join("image-intake.sqlite");
    let current = Intake::load(&path)?;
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
        current.save(&path)?;
        Fence::lock()?.reserve(&current.owner, current.epoch, false)?;
        current.live = false;
        current.releasing = false;
        return current.save(&path);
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
        current.save(&path)?;
    }
    Fence::lock()?.reserve(&current.owner, current.epoch, true)
}

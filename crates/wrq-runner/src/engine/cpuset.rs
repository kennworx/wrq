//! Moving running containers to another cpuset (`docker update --cpuset-cpus`), as a reclaim or
//! the growth of the lent pool does. A container that exited or vanished counts as moved.

use crate::{
    ci_control::state_from_seen,
    container_api_proxy::TASK_OWNER_LABEL,
    docker::{self, Docker},
    runner::{Result, Runner},
    snapshot_db, Error,
};

use std::{io, path::Path, time::Duration};

struct Placement {
    generation: u64,
    lent: bool,
    applied: bool,
    // A Docker CLI failure does not prove that the engine finished the mutation.
    update_pending: bool,
}

impl Placement {
    fn load(dir: &Path) -> Result<Option<(Self, Vec<u32>)>> {
        let db = match snapshot_db::open(&dir.join("placement.sqlite")) {
            Ok(db) => db,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let (placement, count) = db.query_row(
            "SELECT generation, lent, applied, update_pending, cpu_count
             FROM placement WHERE singleton=1",
            [],
            |row| {
                Ok((
                    Self {
                        generation: row.get::<_, i64>(0)?.cast_unsigned(),
                        lent: row.get(1)?,
                        applied: row.get(2)?,
                        update_pending: row.get(3)?,
                    },
                    row.get::<_, usize>(4)?,
                ))
            },
        )?;
        let mut stmt = db.prepare("SELECT position, cpu FROM placement_cpus ORDER BY position")?;
        let mut rows = stmt.query([])?;
        let mut cpus = Vec::new();
        while let Some(row) = rows.next()? {
            if row.get::<_, usize>(0)? != cpus.len() {
                return Err(Error::Invalid("invalid placement CPU position".into()));
            }
            cpus.push(row.get(1)?);
        }
        if cpus.is_empty() || cpus.len() != count {
            return Err(Error::Invalid("incomplete placement CPU list".into()));
        }
        Ok(Some((placement, cpus)))
    }

    fn save(&self, dir: &Path, cpus: &[u32]) -> Result<()> {
        snapshot_db::publish(&dir.join("placement.sqlite"), |db| {
            db.execute_batch(
                "CREATE TABLE placement (
                    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                    generation INTEGER NOT NULL CHECK(generation<>0),
                    lent INTEGER NOT NULL CHECK(lent IN (0,1)),
                    applied INTEGER NOT NULL CHECK(applied IN (0,1)),
                    update_pending INTEGER NOT NULL CHECK(update_pending IN (0,1)),
                    cpu_count INTEGER NOT NULL CHECK(cpu_count>0),
                    CHECK(NOT (applied AND update_pending))
                 ) STRICT;
                 CREATE TABLE placement_cpus (
                    position INTEGER PRIMARY KEY CHECK(position>=0),
                    cpu INTEGER NOT NULL CHECK(cpu BETWEEN 0 AND 4294967295)
                 ) STRICT;",
            )?;
            db.execute(
                "INSERT INTO placement VALUES(1,?1,?2,?3,?4,?5)",
                rusqlite::params![
                    self.generation.cast_signed(),
                    self.lent,
                    self.applied,
                    self.update_pending,
                    cpus.len()
                ],
            )?;
            let mut insert = db.prepare("INSERT INTO placement_cpus VALUES(?1,?2)")?;
            for (position, cpu) in cpus.iter().enumerate() {
                insert.execute(rusqlite::params![position, cpu])?;
            }
            Ok(())
        })?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) fn save_applied_placement(
    dir: &Path,
    generation: u64,
    cpus: &[u32],
    lent: bool,
) -> Result<()> {
    Placement {
        generation,
        lent,
        applied: true,
        update_pending: false,
    }
    .save(dir, cpus)
}

/// How long one `docker update` may take; the coordinator's tick waits for it.
const UPDATE_BOUND: Duration = Duration::from_secs(30);

/// Whether a container with this status no longer runs, so its cpuset no longer matters.
pub(crate) fn gone(status: &str) -> bool {
    matches!(status, "exited" | "dead" | "stopped" | "removing")
}

/// Update every id's cpuset. One that failed to update but is exited or gone afterwards counts as
/// moved; any other failure is reported after the rest were tried.
pub(crate) fn move_ids(
    ids: &[String],
    cpuset: &str,
    update: &mut dyn FnMut(&str, &str) -> Result<()>,
    state: &mut dyn FnMut(&str) -> Result<Option<String>>,
) -> Result<()> {
    let mut failures = Vec::new();
    for id in ids {
        let Err(error) = update(id, cpuset) else {
            continue;
        };
        match state(id) {
            Ok(None) => {}
            Ok(Some(status)) if gone(&status) => {}
            Ok(Some(_)) => failures.push(format!("container {id}: {error}")),
            Err(inspect) => {
                failures.push(format!("container {id}: {error}; state unknown: {inspect}"));
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(Error::Docker(failures.join("; ")))
    }
}

/// `docker update --cpuset-cpus` of one container.
pub(crate) fn update_one(id: &str, cpuset: &str) -> Result<()> {
    let args = docker::words(&["update", "--cpuset-cpus", cpuset, id]);
    docker::command_within(UPDATE_BOUND, &args).map(|_| ())
}

/// The state of one container as Docker answers now; `None` once it is gone.
pub(crate) fn state_of(id: &str) -> Result<Option<String>> {
    state_from_seen(id, docker::inspect_one(id))
}

impl Runner {
    // An existing remote placement supersedes launch attribution, even before confirmation.
    pub(crate) fn remote_sample_pool(
        dir: &Path,
    ) -> Result<Option<Option<crate::sample_pool::SamplePool>>> {
        Ok(Placement::load(dir)?.map(|(record, _)| {
            use crate::sample_pool::SamplePool;
            record
                .applied
                .then_some(SamplePool::Remote(record.lent, record.generation))
        }))
    }

    /// Move a confirmed attempt using the coordinator's placement generation. The caller must
    /// hold the host runner's attempt lock (shared with start, cancellation and observation).
    /// A stale or conflicting request is refused, not acknowledged as an applied placement.
    pub fn move_placement(&self, id: &str, gen: u64, cpus: &[u32], lent: bool) -> Result<()> {
        let generation = gen;
        if generation == 0 || cpus.is_empty() {
            return Err(Error::Invalid(
                "placement needs a positive generation and CPUs".into(),
            ));
        }
        let attempt = self.attempt(id)?;
        if attempt.id != id
            || attempt.host != self.config().host
            || attempt.phase != crate::Phase::Running
            || attempt.main_container_id.is_none()
            || self.lent_create_pending(id)?
        {
            return Err(Error::Invalid(
                "placement requires a confirmed running attempt".into(),
            ));
        }
        let dir = self.directory(id);
        if let Some((previous, previous_cpus)) = Placement::load(&dir)? {
            if generation < previous.generation {
                return Err(Error::Invalid("stale placement generation".into()));
            }
            if generation == previous.generation {
                if cpus != previous_cpus || lent != previous.lent {
                    return Err(Error::Invalid(
                        "conflicting CPUs for placement generation".into(),
                    ));
                }
                if previous.applied {
                    return Ok(());
                }
            }
            if previous.update_pending {
                return Err(Error::Invalid("container update outcome is unknown".into()));
            }
        }
        let cpuset = cpus
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut placement = Placement {
            generation,
            lent,
            applied: false,
            update_pending: false,
        };
        // Fence older requests even if this operation only partially takes effect.
        placement.save(&dir, cpus)?;
        if attempt.forgejo_cleanup.is_some() {
            self.set_ci_cpuset(id, &cpuset)?;
        } else {
            let live = self.live_cpuset_ids(id)?;
            if !live.is_empty() {
                placement.update_pending = true;
                placement.save(&dir, cpus)?;
                for id in live {
                    if let Err(error) = update_one(&id, &cpuset) {
                        // An update cannot land later on an ID the engine confirms is gone.
                        if !matches!(state_of(&id), Ok(None)) {
                            return Err(error);
                        }
                    }
                }
            }
        }
        placement.update_pending = false;
        placement.applied = true;
        placement.save(&dir, cpus)
    }

    /// Move one-job and all of its task containers, including creates without Forgejo labels.
    /// Publish the new cpuset under the same lock that protects Docker creates.
    pub fn set_ci_cpuset(&self, id: &str, cpuset: &str) -> Result<()> {
        self.move_ci_placement(id, cpuset, |owner, placement| {
            let mut ids = self.resources(id)?;
            ids.extend(ci_task_ids(owner)?);
            ids.sort_unstable();
            ids.dedup();
            move_ids(
                &ids,
                cpuset,
                &mut |id, set| placement.update(id, set),
                &mut state_of,
            )
        })
    }

    /// Move every container of attempt `id` to `cpuset` (`"4,5,6"`). Their quotas stay.
    /// Idempotent: a caller that did not see the answer repeats it. A container that exited
    /// meanwhile counts as moved.
    pub fn set_cpuset(&self, id: &str, cpuset: &str) -> Result<()> {
        move_ids(
            &self.live_cpuset_ids(id)?,
            cpuset,
            &mut update_one,
            &mut state_of,
        )
    }

    fn live_cpuset_ids(&self, id: &str) -> Result<Vec<String>> {
        Ok(self
            .inspect(id)?
            .into_iter()
            .filter(|container| !gone(&container.state.status))
            .map(|container| container.id)
            .collect())
    }
}

pub(crate) fn ci_task_ids(owner: &str) -> Result<Vec<String>> {
    let mut tasks = Vec::new();
    for id in docker::Local.list_label("container", TASK_OWNER_LABEL, owner)? {
        if docker::inspected_labels(&docker::Local, "container", &id)?
            .is_some_and(|labels| labels[TASK_OWNER_LABEL] == owner)
        {
            tasks.push(id);
        }
    }
    Ok(tasks)
}

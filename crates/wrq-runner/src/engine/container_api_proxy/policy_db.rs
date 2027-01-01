//! A create sees the resource grant and mount restrictions from one placement generation.
use super::{GiteaLimits, GithubProxyPolicy};
use crate::snapshot_db;
use rusqlite::params;
use std::{io, path::Path};

pub(super) const FILE: &str = "ci-policy.sqlite";

// Even a plain Forgejo placement gets a row: a missing policy must never lift restrictions.
pub(super) fn publish(
    dir: &Path,
    limits: Option<&GiteaLimits>,
    volumes: Option<&[String]>,
    gitlab_project_id: Option<u64>,
) -> io::Result<()> {
    snapshot_db::publish(&dir.join(FILE), |db| {
        db.execute_batch(
            "CREATE TABLE proxy_policy (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                nano_cpus INTEGER CHECK (nano_cpus > 0),
                memory_bytes INTEGER CHECK (memory_bytes != 0),
                restrict_mounts INTEGER NOT NULL CHECK (restrict_mounts IN (0, 1)),
                gitlab_project_id INTEGER,
                CHECK ((nano_cpus IS NULL) = (memory_bytes IS NULL)),
                CHECK (restrict_mounts = 0 OR nano_cpus IS NOT NULL),
                CHECK (restrict_mounts = 1 OR gitlab_project_id IS NULL)
             ) STRICT;
             CREATE TABLE allowed_volumes (
                position INTEGER PRIMARY KEY CHECK (position >= 0),
                name TEXT NOT NULL
             ) STRICT;",
        )?;
        db.execute(
            "INSERT INTO proxy_policy (id, nano_cpus, memory_bytes, restrict_mounts, gitlab_project_id)
             VALUES (1, ?1, ?2, ?3, ?4)",
            params![
                limits.map(|v| v.nano_cpus.cast_signed()),
                limits.map(|v| v.memory.cast_signed()),
                volumes.is_some(),
                gitlab_project_id.map(u64::cast_signed),
            ],
        )?;
        if let Some(volumes) = volumes {
            let mut insert =
                db.prepare("INSERT INTO allowed_volumes (position, name) VALUES (?1, ?2)")?;
            for (position, volume) in volumes.iter().enumerate() {
                insert.execute(params![position, volume])?;
            }
        }
        Ok(())
    })
}

pub(super) fn update_limits(dir: &Path, limits: &GiteaLimits) -> io::Result<()> {
    snapshot_db::update(&dir.join(FILE), |db| {
        let updated = db.execute(
            "UPDATE proxy_policy SET nano_cpus = ?1, memory_bytes = ?2 WHERE id = 1",
            [limits.nano_cpus.cast_signed(), limits.memory.cast_signed()],
        )?;
        if updated != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        Ok(())
    })
}

pub(super) fn load(dir: &Path) -> io::Result<(Option<GiteaLimits>, Option<GithubProxyPolicy>)> {
    snapshot_db::load(&dir.join(FILE), |db| {
        let (cpus, memory, restricted, project) = db.query_row(
            "SELECT nano_cpus, memory_bytes, restrict_mounts, gitlab_project_id
             FROM proxy_policy WHERE id = 1",
            [],
            |row| {
                Ok((
                    row.get::<_, Option<i64>>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            },
        )?;
        let limits = match (cpus, memory) {
            (None, None) if restricted == 0 => None,
            (Some(cpu), Some(bytes)) if cpu > 0 && bytes != 0 => Some(GiteaLimits {
                nano_cpus: cpu.cast_unsigned(),
                memory: bytes.cast_unsigned(),
            }),
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        let policy = match restricted {
            0 if project.is_none() => None,
            1 => {
                let mut volumes =
                    db.prepare("SELECT name FROM allowed_volumes ORDER BY position")?;
                let valid_volumes = volumes
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                Some(GithubProxyPolicy {
                    valid_volumes,
                    gitlab_project_id: project.map(i64::cast_unsigned),
                })
            }
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        Ok((limits, policy))
    })
}

//! Scheduling for runner image retention.
use rusqlite::params;
use std::{collections::BTreeSet, fs, path::Path, time::Duration};
use wrq_core::UnixMillis;
use wrq_runner::snapshot_db;

const DAY: Duration = Duration::from_hours(24);

#[derive(Default)]
pub(crate) struct Schedule {
    pub(crate) version: String,
    pub(crate) last_ms: UnixMillis,
    pub(crate) pending: Vec<String>,
}

impl Schedule {
    pub(crate) fn due(&self, now: UnixMillis) -> bool {
        now.saturating_duration_since(self.last_ms) >= DAY
    }

    fn observe(&mut self, version: &str) {
        if self.version != version {
            if !self.version.is_empty() {
                self.pending.push(version.to_owned());
            }
            version.clone_into(&mut self.version);
        }
    }
}

pub(crate) fn load(root: &Path) -> anyhow::Result<Schedule> {
    let path = root.join("versions/image-prune-schedule.sqlite");
    let db = match snapshot_db::open(&path) {
        Ok(db) => db,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Schedule::default())
        }
        Err(error) => return Err(error.into()),
    };
    let (version, last_ms, count) = db.query_row(
        "SELECT version, last_ms, pending_count FROM schedule WHERE singleton=1",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get::<_, i64>(1)?.cast_unsigned(),
                row.get::<_, usize>(2)?,
            ))
        },
    )?;
    let mut query = db.prepare("SELECT position, version FROM pending_switch ORDER BY position")?;
    let mut rows = query.query([])?;
    let mut pending = Vec::new();
    while let Some(row) = rows.next()? {
        anyhow::ensure!(
            row.get::<_, usize>(0)? == pending.len(),
            "invalid pending switch order"
        );
        pending.push(row.get(1)?);
    }
    anyhow::ensure!(pending.len() == count, "incomplete image prune schedule");
    Ok(Schedule {
        version,
        last_ms: UnixMillis::from_millis(last_ms),
        pending,
    })
}

fn save(root: &Path, schedule: &Schedule) -> anyhow::Result<()> {
    let dir = root.join("versions");
    fs::create_dir_all(&dir)?;
    snapshot_db::publish(&dir.join("image-prune-schedule.sqlite"), |db| {
        db.execute_batch(
            "CREATE TABLE schedule (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1), version TEXT NOT NULL,
                last_ms INTEGER NOT NULL, pending_count INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE pending_switch (
                position INTEGER PRIMARY KEY, version TEXT NOT NULL
            ) STRICT;",
        )?;
        db.execute(
            "INSERT INTO schedule VALUES (1,?,?,?)",
            params![
                schedule.version,
                schedule.last_ms.as_millis().cast_signed(),
                schedule.pending.len()
            ],
        )?;
        let mut insert = db.prepare("INSERT INTO pending_switch VALUES (?,?)")?;
        for (position, version) in schedule.pending.iter().enumerate() {
            insert.execute(params![position, version])?;
        }
        Ok(())
    })?;
    Ok(())
}

/// Persist each version seen at startup, including switches before the next daily pass.
pub(crate) fn observe_start(
    root: &Path,
    version: &str,
    previous: Option<&str>,
) -> anyhow::Result<()> {
    let mut schedule = load(root)?;
    let initial = schedule.version.is_empty();
    if initial {
        if let Some(previous) = previous {
            previous.clone_into(&mut schedule.version);
        }
    }
    if initial || schedule.version != version {
        schedule.observe(version);
        save(root, &schedule)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn observe_version(root: &Path, version: &str) -> anyhow::Result<()> {
    observe_start(root, version, None)
}

pub(crate) fn observe_configured(
    root: &Path,
    version: &str,
    names: &[String],
) -> anyhow::Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    let _launcher = crate::build_retention::launcher();
    observe_start(
        root,
        version,
        std::env::var(crate::switch::ROLLBACK_VERSION)
            .ok()
            .as_deref(),
    )
}

pub(crate) fn versions(root: &Path, current: &str, limit: usize) -> anyhow::Result<Vec<String>> {
    let mut names = BTreeSet::from([current.to_owned()]);
    for entry in fs::read_dir(root.join("versions"))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let version = if entry.file_type()?.is_dir() {
            Some(name.as_str())
        } else {
            name.strip_suffix(".sqlite")
        };
        if let Some(version) = version.filter(|version| {
            wrq_core::is_runner_version(version)
                && !crate::version_history::is_staged(&root.join("versions").join(version))
        }) {
            names.insert(version.to_owned());
        }
    }
    let mut older: Vec<_> = names.into_iter().filter(|name| name != current).collect();
    older.sort_by_key(|name| std::cmp::Reverse(crate::switch::order(name)));
    let mut keep = vec![current.to_owned()];
    keep.extend(older.into_iter().take(limit.saturating_sub(1)));
    Ok(keep)
}

/// The launcher retries fallback builds if the selected child exits before its served interval
/// (`WRQ_READY_SECS`, default 120 seconds). Wait until it has elapsed and recovery is complete,
/// before making the image decision and the following build-retention pass.
pub(crate) fn run_when_safe(
    root: &Path,
    current: &str,
    config: &wrq_runner::RunnerConfig,
    now: u64,
    ready: bool,
) {
    if ready {
        run(root, current, config, UnixMillis::from_millis(now));
    }
}

/// Called only under the maintenance exclusion shared with job admission.
fn run(root: &Path, current: &str, config: &wrq_runner::RunnerConfig, now: UnixMillis) {
    if config.image_names.is_empty() {
        return;
    }
    if let Err(error) = run_inner(root, current, config, now) {
        eprintln!("wrq: {error:#}");
    }
}

fn run_inner(
    root: &Path,
    current: &str,
    config: &wrq_runner::RunnerConfig,
    now: UnixMillis,
) -> anyhow::Result<()> {
    let mut schedule = load(root)?;
    if schedule.version != current {
        schedule.observe(current);
        save(root, &schedule)?;
    }
    if !schedule.due(now) {
        return Ok(());
    }
    let keep = versions(root, current, config.image_keep_versions)?;
    // Reserve the daily pass before Docker calls; keep the pending switch until it completes.
    schedule.last_ms = now;
    save(root, &schedule)?;
    let image_result =
        wrq_runner::prune_recorded(root, &keep, &config.image_names, config.image_inspect_batch);
    crate::build_retention::run(root, current, config.image_keep_versions);
    image_result?;
    if !schedule.pending.is_empty() {
        schedule.pending.remove(0);
        save(root, &schedule)?;
    }
    Ok(())
}

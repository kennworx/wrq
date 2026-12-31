//! Scheduling for runner image retention.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs, io::Write, path::Path, time::Duration};
use wrq_core::UnixMillis;

const DAY: Duration = Duration::from_hours(24);

#[derive(Deserialize, Serialize)]
pub(crate) struct Schedule {
    pub(crate) version: String,
    pub(crate) last_ms: UnixMillis,
    #[serde(default)]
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

fn load(root: &Path) -> anyhow::Result<Schedule> {
    match fs::read(root.join("versions/image-prune-schedule")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Schedule {
            version: String::new(),
            last_ms: UnixMillis::default(),
            pending: Vec::new(),
        }),
        Err(error) => Err(error.into()),
    }
}

fn save(root: &Path, schedule: &Schedule) -> anyhow::Result<()> {
    let dir = root.join("versions");
    fs::create_dir_all(&dir)?;
    let staging = dir.join("image-prune-schedule.new");
    let mut file = fs::File::create(&staging)?;
    file.write_all(&serde_json::to_vec(schedule)?)?;
    file.sync_all()?;
    fs::rename(staging, dir.join("image-prune-schedule"))?;
    fs::File::open(&dir)?.sync_all()?;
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
            name.strip_suffix(".json")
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
    observe_version(root, current)?;
    let mut schedule = load(root)?;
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

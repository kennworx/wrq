//! Schedule Forge checks without waiting for them on the coordinator loop.
use crate::update_check::{check, Check};
use anyhow::{Context, Result};
use std::{
    fs::{self, File},
    io::ErrorKind,
    path::Path,
    sync::{Arc, Mutex},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use wrq_core::{UnixMillis, UpdateConfig};

#[derive(Default)]
pub(crate) struct Checks {
    busy: Mutex<()>,
    pub(crate) build: Mutex<()>,
    pub(crate) action: Mutex<()>,
    configured: arc_swap::ArcSwapOption<UpdateConfig>,
    latest: Mutex<Option<(UpdateConfig, Check)>>,
}

impl Checks {
    pub(crate) fn allows(&self, config: &UpdateConfig) -> bool {
        config.autoupdate && self.configured.load().as_deref() == Some(config)
    }

    pub(crate) fn run(&self, config: &UpdateConfig, running: &str) -> Result<Check> {
        let _guard = self
            .busy
            .try_lock()
            .ok()
            .context("update check already in progress")?;
        let result = check(config, running);
        *self
            .latest
            .lock()
            .ok()
            .context("update check state unavailable")? = Some((config.clone(), result.clone()));
        Ok(result)
    }

    pub(crate) fn latest(&self, config: &UpdateConfig) -> Option<Check> {
        self.latest
            .lock()
            .ok()?
            .as_ref()
            .filter(|(old, _)| old == config)
            .map(|(_, result)| result.clone())
    }
}

pub(crate) fn held(root: &Path) -> Result<bool> {
    Ok(root.join("update-hold").try_exists()?)
}

pub(crate) fn set_hold(root: &Path, hold: bool) -> Result<()> {
    let path = root.join("update-hold");
    if hold {
        File::create(path)?.sync_all()?;
    } else if let Err(error) = fs::remove_file(path) {
        if error.kind() != ErrorKind::NotFound {
            return Err(error.into());
        }
    }
    Ok(File::open(root)?.sync_all()?)
}

#[derive(Default)]
pub(crate) struct Updates {
    pub(crate) checks: Arc<Checks>,
    config: Option<UpdateConfig>,
    last_started: Option<Instant>,
    in_flight: Option<JoinHandle<()>>,
}

impl Updates {
    pub(crate) fn poll(
        &mut self,
        automatic: &mut crate::autoupdate::ApplyLoop,
        c: &mut crate::Manager<crate::SqliteStore>,
        runner: &wrq_runner::Runner,
        running: &str,
    ) {
        if c.switching_to.is_none() && c.state.pool.is_none() {
            let now = wrq_runner::clock::std_instant();
            self.tick_at(
                &c.root,
                c.state.ledger.config().update.as_ref(),
                running,
                now,
            );
            automatic.tick(c, runner, &self.checks, now);
        }
    }

    pub(crate) fn tick_at(
        &mut self,
        root: &Path,
        config: Option<&UpdateConfig>,
        running: &str,
        now: Instant,
    ) {
        if self.config.as_ref() != config {
            self.config = config.cloned();
            self.checks
                .configured
                .store(self.config.clone().map(Arc::new));
            self.last_started = None;
        }
        self.in_flight.take_if(|task| task.is_finished());
        let Some(config) = config else { return };
        if self.in_flight.is_some()
            || self.last_started.is_some_and(|started| {
                now.saturating_duration_since(started)
                    < Duration::from_secs(config.interval_secs.get())
            })
        {
            return;
        }
        if held(root).unwrap_or(true) {
            return;
        }
        self.last_started = Some(now);
        let (root, config, running, checks) = (
            root.to_path_buf(),
            config.clone(),
            running.to_owned(),
            Arc::clone(&self.checks),
        );
        self.in_flight = Some(wrq_runner::spawn_named("update-check", move || {
            if let Ok(result) = checks.run(&config, &running) {
                eprintln!("wrq: update check: {result}");
                if checks.allows(&config) {
                    if let Err(error) = crate::autoupdate::build(&root, &config, &checks, &result) {
                        eprintln!("wrq: automatic build request: {error:#}");
                    }
                }
            }
        }));
    }
}

pub(crate) fn select_commit<'a>(
    explicit: Option<&'a str>,
    checked: &'a Check,
    unverified: bool,
) -> Result<&'a str> {
    match (explicit, checked, unverified) {
        (Some(commit), _, true) if crate::update_check::valid_commit(commit) => Ok(commit),
        (Some(_), _, true) => anyhow::bail!("expected a full lowercase commit SHA"),
        (Some(_), _, false) => anyhow::bail!("--commit requires --allow-unverified"),
        (None, Check::Newer { commit, gate }, allow)
            if allow || *gate == crate::update_check::Gate::Green =>
        {
            Ok(commit)
        }
        (None, Check::Newer { .. }, _) => {
            anyhow::bail!("{checked}; use --allow-unverified to build it")
        }
        (None, _, _) => anyhow::bail!("{checked}"),
    }
}

pub(crate) fn request_build(
    root: &Path,
    config: &UpdateConfig,
    commit: &str,
    release: &str,
) -> Result<String> {
    request_build_as(root, config, commit, release, crate::Trigger::Api)
}

pub(crate) fn request_build_as(
    root: &Path,
    config: &UpdateConfig,
    commit: &str,
    release: &str,
    trigger: crate::Trigger,
) -> Result<String> {
    let version = release_version(
        release,
        commit,
        UnixMillis::from_millis(crate::service::now()),
    );
    let build = crate::VersionBuild::new(
        &config.repository,
        &config.branch,
        commit,
        &version,
        trigger,
    )?;
    let store = crate::autoupdate::open(root)?;
    let policy = matches!(trigger, crate::Trigger::Autoupdate).then_some(config);
    crate::VersionBuildQueue::new(&store, root).request_with_policy(build, policy)
}

pub(super) fn release_version(release: &str, commit: &str, at: UnixMillis) -> String {
    let short = commit.get(..7).unwrap_or(commit);
    let stamp = wrq_core::format_utc_stamp(at.as_millis() / 1000);
    format!("{release}-{short}-{stamp}")
}

#[cfg(test)]
#[path = "tests/update_tests.rs"]
mod tests;

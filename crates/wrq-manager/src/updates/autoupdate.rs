//! Track automatic updates durably and poll for apply preparation on the service loop.
//! Preparation runs off the loop and is applied only at a quiet point.
use crate::{
    update::Checks, update_apply::PreparedApply, AppliedOutcome, SqliteStore, VersionBuildQueue,
};
use anyhow::Result;
use std::{
    path::Path,
    sync::Arc,
    thread::JoinHandle,
    time::{Duration, Instant},
};
use wrq_core::UpdateConfig;

#[derive(Default)]
pub(crate) struct Automatic {
    pub(crate) target: Option<String>,
    pub(crate) policy: [String; 3],
    pub(crate) failures: u32,
    pub(crate) reason: String,
}

pub(crate) fn policy(config: &UpdateConfig) -> [&str; 3] {
    [&config.repository, &config.branch, &config.gate_context]
}

impl Automatic {
    pub(crate) fn authorized_target(&self, config: &UpdateConfig) -> Option<&str> {
        self.target
            .as_deref()
            .filter(|_| self.policy.each_ref().map(String::as_str) == policy(config))
    }
    pub(crate) fn status(&self, max: u32) -> Option<String> {
        (self.failures >= max).then(|| {
            format!(
                "stopped after {} failed updates: {}",
                self.failures, self.reason
            )
        })
    }

    pub(crate) fn reset(&mut self, forget_target: bool) {
        self.failures = 0;
        self.reason.clear();
        if forget_target {
            self.target = None;
        }
    }

    pub(crate) fn fail(&mut self, reason: &str) {
        self.target = None;
        self.failures = self.failures.saturating_add(1);
        self.reason = reason.into();
    }

    pub(crate) fn settle(
        &mut self,
        queue: &VersionBuildQueue<'_>,
        store: &SqliteStore,
    ) -> Result<bool> {
        let Some(target) = &self.target else {
            return Ok(false);
        };
        let record = store.runner_version(target)?;
        if let Some(reason) = queue.publication_conflict(&crate::version_build::job_id(target))? {
            self.fail(&reason);
        } else if let Some(record) = record {
            match record.applied_outcome {
                AppliedOutcome::Applied => *self = Self::default(),
                AppliedOutcome::RolledBack(reason) => self.fail(&reason),
                _ => {
                    if let Some(reason) = record.build_failure.or(record.apply_failure) {
                        self.fail(&reason);
                    } else {
                        return Ok(false);
                    }
                }
            }
        } else {
            return Ok(false);
        }
        Ok(true)
    }
}

pub(crate) fn build(
    root: &Path,
    config: &UpdateConfig,
    checks: &Checks,
    result: &crate::update_check::Check,
) -> Result<()> {
    let Ok(commit) = crate::update::select_commit(None, result, false) else {
        return Ok(());
    };
    let store = open(root)?;
    let queue = VersionBuildQueue::new(&store, root);
    if !queue.can_autobuild(commit, config)? {
        return Ok(());
    }
    let release = crate::update_check::candidate_release(config, commit)?;
    let Ok(_action) = checks.action.try_lock() else {
        return Ok(());
    };
    if may_act(root, config, checks)? {
        crate::update::request_build_as(
            root,
            config,
            commit,
            &release,
            crate::Trigger::Autoupdate,
        )?;
    }
    Ok(())
}

pub(crate) fn status(root: &Path, config: Option<&UpdateConfig>) -> Result<Option<String>> {
    let Some(config) = config.filter(|config| config.autoupdate) else {
        return Ok(None);
    };
    if crate::update::held(root)? {
        return Ok(Some("held".into()));
    }
    let store = open(root)?;
    let state = VersionBuildQueue::new(&store, root).automatic()?;
    if let Some(stopped) = state.status(config.autoupdate_max_failures.get()) {
        return Ok(Some(stopped));
    }
    if let Some(target) = state.authorized_target(config) {
        if store
            .runner_version(target)?
            .and_then(|record| record.ledger_schema)
            .is_some_and(|schema| schema != crate::LEDGER_SCHEMA)
        {
            return Ok(Some(format!(
                "{target} changes the ledger schema; awaiting a human"
            )));
        }
    }
    Ok(None)
}

pub(crate) fn open(root: &Path) -> Result<SqliteStore> {
    SqliteStore::open_version_build(&root.join("state.sqlite"))
}

fn may_act(root: &Path, config: &UpdateConfig, checks: &Checks) -> Result<bool> {
    Ok(checks.allows(config)
        && !crate::update::held(root)?
        && crate::update_apply::OpenApply::protected(root)?.is_none())
}

fn prepare(
    root: &Path,
    config: &UpdateConfig,
    checks: &Checks,
    quiet: bool,
) -> Result<Option<PreparedApply>> {
    let Ok(action) = checks.action.try_lock() else {
        return Ok(None);
    };
    if !may_act(root, config, checks)? {
        return Ok(None);
    }
    let store = open(root)?;
    let queue = VersionBuildQueue::new(&store, root);
    let state = queue.settle_automatic()?;
    let Some(target) = state
        .authorized_target(config)
        .filter(|_| quiet && state.failures < config.autoupdate_max_failures.get())
    else {
        return Ok(None);
    };
    if !queue.staged(target)?
        || store
            .runner_version(target)?
            .is_none_or(|record| record.ledger_schema != Some(crate::LEDGER_SCHEMA))
    {
        return Ok(None);
    }
    drop(action);
    match PreparedApply::prepare(root, Some(target), false) {
        Ok(prepared) => Ok(Some(prepared)),
        Err(error) => {
            if let Ok(_action) = checks.action.try_lock() {
                if may_act(root, config, checks)? {
                    queue.fail_automatic(target, &format!("{error:#}"))?;
                }
            }
            Ok(None)
        }
    }
}

fn still_tracked(root: &Path, config: &UpdateConfig, target: &str) -> Result<bool> {
    let store = SqliteStore::read_versions_now(&root.join("state.sqlite"))?;
    let state = VersionBuildQueue::new(&store, root).automatic()?;
    Ok(state.authorized_target(config) == Some(target)
        && state.failures < config.autoupdate_max_failures.get())
}

type Preparation = JoinHandle<Result<Option<(UpdateConfig, PreparedApply)>>>;

#[derive(Default)]
pub(crate) struct ApplyLoop {
    task: Option<Preparation>,
    ready: Option<(UpdateConfig, PreparedApply)>,
    polled: Option<Instant>,
}

impl ApplyLoop {
    pub(crate) fn tick(
        &mut self,
        c: &mut crate::Manager<SqliteStore>,
        runner: &wrq_runner::Runner,
        checks: &Arc<Checks>,
        now: Instant,
    ) {
        let config = c
            .state
            .ledger
            .config()
            .update
            .as_ref()
            .filter(|config| config.autoupdate);
        if let Some(task) = self.task.take_if(|task| task.is_finished()) {
            match task.join() {
                Ok(Ok(ready)) => self.ready = ready,
                Ok(Err(error)) => eprintln!("wrq: automatic update: {error:#}"),
                Err(_) => eprintln!("wrq: automatic update preparation panicked"),
            }
        }
        let Some(config) = config.filter(|_| !crate::update::held(&c.root).unwrap_or(true)) else {
            self.ready = None;
            return;
        };
        self.ready.take_if(|(old, _)| old != config);
        let quiet = PreparedApply::switch_quiet(c, runner).is_ok();
        if self.ready.is_some() && quiet {
            if let Ok(_action) = checks.action.try_lock() {
                if !crate::update::held(&c.root).unwrap_or(true) {
                    if let Some((_, prepared)) = self.ready.take() {
                        let scheduled =
                            still_tracked(&c.root, config, prepared.target()).and_then(|tracked| {
                                if tracked {
                                    prepared.schedule(c, runner)
                                } else {
                                    Ok(())
                                }
                            });
                        if let Err(error) = scheduled {
                            eprintln!("wrq: automatic update deferred: {error:#}");
                        }
                    }
                }
            }
            return;
        }
        if self.ready.is_none()
            && self.task.is_none()
            && self
                .polled
                .is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_secs(1))
        {
            self.polled = Some(now);
            let (root, checks, config) = (c.root.clone(), Arc::clone(checks), config.clone());
            self.task = Some(wrq_runner::spawn_named("update-prepare", move || {
                Ok(prepare(&root, &config, &checks, quiet)?.map(|prepared| (config, prepared)))
            }));
        }
    }
}

#[cfg(test)]
#[path = "tests/autoupdate_tests.rs"]
mod tests;

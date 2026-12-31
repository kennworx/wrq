//! Fleet-wide graceful restart and pool GitHub Release staging across coordinator and runners.
//! Holds the queue, waits for running jobs to finish, clears the hold before exiting, and
//! coordinates runner update staging and restarts over the authenticated runner transport.
use crate::{
    runner_transport::{RunnerClient, RunnerRequest, Runners, RUNNER_RESTART, STAGE_UPDATE},
    AppliedOutcome, Manager, SqliteStore, Store, Trigger, VersionRecord,
};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Mutex, Weak,
    },
    thread,
};
use wrq_core::{QueueHold, UnixMillis, UpdateConfig, UpdateSource};

#[cfg(test)]
#[path = "tests/fleet_restart_tests.rs"]
mod tests;

/// Active graceful-restart state held by the coordinator while draining running jobs.
#[derive(Clone, Debug)]
pub(crate) struct PendingRestart {
    pub(crate) reason: String,
    pub(crate) target_version: Option<String>,
    pub(crate) restarting: bool,
    pub(crate) reply_guard: Weak<()>,
}

/// Operator request routed from HTTP to the coordinator loop for graceful restart control.
pub(crate) enum FleetAction {
    Restart {
        reason: String,
        target_version: Option<String>,
        reply_guard: Weak<()>,
    },
    CancelRestart,
}

pub(crate) type FleetActionRequest = (FleetAction, mpsc::SyncSender<Result<String>>);

/// Map a runner host's OCI platform string (e.g. `linux/amd64`) to a Rust release arch name.
pub(crate) fn platform_arch(platform: &str) -> Result<&'static str> {
    match platform {
        "linux/amd64" => Ok("x86_64"),
        "linux/arm64" | "linux/arm64/v8" => Ok("aarch64"),
        other => bail!("unsupported runner platform for release updates: {other}"),
    }
}

/// Count currently running or starting jobs in a published `ListSnapshot`.
pub(crate) fn snapshot_running_jobs(snapshot: &crate::jobs::ListSnapshot) -> u32 {
    let count = snapshot.pool.as_ref().map_or_else(
        || snapshot.ledger.running().len(),
        wrq_core::Pool::running_count,
    );
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Count currently running or starting jobs on the live coordinator state.
pub(crate) fn coordinator_running_jobs<S: Store>(coordinator: &Manager<S>) -> usize {
    coordinator.state.pool.as_ref().map_or_else(
        || coordinator.state.ledger.running().len(),
        wrq_core::Pool::running_count,
    )
}

fn release_hold<S: Store>(coordinator: &mut Manager<S>) {
    if let Some(pool) = &mut coordinator.state.pool {
        pool.release_queue();
    } else {
        coordinator.state.ledger.release_queue();
    }
    coordinator.unsaved = true;
    coordinator.urgent_unsaved = true;
}

/// Handle a `restart` or `cancel-restart` request on the coordinator loop.
pub(crate) fn handle_action<S: Store>(
    coordinator: &mut Manager<S>,
    pending: &Mutex<Option<PendingRestart>>,
    action: FleetAction,
    now: u64,
) -> Result<String> {
    let mut guard = pending
        .lock()
        .map_err(|_| anyhow::anyhow!("restart state lock poisoned"))?;
    match action {
        FleetAction::Restart {
            reason,
            target_version,
            reply_guard,
        } => {
            ensure!(guard.is_none(), "graceful restart is already in progress");
            ensure!(
                coordinator.state.queue_hold().is_none(),
                "queue is already held; release the queue hold before restarting"
            );
            let hold = QueueHold {
                reason: reason.clone(),
                since: wrq_core::UnixMillis::from_millis(now),
            };
            if let Some(pool) = &mut coordinator.state.pool {
                pool.hold_for_deploy(hold);
            } else {
                coordinator.state.ledger.hold_for_deploy(hold);
            }
            coordinator.unsaved = true;
            coordinator.urgent_unsaved = true;
            let running = coordinator_running_jobs(coordinator);
            *guard = Some(PendingRestart {
                reason,
                target_version,
                restarting: false,
                reply_guard,
            });
            if running == 0 {
                Ok("queue held; restarting now".into())
            } else {
                Ok(format!(
                    "queue held; waiting for {running} running {} before restarting",
                    if running == 1 { "job" } else { "jobs" }
                ))
            }
        }
        FleetAction::CancelRestart => {
            let current = guard
                .as_ref()
                .context("no graceful restart is in progress")?;
            ensure!(!current.restarting, "restart is already executing");
            *guard = None;
            release_hold(coordinator);
            Ok("graceful restart cancelled; queue hold released".into())
        }
    }
}

/// Advance an active graceful restart once running jobs have drained and the HTTP reply has flushed.
/// Returns `true` when coordinator state changed and callers should republish the snapshot.
pub(crate) fn step_restart<S: Store>(
    coordinator: &mut Manager<S>,
    pending: &Mutex<Option<PendingRestart>>,
    remotes: Option<&Runners>,
    shutdown: &AtomicBool,
) -> bool {
    let target = {
        let Ok(guard) = pending.lock() else {
            return false;
        };
        let Some(state) = guard.as_ref() else {
            return false;
        };
        if state.restarting
            || state.reply_guard.strong_count() > 0
            || coordinator_running_jobs(coordinator) > 0
        {
            return false;
        }
        state.target_version.clone()
    };
    if let Some(version) = target.as_deref() {
        if let Err(error) = activate_staged_version(&coordinator.root, version) {
            eprintln!("wrq: cannot activate staged version {version}: {error:#}");
            if let Ok(mut guard) = pending.lock() {
                *guard = None;
            }
            release_hold(coordinator);
            return true;
        }
    }
    if let Ok(mut guard) = pending.lock() {
        if let Some(state) = guard.as_mut() {
            state.restarting = true;
        }
    }
    // Clear the transient deploy hold and persist before exiting so the restarted coordinator
    // resumes scheduling queued jobs immediately.
    release_hold(coordinator);
    if let Err(error) = coordinator.save_now(crate::service::now(), "restart") {
        eprintln!("wrq: cannot persist queue release before restart: {error:#}");
    }
    if let Some(remotes) = remotes {
        restart_runners(remotes);
    }
    shutdown.store(true, Ordering::Relaxed);
    true
}

/// Remove the staged marker on `version` and record its application so the launcher boots it.
pub(crate) fn activate_staged_version(root: &Path, version: &str) -> Result<()> {
    let failed = root
        .join("versions")
        .join(version)
        .join(crate::switch::FAILED);
    match fs::remove_file(&failed) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let store = SqliteStore::open_version_build(&root.join("state.sqlite"))?;
    let mut record = store
        .runner_version(version)?
        .unwrap_or_else(|| VersionRecord {
            version: version.to_owned(),
            ..VersionRecord::default()
        });
    record.applied_ms = Some(crate::service::now());
    record.replaces = Some(crate::switch::running_version());
    record.applied_outcome = AppliedOutcome::Applied;
    record.apply_failure = None;
    store.record_runner_version(&record)?;
    Ok(())
}

/// Download, verify, and stage a GitHub Release bundle on the pool coordinator, caching bundles
/// for all architectures present in `pool.hosts` so later `apply` does not depend on `releases/latest`.
pub(crate) fn stage_pool_release(
    root: &Path,
    config: &UpdateConfig,
    commit: &str,
    release: &str,
    pool: &wrq_core::Pool,
) -> Result<String> {
    ensure!(
        config.source == UpdateSource::GithubRelease,
        "pool updates require `[update] source = \"github-release\"`"
    );
    let started = UnixMillis::from_millis(crate::service::now());
    let version = super::update::release_version(release, commit, started);
    let local_arch = std::env::consts::ARCH;
    let extra_arches: BTreeSet<&'static str> = pool
        .hosts
        .values()
        .map(|host| platform_arch(&host.platform))
        .collect::<Result<BTreeSet<_>>>()?;
    let bundle =
        crate::github_release::fetch_verified_bundle_for_commit(config, commit, local_arch)?;
    stage_pool_bundle_bytes(
        root,
        &version,
        commit,
        local_arch,
        &bundle,
        started.as_millis(),
    )?;
    let dir = root.join("versions").join(&version);
    for arch in extra_arches {
        if arch == local_arch {
            continue;
        }
        let extra = crate::github_release::fetch_verified_bundle_for_commit(config, commit, arch)?;
        fs::write(dir.join(format!("bundle-{arch}.tar.gz")), extra)?;
    }
    Ok(version)
}

/// Unpack, mark staged, cache the verified bundle, and record `version` in `runner_versions`.
pub(crate) fn stage_pool_bundle_bytes(
    root: &Path,
    version: &str,
    commit: &str,
    arch: &str,
    bundle: &[u8],
    started_ms: u64,
) -> Result<()> {
    crate::github_release::install_staged_bundle(root, version, arch, bundle)?;
    let dir = root.join("versions").join(version);
    let facts = crate::switch_check::checked_facts(root, version)?;
    let binary = fs::read(dir.join("wrq"))?;
    let sha = format!("{:x}", Sha256::digest(&binary));
    let finished_ms = crate::service::now();
    let store = SqliteStore::open_version_build(&root.join("state.sqlite"))?;
    store.record_runner_version(&VersionRecord {
        version: version.to_owned(),
        commit: Some(commit.to_owned()),
        trigger: Some(Trigger::Api),
        job_id: Some(crate::version_build::job_id(version)),
        build_started_ms: Some(started_ms),
        build_finished_ms: Some(finished_ms),
        build_outcome: Some(wrq_runner::Outcome::Passed),
        binary_sha256: Some(sha),
        ledger_schema: Some(facts.ledger_schema),
        schema_changing: Some(facts.ledger_schema != crate::LEDGER_SCHEMA),
        applied_outcome: AppliedOutcome::NeverApplied,
        ..VersionRecord::default()
    })?;
    Ok(())
}

/// Resolve and validate a staged pool version, then push its verified bundle to available runners.
/// Returns `(target_version, skipped_offline_hosts)`.
pub(crate) fn prepare_pool_apply(
    root: &Path,
    config: &UpdateConfig,
    requested: Option<&str>,
    pool: &wrq_core::Pool,
    remotes: &Runners,
    pending: &Mutex<Option<PendingRestart>>,
) -> Result<(String, Vec<String>)> {
    ensure!(
        config.source == UpdateSource::GithubRelease,
        "pool updates require `[update] source = \"github-release\"`"
    );
    ensure!(
        pending
            .lock()
            .map_err(|_| anyhow::anyhow!("restart state lock poisoned"))?
            .is_none(),
        "graceful restart is already in progress"
    );
    ensure!(
        pool.queue_hold().is_none(),
        "queue is already held; release the queue hold before applying an update"
    );
    let target = match requested {
        Some(target) => target.to_owned(),
        None => crate::update_apply::latest(root)?.context("no staged runner version")?,
    };
    let current = crate::switch::running_version();
    ensure!(
        target != current && wrq_core::is_runner_version(&target),
        "invalid target runner version {target}"
    );
    let dir = root.join("versions").join(&target);
    ensure!(
        crate::version_history::is_staged(&dir),
        "version {target} is not staged"
    );
    let facts = crate::switch_check::checked_facts(root, &target)?;
    ensure!(
        facts.ledger_schema == crate::LEDGER_SCHEMA,
        "version {target} changes the ledger schema; update the container image instead"
    );
    let store = SqliteStore::open_version_build(&root.join("state.sqlite"))?;
    let commit = store
        .runner_version(&target)?
        .and_then(|record| record.commit)
        .context("staged version is missing its recorded commit")?;
    let skipped = stage_runners(root, config, &target, &commit, pool, remotes)?;
    Ok((target, skipped))
}

fn load_arch_bundle(
    root: &Path,
    config: &UpdateConfig,
    version: &str,
    commit: &str,
    arch: &'static str,
    cache: &mut BTreeMap<&'static str, String>,
) -> Result<String> {
    if let Some(encoded) = cache.get(arch) {
        return Ok(encoded.clone());
    }
    let cached_path = root
        .join("versions")
        .join(version)
        .join(format!("bundle-{arch}.tar.gz"));
    let bytes = if cached_path.is_file() {
        fs::read(&cached_path)?
    } else {
        crate::github_release::fetch_verified_bundle_for_commit(config, commit, arch)?
    };
    let encoded = STANDARD.encode(&bytes);
    cache.insert(arch, encoded.clone());
    Ok(encoded)
}

fn stage_runners(
    root: &Path,
    config: &UpdateConfig,
    version: &str,
    commit: &str,
    pool: &wrq_core::Pool,
    remotes: &Runners,
) -> Result<Vec<String>> {
    let mut bundles = BTreeMap::<&'static str, String>::new();
    let mut skipped = Vec::new();
    let mut staged_any = false;
    for (name, host) in &pool.hosts {
        if !host.available {
            skipped.push(name.clone());
            continue;
        }
        let remote = remotes
            .get(name)
            .with_context(|| format!("runner {name} has no active transport"))?;
        let arch = platform_arch(&host.platform)?;
        let encoded = load_arch_bundle(root, config, version, commit, arch, &mut bundles)?;
        let mut request = RunnerRequest::new(STAGE_UPDATE, "");
        request.update_version = Some(version.to_owned());
        request.update_bundle = Some(encoded);
        let reply = remote
            .call(&request)
            .with_context(|| format!("failed to stage {version} on runner {name}"))?;
        if let Some(error) = reply.error {
            bail!("runner {name} refused update {version}: {error}");
        }
        staged_any = true;
    }
    ensure!(
        pool.hosts.is_empty() || staged_any,
        "no runners are available to stage {version}"
    );
    Ok(skipped)
}

/// Ask all connected runners to exit cleanly for restart; failures are logged without blocking.
pub(crate) fn restart_runners(remotes: &Runners) {
    let handles: Vec<(String, thread::JoinHandle<()>)> = remotes
        .iter()
        .map(|(name, remote)| {
            let host = name.clone();
            let remote: std::sync::Arc<dyn RunnerClient> = std::sync::Arc::clone(remote);
            let handle = wrq_runner::spawn_named("fleet-runner-restart", move || {
                let request = RunnerRequest::new(RUNNER_RESTART, "");
                match remote.call(&request) {
                    Ok(reply) if reply.error.is_none() => {}
                    Ok(reply) => eprintln!(
                        "wrq: runner {host} restart error: {}",
                        reply.error.unwrap_or_default()
                    ),
                    Err(error) => eprintln!("wrq: runner {host} restart failed: {error}"),
                }
            });
            (name.clone(), handle)
        })
        .collect();
    for (_, handle) in handles {
        let _joined = handle.join();
    }
}

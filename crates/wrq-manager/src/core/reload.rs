//! Reading the host config again while the service runs. A valid file replaces the ledger's copy
//! and applies to the jobs admitted afterwards; a bad one is refused and the running config stays.
//! A reload also looks for a newer version in the volume (`switch`).
use crate::{Manager, Store};
use anyhow::{anyhow, Context, Result};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};
use wrq_core::HostConfig;

/// Where a running service reads its host config again from, and the flag a signal raises to ask
/// for it.
pub struct Reload<'a> {
    /// The host config file the service started with.
    pub path: PathBuf,
    /// Raised by SIGHUP; the service lowers it when it has reloaded.
    pub requested: &'a AtomicBool,
}

impl<S: Store> Manager<S> {
    /// Read the host config file again and give it to the ledger.
    pub(crate) fn reload_config(&mut self) -> Result<()> {
        let path = self
            .config_path
            .as_ref()
            .context("this service has no host config file to reload")?;
        let text = fs::read_to_string(path)
            .map_err(|error| anyhow!("cannot read the host config {}: {error}", path.display()))?;
        let config = HostConfig::parse(&text).map_err(|error| {
            anyhow!(
                "the host config {} is refused and the running config stays: {error}",
                path.display()
            )
        })?;
        validate_launch_cpus(&self.state, &config)
            .map_err(|error| anyhow!("the host config {} is refused: {error}", path.display()))?;
        // The write guard excludes new reservations. Existing markers outlive lost replies.
        if let Some(runner) = &self.local_runner {
            anyhow::ensure!(
                config.logs.dir == runner.config().log_dir,
                "changing logs.dir requires a refreshed runner unit and restart"
            );
            anyhow::ensure!(
                config.retention.attempts == runner.config().retention_age,
                "changing retention.attempts requires a runner restart; the running config stays"
            );
            let references = wrq_runner::RunnerConfig::image_references;
            if references(&config) != references(self.state.ledger.config()) {
                runner.check_image_reload()?;
            }
        }
        let revoked = crate::github::revoked_kvm_jobs(&self.state, |_| Some((&config, None)));
        self.state.ledger.reload(config);
        self.state.assign_legacy_ci();
        let now = crate::service::now_unix();
        self.state.ledger.record_overbooking(now.as_millis());
        self.withdraw_revoked_kvm_jobs(revoked, now)?;
        Ok(())
    }

    /// The `reload` verb: look in the volume for a newer version, then read the host config again.
    /// The look and the check of the version found come first, so a fault in them leaves the config as
    /// it was and a version that fails the check is refused. A version found is the
    /// one the service switches to once the reply is written.
    pub(crate) fn reload_and_plan_switch(
        &mut self,
        expected: Option<&str>,
    ) -> Result<Option<String>> {
        self.reload_with_target(expected, None)
    }

    pub(crate) fn reload_with_target(
        &mut self,
        expected: Option<&str>,
        deploy_reason: Option<&str>,
    ) -> Result<Option<String>> {
        anyhow::ensure!(
            self.job_image_apply.strong_count() == 0,
            "cannot reload during job image cleanup"
        );
        anyhow::ensure!(self.switching_to.is_none(), "runner switch already planned");
        let running = crate::switch::running_version();
        let mut found = crate::switch::newer_than(&self.root, &running)?;
        if let Some((target, reason)) = expected.zip(deploy_reason) {
            let marker = crate::version_directory(&self.root, target)?.join(crate::switch::FAILED);
            anyhow::ensure!(
                fs::read_to_string(marker)
                    .is_ok_and(|text| text == format!("{}{reason}\n", crate::deploy_hold::PENDING)),
                "version {target} is refused (not published for this deploy)"
            );
            let key = crate::switch::order(target);
            let newest = found.as_deref().unwrap_or(&running);
            anyhow::ensure!(
                key > crate::switch::order(newest),
                "version {target} is refused: not newer than {newest}"
            );
            found = Some(target.to_owned());
        }
        if let Some(expected) = expected {
            anyhow::ensure!(
                found.as_deref() == Some(expected),
                "version {expected} is refused: reload would select {} instead",
                found.as_deref().unwrap_or("no newer version")
            );
        }
        if let Some(version) = &found {
            // Refuse a pre-ready switch so it cannot bypass the outgoing image recording.
            anyhow::ensure!(
                self.recovering.is_none(),
                "cannot switch while recovering; retry after service up"
            );
            crate::switch_check::check(&self.root, version)?;
        }
        self.reload_config()?;
        if crate::handover::supervised() {
            if let Some(version) = &found {
                crate::handover::reserve(&self.root, version)?;
            }
        }
        self.switching_to.clone_from(&found);
        Ok(found)
    }

    /// The verbs about the running build: `version` names the version the service runs, `reload`
    /// plans a switch (see [`Self::reload_and_plan_switch`]) and names the version it will switch to.
    pub(crate) fn answer_about_the_build(
        &mut self,
        request: &crate::Request,
        reply: &mut crate::Response,
    ) -> Result<()> {
        match request.verb.as_str() {
            "version" | "versions" => {
                let idle = self.list_snapshots.as_ref().and_then(|snapshots| {
                    snapshots
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .idle
                        .latest()
                });
                answer_version(&self.root, request.verb == "versions", reply, idle)?;
                reply.image_reports = crate::model::image_reports(
                    &self.state.ledger,
                    self.state.pool.as_ref(),
                    self.local_host.as_deref().unwrap_or("local"),
                );
            }
            "reload-version" => {
                let target = request
                    .id
                    .as_deref()
                    .context("reload-version requires a target")?;
                reply.switching_to = self.reload_and_plan_switch(Some(target))?;
            }
            _ => reply.switching_to = self.reload_and_plan_switch(None)?,
        }
        Ok(())
    }

    /// Whether the service loop ends: a shutdown was asked for, or a switch is planned.
    pub(crate) fn stopping(&self, shutdown: &AtomicBool, recording_images: bool) -> bool {
        shutdown.load(Ordering::Relaxed) || (self.switching_to.is_some() && !recording_images)
    }

    /// The version to switch to now the service has drained, unless a shutdown was asked for: a
    /// stop wins over a switch.
    pub(crate) fn take_switch(&mut self, shutdown: &AtomicBool) -> Option<String> {
        let version = self.switching_to.take();
        version.filter(|_| !shutdown.load(Ordering::Relaxed))
    }

    /// Undo only a switch planned by the failed reload, not an earlier plan.
    pub(crate) fn undo_reload_switch(&mut self, planned: Option<String>, supervised: bool) {
        let rejected = std::mem::replace(&mut self.switching_to, planned);
        if supervised && self.switching_to.is_none() {
            if let Some(version) = rejected {
                if let Err(error) = crate::handover::release(&self.root, &version) {
                    eprintln!(
                        "wrq: cannot roll back handover reservation for {version}: {error:#}"
                    );
                }
            }
        }
    }

    pub(crate) fn publish_image_config(&self, images: Option<&mut Vec<String>>) {
        if let Some(images) = images {
            let config = self.state.ledger.config();
            *images = wrq_runner::RunnerConfig::image_references(config);
            images.extend(wrq_runner::RunnerConfig::optional_image_references(config));
            if let Some(runner) = &self.local_runner {
                runner
                    .builds
                    .set_job_image(config.only_forgejo().map(|forge| forge.job_image.clone()));
            }
        }
    }

    /// SIGHUP asked for the host config again: reload, commit, and say on stderr what came of it.
    /// A refusal leaves the running config as it was.
    pub(crate) fn reload_on_signal(&mut self) {
        let before = self.state.clone();
        let planned = self.switching_to.clone();
        let runner = self.local_runner.clone();
        let result = (|| -> Result<()> {
            let mut images = runner
                .as_ref()
                .map(|runner| runner.try_reload_images())
                .transpose()?;
            self.reload_and_plan_switch(None)?;
            if self.state.ledger != before.ledger {
                self.store.save_as(&self.state, "reload")?;
            }
            self.publish_image_config(images.as_deref_mut());
            Ok(())
        })();
        match result {
            Ok(()) => eprintln!("wrq: host config reloaded"),
            Err(error) => {
                self.state = before;
                self.undo_reload_switch(planned, crate::handover::supervised());
                eprintln!("wrq: host config reload failed: {error}");
            }
        }
    }
}

/// An in-flight borrower can still create on its original CPUs, even after pool growth.
pub(crate) fn validate_launch_cpus(state: &crate::model::State, config: &HostConfig) -> Result<()> {
    validate_host_launch_cpus(state, &state.ledger, config, None)
}

// Disabling lending stops new borrowers, but saved borrowers still need a reclaim target.
fn validate_reclaim_target(ledger: &wrq_core::Ledger, config: &HostConfig) -> Result<()> {
    anyhow::ensure!(
        config
            .tests_pool()
            .is_some_and(|pool| !pool.cpus.is_empty())
            || !ledger
                .running()
                .iter()
                .chain(ledger.frozen())
                .any(|admission| admission
                    .tests_pool
                    .as_ref()
                    .is_some_and(|share| share.lent)),
        "cannot clear `[cpus] general` while a borrower is still lent: reclaim needs a target"
    );
    Ok(())
}

pub(crate) fn validate_host_launch_cpus(
    state: &crate::model::State,
    ledger: &wrq_core::Ledger,
    config: &HostConfig,
    host: Option<&str>,
) -> Result<()> {
    validate_reclaim_target(ledger, config)?;
    let retired = host
        .zip(state.pool.as_ref())
        .is_some_and(|(name, pool)| pool.has_retired_placement(name));
    anyhow::ensure!(
        (!retired
            && !state
                .jobs
                .values()
                .any(|job| job.host_lost_cpu_hold && job.host.as_deref() == host))
            || (config.home(wrq_core::Side::Tla) == ledger.config().home(wrq_core::Side::Tla)
                && config.home(wrq_core::Side::General)
                    == ledger.config().home(wrq_core::Side::General)
                && config.tests_pool().map(|pool| &pool.cpus)
                    == ledger.config().tests_pool().map(|pool| &pool.cpus)),
        "cannot change the CPU layout while waiting for host-lost attempt cleanup proof"
    );
    for job in state.jobs.values().filter(|job| {
        job.phase != wrq_runner::Phase::Ended
            && host.is_none_or(|host| job.host.as_deref() == Some(host))
    }) {
        if let Some(ids) = &job.lent_launch_cpus {
            anyhow::ensure!(
                config
                    .tests_pool()
                    .is_some_and(|pool| ids.iter().all(|cpu| pool.cpus.contains(cpu))),
                "staged borrower {} may still hold tests CPUs {ids:?}",
                job.id
            );
        }
        if let Some(ids) = &job.direct_lent_launch_cpus {
            let id = wrq_core::JobId::new(&job.id);
            let reserved = ledger
                .running()
                .iter()
                .find(|a| a.id == id)
                .and_then(|a| a.tests_pool.as_ref())
                .into_iter()
                .flat_map(|share| &share.ids);
            anyhow::ensure!(
                ids.iter()
                    .chain(reserved)
                    .all(|cpu| config.home(wrq_core::Side::Tla).contains(cpu)),
                "direct borrower {} may still hold lent CPUs {ids:?}",
                job.id
            );
        }
    }
    if host.is_some() {
        let tests_cpus = |config: &HostConfig| config.tests_pool().map(|pool| pool.cpus.clone());
        for share in ledger
            .running()
            .iter()
            .filter_map(|a| a.tests_pool.as_ref())
            .filter(|s| s.lent)
        {
            anyhow::ensure!(
                share
                    .ids
                    .iter()
                    .all(|cpu| config.home(wrq_core::Side::Tla).contains(cpu)),
                "lent CPUs {:?} are outside the configured TLA CPUs",
                share.ids
            );
            // Reclaim may have reached the runner before its acknowledgment reached the ledger.
            anyhow::ensure!(
                tests_cpus(config) == tests_cpus(ledger.config()),
                "cannot change the tests CPU reclaim target while a borrower is still lent"
            );
        }
    }
    Ok(())
}

pub(crate) fn answer_version(
    root: &std::path::Path,
    all: bool,
    reply: &mut crate::Response,
    idle: Option<std::sync::Arc<wrq_api::types::RunnerUsageMinute>>,
) -> Result<()> {
    let version = crate::switch::running_version();
    if let Some(step) =
        crate::Startup::read(root).filter(|s| s.pid == std::process::id() && s.version == version)
    {
        reply.progress = step.to_string();
    }
    reply.runner_version = Some(version);
    reply.handover = crate::handover::supervised().then_some(true);
    reply.runner_usage = crate::own_usage();
    reply.runner_cpu = crate::thread_cpu::report();
    reply.http_route_costs = crate::http_route_costs::report();
    reply.runner_usage_minute = crate::storage::RunnerUsageReader::latest(
        &crate::storage::SqliteRunnerUsageReader::new(root.to_path_buf()),
    )
    .ok()
    .flatten();
    if let Some(minute) = idle.filter(|m| {
        reply
            .runner_usage_minute
            .as_ref()
            .is_none_or(|stored| m.sampled_at > stored.sampled_at)
    }) {
        reply.runner_usage_minute = Some((*minute).clone());
    }
    if let Ok((path, sum)) = crate::download::checksum(root) {
        reply.runner_sha256 = Some(sum);
        reply.runner_client_path = path.into_os_string().into_string().ok();
    }
    if all {
        reply.runner_versions = Some(crate::version_inventory::list(root)?);
        if crate::version_inventory::launcher_protocol().is_none() {
            reply.runner_pruning = Some("pruning skipped: launcher protocol unknown".into());
        }
    }
    Ok(())
}

impl Reload<'_> {
    /// Whether a signal asked for a reload since the last call.
    pub(crate) fn take(&self) -> bool {
        self.requested.swap(false, Ordering::Relaxed)
    }
}

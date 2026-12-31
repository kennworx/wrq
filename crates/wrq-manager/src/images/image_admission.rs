use anyhow::{Context, Result};
use std::{collections::BTreeMap, fs, sync::Arc, thread::JoinHandle, time::Duration};
use wrq_core::{JobFile, JobId, UnixMillis};
use wrq_runner::{BuildFailure, BuildProgress, BuildReadiness, PreparedImages, Runner};

use crate::{
    build_log::{Batches, BuildLog, Cursors},
    Job, Manager, Store,
};

// The runner reply and existing probe callers carry retention ages in whole seconds.
pub(crate) type Probe = (Check, Batches, Option<u64>);
type CompletedProbe = (Check, Batches, Option<Duration>);

#[cfg(test)]
#[path = "tests/image_admission_tests.rs"]
mod tests;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) enum Check {
    Ready(PreparedImages),
    Building(PreparedImages, BuildProgress),
    Failed(BuildFailure),
    Absent,
    Retry(PreparedImages),
    Miss(Option<PreparedImages>),
}

pub(crate) fn check(
    runner: &Runner,
    job: &Job,
    launch_id: &str,
    cursors: &Cursors,
    builds: &mut Vec<wrq_runner::Build>,
) -> Result<Probe> {
    let file = JobFile::parse_saved(&job.job_file)?;
    let (mut images, mut inputs) =
        runner.resolve_images(&job.tree, file.job(&job.name)?, launch_id)?;
    for (service, input) in &mut inputs {
        input.set_use_source(&job.source.project, &job.id);
        if input.is_base() {
            if let Some(repository) = &job.source.repository {
                input.set_alias_project(repository);
            }
            images.base = Some(runner.builds.prepare_base_observed(
                launch_id,
                service,
                input,
                &runner.config().build,
                |build| builds.push(build),
            )?);
        } else if matches!(
            runner
                .builds
                .prepared_readiness_for(Some(launch_id), input.key(), None)?,
            BuildReadiness::Absent | BuildReadiness::Building(_)
        ) {
            builds.push(
                runner
                    .builds
                    .request_for(launch_id, input, &runner.config().build)?,
            );
        }
    }
    probe(runner, launch_id, images, cursors)
}

pub(crate) fn probe(
    runner: &Runner,
    job: &str,
    images: PreparedImages,
    cursors: &Cursors,
) -> Result<Probe> {
    let checked = readiness(runner, job, images.clone())?;
    let mut batches = Vec::new();
    for key in images
        .keys
        .values()
        .collect::<std::collections::BTreeSet<_>>()
    {
        let base = images
            .base
            .as_ref()
            .filter(|base| images.keys.get(&base.service) == Some(key));
        match runner.builds.records(key, base, cursors) {
            Ok(Some(batch)) if !batch.1.is_empty() || !cursors.contains_key(&batch.0) => {
                batches.push(batch);
            }
            Ok(_) => (),
            Err(error) => {
                eprintln!("wrq: could not read build records for {key}: {error}");
                return Ok((Check::Retry(images.clone()), batches, None));
            }
        }
    }
    Ok((
        checked,
        batches,
        Some(runner.config().build_retention_age.as_secs()),
    ))
}

fn readiness(runner: &Runner, job: &str, mut images: PreparedImages) -> Result<Check> {
    let mut waiting: Option<BuildProgress> = None;
    let mut absent = false;
    for (service, key) in &images.keys {
        let base = images.base.as_ref().filter(|base| &base.service == service);
        match runner.builds.prepared_readiness_for(Some(job), key, base)? {
            BuildReadiness::Present => (),
            BuildReadiness::PresentWithWarning(warning) => images.warning = Some(warning),
            BuildReadiness::Absent => absent = true,
            BuildReadiness::Failed(failure) => return Ok(Check::Failed(failure)),
            BuildReadiness::Building(progress) => {
                if waiting.as_ref().is_none_or(|old| {
                    (progress.process_running, progress.elapsed)
                        > (old.process_running, old.elapsed)
                }) {
                    waiting = Some(progress);
                }
            }
        }
    }
    Ok(if absent {
        Check::Absent
    } else if let Some(progress) = waiting {
        Check::Building(images, progress)
    } else {
        Check::Ready(images)
    })
}

#[derive(Default)]
pub(crate) struct Checks {
    probes: BTreeMap<String, JoinHandle<Result<Probe>>>,
    probe_hosts: BTreeMap<String, String>,
    publishing: BTreeMap<String, (CompletedProbe, usize)>,
    ready: BTreeMap<(String, Option<String>), PreparedImages>,
    inputs: BTreeMap<String, std::path::PathBuf>,
    waiting: BTreeMap<String, Vec<String>>,
    sweep_keys: Arc<wrq_runner::SweepBuildKeys>,
    needs_check_cache: std::sync::Mutex<BTreeMap<String, bool>>,
}

impl Checks {
    pub(crate) fn probing(&self) -> bool {
        self.probes.values().any(|task| !task.is_finished())
    }

    pub(crate) fn allow(
        &mut self,
        job: &Job,
        runner: &Arc<Runner>,
        root: &std::path::Path,
        launch: bool,
    ) -> bool {
        // Maintenance already has its snapshot of protected projects.
        if let Some(allowed) = self.admission(job) {
            return allowed;
        }
        if launch {
            self.track_if_ready(job, || match crate::image_fence::local_build_work() {
                Ok(work) => Some(local(
                    Arc::clone(runner),
                    job.clone(),
                    None,
                    cursors(root, job),
                    work,
                )),
                Err(error) => {
                    eprintln!("wrq: deferring local image preparation: {error:#}");
                    None
                }
            });
        }
        false
    }

    /// `None` means admission needs a new probe; `Some(false)` means one is already running.
    pub(crate) fn admission(&self, job: &Job) -> Option<bool> {
        self.admission_on(job, None)
    }

    /// Like [`Self::admission`], scoped to `host` (`None` for the local single-host runner).
    pub(crate) fn admission_on(&self, job: &Job, host: Option<&str>) -> Option<bool> {
        if self
            .ready
            .contains_key(&(job.id.clone(), host.map(str::to_owned)))
        {
            Some(true)
        } else if self.probes.contains_key(&job.id) || self.publishing.contains_key(&job.id) {
            Some(false)
        } else {
            (!self.cached_needs_check(job)).then_some(true)
        }
    }

    fn cached_needs_check(&self, job: &Job) -> bool {
        if job.tla.is_some() || job.is_ci() {
            return false;
        }
        let mut cache = self
            .needs_check_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(&cached) = cache.get(&job.id) {
            return cached;
        }
        let needed = needs_check(job);
        if cache.len() >= 1024 {
            cache.clear();
        }
        cache.insert(job.id.clone(), needed);
        needed
    }

    pub(crate) fn ready_queue_age_start(&self, job: &Job) -> Option<u64> {
        self.ready_queue_age_start_on(job, None)
    }

    pub(crate) fn ready_queue_age_start_on(&self, job: &Job, host: Option<&str>) -> Option<u64> {
        (self.admission_on(job, host) == Some(true)).then(|| job.queued_since())
    }

    /// A CPU-blocked job might not have reached its first probe. Count its durable queue age,
    /// but do not protect CPUs for a build or retry tracked by this coordinator. Saved display
    /// progress alone cannot prove that the build still blocks the job after restart.
    pub(crate) fn cpu_queue_age_start(&self, job: &Job) -> Option<u64> {
        (!self.waiting.contains_key(&job.id)).then(|| job.queued_since())
    }

    #[cfg(test)]
    pub(crate) fn track(&mut self, job: &Job, launch: impl FnOnce() -> JoinHandle<Result<Probe>>) {
        self.track_on(job, None, launch);
    }

    fn set_probe_host(&mut self, id: &str, host: Option<String>) {
        if let Some(host) = host {
            self.probe_hosts.insert(id.to_owned(), host);
        } else {
            self.probe_hosts.remove(id);
        }
    }

    pub(crate) fn track_on(
        &mut self,
        job: &Job,
        host: Option<&str>,
        launch: impl FnOnce() -> JoinHandle<Result<Probe>>,
    ) {
        self.track_if_ready(job, || Some(launch()));
        if self.probes.contains_key(&job.id) {
            self.set_probe_host(&job.id, host.map(str::to_owned));
        }
    }

    fn track_if_ready(
        &mut self,
        job: &Job,
        launch: impl FnOnce() -> Option<JoinHandle<Result<Probe>>>,
    ) {
        let Ok(mut keys) = self.sweep_keys.try_lock() else {
            return;
        };
        // Publish unresolved keys before doing any probe work. Only the sweep may
        // wait for this guard: it keeps it while persisting a removal reservation.
        *keys = None;
        drop(keys);
        if let Some(task) = launch() {
            self.inputs.insert(job.id.clone(), job.tree.clone());
            self.probes.insert(job.id.clone(), task);
        } else if let Ok(mut keys) = self.sweep_keys.try_lock() {
            *keys = self.protected();
        }
    }

    pub(crate) fn sweep_keys(&self) -> Arc<wrq_runner::SweepBuildKeys> {
        if let Ok(mut keys) = self.sweep_keys.try_lock() {
            *keys = self.protected();
        }
        Arc::clone(&self.sweep_keys)
    }

    fn clear_probe_state(&mut self, id: &str) {
        self.probes.remove(id);
        self.probe_hosts.remove(id);
        if let Some(((check, _, age), _)) = self.publishing.get_mut(id) {
            // Keep the records and their byte cap; clear the old host's readiness and age.
            *check = Check::Absent;
            *age = None;
        }
        self.inputs.remove(id);
        self.waiting.remove(id);
        self.needs_check_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
    }

    pub(crate) fn release_placement(&mut self, id: &str) {
        self.clear_probe_state(id);
        self.ready.retain(|(job_id, _), _| job_id != id);
    }

    pub(crate) fn release_host(&mut self, host: &str) -> Vec<String> {
        let affected: Vec<String> = self
            .probe_hosts
            .iter()
            .filter(|(_, probe_host)| probe_host.as_str() == host)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &affected {
            self.clear_probe_state(id);
        }
        self.ready
            .retain(|(_, ready_host), _| ready_host.as_deref() != Some(host));
        affected
    }

    pub(crate) fn release_ineligible_probes(
        &mut self,
        allow: impl Fn(&str, &str) -> bool,
    ) -> Vec<String> {
        let affected: Vec<String> = self
            .probe_hosts
            .iter()
            .filter(|(id, host)| !allow(id, host))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &affected {
            self.clear_probe_state(id);
        }
        affected
    }

    pub(crate) fn discard_ready(&mut self) {
        self.ready.clear();
    }

    #[cfg(test)]
    pub(crate) fn has_prepared_images(&self, id: &str) -> bool {
        self.ready.keys().any(|(job_id, _)| job_id == id)
    }

    pub(crate) fn has_prepared_images_on(&self, id: &str, host: &str) -> bool {
        self.ready
            .contains_key(&(id.to_owned(), Some(host.to_owned())))
    }

    pub(crate) fn take(&mut self, id: &str) -> Option<PreparedImages> {
        self.take_on(id, None)
    }

    pub(crate) fn take_on(&mut self, id: &str, host: Option<&str>) -> Option<PreparedImages> {
        self.needs_check_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(id);
        self.probe_hosts.remove(id);
        let prepared = self.ready.remove(&(id.to_owned(), host.map(str::to_owned)));
        self.ready.retain(|(job_id, _), _| job_id != id);
        prepared
    }

    pub(crate) fn inputs(&self) -> impl Iterator<Item = &std::path::PathBuf> {
        self.inputs.values()
    }

    // Upkeep matches resource labels, which name the launch rather than the queue entry.
    pub(crate) fn projects(&self, jobs: &crate::jobs::Jobs) -> std::collections::BTreeSet<String> {
        self.probes
            .keys()
            .chain(self.ready.keys().map(|(id, _)| id))
            .chain(self.publishing.keys())
            .filter_map(|id| jobs.get(id).map(|job| job.launch_id()))
            .collect()
    }

    /// A first probe may not yet have identified all of its keys.
    pub(crate) fn protected(&self) -> Option<std::collections::BTreeSet<String>> {
        self.inputs.is_empty().then(|| {
            self.ready
                .values()
                .flat_map(|images| images.keys.values())
                .chain(self.waiting.values().flatten())
                .cloned()
                .collect()
        })
    }
}

fn needs_check(job: &Job) -> bool {
    if job.tla.is_some() || job.is_ci() {
        return false;
    }
    let possible = (|| {
        let file = JobFile::parse_saved(&job.job_file).ok()?;
        let declaration = file.job(&job.name).ok()?;
        if declaration.image.is_some() {
            return Some(true);
        }
        let compose = fs::read(job.tree.join(&declaration.compose)).ok()?;
        let doc: serde_norway::Value = serde_norway::from_slice(&compose).ok()?;
        Some(may_build(&doc))
    })();
    // A malformed declaration keeps its existing start diagnostic.
    possible.unwrap_or(false)
}

/// Recognize Compose inputs that can be prepared before fenced create.
pub(crate) fn placement_preflight_supported(
    tree: &std::path::Path,
    compose: &std::path::Path,
) -> bool {
    let doc = fs::read(tree.join(compose))
        .ok()
        .and_then(|bytes| serde_norway::from_slice::<serde_norway::Value>(&bytes).ok());
    doc.is_some_and(|doc| {
        only_compose_keys(
            &doc,
            &["name", "version", "services", "networks", "volumes"],
        ) && !may_build(&doc)
            && ["volumes", "networks"]
                .iter()
                .all(|section| doc.get(*section).is_none_or(placement_preflight_resources))
            && doc
                .get("services")
                .and_then(serde_norway::Value::as_mapping)
                .is_some_and(|services| services.values().all(placement_preflight_service))
    })
}

// Image inputs are allowlisted: only service images, with ordinary non-image service settings.
fn placement_preflight_service(service: &serde_norway::Value) -> bool {
    const PLAIN_SERVICE_KEYS: &[&str] = &[
        "image",
        "pull_policy",
        "volumes",
        "depends_on",
        "links",
        "volumes_from",
        "network_mode",
        "ipc",
        "pid",
        "command",
        "entrypoint",
        "environment",
        "env_file",
        "labels",
        "working_dir",
        "user",
        "hostname",
        "domainname",
        "ports",
        "expose",
        "networks",
        "healthcheck",
        "restart",
        "stop_grace_period",
        "stop_signal",
        "init",
        "stdin_open",
        "tty",
        "read_only",
        "tmpfs",
        "cap_add",
        "cap_drop",
        "security_opt",
        "privileged",
        "devices",
        "ulimits",
        "sysctls",
        "extra_hosts",
        "dns",
        "dns_opt",
        "dns_search",
        "logging",
        "mem_limit",
        "mem_reservation",
        "memswap_limit",
        "cpus",
        "cpu_count",
        "cpu_shares",
        "cpu_period",
        "cpu_quota",
        "cpuset",
        "pids_limit",
        "cgroup_parent",
        "shm_size",
        "container_name",
        "profiles",
        "deploy",
        "runtime",
    ];
    only_compose_keys(service, PLAIN_SERVICE_KEYS)
        && service.get("pull_policy").is_none_or(|policy| {
            policy
                .as_str()
                .is_some_and(|value| Runner::placement_preflight_policy(Some(value)))
        })
        && service.get("volumes").is_none_or(|volumes| {
            volumes.as_sequence().is_some_and(|volumes| {
                volumes.iter().all(|mount| {
                    mount.is_string()
                        || matches!(
                            mount.get("type").and_then(serde_norway::Value::as_str),
                            Some("bind" | "volume" | "tmpfs" | "npipe" | "cluster")
                        )
                })
            })
        })
}

// Compose looks up external networks/volumes inside create. Only known internal
// declarations pass preflight. Configs and secrets are not preflighted at all.
fn placement_preflight_resources(resources: &serde_norway::Value) -> bool {
    resources.as_mapping().is_some_and(|resources| {
        resources.values().all(|resource| {
            resource.is_null()
                || (resource.is_mapping()
                    && resource
                        .get("external")
                        .is_none_or(|external| external.as_bool() == Some(false)))
        })
    })
}

fn only_compose_keys(value: &serde_norway::Value, allowed: &[&str]) -> bool {
    value.as_mapping().is_some_and(|mapping| {
        mapping
            .keys()
            .all(|key| key.as_str().is_some_and(|key| allowed.contains(&key)))
    })
}

fn may_build(value: &serde_norway::Value) -> bool {
    match value {
        serde_norway::Value::Mapping(map) => map.iter().any(|(key, value)| {
            matches!(key.as_str(), Some("build" | "include" | "extends" | "<<")) || may_build(value)
        }),
        serde_norway::Value::Sequence(values) => values.iter().any(may_build),
        serde_norway::Value::Tagged(tagged) => may_build(&tagged.value),
        _ => false,
    }
}

pub(crate) fn local(
    runner: Arc<Runner>,
    job: Job,
    images: Option<PreparedImages>,
    cursors: Cursors,
    work: Option<(std::path::PathBuf, fs::File)>,
) -> JoinHandle<Result<Probe>> {
    wrq_runner::spawn_named("image-check", move || {
        let mut builds = Vec::new();
        let launch_id = job.launch_id();
        let result = match images {
            Some(images) => {
                std::thread::sleep(Duration::from_millis(250));
                probe(&runner, &launch_id, images, &cursors)
            }
            None => check(&runner, &job, &launch_id, &cursors, &mut builds),
        };
        if let Some((path, active)) = work {
            let _settlement = wrq_runner::spawn_named("image-settle", move || {
                settle_local_builds(&path, &builds);
                drop(active);
            });
        }
        let (checked, batches, age) = result?;
        Ok((claim(&runner, &launch_id, checked)?, batches, age))
    })
}

fn settle_local_builds(path: &std::path::Path, builds: &[wrq_runner::Build]) {
    for build in builds {
        while build.result().is_none() {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !build.settlement_confirmed() {
            return;
        }
    }
    // Deleting only after positive proof is safe even if an engine-lock holder sees the old file.
    if let Err(error) = fs::remove_file(path) {
        eprintln!("wrq: could not retire local build reservation: {error}");
    }
}

pub(crate) fn claim(runner: &Runner, id: &str, checked: Check) -> Result<Check> {
    if let Check::Ready(images) = &checked {
        if !runner.claim_prepared_project(id, images)? {
            return Ok(Check::Absent);
        }
    }
    Ok(checked)
}

pub(crate) fn refresh<S: Store>(
    coordinator: &mut Manager<S>,
    retry: impl Fn(Option<&str>, &Job, PreparedImages, Cursors) -> JoinHandle<Result<Probe>>,
    now: u64,
) -> Result<()> {
    let shared_keys = Arc::clone(&coordinator.image_checks.sweep_keys);
    let Ok(mut keys) = shared_keys.try_lock() else {
        // Leave the completed probes and previous protection intact for the next tick.
        return Ok(());
    };
    refresh_probes(coordinator, retry, UnixMillis::from_millis(now), &mut keys)
}

fn refresh_probes<S: Store>(
    coordinator: &mut Manager<S>,
    retry: impl Fn(Option<&str>, &Job, PreparedImages, Cursors) -> JoinHandle<Result<Probe>>,
    now: UnixMillis,
    keys: &mut Option<std::collections::BTreeSet<String>>,
) -> Result<()> {
    let checks = &mut coordinator.image_checks;
    let queued = |id: &String| {
        coordinator
            .state
            .jobs
            .get(id)
            .is_some_and(|job| job.phase == wrq_runner::Phase::Queued)
    };
    checks.ready.retain(|(id, _), _| queued(id));
    checks.waiting.retain(|id, _| queued(id));
    checks.publishing.retain(|id, _| queued(id));
    checks.probe_hosts.retain(|id, _| queued(id));
    let finished: Vec<_> = checks
        .probes
        .iter()
        .filter(|(_, probe)| probe.is_finished())
        .map(|(id, _)| id.clone())
        .chain(checks.publishing.keys().cloned())
        .collect();
    let keys_changed = !finished.is_empty();
    for id in finished {
        let checks = &mut coordinator.image_checks;
        let pending = checks.publishing.remove(&id);
        let fresh = pending.is_none();
        let (result, pending_cap) = if let Some((probe, cap)) = pending {
            (Ok(probe), Some(cap))
        } else {
            checks.inputs.remove(&id);
            (
                checks
                    .probes
                    .remove(&id)
                    .context("missing image probe")?
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("image check panicked")))
                    .map(|(check, batches, age)| (check, batches, age.map(Duration::from_secs))),
                None,
            )
        };
        let host = coordinator.image_checks.probe_hosts.remove(&id);
        if let Some(host) = host
            .as_deref()
            .filter(|host| fresh && probe_answered(host, &result))
        {
            coordinator.host_answered(host, now.as_millis());
        }
        let Some(job) = coordinator
            .state
            .jobs
            .get_mut(&id)
            .filter(|job| job.phase == wrq_runner::Phase::Queued)
        else {
            continue;
        };
        let (result, batches, age) = match result {
            Ok((checked, batches, age)) => (Ok(checked), batches, age),
            Err(error) => (Err(error), Vec::new(), None),
        };
        forget_build_wait(job);
        let mut feed = BuildLog::read(&coordinator.root, &id).unwrap_or_default();
        if matches!(result, Ok(Check::Failed(_))) {
            feed.retention_age_secs = age.as_ref().map(Duration::as_secs);
        }
        let cap = pending_cap.unwrap_or_else(|| {
            coordinator
                .retention_policies
                .get(
                    host.as_deref()
                        .or(coordinator.local_host.as_deref())
                        .unwrap_or_default(),
                )
                .map_or(16 * 1024 * 1024, |policy| policy.log_cap_bytes)
        });
        if let Err(error) = feed.save(&coordinator.root, &id, batches.clone(), cap) {
            eprintln!("wrq: could not retain image build records for {id}: {error:#}");
            if let Ok(checked) = result {
                let checked = match checked {
                    Check::Ready(images) => Check::Retry(images),
                    other => other,
                };
                if let Check::Retry(images) | Check::Building(images, _) = &checked {
                    coordinator
                        .image_checks
                        .waiting
                        .insert(id.clone(), images.keys.values().cloned().collect());
                }
                coordinator.image_checks.set_probe_host(&id, host);
                coordinator
                    .image_checks
                    .publishing
                    .insert(id, ((checked, batches, age), cap));
            }
            continue;
        }
        coordinator.image_checks.waiting.remove(&id);
        match result {
            Ok(Check::Ready(images)) => {
                job.progress = None;
                job.image_build_warning.clone_from(&images.warning);
                coordinator.image_checks.ready.insert((id, host), images);
            }
            Ok(Check::Building(images, progress)) => {
                job.progress = Some(crate::Progress {
                    waiting_for: Some(reason(&progress)),
                    ..Default::default()
                });
                coordinator
                    .image_checks
                    .waiting
                    .insert(id.clone(), images.keys.values().cloned().collect());
                *keys = coordinator.image_checks.protected();
                let task = retry(host.as_deref(), job, images, feed.resume_cursors());
                coordinator.image_checks.set_probe_host(&id, host);
                coordinator.image_checks.probes.insert(id, task);
            }
            Ok(Check::Retry(images) | Check::Miss(Some(images))) => {
                // A missed reply is not a new request. Keep this generation until the
                // host replies or pool contact releases its check.
                coordinator
                    .image_checks
                    .waiting
                    .insert(id.clone(), images.keys.values().cloned().collect());
                *keys = coordinator.image_checks.protected();
                let task = retry(host.as_deref(), job, images, feed.resume_cursors());
                coordinator.image_checks.set_probe_host(&id, host);
                coordinator.image_checks.probes.insert(id, task);
            }
            Ok(Check::Absent | Check::Miss(_)) => job.progress = None,
            Ok(Check::Failed(failure)) => {
                if let Err(error) = save_tail(&coordinator.root, job, failure.tail, age) {
                    eprintln!("wrq: could not retain image build failure log for {id}: {error:#}");
                }
                coordinator.state.withdraw(&JobId::new(&id));
                coordinator.observed(&id, Err(anyhow::anyhow!(failure.message)), true)?;
            }
            Err(error) => {
                coordinator.state.withdraw(&JobId::new(&id));
                coordinator.observed(&id, Err(error), true)?;
            }
        }
    }
    if keys_changed {
        *keys = coordinator.image_checks.protected();
    }
    Ok(())
}

pub(crate) fn cursors(root: &std::path::Path, job: &Job) -> Cursors {
    BuildLog::read(root, &job.id)
        .unwrap_or_default()
        .resume_cursors()
}

fn probe_answered(host: &str, result: &Result<CompletedProbe>) -> bool {
    match result {
        Ok((check, _, _)) => !matches!(check, Check::Miss(_)),
        Err(error) => crate::pool_contact::fault_replied(host, error),
    }
}

pub(crate) const MAX_PREPARED_START_RETRIES: u8 = 3;
pub(crate) const STALE_CLAIM_WAIT: &str = "preparing image again: prepared image claim is stale";

pub(crate) fn admission_wait(job: &Job) -> String {
    waiting(job).unwrap_or_else(|| "waiting for first image check".into())
}
const RESERVED_BUILD_WAIT: &str = "waiting for image preparation (build reserved)";

pub(crate) fn forget_build_wait(job: &mut Job) {
    // A saved or unanswered observation cannot prove a build is still running.
    if job
        .progress
        .as_ref()
        .and_then(|progress| progress.waiting_for.as_deref())
        .is_some_and(|reason| reason.starts_with("building image ("))
    {
        job.progress = None;
    }
}

pub(crate) fn waiting(job: &Job) -> Option<String> {
    job.progress.as_ref()?.waiting_for.clone().filter(|reason| {
        reason == STALE_CLAIM_WAIT
            || reason == RESERVED_BUILD_WAIT
            || reason.starts_with("building image (")
    })
}

pub(crate) fn failed(job: &Job) -> bool {
    matches!(&job.outcome, Some(wrq_runner::Outcome::Error(error)) if error.starts_with("image build failed:"))
}

pub(crate) fn failure_page(
    root: &std::path::Path,
    job: &Job,
    after: u64,
) -> Result<wrq_runner::LogPage> {
    let mut lines = Vec::new();
    if let Some(file) = crate::http_logs::open(root, &job.id)? {
        crate::http_logs::scan(file, |_, line| {
            if line.sequence > after {
                lines.push(line);
            }
            Ok(())
        })?;
    }
    let cursor = lines.last().map_or(after, |line| line.sequence);
    Ok(wrq_runner::LogPage { lines, cursor })
}

pub(crate) fn elapsed(time: Duration) -> String {
    let seconds = time.as_secs();
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("{s} s"),
        (m, 0) => format!("{m} m"),
        (m, s) => format!("{m} m {s} s"),
    }
}

fn reason(progress: &BuildProgress) -> String {
    if !progress.process_running {
        return RESERVED_BUILD_WAIT.into();
    }
    let age = elapsed(progress.elapsed);
    if progress.idle >= Duration::from_secs(60) {
        format!(
            "building image ({age}, no output for {})",
            elapsed(progress.idle)
        )
    } else {
        format!("building image ({age})")
    }
}

fn save_tail(
    root: &std::path::Path,
    job: &Job,
    tail: Vec<String>,
    age: Option<Duration>,
) -> Result<()> {
    let dir = root.join("attempts/image-builds");
    fs::create_dir_all(&dir)?;
    let log: Vec<_> = (1..)
        .zip(tail)
        .map(|(sequence, text)| wrq_runner::LogLine {
            sequence,
            text,
            service: job.main_service.clone().unwrap_or_default(),
            newline: true,
            timestamp_ms: crate::service::now(),
            stream: wrq_runner::Stream::Stdout,
        })
        .collect();
    let retention_age_secs = age.as_ref().map(Duration::as_secs);
    fs::write(
        dir.join(format!("{}.job-tail-new", job.id)),
        serde_json::to_vec(
            &serde_json::json!({"phase":"Ended", "log":log, "retention_age_secs":retention_age_secs}),
        )?,
    )?;
    Ok(fs::rename(
        dir.join(format!("{}.job-tail-new", job.id)),
        dir.join(format!("{}.job-tail", job.id)),
    )?)
}

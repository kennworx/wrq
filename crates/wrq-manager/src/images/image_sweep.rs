//! One sweep per service after readiness, then periodically, without holding the admission lock.
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use wrq_core::{HostConfig, UnixMillis};
use wrq_runner::{ImageSweepAges, Runner};

#[derive(Default)]
pub(crate) struct ImageSweep {
    stop: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
    last_sweep: Option<UnixMillis>,
}

impl ImageSweep {
    pub(crate) fn running(&self) -> bool {
        self.task.is_some()
    }

    pub(crate) fn tick_when_ready(
        &mut self,
        runner: &Arc<Runner>,
        root: &Path,
        elapsed: Duration,
        fallback_window: Duration,
        host: Option<&HostConfig>,
        images: Option<&crate::image_admission::Checks>,
    ) {
        if elapsed >= fallback_window {
            let now = UnixMillis::from_millis(crate::service::now());
            self.tick_with_root(runner, root, now, host, images);
        }
    }

    pub(crate) fn tick_when_ready_with_keys(
        &mut self,
        runner: &Arc<Runner>,
        root: &Path,
        elapsed: Duration,
        fallback_window: Duration,
        host: Option<&HostConfig>,
        keys: impl FnOnce() -> Option<Arc<wrq_runner::SweepBuildKeys>>,
    ) {
        if elapsed >= fallback_window {
            let now = UnixMillis::from_millis(crate::service::now());
            self.tick_with_keys(runner, root, now, host, keys);
        }
    }

    fn tick_with_root(
        &mut self,
        runner: &Arc<Runner>,
        root: &Path,
        now: UnixMillis,
        host: Option<&HostConfig>,
        images: Option<&crate::image_admission::Checks>,
    ) {
        self.tick_with_keys(runner, root, now, host, || {
            images.map(crate::image_admission::Checks::sweep_keys)
        });
    }

    fn sweep_in(&self, now: UnixMillis, interval: Duration) -> Duration {
        // The numeric config used to saturate when converting seconds to milliseconds.
        let interval = interval.min(Duration::from_millis(u64::MAX));
        self.last_sweep.map_or(Duration::ZERO, |last| {
            interval.saturating_sub(now.saturating_duration_since(last))
        })
    }

    fn due(&self, now: UnixMillis, interval: Duration) -> bool {
        self.sweep_in(now, interval).is_zero()
    }

    pub(crate) fn next_in(&self, runner: &Runner, elapsed: Duration, ready: Duration) -> Duration {
        let startup = ready.saturating_sub(elapsed);
        if !startup.is_zero() {
            return startup;
        }
        let interval = Duration::from_secs(runner.config().image_sweep_interval_secs);
        self.sweep_in(crate::service::now_unix(), interval)
            .min(runner.teardown_images_in(Instant::now()))
    }

    fn tick_with_keys(
        &mut self,
        runner: &Arc<Runner>,
        root: &Path,
        now: UnixMillis,
        host: Option<&HostConfig>,
        keys: impl FnOnce() -> Option<Arc<wrq_runner::SweepBuildKeys>>,
    ) {
        if let Some(task) = self.task.take_if(|task| task.is_finished()) {
            join(task);
        }
        let interval = Duration::from_secs(
            host.map_or(runner.config().image_sweep_interval_secs, |config| {
                config.image_sweep_interval_secs
            }),
        );
        let sweep_due = self.due(now, interval);
        let at = Instant::now();
        let teardown_due = runner.teardown_images_due(at);
        if self.task.is_some() || (!sweep_due && !teardown_due) {
            return;
        }
        if sweep_due {
            self.last_sweep = Some(now);
        }
        let ages = host.map(ImageSweepAges::from);
        let keys = if sweep_due { keys() } else { None };
        let runner = Arc::clone(runner);
        let stop = Arc::clone(&self.stop);
        let root = root.to_owned();
        self.task = Some(wrq_runner::spawn_named("image-sweep", move || {
            if teardown_due {
                if let Err(error) = runner.remove_teardown_images(at, &stop) {
                    eprintln!("wrq: prepared image teardown: {error}");
                }
            }
            if !sweep_due {
                return;
            }
            let timing = crate::upkeep_journal::Timing::start("image inventory and sweep");
            let versions = match version_images(&root) {
                Ok(versions) => versions,
                Err(error) => {
                    eprintln!("wrq: runner version image sweep skipped: {error:#}");
                    None
                }
            };
            let result = runner.sweep_images_with_versions(
                now.as_millis(),
                &stop,
                versions.as_ref(),
                ages,
                keys.as_deref(),
            );
            if let Err(error) = result {
                if !stop.load(Ordering::Relaxed) {
                    eprintln!("wrq: image sweep: {error}");
                }
            }
            timing.finish(0);
        }));
    }
}

fn version_images(root: &Path) -> anyhow::Result<Option<wrq_runner::VersionImages>> {
    let Some(launcher) = crate::build_retention::launcher() else {
        return Ok(None);
    };
    let running = crate::running_version();
    anyhow::ensure!(
        wrq_core::is_runner_version(&running),
        "invalid running version {running}"
    );
    let owner = std::env::var("WRQ_RUNNER_CONTAINER").unwrap_or_default();
    anyhow::ensure!(
        !owner.is_empty(),
        "WRQ_RUNNER_CONTAINER is not set; regenerate the runner unit"
    );
    // Do not race an apply/rollback. Protect even staged and unrecognized volume directories.
    if crate::update_apply::OpenApply::protected(root)?.is_some() {
        return Ok(None);
    }
    let mut keep = vec![launcher];
    keep.extend(crate::build_retention::predecessor(root, &running)?);
    match std::fs::read_dir(root.join("versions")) {
        Ok(entries) => {
            for entry in entries {
                let name = entry?.file_name().to_string_lossy().into_owned();
                if wrq_core::is_runner_version(&name) {
                    keep.push(name);
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    Ok(Some(wrq_runner::VersionImages::new(&owner, &running, keep)))
}

fn join(task: JoinHandle<()>) {
    if task.join().is_err() {
        eprintln!("wrq: image sweep panicked");
    }
}

impl Drop for ImageSweep {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(task) = self.task.take() {
            join(task);
        }
    }
}

#[derive(Default)]
pub(crate) struct JobImageTask {
    shutdown: Arc<AtomicBool>,
    stopping: bool,
    task: Option<JoinHandle<()>>,
}

impl JobImageTask {
    pub(crate) fn use_shutdown(&mut self, shutdown: &Arc<AtomicBool>) {
        self.shutdown = Arc::clone(shutdown);
    }

    pub(crate) fn stop_and_join(&mut self) {
        // A version switch already excludes active apply. Do not turn a switch into SIGTERM.
        self.stopping = true;
        if let Some(task) = self.task.take() {
            join(task);
        }
    }
}

impl Drop for JobImageTask {
    fn drop(&mut self) {
        if self.task.is_some() {
            self.shutdown.store(true, Ordering::Relaxed);
        }
        self.stop_and_join();
    }
}

pub(crate) fn dispatch<S: crate::Store>(
    coordinator: &mut crate::Manager<S>,
    request: &crate::Request,
    mut socket: std::os::unix::net::UnixStream,
) {
    use std::io::Write as _;
    let version = request.version;
    let runner = match preview_target(coordinator, request) {
        Ok(runner) => runner,
        Err(error) => {
            return crate::service::write_response(socket, Err(error), wrq_core::PROTOCOL_VERSION)
        }
    };
    let age = request.min_age_s;
    let ages = ImageSweepAges::from(coordinator.state.ledger.config());
    if request.verb == "images-apply-job-clean" {
        if let Err(error) = check_apply(coordinator, request, &runner) {
            return crate::service::write_response(socket, Err(error), version);
        }
        let active = Arc::new(());
        coordinator.job_image_apply = Arc::downgrade(&active);
        let task = &mut coordinator.job_image_task;
        if let Some(previous) = task.task.take() {
            join(previous);
        }
        let stop = Arc::clone(&task.shutdown);
        task.task = Some(wrq_runner::spawn_named("image-prune", move || {
            let mut report = wrq_runner::ImagePrunePreview::default();
            let _timeout = socket.set_write_timeout(Some(Duration::from_secs(1)));
            let result = runner.clean_job_images(
                crate::service::now(),
                age,
                &stop,
                &mut report,
                ages,
                |progress| {
                    for line in progress.lines() {
                        let _sent = writeln!(socket, "wrq: {line}");
                    }
                },
            );
            let mut response = result.map_or_else(
                |error| crate::service::error_response(&error.into(), version),
                |()| crate::Response {
                    version,
                    ..Default::default()
                },
            );
            response.image_plan = (!report.text.is_empty()).then_some(report);
            drop(active);
            crate::service::write_response(socket, Ok(response), version);
        }));
        return;
    }
    let _task = wrq_runner::spawn_named("image-prune", move || {
        let stop = Arc::new(AtomicBool::new(false));
        let now = crate::service::now();
        let result = runner.preview_job_images(now, age, &stop, ages);
        crate::service::write_response(
            socket,
            result
                .map(|plan| crate::Response {
                    version,
                    image_plan: Some(plan),
                    ..Default::default()
                })
                .map_err(Into::into),
            version,
        );
    });
}

fn check_apply<S: crate::Store>(
    coordinator: &crate::Manager<S>,
    request: &crate::Request,
    runner: &Runner,
) -> anyhow::Result<()> {
    use anyhow::ensure;
    ensure!(
        coordinator.state.queue_hold().is_some(),
        "hold the queue before applying job image cleanup"
    );
    ensure!(
        request.engine_quiescent,
        "job image cleanup requires --engine-quiescent"
    );
    ensure!(
        coordinator.state.pool.is_none(),
        "job image cleanup apply requires a single-host runner"
    );
    ensure!(
        !coordinator.state.jobs.values().any(|job| matches!(
            job.phase,
            wrq_runner::Phase::Running | wrq_runner::Phase::Stopping
        )),
        "drain running jobs before applying job image cleanup"
    );
    ensure!(
        !coordinator.job_image_task.stopping
            && !coordinator.job_image_task.shutdown.load(Ordering::Relaxed),
        "runner is stopping"
    );
    // Upkeep clones the lock at dispatch, before the task takes its write guard.
    ensure!(
        Arc::strong_count(&coordinator.admission_lock) == 1,
        "admission or maintenance is dispatched"
    );
    let _quiet = crate::update_apply::PreparedApply::quiet(coordinator, runner)?;
    Ok(())
}

fn preview_target<S: crate::Store>(
    coordinator: &crate::Manager<S>,
    request: &crate::Request,
) -> anyhow::Result<Arc<Runner>> {
    use anyhow::{ensure, Context as _};
    crate::manager::check_protocol(request.version)?;
    ensure!(
        request.image_ids.is_none(),
        "job image cleanup selects its own preview; image IDs cannot be supplied"
    );
    coordinator
        .local_runner
        .clone()
        .context("job image cleanup requires a single-host runner")
}

#[cfg(test)]
#[path = "tests/image_sweep_tests.rs"]
mod tests;

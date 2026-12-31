//! Update recovery at the combined coordinator's startup and readiness boundaries.
use crate::forge_adapter::ForgeStartup;
use crate::{service, switch_guard, update_apply::OpenApply, Manager, SqliteStore};
use anyhow::{ensure, Context, Result};
use std::{
    fs,
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use wrq_core::HostConfig;

pub(crate) type Claim = (fs::File, UnixListener, PathBuf);

pub(crate) struct Startup {
    pub(crate) lock: fs::File,
    pub(crate) listener: UnixListener,
    pub(crate) path: PathBuf,
    pub(crate) apply: Option<OpenApply>,
    pub(crate) coordinator: Manager<SqliteStore>,
}

pub(crate) const WORKING_LEDGER: &str = "WRQ_WORKING_LEDGER";

pub(crate) fn working_path(root: &Path) -> Result<Option<PathBuf>> {
    let Some(path) = std::env::var_os(WORKING_LEDGER).map(PathBuf::from) else {
        return Ok(None);
    };
    ensure!(
        std::env::var_os("WRQ_LAUNCHER_CHILD").as_deref() == Some("1".as_ref())
            && std::env::var_os(crate::handover::TOKEN_ENV).is_some()
            && std::env::var_os(crate::handover::ID_ENV).is_none(),
        "a working ledger requires a supervised launcher start"
    );
    let root = root.canonicalize()?;
    let dir = path.parent().context("working ledger has no parent")?;
    ensure!(
        path == path.canonicalize()?
            && dir.parent() == Some(root.as_path())
            && dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(".schema-work-"))
            && path.file_name() == Some("state.sqlite".as_ref()),
        "invalid working ledger path"
    );
    Ok(Some(path))
}

pub(crate) fn await_publication(
    root: &Path,
    working: &Path,
    shutdown: &AtomicBool,
) -> Result<Option<SqliteStore>> {
    let confirmed = working.with_file_name("published");
    switch_guard::queue_startup_diagnostic(root, "ledger ready for publication");
    crate::Startup::publish(root, "ledger ready for publication", None)
        .context("cannot report ledger publication readiness")?;
    while !shutdown.load(Ordering::Relaxed) {
        // Only the launcher creates this in the private staging directory, after the rename
        // and directory syncs. A vanished staging path alone is not a successful publication.
        if confirmed.try_exists()? {
            switch_guard::startup_step(root, "published ledger open");
            return SqliteStore::reopen_published(&root.join("state.sqlite")).map(Some);
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(None)
}

#[cfg(test)]
pub(crate) fn open(
    root: &Path,
    running: &str,
    runner: &wrq_runner::RunnerConfig,
    config: HostConfig,
    grace_ms: u64,
    claimed: Option<Claim>,
) -> Result<Startup> {
    let startup = config.into();
    open_at(root, running, runner, startup, grace_ms, claimed, None)
}

pub(crate) fn open_at(
    root: &Path,
    running: &str,
    runner: &wrq_runner::RunnerConfig,
    startup: ForgeStartup<HostConfig>,
    grace_ms: u64,
    claimed: Option<Claim>,
    working: Option<&Path>,
) -> Result<Startup> {
    let (lock, listener, path) = match claimed {
        Some(preflighted) => preflighted,
        None => {
            let claim = service::claim(root)?;
            service::check_coordinator_storage(root, working)?;
            claim
        }
    };
    let apply = if working.is_some() {
        // The launcher has already settled unrelated intents. Do not write through a
        // recovery connection to the original while its outside-write fence is active.
        OpenApply::for_target(root, running)?
    } else {
        OpenApply::recover(root, running)?
    };
    let final_path = root.join("state.sqlite");
    let ledger = working.unwrap_or(&final_path);
    let open =
        || service::open_store_with_image_schedule(root, ledger, running, &runner.image_names);
    let store = if apply.is_some() {
        switch_guard::open_update_ledger(open)?
    } else {
        open()?
    };
    switch_guard::startup_step(root, "ledger load");
    let coordinator = Manager::open_with_forge(store, root.into(), startup, grace_ms)?;
    Ok(Startup {
        lock,
        listener,
        path,
        apply,
        coordinator,
    })
}

pub(crate) fn announce(
    root: &Path,
    announced: &mut bool,
    apply: Option<&OpenApply>,
    coordinator: &mut Manager<SqliteStore>,
) -> Result<bool> {
    let reconciling = coordinator.recovering.is_some();
    if !*announced && !reconciling {
        if let Some(apply) = apply {
            switch_guard::confirm_health(|| apply.confirm_health(coordinator))?;
            *announced = true;
        }
    }
    switch_guard::ready_once(announced, !reconciling, root)?;
    Ok(reconciling)
}

#[derive(Default)]
pub(crate) enum ImageRecording {
    #[default]
    Pending,
    Recording(JoinHandle<String>, mpsc::Receiver<(usize, usize)>, Instant),
    // The switch can proceed, but recording may still be running in the outgoing process.
    SwitchWaitExpired,
    Finished,
}

const SWITCH_WAIT: Duration = Duration::from_secs(35);
const STEP: &str = "record configured images after service up";

impl ImageRecording {
    fn started(
        root: &Path,
        task: std::io::Result<JoinHandle<String>>,
        progress: mpsc::Receiver<(usize, usize)>,
        now: Instant,
    ) -> Self {
        match task {
            Ok(task) => Self::Recording(task, progress, now),
            Err(error) => {
                crate::Startup::report_image_recording(
                    root,
                    format!("{STEP}: cannot start: {error}"),
                );
                Self::Finished
            }
        }
    }
    pub(crate) fn blocks_switch(&self) -> bool {
        matches!(self, Self::Recording(..))
    }

    pub(crate) fn retention_ready(&self, launcher_ready: bool) -> bool {
        launcher_ready && matches!(self, Self::Pending | Self::Finished)
    }

    /// The task writes only the immutable version record. The loop owns startup reporting,
    /// so a task still in flight when the service stops cannot overwrite a new start's report.
    pub(crate) fn tick(
        &mut self,
        root: &Path,
        config: &wrq_runner::RunnerConfig,
        ready: bool,
        switching: bool,
        now: Instant,
    ) {
        if let Self::Recording(_, progress, _) = self {
            report_batches(root, progress);
        }
        match self {
            Self::Pending if ready && !config.image_names.is_empty() => {
                crate::Startup::report_image_recording(root, format!("{STEP}: in progress"));
                let record_root = root.to_owned();
                let names = config.image_names.clone();
                let batch = config.image_inspect_batch;
                let (send, receive) = mpsc::channel();
                let builder = thread::Builder::new().name("image-inventory".into());
                let task = builder.spawn(move || {
                    let start = Instant::now();
                    let result = wrq_runner::record_images(
                        &record_root,
                        &crate::running_version(),
                        &names,
                        batch,
                        Some(send),
                        &wrq_runner::LauncherIdentity::local(),
                    );
                    let elapsed = start.elapsed().as_millis();
                    result.map_or_else(
                        |err| format!("{STEP}: failed after {elapsed}ms: {err}"),
                        |()| format!("{STEP}: finished in {elapsed}ms"),
                    )
                });
                *self = Self::started(root, task, receive, now);
            }
            Self::Recording(task, _, _) if task.is_finished() => {
                if let Self::Recording(task, progress, _) = std::mem::replace(self, Self::Finished)
                {
                    report_batches(root, &progress);
                    let status = task
                        .join()
                        .unwrap_or_else(|_| format!("{STEP}: interrupted"));
                    crate::Startup::report_image_recording(root, status);
                }
            }
            Self::Recording(_, _, started)
                if switching && now.saturating_duration_since(*started) >= SWITCH_WAIT =>
            {
                // Bound the wait for a switch, not the duration of recording.
                *self = Self::SwitchWaitExpired;
                crate::Startup::report_image_recording(
                    root,
                    format!(
                        "{STEP}: switch wait timed out; proceeding without waiting for the record"
                    ),
                );
            }
            _ => {}
        }
    }
}

fn report_batches(root: &Path, progress: &mpsc::Receiver<(usize, usize)>) {
    for (index, total) in progress.try_iter() {
        crate::Startup::report_image_recording(
            root,
            format!("{STEP}: in progress (batch {index} of {total})"),
        );
    }
}

#[cfg(test)]
#[path = "tests/update_startup_tests.rs"]
mod tests;

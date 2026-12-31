//! What keeps a switch safe once the new binary runs: a version that does not become ready in time
//! (or cannot start the service at all) is given up and the version before it is exec'd back; one
//! that becomes ready stops the rollback watch; retention waits for the launcher interval too.
use crate::switch::{
    binary_of, replace_process, running_version, FAILED, LISTEN_FD, ROLLBACK_TO, ROLLBACK_VERSION,
};
use anyhow::Result;
use std::{
    fs,
    io::Write,
    os::fd::RawFd,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, LazyLock, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};
use wrq_runner::clock::std_instant;

/// How long a switched-to version has to become ready: to have reconciled the running jobs.
const READY: Duration = Duration::from_secs(120);
/// The environment variable that overrides [`READY`] in whole seconds.
const READY_VAR: &str = "WRQ_READY_SECS";
/// How many of the newest versions stay in the volume.
pub(crate) const KEPT: usize = 3;

/// Duration before a supervised version is treated as having served.
#[must_use]
pub fn ready_interval() -> Duration {
    std::env::var(READY_VAR)
        .ok()
        .and_then(|text| text.parse().ok())
        .map_or(READY, Duration::from_secs)
}

/// Set when the service is ready (or has stopped): the watch for readiness then gives way.
static SETTLED: AtomicBool = AtomicBool::new(false);
static SETTLEMENT: Mutex<()> = Mutex::new(());
static LEDGER_OPEN: Mutex<()> = Mutex::new(());

fn settlement() -> MutexGuard<'static, ()> {
    SETTLEMENT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// The first side to settle the durable record under this lock wins. The watchdog claims
// the flag before rolling back; success sets it only after the record is committed.
pub(crate) fn finalize(settled: &AtomicBool, record: impl FnOnce() -> Result<()>) -> Result<()> {
    let _guard = settlement();
    anyhow::ensure!(
        !settled.load(Ordering::Relaxed),
        "apply already settled by watchdog"
    );
    record()?;
    settled.store(true, Ordering::Relaxed);
    Ok(())
}

pub(crate) fn confirm_health(record: impl FnOnce() -> Result<()>) -> Result<()> {
    finalize(&SETTLED, record)
}

pub(crate) fn open_update_ledger<T>(open: impl FnOnce() -> Result<T>) -> Result<T> {
    // Do not let a migration commit between rollback's schema check and exec back.
    let guard = settlement();
    anyhow::ensure!(
        !SETTLED.load(Ordering::Relaxed),
        "apply already settled by watchdog"
    );
    let _ledger = LEDGER_OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    drop(guard);
    open()
}

static STARTUP: LazyLock<(Instant, Mutex<&'static str>)> =
    LazyLock::new(|| (Instant::now(), Mutex::new("initialize service")));

type Diagnostic = (PathBuf, String, Option<mpsc::Sender<()>>);

// Keep diagnostics off stderr entirely: even another descriptor would share the same pipe
// capacity as the service's existing synchronous writes.
static DIAGNOSTICS: LazyLock<mpsc::SyncSender<Diagnostic>> = LazyLock::new(|| {
    let (send, receive) = mpsc::sync_channel::<Diagnostic>(16);
    let builder = thread::Builder::new().name("startup-log".into());
    let _thread = builder.spawn(move || {
        for (path, line, delivered) in receive {
            let _written = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .and_then(|mut file| file.write_all(line.as_bytes()));
            if let Some(delivered) = delivered {
                let _sent = delivered.send(());
            }
        }
    });
    send
});

/// Record a step before doing its work, so a blocked step is visible independently of stderr.
pub(crate) fn startup_step(root: &Path, step: &'static str) {
    startup_progress(root, step, None);
}

pub(crate) fn startup_progress(root: &Path, step: &'static str, count: Option<usize>) {
    if count.unwrap_or_default() == 0 {
        queue_startup_diagnostic(root, step);
    }
    crate::Startup::report(root, step, count);
}

/// Record a diagnostic without touching the state-lock holder's report.
pub(crate) fn queue_startup_diagnostic(root: &Path, step: &'static str) {
    *STARTUP.1.lock().unwrap_or_else(PoisonError::into_inner) = step;
    log_startup(root, step);
}

/// A diagnostic that does not change the watchdog's last readiness step.
pub(crate) fn log_startup(root: &Path, message: &str) {
    let _queued = DIAGNOSTICS.try_send((
        root.join("startup.log"),
        format!(
            "wrq: startup +{}ms: {message}\n",
            STARTUP.0.elapsed().as_millis()
        ),
        None,
    ));
}

/// A process started by a switch: where the version before it can be exec'd back, and its name.
#[derive(Clone, Debug)]
pub(crate) struct Armed {
    pub(crate) previous: PathBuf,
    pub(crate) version: String,
}

impl Armed {
    /// The two variables a switch sets, if both are there.
    pub(crate) fn from_vars(previous: Option<String>, version: Option<String>) -> Option<Self> {
        Some(Self {
            previous: previous?.into(),
            version: version?,
        })
    }

    /// Whether this process was started by a switch.
    pub(crate) fn from_env() -> Option<Self> {
        Self::from_vars(
            std::env::var(ROLLBACK_TO).ok(),
            std::env::var(ROLLBACK_VERSION).ok(),
        )
    }

    /// Give this version up for `reason` and exec the one before it, with the listening socket `fd`
    /// if it is still open. It returns only the error that kept that from starting.
    pub(crate) fn rollback(&self, root: &Path, reason: &str, fd: Option<RawFd>) -> anyhow::Error {
        let target = running_version();
        match crate::update_apply::settle_failed_apply(root, &self.version, &target, reason) {
            Ok(true) => (),
            Ok(false) => give_up(root, &target, reason),
            Err(error) => return error,
        }
        if crate::handover::supervised() {
            // Keep the current handover visible until exit. The launcher reselects against
            // the committed ledger schema rather than exec'ing an unchecked predecessor.
            return anyhow::anyhow!("version {target} given up: {reason}");
        }
        let error = replace_process(
            &self.previous,
            std::env::args_os().collect(),
            &self.version,
            fd,
            None,
            None,
        );
        anyhow::anyhow!("cannot go back to version {}: {error}", self.version)
    }

    /// Roll back, when the service ended in error before it was `settled` (ready, or stopped); any
    /// other end stands, and an error after a version has proved itself is its own.
    pub(crate) fn settle<T>(
        armed: Option<&Self>,
        root: &Path,
        settled: &AtomicBool,
        ended: Result<T>,
    ) -> Result<T> {
        let _guard = settlement();
        match (ended, armed) {
            (Err(error), Some(armed)) if !settled.swap(true, Ordering::Relaxed) => {
                Err(armed.rollback(root, &format!("{error:#}"), None))
            }
            (ended, _) => ended,
        }
    }

    /// [`Self::settle`] for the service of this process.
    pub(crate) fn settle_service<T>(
        armed: Option<&Self>,
        root: &Path,
        ended: Result<T>,
    ) -> Result<T> {
        Self::settle(armed, root, &SETTLED, ended)
    }

    /// Watch, on a thread, for the service to be ready: when it is not within the time allowed
    /// (`WRQ_READY_SECS`, else 120 s) roll back.
    pub(crate) fn watch_with(
        self,
        root: &Path,
        limit: Duration,
        update: bool,
    ) -> thread::JoinHandle<()> {
        let root = root.to_owned();
        wrq_runner::spawn_named("apply-watch", move || {
            if let Some(error) = self.expire(&root, &SETTLED, limit) {
                if update {
                    log_failure(&root, format!("wrq: {error:#}\n"));
                    std::process::exit(70);
                }
                eprintln!("wrq: {error:#}");
            }
        })
    }

    /// Wait up to `limit` for `settled`; if it is not set by then roll back. None when it was.
    pub(crate) fn expire(
        &self,
        root: &Path,
        settled: &AtomicBool,
        limit: Duration,
    ) -> Option<anyhow::Error> {
        expire_with(settled, limit, |reason| self.expire_start(root, &reason))
    }

    fn expire_start(&self, root: &Path, reason: &str) -> anyhow::Error {
        let fd = std::env::var(LISTEN_FD)
            .ok()
            .and_then(|text| text.parse().ok());
        if let Err(std::sync::TryLockError::WouldBlock) = LEDGER_OPEN.try_lock() {
            // Migration may still commit. Leave SQLite alone until a new process owns it.
            let result = crate::update_apply::persist_failure(root, &running_version(), reason);
            std::process::exit(if result.is_ok() { 70 } else { 74 });
        }
        self.rollback(root, reason, fd)
    }
}

/// The launcher owns failure settlement for an isolated apply, on either side of rename.
pub(crate) fn watch_isolated_apply(root: &Path, limit: Duration) {
    let root = root.to_owned();
    wrq_runner::spawn_named("apply-watch", move || {
        expire_with(&SETTLED, limit, |reason| {
            log_failure(&root, format!("wrq: {reason}\n"));
            std::process::exit(70);
        });
    });
}

fn expire_with<T>(
    settled: &AtomicBool,
    limit: Duration,
    on_expiry: impl FnOnce(String) -> T,
) -> Option<T> {
    let started = std_instant();
    while !settled.load(Ordering::Relaxed) {
        if std_instant().saturating_duration_since(started) >= limit {
            let _guard = settlement();
            if settled.swap(true, Ordering::Relaxed) {
                return None;
            }
            let last = *STARTUP.1.lock().unwrap_or_else(PoisonError::into_inner);
            return Some(on_expiry(format!(
                "did not become ready in {limit:?}; last startup step: {last}"
            )));
        }
        thread::sleep(Duration::from_millis(20));
    }
    None
}

/// Record that `version` is given up for `reason`: it is logged, and written in its directory so it
/// is not switched to again.
pub(crate) fn give_up(root: &Path, version: &str, reason: &str) {
    let marker = binary_of(root, version).with_file_name(FAILED);
    let mut line = format!("wrq: version {version} given up: {reason}\n");
    if let Err(error) = fs::write(&marker, format!("{reason}\n")) {
        use std::fmt::Write as _;
        let _formatted = writeln!(
            line,
            "wrq: cannot record that version {version} failed: {error}"
        );
    }
    log_failure(root, line);
}

fn log_failure(root: &Path, line: String) {
    // Give a healthy sink a chance to emit the reason before exec replaces this process, but
    // never wait for the sink to unblock. The durable reason is already in the marker.
    let (delivered, wait) = mpsc::channel();
    if DIAGNOSTICS
        .try_send((root.join("startup.log"), line, Some(delivered)))
        .is_ok()
    {
        let _delivered = wait.recv_timeout(Duration::from_millis(20));
    }
}

/// Publish readiness before declaring startup complete or disarming rollback.
pub(crate) fn ready_once(announced: &mut bool, reconciled: bool, root: &Path) -> Result<()> {
    let _guard = settlement();
    if reconciled && !*announced {
        use anyhow::Context;
        crate::Startup::publish(root, "service up", None)
            .context("cannot publish startup readiness")?;
        SETTLED.store(true, Ordering::Relaxed);
        *announced = true;
    }
    Ok(())
}

/// The service has stopped: nothing is left to become ready.
pub(crate) fn stopped() {
    let _guard = settlement();
    SETTLED.store(true, Ordering::Relaxed);
}

#[cfg(test)]
pub(crate) fn reset_for_test_restart() {
    SETTLED.store(false, Ordering::Relaxed);
}

//! Select a volume version before the image's service reads config or state.
#[path = "launcher_fallback.rs"]
mod fallback;
#[cfg(test)]
#[path = "tests/launcher_raise_tests.rs"]
mod raise_tests;
#[path = "launcher_schema.rs"]
mod schema_backup;
#[cfg(test)]
#[path = "tests/launcher_tests.rs"]
mod tests;
#[path = "launcher_watch.rs"]
mod watch;

use anyhow::{Context, Result};
use serde::Deserialize;
use signal_hook::{
    consts::signal::{SIGHUP, SIGINT, SIGQUIT, SIGTERM},
    iterator::Signals,
};
use std::{
    ffi::OsString,
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::PermissionsExt,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, LazyLock,
    },
    thread,
    time::{Duration, Instant},
};

use schema_backup::isolated::{self, Working};
use wrq_core::version_order as order;
use wrq_runner::clock;

const CHILD: &str = "WRQ_LAUNCHER_CHILD";
const WORKING_LEDGER: &str = "WRQ_WORKING_LEDGER";
// Neither the timestamp change (22) nor the forge layout (23) has a migration.
// Other schema changes may still stage private copies.
const FRESH_LEDGER_SCHEMAS: std::ops::RangeInclusive<u32> = 22..=23;

type Diagnostic = (Vec<u8>, Option<mpsc::Sender<()>>);
// A blocked sink must never delay a startup decision or a fallback.
static LOG: LazyLock<mpsc::SyncSender<Diagnostic>> = LazyLock::new(|| {
    let (send, receive) = mpsc::sync_channel::<Diagnostic>(16);
    wrq_runner::spawn_named("launcher-log", move || {
        for (bytes, flushed) in receive {
            let _written = std::io::stderr().write_all(&bytes);
            if let Some(flushed) = flushed {
                let _sent = flushed.send(());
            }
        }
    });
    send
});

fn diagnostic(line: String) {
    let _queued = LOG.try_send(((line + "\n").into_bytes(), None));
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    protocol: u32,
    ledger_schema: u32,
}

/// Executables with matching manifests and compatible protocols, newest first.
fn candidates(root: &Path) -> Result<Vec<(String, PathBuf, u32)>> {
    let entries = match fs::read_dir(root.join("versions")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        // An unreadable volume is not an empty volume: fail rather than hide a state fault.
        Err(error) => return Err(error.into()),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let key = order(&name);
        if key.is_empty() {
            continue;
        }
        // The live switch already gave this version up; a restart must not retry it.
        if entry.path().join("failed").exists()
            || entry.path().join(wrq_manager::HANDOVER_PENDING).exists()
        {
            continue;
        }
        if let Err(error) = wrq_manager::check_version_layout(root, &name) {
            diagnostic(format!("wrq: version {name} refused: {error:#}"));
            continue;
        }
        let binary = entry.path().join("wrq");
        if !fs::metadata(&binary).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            continue;
        }
        let Ok(text) = fs::read_to_string(entry.path().join("manifest.toml")) else {
            continue;
        };
        let Ok(manifest) = toml::from_str::<Manifest>(&text) else {
            continue;
        };
        if manifest.version != name
            || !wrq_core::accepts_from(manifest.protocol, wrq_core::PROTOCOL_VERSION)
        {
            continue;
        }
        found.push((name, binary, manifest.ledger_schema));
    }
    found.sort_by_key(|(name, _, _)| std::cmp::Reverse(order(name)));
    Ok(found)
}

/// Whether the state directory currently contains at least one runnable volume version.
pub(crate) fn has_volume_candidates(root: &Path) -> bool {
    candidates(root).is_ok_and(|list| !list.is_empty())
}

/// Start and supervise a volume version or the image service.
pub(crate) fn launch(root: &Path, args: impl IntoIterator<Item = OsString>) -> Option<u8> {
    // A live version switch has already selected the executable and handed over its socket.
    if std::env::var_os(CHILD).is_some() || std::env::var_os("WRQ_VERSION").is_some() {
        return None;
    }
    #[cfg(target_os = "linux")]
    let _named = std::fs::write("/proc/thread-self/comm", "launcher");
    launch_with_stop(root, args, schema_backup::stop_flag)
}

fn launch_with_stop(
    root: &Path,
    args: impl IntoIterator<Item = OsString>,
    register_stop: impl FnOnce() -> Result<Arc<AtomicBool>>,
) -> Option<u8> {
    let args: Vec<_> = args.into_iter().skip(1).collect();
    let stop = match register_stop() {
        Ok(stop) => stop,
        Err(error) => {
            eprintln!("wrq: cannot watch for stop during ledger backup: {error}");
            return Some(70);
        }
    };
    loop {
        if let Err(error) = wrq_manager::settle_manual_rollback(root, None) {
            diagnostic(format!("wrq: cannot settle manual rollback yet: {error:#}"));
        }
        let code = match select(root, &args, &stop) {
            Ok(None) => continue,
            Ok(Some(code)) => code,
            Err(error) => {
                diagnostic(format!("wrq: {error:#}"));
                70
            }
        };
        let (flushed, wait) = mpsc::channel();
        let _queued = LOG.try_send((Vec::new(), Some(flushed)));
        let _flushed = wait.recv_timeout(Duration::from_millis(25));
        return Some(code);
    }
}

fn select(root: &Path, args: &[OsString], stop: &Arc<AtomicBool>) -> Result<Option<u8>> {
    let mut versions = candidates(root)?;
    let newest = versions
        .first()
        .map(|(name, _, _)| name.clone())
        .unwrap_or_default();
    let target = fallback::prefer(root, &mut versions).unwrap_or_else(|error| {
        diagnostic(format!(
            "wrq: cannot read startup fallback history: {error}"
        ));
        None
    });
    let image = std::env::current_exe()?;
    let built = wrq_manager::running_version();
    let mut skipped = Vec::new();
    let mut handover = true;
    for (version, binary, schema) in versions
        .into_iter()
        .map(|(v, b, s)| (v, b, Some(s)))
        .chain(target.is_none().then_some((built, image, None)))
    {
        if !eligible(
            root,
            &binary,
            &newest,
            &version,
            schema,
            handover,
            &mut skipped,
        )? {
            continue;
        }
        // Skipped volume entries cannot preempt an apply target. The image fallback also
        // settles the intent, even if schema filtering skipped the predecessor.
        if wrq_manager::settle_apply_before_launch(root, &version)? {
            return Ok(None);
        }
        let mut signals = Signals::new([SIGTERM, SIGINT, SIGHUP, SIGQUIT])?;
        let mut clock = watch::Watch::new(clock::std_instant());
        let mut prepared = match prepare_start(root, &version, &binary, schema, stop, &mut clock)? {
            Preparation::Start(prepared) => prepared,
            Preparation::Skip { marker_written } => {
                handover &= marker_written;
                continue;
            }
            Preparation::Stop => return Ok(Some(0)),
        };
        let token = uuid::Uuid::new_v4().to_string();
        if prepared.work.is_none() {
            clock = watch::Watch::new(clock::std_instant());
        }
        clock.track_good = schema.is_some();
        let launched = clock::std_instant();
        let Some(mut child) = spawn_candidate(
            &binary,
            args,
            &version,
            &token,
            handover,
            schema.is_some(),
            prepared.work.as_ref(),
        )?
        else {
            continue;
        };
        announce_start(&version, schema.is_some(), &mut skipped);
        let mut active = version.clone();
        let ((end, switched), tail, elapsed) = supervise(
            root,
            &mut child,
            &mut signals,
            &mut active,
            &token,
            (clock, launched),
            prepared.work.as_mut(),
        )?;
        let exit = match &end {
            watch::End::Exit(status, false) => exit_code(*status),
            _ => 70,
        };
        let published = !switched && prepared.work.as_ref().is_some_and(Working::published);
        drop(prepared.work);
        let outcome = startup_outcome(end, switched || schema.is_some(), &active, &tail)?;
        match settle_start(
            root,
            &active,
            (switched, published),
            outcome,
            prepared.backup.as_deref(),
        )? {
            Selection::Return(code) => return Ok(code),
            // The watchdog has excluded the committed target. Rebuild the candidate list
            // so the ordinary watchdog recovery path, including the image, is available.
            Selection::Next if target.as_deref() == Some(active.as_str()) => return Ok(None),
            Selection::Next => {}
            Selection::Early(reason) => {
                return fallback::retry_exit(root, &active, elapsed, &reason, exit)
            }
        }
    }
    Err(target.map_or_else(
        || anyhow::anyhow!("no service executable could start"),
        |target| {
            anyhow::anyhow!("committed fallback could not start {target}; will retry on restart")
        },
    ))
}

fn spawn_candidate(
    binary: &Path,
    args: &[OsString],
    version: &str,
    token: &str,
    handover: bool,
    volume: bool,
    work: Option<&Working>,
) -> Result<Option<std::process::Child>> {
    let mut command = Command::new(binary);
    command.env_remove(WORKING_LEDGER);
    if let Some(work) = work {
        command.env(WORKING_LEDGER, work.path().canonicalize()?);
    }
    match command
        .args(args)
        .env(CHILD, "1")
        .env("WRQ_STARTUP_TOKEN", token)
        .env_remove("WRQ_HANDOVER_ID")
        .env(
            wrq_manager::HANDOVER_SUPPORTED,
            u8::from(handover).to_string(),
        )
        .env(wrq_manager::HANDOVER_ROLLBACK, "1")
        .env("WRQ_VERSION", version)
        .env(wrq_manager::LAUNCHER_VERSION, version)
        .env(
            wrq_manager::LAUNCHER_PROTOCOL,
            wrq_core::PROTOCOL_VERSION.to_string(),
        )
        .process_group(0)
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => Ok(Some(child)),
        Err(error) if volume => {
            diagnostic(format!("wrq: cannot start version {version}: {error}"));
            Ok(None)
        }
        Err(error) => Err(error).context("cannot start image service"),
    }
}

enum Selection {
    Return(Option<u8>),
    Next,
    Early(String),
}

fn settle_start(
    root: &Path,
    version: &str,
    (switched, published): (bool, bool),
    outcome: StartupOutcome,
    backup: Option<&Path>,
) -> Result<Selection> {
    let (reason, timed_out) = match outcome {
        StartupOutcome::Exit(code) => return Ok(Selection::Return(Some(code))),
        StartupOutcome::Refused(reason) => (reason, false),
        StartupOutcome::TimedOut(reason) => (reason, true),
    };
    if switched {
        record_failure(root, version, &reason)?;
        return Ok(Selection::Return(None));
    }
    let disposition = backup_disposition(published, backup);
    if wrq_manager::settle_apply_startup_failure(root, version, &reason, &disposition, published)? {
        return Ok(Selection::Return(None));
    }
    let reason = format!("{reason}{disposition}");
    if timed_out || published {
        record_failure(root, version, &reason)?;
        return Ok(if published {
            Selection::Return(None)
        } else {
            Selection::Next
        });
    }
    if backup.is_some() {
        record_failure(root, version, &reason)?;
        return Ok(Selection::Next);
    }
    Ok(Selection::Early(reason))
}

#[derive(Debug, PartialEq, Eq)]
enum StartupOutcome {
    Exit(u8),
    Refused(String),
    TimedOut(String),
}

fn startup_outcome(
    end: watch::End,
    volume: bool,
    version: &str,
    tail: &str,
) -> Result<StartupOutcome> {
    match end {
        watch::End::Stopped => Ok(StartupOutcome::Exit(0)),
        watch::End::Exit(status, ready) if ready || !volume => {
            let code = exit_code(status);
            if !status.success() {
                diagnostic(format!("wrq: version {version} exited with status {code}"));
            }
            Ok(StartupOutcome::Exit(code))
        }
        watch::End::Exit(status, _) => {
            let tail = tail.trim();
            let reason = if tail.is_empty() {
                format!("exited with status {}", exit_code(status))
            } else {
                tail.replace('\n', " ")
            };
            Ok(StartupOutcome::Refused(reason))
        }
        watch::End::Timeout(reason) if volume => Ok(StartupOutcome::TimedOut(reason)),
        watch::End::Timeout(reason) => anyhow::bail!("image service: {reason}"),
    }
}

struct Prepared {
    backup: Option<PathBuf>,
    work: Option<Working>,
}

enum Preparation {
    Start(Prepared),
    Skip { marker_written: bool },
    Stop,
}

fn prepare_start(
    root: &Path,
    version: &str,
    binary: &Path,
    volume: Option<u32>,
    stop: &Arc<AtomicBool>,
    clock: &mut watch::Watch,
) -> Result<Preparation> {
    let target = volume.unwrap_or(wrq_manager::LEDGER_SCHEMA);
    let prepared = if let Some(schema) = ledger_schema(root)?.filter(|schema| *schema < target) {
        // A ledger mismatch is not a failed build. Do not mark the candidate unusable.
        anyhow::ensure!(
            schema >= *FRESH_LEDGER_SCHEMAS.end() || target < *FRESH_LEDGER_SCHEMAS.start(),
            "ledger schema {schema} is not supported; use a fresh database (expected schema {target})"
        );
        prepare_isolated(root, version, binary, (schema, target), stop, clock).map(|work| {
            Prepared {
                backup: work.snapshot().map(Path::to_owned),
                work: Some(work),
            }
        })
    } else {
        Ok(Prepared {
            backup: None,
            work: None,
        })
    };
    if stop.load(Ordering::Relaxed) {
        diagnostic("wrq: stopped before starting the candidate".into());
        return Ok(Preparation::Stop);
    }
    match prepared {
        Ok(prepared) => Ok(Preparation::Start(prepared)),
        Err(error) if volume.is_some() => {
            // If the target cannot be excluded on disk, the fallback must not authorize
            // cooperative handovers. A restart will run the backup check again.
            let reason = format!("{error:#}");
            let marker_written = match record_failure(root, version, &reason) {
                Ok(()) => true,
                Err(marker_error) => {
                    diagnostic(format!("wrq: {reason}; {marker_error:#}; using only the image fallback without live version switches"));
                    false
                }
            };
            Ok(Preparation::Skip { marker_written })
        }
        Err(error) => Err(error),
    }
}

fn prepare_isolated(
    root: &Path,
    version: &str,
    binary: &Path,
    (schema, target): (u32, u32),
    stop: &AtomicBool,
    clock: &mut watch::Watch,
) -> Result<Working> {
    let checked = || -> Result<()> {
        let facts = wrq_manager::launcher_facts(binary)?;
        anyhow::ensure!(
            facts.handover,
            "candidate does not advertise cooperative handover"
        );
        anyhow::ensure!(
            facts.working_ledger,
            "candidate does not advertise working-ledger support"
        );
        anyhow::ensure!(
            facts.ledger_schema == target
                && wrq_core::accepts_from(facts.protocol, wrq_core::PROTOCOL_VERSION),
            "candidate reports incompatible version facts"
        );
        Ok(())
    };
    checked().with_context(|| format!("refusing schema raise for {version} at {}: use the stopped-runner backup and manual rollback procedure in mdbook/operating/runner-maintenance.md", root.join("state.sqlite").display()))?;
    isolated::prepare(
        root,
        version,
        (schema, target),
        stop,
        isolated::available,
        |step, count| clock.copied(step, count),
    )
}

fn backup_disposition(published: bool, backup: Option<&Path>) -> String {
    if published {
        return "; published ledger retained".into();
    }
    match backup {
        Some(path) => format!(
            "; backup {} not restored; check the ledger before restoring by hand",
            path.display()
        ),
        None => String::new(),
    }
}

fn eligible(
    root: &Path,
    binary: &Path,
    newest: &str,
    version: &str,
    schema: Option<u32>,
    handover: bool,
    skipped: &mut Vec<(String, u32, u32)>,
) -> Result<bool> {
    let Some(schema) = schema else {
        return Ok(true); // The image remains eligible even when volume fallback is fenced.
    };
    let marker = binary.with_file_name("bad");
    if !handover || bad_at(&marker, newest) {
        return Ok(false);
    }
    if let Some(ledger) = older_schema(root, schema)? {
        skipped.push((version.to_owned(), schema, ledger));
        return Ok(false);
    }
    if !preserves_pins(root, binary, version) {
        return Ok(false);
    }
    match fs::remove_file(marker) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(true)
}

fn preserves_pins(root: &Path, binary: &Path, version: &str) -> bool {
    let require_pins = wrq_manager::fallback_pins_require_support(root).unwrap_or_else(|error| {
        diagnostic(format!(
            "wrq: cannot read known-good build pins: {error}; requiring pin support"
        ));
        true
    });
    if !require_pins || wrq_manager::launcher_facts(binary).is_ok_and(|facts| facts.retention_pins)
    {
        return true;
    }
    diagnostic(format!(
        "wrq: version {version} skipped: cannot honor known-good build pins"
    ));
    false
}

fn record_failure(root: &Path, version: &str, reason: &str) -> Result<()> {
    let dir = wrq_manager::version_directory(root, version)?;
    let marker = dir.join("failed");
    let write_marker = || -> std::io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        writeln!(file, "{reason}")?;
        file.as_file().sync_all()?;
        file.persist_noclobber(&marker)?;
        Ok(())
    };
    match write_marker() {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && marker.exists() => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot record failed version {version}"))
        }
    }
    diagnostic(format!("wrq: version {version} given up: {reason}"));
    Ok(())
}

fn supervise(
    root: &Path,
    child: &mut std::process::Child,
    signals: &mut Signals,
    version: &mut String,
    token: &str,
    (clock, launched): (watch::Watch, Instant),
    work: Option<&mut Working>,
) -> Result<((watch::End, bool), String, Duration)> {
    let stderr = prepare_stderr(child, nonblocking)?;
    let finished = Arc::new(AtomicBool::new(false));
    let done = Arc::clone(&finished);
    let reader = wrq_runner::spawn_named("launcher-stderr", move || stderr_tail(stderr, &done));
    let end = watch::supervise(root, child, signals, version, token, clock, work);
    let elapsed = clock::std_instant().saturating_duration_since(launched);
    if end.is_err() {
        if let Ok(pid) = i32::try_from(child.id()) {
            forward(-pid, libc::SIGKILL);
        }
        let _waited = child.wait();
    }
    finished.store(true, Ordering::Release);
    let tail = reader.join().unwrap_or_default();
    Ok((end?, tail, elapsed))
}

fn prepare_stderr(
    child: &mut std::process::Child,
    prepare: impl FnOnce(std::os::fd::RawFd) -> std::io::Result<()>,
) -> Result<std::process::ChildStderr> {
    let stderr = child.stderr.take().context("child stderr is missing")?;
    if let Err(error) = prepare(stderr.as_raw_fd()) {
        let _killed = child.kill();
        let _waited = child.wait();
        return Err(error.into());
    }
    Ok(stderr)
}

/// A previous candidate may have migrated the ledger before it failed.
fn older_schema(root: &Path, version: u32) -> Result<Option<u32>> {
    Ok(ledger_schema(root)?.filter(|ledger| version < *ledger))
}

/// Read SQLite's current schema, including any committed WAL, without opening for writes or
/// taking the coordinator's process lock. An unreadable ledger is not an empty ledger.
fn ledger_schema(root: &Path) -> Result<Option<u32>> {
    let path = root.join("state.sqlite");
    match fs::metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let db =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("cannot read ledger {}", path.display()))?;
    let schema = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .with_context(|| format!("cannot read ledger schema {}", path.display()))?;
    if schema == 0
        && !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*')",
            [],
            |row| row.get::<_, bool>(0),
        )?
    {
        return Ok(None);
    }
    Ok(Some(schema))
}

fn announce_start(version: &str, volume: bool, skipped: &mut Vec<(String, u32, u32)>) {
    let label = if volume { version } else { "image" };
    for (name, schema, ledger) in skipped.drain(..) {
        diagnostic(format!("wrq: version {name} skipped: ledger_schema {schema} is older than the ledger's {ledger}; running {label}"));
    }
    let source = if volume {
        "the state volume"
    } else {
        "the runner image"
    };
    diagnostic(format!("wrq: starting version {version} from {source}"));
}

/// A bad marker records the newest candidate seen when it was written, then the diagnostic.
fn bad_at(marker: &Path, newest: &str) -> bool {
    match fs::read_to_string(marker) {
        Ok(text) => text
            .lines()
            .next()
            .is_none_or(|seen| order(newest) <= order(seen)),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Relay stderr while retaining only the final bytes for a startup refusal.
fn stderr_tail(mut stderr: impl Read, finished: &AtomicBool) -> String {
    let mut tail = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        match stderr.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let bytes = buffer.get(..count).unwrap_or_default();
                let _queued = LOG.try_send((bytes.to_vec(), None));
                tail.extend_from_slice(bytes);
                if tail.len() > 4096 {
                    tail.drain(..tail.len() - 4096);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if finished.load(Ordering::Acquire) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&tail).into_owned()
}

/// A descendant can keep the pipe open after the selected child has exited.
#[expect(unsafe_code, reason = "nonblocking pipe reads require fcntl")]
pub(crate) fn nonblocking(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    // SAFETY: fcntl reads flags from the file descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: fcntl changes flags on the file descriptor.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[expect(
    unsafe_code,
    reason = "forwarding a signal to the selected process requires kill"
)]
fn forward(pid: i32, signal: i32) {
    // SAFETY: kill takes only integer values; a child that has already exited needs no signal.
    let _result = unsafe { libc::kill(pid, signal) };
}

fn exit_code(status: ExitStatus) -> u8 {
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    u8::try_from(code).unwrap_or(70)
}

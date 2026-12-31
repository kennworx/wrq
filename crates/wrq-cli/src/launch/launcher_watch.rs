//! One monotonic watch per executable, including reloads in the same process.
#[cfg(test)]
#[path = "tests/launcher_watch_tests.rs"]
mod tests;
use super::{forward, schema_backup::isolated::Working, Signals, SIGHUP};
use std::{
    collections::HashSet,
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, ExitStatus},
    thread,
    time::{Duration, Instant},
};
use wrq_manager::{Handover, Startup};
use wrq_runner::clock::std_instant as now;

const TICK: Duration = Duration::from_millis(25);

pub(super) enum End {
    Exit(ExitStatus, bool),
    Timeout(String),
    Stopped,
}

pub(super) struct Watch {
    started: Instant,
    progressed: Instant,
    stall: Duration,
    max: Duration,
    step: Option<Startup>,
    ready: bool,
    ready_since: Option<Instant>,
    recorded_good: bool,
    pub(super) track_good: bool,
    probe: Option<Probe>,
    retry: Instant,
}

impl Watch {
    pub(super) fn new(started: Instant) -> Self {
        Self {
            started,
            progressed: started,
            stall: std::env::var("WRQ_READY_STALL_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .map_or_else(wrq_manager::ready_interval, Duration::from_secs),
            max: std::env::var("WRQ_READY_MAX_SECS")
                .ok()
                .and_then(|value| value.parse().ok())
                .map_or(Duration::from_mins(30), Duration::from_secs),
            step: None,
            ready: false,
            ready_since: None,
            recorded_good: false,
            track_good: false,
            probe: None,
            retry: started,
        }
    }

    fn observe(&mut self, step: Startup) {
        self.ready |= step.step == "service up";
        self.probe = None;
        if self
            .step
            .as_ref()
            .is_none_or(|last| last.step != step.step || step.count > last.count)
        {
            self.progressed = now();
            self.step = Some(step);
        }
    }

    pub(super) fn check(&self) -> anyhow::Result<()> {
        if let Some(reason) = self.expired() {
            anyhow::bail!("{reason}");
        }
        Ok(())
    }

    pub(super) fn copied(&mut self, step: &str, count: usize) -> anyhow::Result<()> {
        self.check()?;
        self.observe(Startup {
            pid: std::process::id(),
            token: None,
            handover_id: None,
            version: String::new(),
            step: step.into(),
            count: Some(count),
            since: wrq_core::UnixMillis::default(),
            image_recording: None,
        });
        Ok(())
    }

    fn expired(&self) -> Option<String> {
        let reason = if now().saturating_duration_since(self.started) >= self.max {
            format!("overall startup cap of {:?} reached", self.max)
        } else if !self.stall.is_zero()
            && now().saturating_duration_since(self.progressed) >= self.stall
        {
            format!("no startup progress for {:?}", self.stall)
        } else {
            return None;
        };
        let step = self
            .step
            .as_ref()
            .map_or_else(|| "no startup step".into(), ToString::to_string);
        Some(format!("{reason}; last step: {step}"))
    }

    fn record_ready(&mut self, now: Instant) -> Option<bool> {
        if !self.ready {
            return None;
        }
        let Some(since) = self.ready_since else {
            self.ready_since = Some(now);
            return Some(false);
        };
        if self.track_good
            && !self.recorded_good
            && now.duration_since(since) >= super::fallback::GOOD_AFTER
        {
            self.recorded_good = true;
            return Some(true);
        }
        None
    }

    fn persist_readiness(
        &mut self,
        root: &Path,
        version: &str,
        now: Instant,
        exited: bool,
        stopping: bool,
    ) {
        if let Some(good) = self.record_ready(now) {
            if (!good || (!exited && !stopping))
                && super::fallback::ready(root, version, good).is_err()
            {
                super::diagnostic(format!(
                    "wrq: cannot record startup readiness for {version}"
                ));
            }
        }
    }

    fn legacy(&mut self, root: &Path, version: &str, pid: i32) {
        if self.step.is_some() {
            return;
        }
        if self.probe.is_none() && now() >= self.retry {
            self.probe = Probe::start(root, pid).ok();
            self.retry = now() + Duration::from_millis(200);
        }
        if let Some(ready) = self.probe.as_mut().and_then(|probe| probe.poll(version)) {
            self.ready = ready;
            self.probe = None;
        }
    }
}

/// Consume handovers before looking at readiness or classifying an exit.
pub(super) fn supervise(
    root: &Path,
    child: &mut Child,
    signals: &mut Signals,
    version: &mut String,
    token: &str,
    mut watch: Watch,
    mut work: Option<&mut Working>,
) -> io::Result<(End, bool)> {
    let versions = root
        .canonicalize()
        .unwrap_or_else(|_| root.to_owned())
        .join("versions");
    let exe_path = PathBuf::from(format!("/proc/{}/exe", child.id()));
    let image = std::env::current_exe().ok();
    let pid = i32::try_from(child.id()).map_err(io::Error::other)?;
    let mut exe = None;
    let mut handovers = Handovers::default();
    let mut stopping = false;
    let mut rollback_retry = None;
    loop {
        let isolated_startup = work.is_some() && handovers.current.is_none() && !watch.ready;
        forward_signals(signals, pid, isolated_startup, &mut stopping);
        let status = child.try_wait()?;
        // Sample procfs first: an exec observed there must already have published its record.
        let path = fs::read_link(&exe_path).ok();
        if !isolated_startup && handovers.accept(root, token, child.id(), version) {
            watch = Watch::new(now());
            watch.track_good = true;
            exe = None;
        }
        let detect_exec = handovers.current.is_none() || watch.ready;
        if let Some(path) = path.filter(|_| detect_exec) {
            if unexpected_exec(&path, exe.as_deref(), &versions, image.as_deref(), version) {
                forward(-pid, libc::SIGKILL);
                child.wait()?;
                return Err(io::Error::other(format!("version {version} changed executable to {} without a handover record; use a unit restart", path.display())));
            }
            exe = Some(path);
        }
        if let Some(step) = Startup::read(root).filter(|step| {
            step.pid == child.id()
                && step.token.as_deref() == Some(token)
                && step.version == *version
                && step.handover_id == handovers.current
        }) {
            let was_ready = watch.ready;
            let pending = work.as_deref_mut().filter(|work| !work.published());
            if let Err(error) = observe_startup(
                &mut watch,
                step,
                pending,
                (signals, child, pid, &mut stopping),
                status.is_none(),
            ) {
                forward(-pid, libc::SIGKILL);
                child.wait()?;
                let end = if stopping {
                    End::Stopped
                } else {
                    End::Timeout(format!("ledger publication refused: {error:#}"))
                };
                return Ok((end, false));
            }
            if !was_ready && watch.ready {
                rollback_retry = Some(now());
            }
        }
        if rollback_retry.is_some_and(|at| now() >= at) {
            rollback_retry = wrq_manager::settle_manual_rollback(root, Some(version))
                .err()
                .map(|error| {
                    super::diagnostic(format!("wrq: cannot settle manual rollback yet: {error:#}"));
                    now() + Duration::from_secs(1)
                });
        }
        watch.persist_readiness(root, version, now(), status.is_some(), stopping);
        if let Some(status) = status {
            return Ok((
                End::Exit(status, stopping || watch.ready),
                handovers.current.is_some(),
            ));
        }
        if !stopping && !watch.ready {
            if let Some(reason) = watch.expired() {
                forward(-pid, libc::SIGKILL);
                child.wait()?;
                // The child may have published immediately before the kill. Never blame the
                // predecessor for a target that crossed that last polling boundary.
                let reason =
                    if !isolated_startup && handovers.accept(root, token, child.id(), version) {
                        "handover interrupted at the startup deadline".into()
                    } else {
                        reason
                    };
                return Ok((End::Timeout(reason), handovers.current.is_some()));
            }
            if !isolated_startup && handovers.current.is_none() {
                watch.legacy(root, version, pid);
            }
        }
        thread::sleep(TICK);
    }
}

fn forward_signals(signals: &mut Signals, pid: i32, isolated: bool, stopping: &mut bool) {
    for signal in signals.pending() {
        *stopping |= signal != SIGHUP;
        if !isolated || signal != SIGHUP {
            forward(pid, signal);
        }
    }
}

fn observe_startup(
    watch: &mut Watch,
    step: Startup,
    pending: Option<&mut Working>,
    (signals, child, pid, stopping): (&mut Signals, &mut Child, i32, &mut bool),
    alive: bool,
) -> anyhow::Result<()> {
    if let Some(work) = pending {
        // Ordinary readiness cannot authorize publication or disable the watchdog.
        if step.step == "service up" || watch.expired().is_some() {
            return Ok(());
        }
        if alive && !*stopping && step.step == "ledger ready for publication" {
            work.publish(|| {
                forward_signals(signals, pid, true, stopping);
                anyhow::ensure!(!*stopping, "publication stopped");
                anyhow::ensure!(
                    child.try_wait()?.is_none(),
                    "candidate exited before publication"
                );
                watch.check()
            })?;
            // Confirm only after the rename, both syncs, and release of the original lock.
            fs::write(work.path().with_file_name("published"), [])?;
        }
    }
    watch.observe(step);
    Ok(())
}

#[derive(Default)]
struct Handovers {
    current: Option<String>,
    seen: HashSet<String>,
}

impl Handovers {
    fn accept(&mut self, root: &Path, token: &str, pid: u32, version: &mut String) -> bool {
        let Ok(records) = Handover::read(root) else {
            return false;
        };
        let mut accepted = false;
        for record in records {
            if record.format != 1
                || record.token != token
                || record.pid != pid
                || record.source != *version
                || record.source == record.target
                || uuid::Uuid::parse_str(&record.id).is_err()
                || self.seen.contains(&record.id)
                || !wrq_manager::volume_version_name(&record.target)
            {
                continue;
            }
            self.seen.insert(record.id.clone());
            self.current = Some(record.id);
            *version = record.target;
            accepted = true;
        }
        accepted
    }
}

fn unexpected_exec(
    path: &Path,
    old: Option<&Path>,
    versions: &Path,
    image: Option<&Path>,
    version: &str,
) -> bool {
    let expected = versions.join(version);
    if path.starts_with(&expected) || old == Some(path) {
        return false;
    }
    // Script fixtures and legacy wrappers can run via interpreters outside the volume.
    // Diagnose a visible transition from a known executable, or into another version.
    volume_version(path, versions).is_some()
        || old.is_some_and(|old| old.starts_with(expected) || Some(old) == image)
        || (Some(path) == image && old.is_some())
}

fn volume_version<'a>(exe: &'a Path, versions: &Path) -> Option<&'a str> {
    let relative = exe.strip_prefix(versions).ok()?;
    relative.parent()?.components().next()?.as_os_str().to_str()
}

struct Probe {
    socket: UnixStream,
    started: Instant,
    reply: Vec<u8>,
}

impl Probe {
    fn start(root: &Path, pid: i32) -> anyhow::Result<Self> {
        let started = now();
        let socket = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)?;
        socket.set_nonblocking(true)?;
        socket.connect(&socket2::SockAddr::unix(root.join("coordinator.sock"))?)?;
        #[cfg(target_os = "linux")]
        anyhow::ensure!(
            peer_pid(&socket) == Some(pid),
            "legacy probe reached a different process"
        );
        #[cfg(not(target_os = "linux"))]
        let _ = pid;
        let mut socket: UnixStream = socket.into();
        socket.write_all(b"version\n")?;
        serde_json::to_writer(&socket, &wrq_manager::Request::new("version"))?;
        socket.write_all(b"\n")?;
        socket.shutdown(Shutdown::Write)?;
        Ok(Self {
            socket,
            started,
            reply: Vec::new(),
        })
    }

    // Nonblocking and single-flight: partial replies cannot hold up supervision or extend a timer.
    fn poll(&mut self, version: &str) -> Option<bool> {
        if now().saturating_duration_since(self.started) >= Duration::from_secs(5)
            || self.reply.len() >= 8192
        {
            return Some(false);
        }
        let mut chunk = [0; 1024];
        match self.socket.read(&mut chunk) {
            Ok(n) => {
                self.reply
                    .extend_from_slice(chunk.get(..n).unwrap_or_default());
                if n == 0 || self.reply.ends_with(b"\n") {
                    return Some(
                        serde_json::from_slice::<LegacyVersion>(&self.reply).is_ok_and(|reply| {
                            reply.runner_version == version
                                && reply.recovering.is_none()
                                && reply.code == 0
                        }),
                    );
                }
                None
            }
            Err(error) => (error.kind() != io::ErrorKind::WouldBlock).then_some(false),
        }
    }
}

#[cfg(target_os = "linux")]
#[expect(unsafe_code, reason = "Linux socket peer PID requires getsockopt")]
fn peer_pid(socket: &socket2::Socket) -> Option<i32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = libc::socklen_t::try_from(std::mem::size_of_val(&cred)).ok()?;
    // SAFETY: cred and len are valid writable buffers of the requested sizes.
    let status = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut cred).cast(),
            &mut len,
        )
    };
    (status == 0).then_some(cred.pid)
}

#[derive(serde::Deserialize)]
struct LegacyVersion {
    runner_version: String,
    recovering: Option<usize>,
    code: u8,
}

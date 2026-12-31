//! Local expiry enforcement, independent of the pool runner's process and locks.

use crate::{
    clock::now_unix as now,
    docker::{self, Docker as _},
    runner::{Error, Result},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use wrq_core::UnixMillis;

#[cfg(test)]
#[path = "tests/placement_expiry_tests.rs"]
mod tests;

const SCAN_INTERVAL: Duration = Duration::from_millis(200);
const STOP_BOUND: Duration = Duration::from_secs(5);
// 30 s for logs, 30 s for cleanup's Docker calls, 15 s for delivery and clock error.
const SETTLEMENT_INTERVAL: Duration = Duration::from_secs(75);
/// Maximum interval between a verified stop and receipt of a cleaned settlement.
pub const PLACEMENT_SETTLEMENT_MS: u64 = SETTLEMENT_INTERVAL.as_secs() * 1_000;
pub(crate) const SETTLEMENT_CLEANUP_BOUND: Duration = Duration::from_secs(30);

fn stop_bound(deadline: UnixMillis, now: UnixMillis) -> Duration {
    let remaining = deadline
        .saturating_add(STOP_BOUND)
        .saturating_duration_since(now);
    // Detection and sealing use part of the window. If it was missed, still try to stop
    // the containers; late verification is never backdated.
    if remaining.is_zero() {
        STOP_BOUND
    } else {
        remaining.min(STOP_BOUND)
    }
}

#[derive(Deserialize, Serialize)]
struct Lease {
    host: String,
    instance: String,
    deadline_ms: UnixMillis,
    #[serde(default)]
    engine: Option<String>,
    #[serde(default)]
    sealed: bool,
    #[serde(default)]
    verified_ms: Option<UnixMillis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settlement_stop_ms: Option<UnixMillis>,
}

fn engine_store() -> Result<String> {
    // Podman's Docker-compatible .ID changes on each query; DockerRootDir is its graph root.
    let root = docker::text(&docker::words(&["info", "--format", "{{.DockerRootDir}}"]))?;
    let root = root.trim();
    if !Path::new(root).is_absolute() {
        return Err(Error::Invalid(
            "local engine did not provide an absolute storage root".into(),
        ));
    }
    Ok(root.to_owned())
}

// Publish a locked inode. The lock vanishes when the enforcer exits, including on a crash.
fn announce(dir: &Path) -> Result<File> {
    let mut ready = tempfile::NamedTempFile::new_in(dir)?;
    ready.as_file().try_lock().map_err(io::Error::other)?;
    ready
        .write_all(docker::with_read_deadline(Duration::from_secs(1), engine_store)?.as_bytes())?;
    Ok(ready
        .persist(dir.join("settlement-ready"))
        .map_err(|error| error.error)?)
}

fn ready_engine(dir: &Path) -> Result<Option<String>> {
    let path = dir.join("settlement-ready");
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)) {
        return Ok(None);
    }
    let mut identity = String::new();
    io::Read::read_to_string(&mut &file, &mut identity)?;
    Ok(
        (docker::with_read_deadline(Duration::from_secs(1), engine_store)? == identity
            && matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)))
        .then_some(identity),
    )
}

impl Lease {
    fn read(path: &Path) -> Result<Self> {
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }

    fn write(&self, path: &Path) -> Result<()> {
        let parent = path
            .parent()
            .expect("lease path is inside the state directory");
        let pending = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(pending.as_file(), self)?;
        pending.as_file().sync_all()?;
        pending.persist(path).map_err(|error| error.error)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }

    fn due(&self) -> bool {
        self.verified_ms.is_none() && (self.sealed || self.expired_at(now()))
    }

    fn expired_at(&self, at: UnixMillis) -> bool {
        at >= self.deadline_ms
    }
}

/// Enforce expired placement leases from `state_dir` until signalled, or make one pass.
/// A failed engine check leaves the sealed lease without stop proof and is retried next pass.
pub fn run_placement_expiry(state_dir: &Path, once: bool, stop: &AtomicBool) -> Result<()> {
    let mut checks = Checks::new();
    let _ready = if once {
        None
    } else {
        match announce(state_dir) {
            Ok(ready) => Some(ready),
            Err(error) => {
                report(Err(error));
                None
            }
        }
    };
    loop {
        let result = collect(&mut checks, false).and(scan(state_dir, &mut checks));
        if once {
            return collect(&mut checks, true).and(result);
        }
        report(result);
        if stop.load(Ordering::Relaxed) {
            report(collect(&mut checks, true));
            return Ok(());
        }
        thread::sleep(SCAN_INTERVAL);
    }
}

fn report(result: Result<()>) {
    if let Err(error) = result {
        eprintln!("wrq: placement expiry: {error}");
    }
}

type Checks = BTreeMap<PathBuf, thread::JoinHandle<Result<()>>>;

fn collect(checks: &mut Checks, drain: bool) -> Result<()> {
    let mut result = Ok(());
    // A fault in one check must not skip joining the others when draining.
    for (_, check) in checks.extract_if(.., |_, check| drain || check.is_finished()) {
        result = check
            .join()
            .map_err(|panic| Error::Invalid(format!("expiry check panic: {panic:?}")))
            .flatten()
            .and(result);
    }
    result
}

fn scan(dir: &Path, checks: &mut Checks) -> Result<()> {
    let mut result = Ok(());
    for entry in fs::read_dir(dir)? {
        match entry
            .map_err(Error::from)
            .and_then(|entry| eligible(&entry, checks))
        {
            Ok(Some(path)) => {
                let id = path.clone();
                checks.insert(
                    id,
                    crate::spawn_named("lease-expiry", move || enforce(&path)),
                );
            }
            Ok(None) => (),
            Err(error) => result = Err(error),
        }
    }
    result
}

fn eligible(entry: &fs::DirEntry, checks: &Checks) -> Result<Option<PathBuf>> {
    let path = entry.path();
    if checks.contains_key(&path)
        || path.extension().is_none_or(|extension| extension != "json")
        || !entry.file_type()?.is_file()
    {
        return Ok(None);
    }
    Ok(Lease::read(&path)?.due().then_some(path))
}

fn lease_lock(path: &Path) -> Result<File> {
    // Both writers use the stable sibling lock file, not the atomically replaced JSON inode.
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.try_lock().map_err(io::Error::other)?;
    Ok(lock)
}

fn enforce(path: &Path) -> Result<()> {
    let lock = lease_lock(path)?;
    let mut lease = Lease::read(path)?;
    if !lease.due() {
        return Ok(());
    }
    let attempt = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| Error::Invalid("non-UTF-8 placement attempt id".into()))?;
    if let Some(stopped) = lease.settlement_stop_ms {
        // The record is already sealed. Do not hold the lock over engine calls.
        drop(lock);
        let deadline = stopped.saturating_add(SETTLEMENT_INTERVAL);
        if now() < deadline {
            match docker::with_read_deadline(STOP_BOUND, || verify_retained_stop(attempt, &lease)) {
                Ok(false) => return record_absence(path),
                Ok(true) if now() < deadline => return Ok(()),
                _ => (),
            }
        }
        let _lock = lease_lock(path)?;
        lease.settlement_stop_ms = None;
        lease.write(path)?;
    } else {
        if !lease.sealed {
            lease.sealed = true;
            lease.write(path)?;
        }
        // A sealed record cannot be renewed. The scan deduplicates in-flight stops.
        drop(lock);
    }
    docker::with_read_deadline(stop_bound(lease.deadline_ms, now()), || {
        stop_owned(attempt, &lease)
    })?;
    record_absence(path)
}

// A sealed attempt cannot start again. Remember verified absence without clearing its report grant.
fn record_absence(path: &Path) -> Result<()> {
    let verified_ms = now();
    let _lock = lease_lock(path)?;
    let mut lease = Lease::read(path)?;
    if lease.verified_ms.is_none() {
        lease.verified_ms = Some(verified_ms);
        lease.write(path)?;
    }
    Ok(())
}

impl crate::Runner {
    fn lease_dir(&self) -> PathBuf {
        self.root.with_file_name("placement-expiry")
    }

    fn lease_path(&self, id: &str) -> Result<PathBuf> {
        crate::runner::valid_id(id)?;
        Ok(self.lease_dir().join(format!("{id}.json")))
    }

    /// Whether this runner shares a local engine with a live independent expiry enforcer.
    #[must_use]
    pub fn placement_lease_ready(&self) -> bool {
        ready_engine(&self.lease_dir()).is_ok_and(|engine| engine.is_some())
    }

    /// Install an absolute grant before the first launch, or extend the still-live grant.
    /// A renewal cannot create the initial record, change its owner or reopen a sealed record.
    pub fn install_placement_grant(
        &self,
        id: &str,
        instance: &str,
        deadline_ms: u64,
        renewal: bool,
    ) -> Result<u64> {
        let invalid = |reason: &str| Error::Invalid(reason.into());
        if instance != self.instance() {
            return Err(invalid("placement grant runner instance mismatch"));
        }
        let engine = ready_engine(&self.lease_dir())?
            .ok_or_else(|| invalid("placement expiry enforcer is not ready"))?;
        let path = self.lease_path(id)?;
        let _lock = lease_lock(&path)?;
        let held = read_optional(&path)?;
        let now = now();
        let deadline = UnixMillis::from_millis(deadline_ms);
        if deadline <= now {
            return Err(invalid("placement lease expired"));
        }
        let mut lease = match held {
            Some(lease) => {
                self.check_live_lease(&lease, now)?;
                if lease.engine.as_ref() != Some(&engine) {
                    return Err(invalid("placement lease engine mismatch"));
                }
                lease
            }
            None if renewal => return Err(invalid("no placement lease to renew")),
            None => Lease {
                host: self.config().host.clone(),
                instance: instance.into(),
                deadline_ms: UnixMillis::from_millis(0),
                engine: Some(engine),
                sealed: false,
                verified_ms: None,
                settlement_stop_ms: None,
            },
        };
        if deadline > lease.deadline_ms {
            lease.deadline_ms = deadline;
            lease.write(&path)?;
        }
        Ok(lease.deadline_ms.as_millis())
    }

    pub(crate) fn record_placement_settlement(&self, id: &str) {
        if let Err(error) = self.begin_placement_settlement(id) {
            // Leave the original execution deadline and independent enforcer in charge.
            eprintln!("wrq: {id} placement settlement: {error}");
        }
    }

    // The runner calls this under the attempt lock, after stop and before log capture.
    fn begin_placement_settlement(&self, id: &str) -> Result<()> {
        let path = self.lease_path(id)?;
        let Some(lease) = read_optional(&path)? else {
            return Ok(());
        };
        if lease.settlement_stop_ms.is_some() {
            return Ok(());
        }
        self.check_live_lease(&lease, now())?;
        docker::with_read_deadline(STOP_BOUND, || verify_retained_stop(id, &lease))?;
        let _lock = lease_lock(&path)?;
        let mut lease = Lease::read(&path)?;
        let stopped = now();
        self.check_live_lease(&lease, stopped)?;
        lease.sealed = true;
        lease.settlement_stop_ms = Some(stopped);
        lease.write(&path)
    }

    /// A verified stop, with the execution deadline held at sealing. Refuses expired grants.
    pub fn placement_settlement(&self, id: &str) -> Result<Option<(u64, u64)>> {
        Ok(self
            .placement_settlement_times(id)?
            .map(|(deadline, stop)| (deadline.as_millis(), stop.as_millis())))
    }

    pub(crate) fn placement_settlement_times(
        &self,
        id: &str,
    ) -> Result<Option<(UnixMillis, UnixMillis)>> {
        let Some(lease) = read_optional(&self.lease_path(id)?)? else {
            return Ok(None);
        };
        let Some(stopped) = lease.settlement_stop_ms else {
            return Ok(None);
        };
        if now() >= stopped.saturating_add(SETTLEMENT_INTERVAL)
            || lease.host != self.config().host
            || lease.instance != self.instance()
        {
            return Err(Error::Invalid(
                "placement settlement expired or owner mismatch".into(),
            ));
        }
        Ok(Some((lease.deadline_ms, stopped)))
    }

    // Teardown still follows the lease path if the saved grant has already expired.
    pub(crate) fn has_placement_grant(&self, id: &str) -> Result<bool> {
        self.lease_path(id)?.try_exists().map_err(Into::into)
    }

    /// Read the deadline for a report or launch. Legacy attempts have no local grant.
    pub fn placement_deadline(&self, id: &str) -> Result<Option<u64>> {
        Ok(self.live_placement_deadline(id)?.map(UnixMillis::as_millis))
    }

    pub(crate) fn live_placement_deadline(&self, id: &str) -> Result<Option<UnixMillis>> {
        let lease = read_optional(&self.lease_path(id)?)?;
        lease
            .map(|lease| {
                self.check_live_lease(&lease, now())?;
                Ok(lease.deadline_ms)
            })
            .transpose()
    }

    /// Check the local store before the runner proves that an elapsed grant left no containers.
    pub fn check_placement_cleanup(&self, id: &str, deadline_ms: u64) -> Result<()> {
        let now = now();
        if now < UnixMillis::from_millis(deadline_ms) {
            return Err(Error::Invalid(
                "issued placement grant has not expired".into(),
            ));
        }
        if let Some(lease) = read_optional(&self.lease_path(id)?)? {
            let engine = docker::with_read_deadline(Duration::from_secs(1), engine_store)?;
            if !lease.expired_at(now)
                || lease.instance != self.instance()
                || lease.host != self.config().host
                || lease.engine.as_ref() != Some(&engine)
            {
                return Err(Error::Invalid(
                    "cannot verify expired placement on this engine".into(),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn check_placement_launch(&self, id: &str, leased: bool) -> Result<()> {
        if !leased {
            return Ok(());
        }
        let lease = Lease::read(&self.lease_path(id)?)?;
        self.check_live_lease(&lease, now())?;
        let engine = ready_engine(&self.lease_dir())?;
        if engine.is_none() || lease.engine != engine {
            return Err(Error::Invalid(
                "placement expiry enforcer is not ready on the leased engine".into(),
            ));
        }
        self.check_live_lease(&lease, now())
    }

    fn check_live_lease(&self, lease: &Lease, now: UnixMillis) -> Result<()> {
        if lease.host != self.config().host || lease.instance != self.instance() {
            return Err(Error::Invalid("placement lease owner mismatch".into()));
        }
        if lease.sealed || lease.expired_at(now) {
            return Err(Error::Invalid("placement lease expired".into()));
        }
        Ok(())
    }
}

fn read_optional(path: &Path) -> Result<Option<Lease>> {
    match Lease::read(path) {
        Ok(lease) => Ok(Some(lease)),
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// True if the verified stop still retains at least one owned container.
fn verify_retained_stop(attempt: &str, lease: &Lease) -> Result<bool> {
    if Some(&engine_store()?) != lease.engine.as_ref() {
        return Err(Error::Invalid("placement lease engine mismatch".into()));
    }
    let daemon = docker::Local;
    let mut retained = false;
    for id in daemon.list_runner("container", &lease.instance, Some(attempt))? {
        let inspected = match daemon.inspect("container", &id) {
            Ok(inspected) => inspected,
            Err(error) if docker::object_missing("container", &id, &error) => continue,
            Err(error) => return Err(error),
        };
        let labels = inspected
            .pointer("/0/Config/Labels")
            .filter(|labels| labels.is_object())
            .ok_or_else(|| {
                Error::Invalid(format!("placement container {id} has no inspected labels"))
            })?;
        if !crate::retention::owned(Some(labels), &lease.instance, &lease.host)
            || labels["wrq.job"].as_str() != Some(attempt)
        {
            continue;
        }
        retained = true;
        let flag = |key| inspected.pointer(key).and_then(serde_json::Value::as_bool);
        let text = |key| inspected.pointer(key).and_then(serde_json::Value::as_str);
        if flag("/0/State/Running") != Some(false)
            || flag("/0/State/Restarting") == Some(true)
            || !matches!(
                text("/0/State/Status"),
                Some("created" | "configured" | "exited" | "dead" | "stopped")
            )
            || text("/0/HostConfig/RestartPolicy/Name") != Some("no")
        {
            return Err(Error::Invalid(format!(
                "placement container {id} is not verified stopped with restart disabled"
            )));
        }
    }
    Ok(retained)
}

fn stop_owned(attempt: &str, lease: &Lease) -> Result<()> {
    if let Some(expected) = &lease.engine {
        // Stay inside the enclosing stop deadline, not a fresh one for this read.
        if engine_store()? != *expected {
            return Err(Error::Invalid("placement lease engine mismatch".into()));
        }
    }
    let owned = || {
        docker::owned_ids(
            &docker::Local,
            "container",
            &lease.instance,
            &lease.host,
            Some(attempt),
        )
    };
    let ids = owned()?;
    if !ids.is_empty() {
        // Remove, not just signal: an engine restart policy cannot revive a removed container.
        let mut args = docker::words(&["container", "rm", "--force"]);
        args.extend(ids);
        docker::command(&args)?;
        if !owned()?.is_empty() {
            return Err(Error::Invalid(format!(
                "attempt {attempt}: containers still present after force removal"
            )));
        }
    }
    Ok(())
}

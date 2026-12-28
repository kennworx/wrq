//! Small, bounded calls to the local Docker CLI. No context switch and no shell interpolation.
//! Child modules dispatch engine actions, transfer archives and verify inventories and resources.

mod actions;
use actions::{command_via_engine, ok_empty_output};
mod copy;
use copy::engine_cp;
pub(crate) use copy::{cp_target_dir, write_tar_for_cp_to_container};
#[cfg(test)]
pub(crate) use copy::{
    strip_leading_normal, tar_for_cp_to_container, unpack_dir_tar, validate_tar_rel_path,
};
mod inventory;
#[cfg(test)]
pub(crate) use inventory::parse_container_images;
pub(crate) use inventory::{
    configured_image_references, container_image_references, image_not_found, inspect,
    inspect_container_output, inspect_images, inspect_one, inspect_with_context, local_image_name,
    object_missing, parse_image_inspection, running_jobs, volume_in_use, Container, ImageInfo,
    ImageRemoval, RunningJob, Seen,
};
use inventory::{engine_list_images, list_by_labels_via_engine};
#[cfg(test)]
pub(crate) use inventory::{
    inspect_inventory, inspect_one_within, parse_running_jobs, ContainerConfig, ContainerState,
};
mod resources;
pub(crate) use resources::{
    claim_name, image_removal_refused, inspected_labels, job_made, labels_of, made_by_job,
    owned_ids, owned_objects, remove, remove_image, remove_unused_image, volume_labels,
};
#[cfg(test)]
pub(crate) use resources::{claimed, image_removal_error};
use resources::{label_prefix, ls};

use crate::{
    retention::owned,
    runner::{Error, Result},
};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    num::NonZeroUsize,
    path::Path,
    process::{Command, Output},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::Sender,
        Arc,
    },
    time::{Duration, Instant},
};
#[cfg(test)]
use std::{
    io::Read,
    process::{Child, Stdio},
    sync::{Mutex, PoisonError},
    thread::JoinHandle,
};

thread_local! {
    static INVENTORY_BATCH: std::cell::Cell<NonZeroUsize> = const { std::cell::Cell::new(wrq_core::default_image_inspect_batch()) };
    static INVENTORY_PROGRESS: std::cell::RefCell<Option<Sender<(usize, usize)>>> = const { std::cell::RefCell::new(None) };
    static INVENTORY_STOP: std::cell::RefCell<Option<Arc<AtomicBool>>> = const { std::cell::RefCell::new(None) };
    static CAP_DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    pub(crate) static PROGRESS: std::cell::RefCell<Option<Arc<AtomicUsize>>> = const { std::cell::RefCell::new(None) };
}

fn inventory_stopped() -> bool {
    INVENTORY_STOP.with_borrow(|stop| {
        stop.as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
    })
}

/// Count completed Docker calls on this thread during startup reconciliation.
pub fn track_docker_progress<T>(progress: Option<Arc<AtomicUsize>>, work: impl FnOnce() -> T) -> T {
    let previous = PROGRESS.replace(progress);
    let result = work();
    PROGRESS.replace(previous);
    result
}

pub(crate) fn set_cap_deadline(bound: Duration) {
    CAP_DEADLINE.set(Some(
        Instant::now() + bound.saturating_sub(Duration::from_millis(20)),
    ));
}

pub(crate) fn with_read_deadline<T>(bound: Duration, read: impl FnOnce() -> T) -> T {
    let previous = CAP_DEADLINE.replace(Some(Instant::now() + bound));
    let result = read();
    CAP_DEADLINE.set(previous);
    result
}

pub(crate) fn with_inventory_batch<T>(size: NonZeroUsize, read: impl FnOnce() -> T) -> T {
    let previous = INVENTORY_BATCH.replace(size);
    let result = read();
    INVENTORY_BATCH.set(previous);
    result
}

pub(crate) fn with_inventory_progress<T>(
    progress: Option<Sender<(usize, usize)>>,
    read: impl FnOnce() -> T,
) -> T {
    let previous = INVENTORY_PROGRESS.replace(progress);
    let result = read();
    INVENTORY_PROGRESS.replace(previous);
    result
}

/// Runs `read` with `stop` registered as the cancellation flag for image inventory reads.
pub fn sweep_reads<T>(stop: &Arc<AtomicBool>, read: impl FnOnce() -> T) -> T {
    let previous = INVENTORY_STOP.replace(Some(Arc::clone(stop)));
    let result = read();
    INVENTORY_STOP.replace(previous);
    result
}

pub(crate) fn cancellable_read(
    command: &mut Command,
    bound: Duration,
    stop: &AtomicBool,
) -> io::Result<Output> {
    let mut check = || {
        if stop.load(Ordering::Relaxed) {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "image sweep stopped",
            ))
        } else {
            Ok(false)
        }
    };
    check()?;
    crate::bounded::output_group_checked(command, bound, Duration::from_millis(20), &mut check)
}

fn output(command: &mut Command, bound: Duration) -> io::Result<Output> {
    let result = if let Some(result) = INVENTORY_STOP.with_borrow(|stop| {
        stop.as_ref()
            .map(|stop| cancellable_read(command, bound, stop))
    }) {
        result
    } else {
        match CAP_DEADLINE.get() {
            Some(end) => crate::bounded::output_group(
                command,
                bound.min(end.saturating_duration_since(Instant::now())),
            ),
            None => crate::bounded::output(command, bound),
        }
    };
    PROGRESS.with_borrow(|progress| {
        if let Some(progress) = progress {
            progress.fetch_add(1, Ordering::Relaxed);
        }
    });
    result
}

/// Whether a container name is a Forgejo task container's: `FORGEJO-ACTIONS-TASK-<id>` then `_` or `-`.
pub(crate) fn forgejo_task_name(name: &str) -> bool {
    let Some(rest) = name
        .trim_start_matches('/')
        .strip_prefix("FORGEJO-ACTIONS-TASK-")
    else {
        return false;
    };
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && matches!(rest.as_bytes().get(digits), None | Some(b'_' | b'-'))
}

const COMMAND_BOUND: u64 = 600;

pub(crate) fn command(args: &[String]) -> Result<Output> {
    command_within(COMMAND_BOUND, args)
}

/// How long a read of Docker (`inspect`, `ps`, `info`, a listing) may take, as seconds: the polls
/// wait on it.
pub(crate) const READ_BOUND: u64 = 30;
const CLAIM_ATTEMPTS: u64 = 3;

/// Docker time allowed to claim a Compose project name, including label checks, the existing
/// retries if the volume disappears, and one timeout retry per call.
pub const PROJECT_CLAIM_DOCKER_SECS: u64 = CLAIM_ATTEMPTS * 2 * (COMMAND_BOUND + READ_BOUND);

/// An idempotent preparation call. `name` is a safe diagnostic, not the command's argv.
pub(crate) fn preparation_output(
    job: Option<&str>,
    name: &str,
    mut run: impl FnMut() -> io::Result<Output>,
) -> io::Result<Output> {
    let first = run();
    let result = if let Some(job) = job.filter(|_| first.as_ref().is_err_and(io_timed_out)) {
        crate::runner::phase_mark_source(
            job,
            "docker_prepare_retry",
            crate::runner::now(),
            Some(name),
        );
        run()
    } else {
        first
    };
    match result {
        Err(error) if io_timed_out(&error) => {
            Err(io::Error::new(error.kind(), format!("{name}: {error}")))
        }
        result => result,
    }
}

fn io_timed_out(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::TimedOut
}

pub(crate) fn preparation_timed_out(error: &Error) -> bool {
    matches!(error, Error::Io(error) if io_timed_out(error))
}

pub(crate) fn preparation_text(job: &str, name: &str, args: &[String]) -> Result<String> {
    let output = preparation_command(job, name, READ_BOUND, args)?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn create_named_volume(job: &str, name: &str, args: &[String]) -> Result<()> {
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        let mut labels = BTreeMap::new();
        let mut volume_name = None;
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--label" && i + 1 < args.len() {
                if let Some((k, v)) = args[i + 1].split_once('=') {
                    labels.insert(k.to_owned(), v.to_owned());
                }
                i += 2;
            } else {
                if !args[i].starts_with('-') && args[i] != "volume" && args[i] != "create" {
                    volume_name = Some(args[i].as_str());
                }
                i += 1;
            }
        }
        if let Some(vol) = volume_name {
            return preparation_output(Some(job), name, || {
                engine
                    .create_volume(vol, &labels, Duration::from_secs(COMMAND_BOUND))
                    .map(|_| Output {
                        status: std::process::ExitStatus::default(),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    })
            })
            .map(|_| ())
            .map_err(|error| {
                if io_timed_out(&error) {
                    Error::Io(error)
                } else {
                    Error::Docker(format!("docker volume create {vol}: {error}"))
                }
            });
        }
    }
    preparation_command(job, name, COMMAND_BOUND, args).map(|_| ())
}

fn preparation_command(job: &str, name: &str, seconds: u64, args: &[String]) -> Result<Output> {
    let mut docker_err = None;
    let out = preparation_output(Some(job), name, || match command_within(seconds, args) {
        Ok(out) => Ok(out),
        Err(Error::Io(err)) => Err(err),
        Err(err) => {
            docker_err = Some(err);
            Ok(ok_empty_output())
        }
    })?;
    match docker_err {
        Some(err) => Err(err),
        None => Ok(out),
    }
}

/// A call that is killed after `seconds`, with KILL by the runner itself ([`crate::bounded`]).
pub(crate) fn command_within(seconds: u64, args: &[String]) -> Result<Output> {
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        if inventory_stopped() {
            return Err(Error::Cancelled);
        }
        let bound = match CAP_DEADLINE.get() {
            Some(deadline) => {
                Duration::from_secs(seconds).min(deadline.saturating_duration_since(Instant::now()))
            }
            None => Duration::from_secs(seconds),
        };
        PROGRESS.with_borrow(|progress| {
            if let Some(counter) = progress {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        });
        if let Some(res) = command_via_engine(engine.as_ref(), args, bound) {
            return res;
        }
    }
    let result = output(
        Command::new("docker").args(args),
        Duration::from_secs(seconds),
    );
    command_result(result, args, false)
}

fn command_result(
    result: io::Result<Output>,
    args: &[String],
    preparation: bool,
) -> Result<Output> {
    let output = result.map_err(|error| {
        if preparation && io_timed_out(&error) {
            Error::Io(error)
        } else {
            Error::Docker(format!("docker {}: {error}", args.join(" ")))
        }
    })?;
    if !output.status.success() {
        return Err(Error::Docker(format!(
            "docker {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(output)
}

/// A state copy with a bounded reap wait, preserving timeout details for the caller.
pub(crate) fn command_reaped(
    args: &[String],
    bound: Duration,
    _poll: Duration,
    over_limit: &mut dyn FnMut() -> std::io::Result<bool>,
) -> std::io::Result<Output> {
    let start = Instant::now();
    if over_limit()? {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            crate::bounded::OverLimit { unreaped: false },
        ));
    }
    let secs = bound.as_secs().max(1);
    let result = command_within(secs, args).map_err(|error| match error {
        Error::Io(err) => err,
        other => io::Error::other(other.to_string()),
    })?;
    if start.elapsed() > bound {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("docker {} timed out", args.join(" ")),
        ));
    }
    if over_limit()? {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            crate::bounded::OverLimit { unreaped: false },
        ));
    }
    Ok(result)
}

/// What a read of Docker printed: bounded by [`READ_BOUND`].
pub(crate) fn text(args: &[String]) -> Result<String> {
    text_within(READ_BOUND, args)
}

pub(crate) fn text_within(seconds: u64, args: &[String]) -> Result<String> {
    Ok(String::from_utf8_lossy(&command_within(seconds, args)?.stdout).into_owned())
}

pub(crate) fn words(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_owned()).collect()
}

/// What the orphan sweep and a job's cleanup ask of Docker, so a test can stand in for the daemon.
pub(crate) trait Docker {
    fn list_images(&self) -> Result<Vec<ImageInfo>>;
    fn dangling_images(&self) -> Result<BTreeSet<String>>;
    fn images_in_use(&self) -> Result<BTreeSet<String>>;
    #[cfg(test)]
    fn untag_image(&self, reference: &str) -> Result<()>;
    fn remove_image_by_id(&self, id: &str) -> Result<ImageRemoval>;
    /// Wait for a container to exit and return its exit code.
    #[cfg(test)]
    fn wait_container(&self, name: &str) -> Result<WaitHandle>;
    /// Ids of the objects of `kind` that carry this runner's id label (and, with a `job`, that job's
    /// label), with the images by their `wrq.image.` labels. A listing is only a list of candidates
    /// and may hold more than that: [`owned_objects`] checks each object's own labels.
    fn list_runner(&self, kind: &str, runner: &str, job: Option<&str>) -> Result<Vec<String>>;
    /// Ids of the objects of `kind` that carry the label `key=value`, whoever made them. Only
    /// candidates, like [`Docker::list_runner`]'s.
    fn list_label(&self, kind: &str, key: &str, value: &str) -> Result<Vec<String>>;
    /// The object's `inspect` record as JSON.
    fn inspect(&self, kind: &str, id: &str) -> Result<serde_json::Value>;
    /// Remove the object.
    fn remove(&self, kind: &str, id: &str) -> Result<()>;
    /// Remove an image unless something else needs it; false when it was left.
    fn remove_image(&self, id: &str, claims: &crate::Claims) -> Result<bool>;
}

#[cfg(test)]
struct WaitState {
    child: Option<Child>,
    cancelled: bool,
    stdout: Option<JoinHandle<io::Result<Vec<u8>>>>,
    stderr: Option<JoinHandle<io::Result<Vec<u8>>>>,
}

#[cfg(test)]
impl Drop for WaitState {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _killed = child.kill();
            }
            let _reaped = child.wait();
        }
    }
}

#[cfg(test)]
fn read_capped(mut input: impl Read) -> io::Result<Vec<u8>> {
    const CAP: usize = 64 * 1024;
    let mut output = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            return Ok(output);
        }
        let keep = n.min(CAP.saturating_sub(output.len()));
        output.extend(buffer.iter().take(keep).copied());
    }
}

#[cfg(test)]
fn read_result(thread: JoinHandle<io::Result<Vec<u8>>>) -> Result<Vec<u8>> {
    thread
        .join()
        .map_err(|_panic| Error::Docker("docker wait output reader panicked".into()))?
        .map_err(Error::from)
}

#[cfg(test)]
const WAIT_AFTER_EOF: Duration = Duration::from_millis(1);

/// A cancellable Docker wait client. Cancelling never stops the container.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct WaitHandle {
    name: String,
    state: Arc<Mutex<WaitState>>,
    changed: std::sync::mpsc::Sender<()>,
    events: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
    #[cfg(test)]
    eof_observer: Option<std::sync::mpsc::Sender<()>>,
}

#[cfg(test)]
impl WaitHandle {
    #[cfg(test)]
    pub(crate) fn observe_eof(&mut self, observer: std::sync::mpsc::Sender<()>) {
        self.eof_observer = Some(observer);
    }

    pub(crate) fn cancel(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(child) = &mut state.child {
            if child.try_wait()?.is_none() {
                let killed = child.kill();
                child.wait()?;
                killed?;
                state.cancelled = true;
                let _sent = self.changed.send(());
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn pid(&self) -> u32 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .child
            .as_ref()
            .unwrap()
            .id()
    }

    pub(crate) fn wait(&self) -> Result<i64> {
        let events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        let mut eof = false;
        loop {
            let ready = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                let child = state
                    .child
                    .as_mut()
                    .ok_or_else(|| Error::Docker("wait already taken".into()))?;
                if child.try_wait()?.is_some() {
                    Some((
                        state.child.take().expect("child present"),
                        state.cancelled,
                        state.stdout.take().expect("stdout reader"),
                        state.stderr.take().expect("stderr reader"),
                    ))
                } else {
                    None
                }
            };
            if let Some((mut child, cancelled, stdout, stderr)) = ready {
                let status = child.wait()?;
                if cancelled {
                    return Err(Error::Cancelled);
                }
                let stdout = read_result(stdout)?;
                let stderr = read_result(stderr)?;
                if !status.success() {
                    return Err(Error::Docker(format!(
                        "docker wait {}: {}",
                        self.name,
                        String::from_utf8_lossy(&stderr)
                    )));
                }
                return String::from_utf8_lossy(&stdout)
                    .trim()
                    .parse()
                    .map_err(|error| {
                        Error::Docker(format!(
                            "docker wait {}: invalid exit code: {error}",
                            self.name
                        ))
                    });
            }
            if eof {
                let _event = events.recv_timeout(WAIT_AFTER_EOF);
            } else {
                let _event = events.recv();
                #[cfg(test)]
                if let Some(observer) = &self.eof_observer {
                    let _sent = observer.send(());
                }
                eof = true;
            }
        }
    }
}

/// The local Docker daemon, through its CLI.
pub(crate) struct Local;

fn require_engine() -> Result<Arc<dyn crate::engine::container_engine::ContainerEngine>> {
    crate::engine::container_engine::active_engine()
        .ok_or_else(|| Error::Docker("no container engine socket available".into()))
}

impl Docker for Local {
    #[cfg(test)]
    fn wait_container(&self, name: &str) -> Result<WaitHandle> {
        let mut child = Command::new("docker")
            .args(["wait", name])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");
        let (changed, events) = std::sync::mpsc::channel();
        let stdout_changed = changed.clone();
        Ok(WaitHandle {
            name: name.into(),
            changed,
            events: Arc::new(Mutex::new(events)),
            #[cfg(test)]
            eof_observer: None,
            state: Arc::new(Mutex::new(WaitState {
                child: Some(child),
                cancelled: false,
                stdout: Some(crate::spawn_named("docker-stdout", move || {
                    let result = read_capped(stdout);
                    let _sent = stdout_changed.send(());
                    result
                })),
                stderr: Some(crate::spawn_named("docker-stderr", move || {
                    read_capped(stderr)
                })),
            })),
        })
    }

    fn list_images(&self) -> Result<Vec<ImageInfo>> {
        if let Some(engine) = crate::engine::container_engine::active_engine() {
            let raw = engine_list_images(engine, Duration::from_secs(READ_BOUND))?;
            let json =
                serde_json::to_string(&raw).map_err(|error| Error::Docker(error.to_string()))?;
            return parse_image_inspection(&json)
                .map_err(|_invalid_json| Error::Docker("invalid image inspection JSON".into()));
        }
        inspect_images(&ls("image", &[])?)
    }

    fn dangling_images(&self) -> Result<BTreeSet<String>> {
        let engine = require_engine()?;
        let ids = engine
            .dangling_image_ids(Duration::from_secs(READ_BOUND))
            .map_err(|error| Error::Docker(error.to_string()))?;
        Ok(ids.into_iter().collect())
    }

    fn images_in_use(&self) -> Result<BTreeSet<String>> {
        let engine = require_engine()?;
        if inventory_stopped() {
            return Err(Error::Cancelled);
        }
        let containers = engine
            .list_containers(true, Duration::from_secs(READ_BOUND))
            .map_err(|error| Error::Docker(error.to_string()))?;
        let lines: Vec<String> = containers
            .iter()
            .filter_map(|val| serde_json::to_string(val).ok())
            .collect();
        container_image_references(lines.iter().map(String::as_str), |names| {
            let mut ids = Vec::new();
            for name in names {
                if let Ok(Some(img)) = engine.inspect_image(name, Duration::from_secs(READ_BOUND)) {
                    if let Some(id) = img.get("Id").and_then(serde_json::Value::as_str) {
                        ids.push(id.to_owned());
                    }
                }
            }
            Ok(ids)
        })
    }

    #[cfg(test)]
    fn untag_image(&self, reference: &str) -> Result<()> {
        remove("image", reference)
    }

    fn remove_image_by_id(&self, id: &str) -> Result<ImageRemoval> {
        let engine = require_engine()?;
        match engine.delete_image(id, Duration::from_secs(READ_BOUND)) {
            Ok(false) => Ok(ImageRemoval::NotFound),
            Ok(true) => Ok(ImageRemoval::Removed),
            Err(error) => Err(Error::Docker(error.to_string())),
        }
    }

    fn list_runner(&self, kind: &str, runner: &str, job: Option<&str>) -> Result<Vec<String>> {
        let prefix = label_prefix(kind);
        if let Some(engine) = crate::engine::container_engine::active_engine() {
            let runner_key = format!("{prefix}.runner");
            let job_key = format!("{prefix}.job");
            let mut required = vec![(runner_key.as_str(), runner)];
            if let Some(job) = job {
                required.push((job_key.as_str(), job));
            }
            return list_by_labels_via_engine(engine.as_ref(), kind, &required);
        }
        let mut filters = vec![format!("label={prefix}.runner={runner}")];
        filters.extend(job.map(|job| format!("label={prefix}.job={job}")));
        ls(kind, &filters)
    }

    fn list_label(&self, kind: &str, key: &str, value: &str) -> Result<Vec<String>> {
        let engine = require_engine()?;
        list_by_labels_via_engine(engine.as_ref(), kind, &[(key, value)])
    }

    fn inspect(&self, kind: &str, id: &str) -> Result<serde_json::Value> {
        if let Some(engine) = crate::engine::container_engine::active_engine() {
            let bound = Duration::from_secs(READ_BOUND);
            let value = match kind {
                "image" => engine
                    .inspect_image(id, bound)
                    .map_err(|error| Error::Docker(error.to_string()))?
                    .map(|val| serde_json::Value::Array(vec![val])),
                "container" => engine
                    .inspect_container(id, bound)
                    .map_err(|error| Error::Docker(error.to_string()))?
                    .map(|bytes| serde_json::from_slice(&bytes))
                    .transpose()?
                    .map(|val| serde_json::Value::Array(vec![val])),
                "volume" => engine
                    .inspect_volume(id, bound)
                    .map_err(|error| Error::Docker(error.to_string()))?
                    .map(|val| serde_json::Value::Array(vec![val])),
                "network" => engine
                    .list_networks(bound)
                    .map_err(|error| Error::Docker(error.to_string()))?
                    .into_iter()
                    .find(|net| {
                        net.get("Id").and_then(serde_json::Value::as_str) == Some(id)
                            || net.get("Name").and_then(serde_json::Value::as_str) == Some(id)
                    })
                    .map(|val| serde_json::Value::Array(vec![val])),
                _ => None,
            };
            if let Some(found) = value {
                return Ok(found);
            }
            if matches!(kind, "image" | "container" | "volume" | "network") {
                return Err(Error::Docker(format!("no such {kind}: {id}")));
            }
        }
        Ok(serde_json::from_str(&text(&words(&[
            kind, "inspect", id,
        ]))?)?)
    }

    fn remove(&self, kind: &str, id: &str) -> Result<()> {
        if let Some(engine) = crate::engine::container_engine::active_engine() {
            let bound = Duration::from_secs(READ_BOUND);
            let res = match kind {
                "container" => engine.remove_container(id, true, true, bound).map(|_| ()),
                "volume" => engine.remove_volume(id, true, bound).map(|_| ()),
                "network" => engine.remove_network(id, bound).map(|_| ()),
                _ => engine.delete_image(id, bound).map(|_| ()),
            };
            return res.map_err(|error| Error::Docker(error.to_string()));
        }
        remove(kind, id).or_else(|e| object_missing(kind, id, &e).then_some(()).ok_or(e))
    }

    fn remove_image(&self, id: &str, claims: &crate::Claims) -> Result<bool> {
        remove_image(id, claims)
    }
}

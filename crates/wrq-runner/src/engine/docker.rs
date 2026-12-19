//! Small, bounded calls to the local Docker CLI. No context switch and no shell interpolation.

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

fn ok_empty_output() -> Output {
    Output {
        status: std::process::ExitStatus::default(),
        stdout: Vec::new(),
        stderr: Vec::new(),
    }
}

fn ok_bytes_output(stdout: Vec<u8>) -> Output {
    Output {
        status: std::process::ExitStatus::default(),
        stdout,
        stderr: Vec::new(),
    }
}

fn for_each_id<T>(ids: &[String], mut op: impl FnMut(&str) -> io::Result<T>) -> io::Result<()> {
    for id in ids {
        op(id)?;
    }
    Ok(())
}

fn engine_container_lifecycle(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<io::Result<()>> {
    match args {
        [action, ids @ ..] if action == "pause" && !ids.is_empty() => {
            Some(for_each_id(ids, |id| engine.pause_container(id, bound)))
        }
        [action, ids @ ..] if action == "unpause" && !ids.is_empty() => {
            Some(for_each_id(ids, |id| engine.unpause_container(id, bound)))
        }
        [action, ids @ ..] if action == "stop" && !ids.is_empty() && !ids[0].starts_with('-') => {
            Some(for_each_id(ids, |id| {
                engine.stop_container(id, None, bound)
            }))
        }
        [action, flag, timeout, ids @ ..]
            if action == "stop" && (flag == "-t" || flag == "--time") && !ids.is_empty() =>
        {
            timeout
                .parse::<u64>()
                .ok()
                .map(|secs| for_each_id(ids, |id| engine.stop_container(id, Some(secs), bound)))
        }
        _ => None,
    }
}

fn engine_container_update(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<io::Result<()>> {
    match args {
        [action, flag1, cpuset, flag2, cpus, ids @ ..]
            if action == "update"
                && flag1 == "--cpuset-cpus"
                && flag2 == "--cpus"
                && !ids.is_empty() =>
        {
            cpus.parse::<u64>().ok().map(|n| {
                let nano = n.saturating_mul(1_000_000_000);
                for_each_id(ids, |id| engine.update_resources(id, cpuset, nano, bound))
            })
        }
        [action, flag, cpuset, ids @ ..]
            if action == "update" && flag == "--cpuset-cpus" && !ids.is_empty() =>
        {
            Some(for_each_id(ids, |id| {
                engine.update_cpuset(id, cpuset, bound)
            }))
        }
        _ => None,
    }
}

fn engine_container_rm(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<io::Result<()>> {
    match args {
        [action, flag1, flag2, ids @ ..]
            if action == "rm"
                && (flag1 == "-f" || flag1 == "--force")
                && (flag2 == "-v" || flag2 == "--volumes")
                && !ids.is_empty() =>
        {
            Some(for_each_id(ids, |id| {
                engine.remove_container(id, true, true, bound)
            }))
        }
        [action, flag, ids @ ..]
            if action == "rm" && (flag == "-f" || flag == "--force") && !ids.is_empty() =>
        {
            Some(for_each_id(ids, |id| {
                engine.remove_container(id, true, false, bound)
            }))
        }
        [kind, action, flag, ids @ ..]
            if kind == "container"
                && action == "rm"
                && (flag == "-f" || flag == "--force")
                && !ids.is_empty() =>
        {
            Some(for_each_id(ids, |id| {
                engine.remove_container(id, true, false, bound)
            }))
        }
        _ => None,
    }
}

fn engine_container_action(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<io::Result<()>> {
    engine_container_lifecycle(engine, args, bound)
        .or_else(|| engine_container_update(engine, args, bound))
        .or_else(|| engine_container_rm(engine, args, bound))
}

fn engine_volume_create(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> io::Result<()> {
    let mut labels = std::collections::BTreeMap::new();
    let mut name = String::new();
    let mut i = 2;
    while i < args.len() {
        if args[i] == "--label" && i + 1 < args.len() {
            if let Some((k, v)) = args[i + 1].split_once('=') {
                labels.insert(k.to_owned(), v.to_owned());
            }
            i += 2;
        } else {
            name.clone_from(&args[i]);
            i += 1;
        }
    }
    engine.create_volume(&name, &labels, bound).map(|_| ())
}

fn engine_volume_or_image_action(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<Result<Output>> {
    match args {
        [kind, action, name] if kind == "volume" && action == "inspect" => {
            Some(engine_volume_inspect(engine, name, args, bound))
        }
        [kind, action, ..] if kind == "volume" && action == "create" => Some(
            engine_volume_create(engine, args, bound)
                .map(|()| ok_empty_output())
                .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" ")))),
        ),
        [action, ..] if action == "create" => Some(
            engine
                .create_container(args, bound)
                .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" "))))
                .and_then(|out| {
                    if out.status.success() {
                        Ok(out)
                    } else {
                        Err(Error::Docker(format!(
                            "docker {}: {}",
                            args.join(" "),
                            String::from_utf8_lossy(&out.stderr).trim()
                        )))
                    }
                }),
        ),
        [action, flag, id] if action == "start" && flag == "--attach" => {
            Some(engine_start_attach(engine, id, args, bound))
        }
        [kind, action, ..] if kind == "image" && action == "prune" => {
            let until = args
                .windows(2)
                .find_map(|pair| {
                    (pair[0] == "--filter")
                        .then(|| pair[1].strip_prefix("until="))
                        .flatten()
                })
                .unwrap_or("24h");
            Some(
                engine
                    .prune_dangling_images(until, bound)
                    .map(|()| ok_empty_output())
                    .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" ")))),
            )
        }
        [action, source, target] if action == "tag" => Some(
            engine
                .tag_image(source, target, bound)
                .map(|()| ok_empty_output())
                .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" ")))),
        ),
        [kind, action, rest @ ..] if kind == "image" && action == "rm" => {
            let ids: Vec<String> = rest
                .iter()
                .filter(|arg| !arg.starts_with('-'))
                .cloned()
                .collect();
            Some(
                for_each_id(&ids, |id| engine.delete_image(id, bound))
                    .map(|()| ok_empty_output())
                    .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" ")))),
            )
        }
        _ => None,
    }
}

fn engine_volume_inspect(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    name: &str,
    args: &[String],
    bound: Duration,
) -> Result<Output> {
    let vol = engine
        .inspect_volume(name, bound)
        .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" "))))?;
    let Some(val) = vol else {
        return Err(Error::Docker(format!(
            "docker volume inspect {name}: Error: no such volume"
        )));
    };
    let body = serde_json::to_vec(&[val])
        .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" "))))?;
    Ok(ok_bytes_output(body))
}

fn engine_start_attach(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    id: &str,
    args: &[String],
    bound: Duration,
) -> Result<Output> {
    let output = engine
        .start_attach(id, bound)
        .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" "))))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Docker(format!(
            "docker {} exited {}: {}",
            args.join(" "),
            output.status,
            detail.trim()
        )));
    }
    Ok(output)
}

pub(crate) fn cp_target_dir(src: &str, dest_path: &str) -> String {
    if src.ends_with("/.") || Path::new(src).is_dir() || dest_path.ends_with('/') {
        return dest_path.to_owned();
    }
    Path::new(dest_path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/".to_owned())
}

pub(crate) fn write_tar_for_cp_to_container<W: io::Write>(
    writer: W,
    src: &str,
    dest_path: &str,
) -> io::Result<()> {
    let mut builder = tar::Builder::new(writer);
    if let Some(dir_str) = src.strip_suffix("/.") {
        builder.append_dir_all(".", dir_str)?;
        return builder.finish();
    }
    let src_path = Path::new(src);
    if src_path.is_dir() {
        let entry_root = if dest_path.ends_with('/') {
            src_path.file_name().and_then(|n| n.to_str()).unwrap_or(".")
        } else {
            "."
        };
        builder.append_dir_all(entry_root, src_path)?;
        return builder.finish();
    }
    let file_name = if dest_path.ends_with('/') {
        src_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
    } else {
        Path::new(dest_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
    };
    builder.append_path_with_name(src_path, file_name)?;
    builder.finish()
}

#[cfg(test)]
pub(crate) fn tar_for_cp_to_container(
    src: &str,
    dst: &str,
    dest_path: &str,
) -> Result<(Vec<u8>, String)> {
    let err = |error: io::Error| Error::Docker(format!("docker cp {src} {dst}: {error}"));
    let mut buf = Vec::new();
    write_tar_for_cp_to_container(&mut buf, src, dest_path).map_err(err)?;
    Ok((buf, cp_target_dir(src, dest_path)))
}

pub(crate) fn validate_tar_rel_path(path: &Path) -> io::Result<()> {
    if path.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsafe tar path: {}", path.display()),
        ));
    }
    Ok(())
}

fn cp_io_err(src: &str, dst: &str, error: io::Error) -> Error {
    if matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::FileTooLarge
    ) {
        Error::Io(error)
    } else {
        Error::Docker(format!("docker cp {src} {dst}: {error}"))
    }
}

pub(crate) fn strip_leading_normal(path: &Path) -> io::Result<&Path> {
    let mut comps = path.components();
    if !matches!(comps.next(), Some(std::path::Component::Normal(_))) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsafe tar path: {}", path.display()),
        ));
    }
    Ok(comps.as_path())
}

fn unpack_stripped_entry<R: io::Read>(
    mut item: tar::Entry<'_, R>,
    dst_path: &Path,
    src: &str,
    dst: &str,
) -> Result<()> {
    let err = |error: io::Error| cp_io_err(src, dst, error);
    let rel = item.path().map_err(err)?.into_owned();
    let stripped = strip_leading_normal(&rel).map_err(err)?;
    if stripped.as_os_str().is_empty() {
        return Ok(());
    }
    validate_tar_rel_path(stripped).map_err(err)?;
    let link_target = item
        .link_name()
        .map_err(err)?
        .map(std::borrow::Cow::into_owned);
    if let Some(target) = &link_target {
        validate_tar_rel_path(target).map_err(err)?;
    }
    let out_file = dst_path.join(stripped);
    if let Some(parent) = out_file.parent() {
        fs::create_dir_all(parent)?;
    }
    if item.header().entry_type().is_hard_link() {
        let link = link_target.unwrap_or_default();
        let stripped_target = strip_leading_normal(&link).map_err(err)?;
        if stripped_target.as_os_str().is_empty() {
            return Err(err(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty hardlink target",
            )));
        }
        validate_tar_rel_path(stripped_target).map_err(err)?;
        fs::hard_link(dst_path.join(stripped_target), &out_file).map_err(err)?;
    } else {
        item.unpack(&out_file).map_err(err)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn unpack_dir_tar(
    tar_bytes: Vec<u8>,
    dst_path: &Path,
    src: &str,
    dst: &str,
) -> Result<()> {
    let err = |error: io::Error| cp_io_err(src, dst, error);
    fs::create_dir_all(dst_path)?;
    let mut archive = tar::Archive::new(io::Cursor::new(tar_bytes));
    for item in archive.entries().map_err(err)? {
        unpack_stripped_entry(item.map_err(err)?, dst_path, src, dst)?;
    }
    Ok(())
}

fn engine_cp(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    src: &str,
    dst: &str,
    bound: Duration,
) -> Option<Result<Output>> {
    if let Some((container, dest_path)) = dst.split_once(':') {
        return Some(
            engine
                .copy_host_path_to_container(container, src, dest_path, bound)
                .map(|()| ok_empty_output())
                .map_err(|error| Error::Docker(format!("docker cp {src} {dst}: {error}"))),
        );
    }
    let (container, src_path) = src.split_once(':')?;
    Some(engine_cp_from_container(
        engine, container, src_path, src, dst, bound,
    ))
}

fn engine_cp_from_container(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    container: &str,
    src_path: &str,
    src: &str,
    dst: &str,
    bound: Duration,
) -> Result<Output> {
    let err = |error: io::Error| cp_io_err(src, dst, error);
    let reader = engine
        .copy_from_container_stream(container, src_path, bound)
        .map_err(err)?;
    let dst_path = Path::new(dst);
    if dst_path.is_dir() {
        tar::Archive::new(reader).unpack(dst_path).map_err(err)?;
        return Ok(ok_empty_output());
    }
    if let Some(parent) = dst_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut archive = tar::Archive::new(reader);
    let mut entries = archive.entries().map_err(err)?;
    if let Some(entry_res) = entries.next() {
        let mut entry = entry_res.map_err(err)?;
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(dst_path)?;
            for item in entries {
                unpack_stripped_entry(item.map_err(err)?, dst_path, src, dst)?;
            }
        } else {
            let mut file = fs::File::create(dst_path)?;
            io::copy(&mut entry, &mut file)?;
        }
    }
    Ok(ok_empty_output())
}

fn engine_ps_or_inspect(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<Result<Output>> {
    if (args.len() >= 2 && args[0] == "container" && args[1] == "ls")
        || args.first().map(String::as_str) == Some("ps")
    {
        return Some(engine_list_containers_cli(engine, args));
    }
    if args.len() >= 2 && args[0] == "inspect" && !args[1].starts_with('-') {
        return Some(engine_inspect_containers_cli(engine, &args[1..], bound));
    }
    if args.len() == 5
        && args[0] == "image"
        && args[1] == "inspect"
        && args[2] == "--format"
        && args[3] == "{{.Id}}"
    {
        return Some(engine_image_inspect_id(engine, &args[4], bound));
    }
    if args.len() == 3 && args[0] == "image" && args[1] == "inspect" {
        return Some(engine_image_inspect_json(engine, &args[2], bound));
    }
    if args.len() == 3
        && args[0] == "info"
        && args[1] == "--format"
        && args[2] == "{{.DockerRootDir}}"
    {
        return Some(engine_info_root_dir(engine, bound));
    }
    None
}

fn engine_list_containers_cli(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
) -> Result<Output> {
    let mut label_filters: Vec<(&str, &str)> = Vec::new();
    let mut i = if args[0] == "ps" { 1 } else { 2 };
    while i < args.len() {
        if args[i] == "--filter" && i + 1 < args.len() {
            if let Some(expr) = args[i + 1].strip_prefix("label=") {
                if let Some((k, v)) = expr.split_once('=') {
                    label_filters.push((k, v));
                }
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    let ids = list_by_labels_via_engine(engine, "container", &label_filters)?;
    let mut text = ids.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    Ok(ok_bytes_output(text.into_bytes()))
}

fn engine_inspect_containers_cli(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    targets: &[String],
    bound: Duration,
) -> Result<Output> {
    let mut values = Vec::with_capacity(targets.len());
    for target in targets {
        match engine.inspect_container(target, bound) {
            Ok(Some(bytes)) => {
                let val: serde_json::Value =
                    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
                values.push(val);
            }
            Ok(None) => {
                return Err(Error::Docker(format!(
                    "docker inspect {target}: Error: No such object: {target}"
                )));
            }
            Err(error) => return Err(Error::Docker(error.to_string())),
        }
    }
    Ok(ok_bytes_output(
        serde_json::to_vec(&values).unwrap_or_default(),
    ))
}

fn engine_image_inspect_id(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    reference: &str,
    bound: Duration,
) -> Result<Output> {
    match engine.inspect_image(reference, bound) {
        Ok(Some(val)) => {
            let id = val
                .get("Id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            Ok(ok_bytes_output(format!("{id}\n").into_bytes()))
        }
        Ok(None) => Err(Error::Docker(format!(
            "docker image inspect --format {{{{.Id}}}} {reference}: Error: No such image: {reference}"
        ))),
        Err(error) => Err(Error::Docker(error.to_string())),
    }
}

fn engine_image_inspect_json(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    reference: &str,
    bound: Duration,
) -> Result<Output> {
    match engine.inspect_image(reference, bound) {
        Ok(Some(val)) => Ok(ok_bytes_output(
            serde_json::to_vec(&vec![val]).unwrap_or_default(),
        )),
        Ok(None) => Err(Error::Docker(format!(
            "docker image inspect {reference}: Error: No such image: {reference}"
        ))),
        Err(error) => Err(Error::Docker(error.to_string())),
    }
}

fn engine_info_root_dir(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    bound: Duration,
) -> Result<Output> {
    let info = engine
        .daemon_info(bound)
        .map_err(|error| Error::Docker(error.to_string()))?;
    let root = info
        .get("DockerRootDir")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    Ok(ok_bytes_output(format!("{root}\n").into_bytes()))
}

fn command_via_engine(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<Result<Output>> {
    if let Some(outcome) = engine_container_action(engine, args, bound) {
        return Some(outcome.map(|()| ok_empty_output()).map_err(|error| {
            if io_timed_out(&error) {
                Error::Io(error)
            } else {
                Error::Docker(format!("docker {}: {error}", args.join(" ")))
            }
        }));
    }
    if let Some(res) = engine_volume_or_image_action(engine, args, bound) {
        return Some(res);
    }
    if args.len() == 3 && args[0] == "cp" {
        if let Some(res) = engine_cp(engine, &args[1], &args[2], bound) {
            return Some(res);
        }
    }
    engine_ps_or_inspect(engine, args, bound)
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

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct Container {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub image: String,
    pub state: ContainerState,
    pub config: ContainerConfig,
    #[serde(skip)]
    pub kernel_oom: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct ContainerState {
    pub running: bool,
    pub status: String,
    #[serde(default)]
    pub started_at: String,
    pub finished_at: String,
    #[serde(rename = "OOMKilled")]
    pub oom: bool,
    pub exit_code: i32,
    pub error: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct ContainerConfig {
    #[serde(default)]
    pub stop_signal: Option<String>,
    pub labels: std::collections::BTreeMap<String, String>,
    pub working_dir: String,
}

/// Labels from one running container in this runner's listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunningJob {
    pub(crate) id: String,
    pub(crate) job: String,
    pub(crate) service: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) name: String,
}

/// Full ids and labels of this runner's running containers, in one listing.
pub(crate) fn running_jobs(runner: &str) -> Result<Vec<RunningJob>> {
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        let items = engine
            .list_containers(false, Duration::from_secs(READ_BOUND))
            .map_err(|error| Error::Docker(error.to_string()))?;
        let mut jobs = Vec::new();
        for item in items {
            let labels = item
                .get("Labels")
                .or_else(|| item.pointer("/Config/Labels"))
                .and_then(serde_json::Value::as_object);
            let Some(labels) = labels else {
                continue;
            };
            if labels.get("wrq.runner").and_then(serde_json::Value::as_str) != Some(runner) {
                continue;
            }
            let Some(id) = item.get("Id").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let job = labels
                .get("wrq.job")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let label_opt = |key: &str| {
                labels
                    .get(key)
                    .and_then(serde_json::Value::as_str)
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
            };
            let name = item
                .get("Names")
                .and_then(serde_json::Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(serde_json::Value::as_str)
                .or_else(|| item.get("Name").and_then(serde_json::Value::as_str))
                .unwrap_or_default()
                .trim_start_matches('/')
                .to_owned();
            jobs.push(RunningJob {
                id: id.to_owned(),
                job,
                service: label_opt("com.docker.compose.service"),
                kind: label_opt("wrq.kind"),
                name,
            });
        }
        return Ok(jobs);
    }
    let mut args = words(&[
        "container",
        "ls",
        "--no-trunc",
        "--format",
        "{{.ID}}\t{{.Label \"wrq.job\"}}\t{{.Label \"com.docker.compose.service\"}}\t{{.Label \"wrq.kind\"}}\t{{.Names}}",
        "--filter",
    ]);
    args.push(format!("label=wrq.runner={runner}"));
    Ok(parse_running_jobs(&text(&args)?))
}

pub(crate) fn parse_running_jobs(output: &str) -> Vec<RunningJob> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let id = fields.next()?.to_owned();
            let job = fields.next()?.to_owned();
            let optional = |value: &str| (!value.is_empty()).then(|| value.to_owned());
            let service = optional(fields.next()?);
            let kind = optional(fields.next()?);
            let name = fields.next()?.trim_start_matches('/').to_owned();
            Some(RunningJob {
                id,
                job,
                service,
                kind,
                name,
            })
        })
        .collect()
}

/// A direct inspection distinguishes a daemon-confirmed absence from an unreadable container.
pub(crate) enum Seen {
    Present(Container),
    Absent { confirmed: bool },
    Unknown(Error),
}

pub(crate) fn inspect_one(id: &str) -> Seen {
    inspect_one_within(id, Duration::from_secs(READ_BOUND))
}

/// Keep the raw inspection for callers that need fields beyond `Container`, such as mounts.
pub(crate) fn inspect_container_output(id: &str, bound: Duration) -> Result<Option<Vec<u8>>> {
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        return match engine.inspect_container(id, bound) {
            Ok(Some(body)) => {
                let mut array = Vec::with_capacity(body.len() + 2);
                array.push(b'[');
                array.extend_from_slice(&body);
                array.push(b']');
                Ok(Some(array))
            }
            Ok(None) => {
                eprintln!("wrq: container {id} already gone");
                Ok(None)
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::TimedOut {
                    return Err(Error::Io(error));
                }
                let err = Error::Docker(format!("container inspect {id}: {error}"));
                if object_missing("container", id, &err) {
                    Ok(None)
                } else {
                    Err(err)
                }
            }
        };
    }
    let output = output(
        Command::new("docker").args(["container", "inspect", id]),
        bound,
    )
    .map_err(|error| Error::Docker(format!("docker container inspect {id}: {error}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        if [
            format!("Error: No such container: {id}"),
            format!("Error response from daemon: No such container: {id}"),
            // Podman forwards the lookup or state refresh error, including the requested ID.
            format!("Error response from daemon: no container with name or ID \"{id}\" found: no such container"),
            format!("Error response from daemon: no container with ID {id} found in database: no such container"),
            format!("Error response from daemon: container {id} does not exist in database: no such container"),
        ]
        .iter()
        .any(|missing| message.eq_ignore_ascii_case(missing))
        {
            eprintln!("wrq: container {id} already gone");
            return Ok(None);
        }
        return Err(Error::Docker(format!(
            "docker container inspect {id}: {message}"
        )));
    }
    Ok(Some(output.stdout))
}

pub(crate) fn inspect_one_within(id: &str, bound: Duration) -> Seen {
    let bytes = match inspect_container_output(id, bound) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Seen::Absent { confirmed: true },
        Err(error) => return Seen::Unknown(error),
    };
    match serde_json::from_slice::<Vec<Container>>(&bytes) {
        Ok(mut containers)
            if containers.len() == 1
                && containers
                    .first()
                    .is_some_and(|container| container.id == id) =>
        {
            Seen::Present(containers.remove(0))
        }
        Ok(_) => Seen::Unknown(Error::Docker(format!(
            "docker container inspect {id}: unexpected response"
        ))),
        Err(error) => Seen::Unknown(error.into()),
    }
}

pub(crate) fn inspect(ids: &[String]) -> Result<Vec<Container>> {
    inspect_with_context(ids, None)
}

pub(crate) fn inspect_with_context(
    ids: &[String],
    preparation: Option<&str>,
) -> Result<Vec<Container>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let engine = require_engine()?;
    let bound = Duration::from_secs(READ_BOUND);
    let mut containers = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(bytes) = engine.inspect_container(id, bound).map_err(|error| {
            if preparation.is_some() && io_timed_out(&error) {
                Error::Io(error)
            } else {
                Error::Docker(error.to_string())
            }
        })? {
            containers.push(serde_json::from_slice(&bytes)?);
        }
    }
    Ok(containers)
}

/// Take `name` for a compose project by creating a volume of that name. Docker answers a volume that
/// exists with that volume, whoever made it, so the claim is the caller's only when the volume's
/// `wrq.runner` and `wrq.job` labels are the caller's: `false` when the name is another job's. The
/// volume carries the job's labels, so the job's cleanup removes it with the rest of its resources.
/// (A network would do as well but takes an address from Docker's small pool.)
pub(crate) fn claim_name(job: &str, name: &str, labels: &[(&str, &str)]) -> Result<bool> {
    let mut args = words(&["volume", "create"]);
    for (key, value) in labels {
        args.extend(["--label".into(), format!("{key}={value}")]);
    }
    args.push(name.into());
    // A daemon that refuses an existing name is read by the labels as well; one that is down fails
    // the inspection too, and the creation's fault is the one returned.
    claimed(
        || {
            let creation_fault =
                match create_named_volume(job, &format!("docker volume create {name}"), &args) {
                    Err(error) if preparation_timed_out(&error) => return Err(error),
                    result => result.err(),
                };
            volume_labels(name, Some(job)).map_err(|error| match creation_fault {
                Some(fault) if !preparation_timed_out(&error) => fault,
                _ => error,
            })
        },
        labels,
    )
}

/// The claim from the labels `ask` finds on the name's volume. The owner may remove its volume
/// between creation and inspection; then the volume is created again, a few times at most.
/// A preparation timeout has already been retried at the call boundary; stop on that fault.
pub(crate) fn claimed(
    mut ask: impl FnMut() -> Result<serde_json::Value>,
    labels: &[(&str, &str)],
) -> Result<bool> {
    let mut asked = ask();
    for _ in 1..CLAIM_ATTEMPTS {
        if asked.is_ok() || asked.as_ref().is_err_and(preparation_timed_out) {
            break;
        }
        asked = ask();
    }
    let owner = asked?;
    let mine = |key: &str| labels.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    Ok(["wrq.runner", "wrq.job"]
        .into_iter()
        .all(|key| owner.get(key).and_then(serde_json::Value::as_str) == mine(key)))
}

pub(crate) fn volume_labels(name: &str, preparation: Option<&str>) -> Result<serde_json::Value> {
    let engine = require_engine()?;
    let label = format!("docker volume inspect {name}");
    let mut found = None;
    let result = preparation_output(preparation, &label, || {
        found = engine.inspect_volume(name, Duration::from_secs(READ_BOUND))?;
        Ok(ok_empty_output())
    });
    result.map_err(|error| {
        if preparation.is_some() && io_timed_out(&error) {
            Error::Io(error)
        } else {
            Error::Docker(format!("docker volume inspect {name}: {error}"))
        }
    })?;
    match found {
        Some(entry) => Ok(entry.get("Labels").cloned().unwrap_or_default()),
        None => Err(Error::Docker(format!(
            "docker volume inspect {name}: Error: no such volume"
        ))),
    }
}

/// An image's full id, references and inspected labels.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct ImageInfo {
    pub id: String,
    pub size: u64,
    pub created: Option<String>,
    pub repo_tags: Vec<String>,
    pub repo_digests: Vec<String>,
    pub labels: BTreeMap<String, String>,
}

impl ImageInfo {
    pub(crate) fn configured(&self, names: &[String]) -> bool {
        names.iter().any(|name| {
            let name = local_image_name(name);
            let id = self.id.trim_start_matches("sha256:");
            let prefix = name.trim_start_matches("sha256:");
            name == self.id
                || (prefix.len() >= 12
                    && prefix.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && id.starts_with(prefix))
                || self
                    .repo_digests
                    .iter()
                    .any(|digest| local_image_name(digest) == name)
                || self.repo_tags.iter().any(|tag| {
                    let tag = local_image_name(tag);
                    tag == name || tag.strip_suffix(":latest") == Some(name)
                })
        })
    }
}

pub(crate) fn local_image_name(name: &str) -> &str {
    name.strip_prefix("localhost/").unwrap_or(name)
}

/// Outcome of removing an image by id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageRemoval {
    Removed,
    NotFound,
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

fn engine_list_images(
    engine: Arc<dyn crate::engine::container_engine::ContainerEngine>,
    bound: Duration,
) -> Result<Vec<serde_json::Value>> {
    if inventory_stopped() {
        return Err(Error::Cancelled);
    }
    if let Some(stop) = INVENTORY_STOP.with_borrow(Clone::clone) {
        let progress = PROGRESS.with_borrow(Clone::clone);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(track_docker_progress(progress, || {
                engine.list_images(bound)
            }));
        });
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(res) => return res.map_err(|error| Error::Docker(error.to_string())),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::Docker("list_images thread disconnected".into()));
                }
            }
        }
    }
    engine
        .list_images(bound)
        .map_err(|error| Error::Docker(error.to_string()))
}

// Keep literal references as well: inventory can see a tag published after resolution.
fn list_by_labels_via_engine(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    kind: &str,
    required: &[(&str, &str)],
) -> Result<Vec<String>> {
    let bound = Duration::from_secs(READ_BOUND);
    let (items, id_key, labels_ptr) = match kind {
        "container" => (
            engine
                .list_containers(true, bound)
                .map_err(|error| Error::Docker(error.to_string()))?,
            "Id",
            "/Config/Labels",
        ),
        "volume" => (
            engine
                .list_volumes(bound)
                .map_err(|error| Error::Docker(error.to_string()))?,
            "Name",
            "/Labels",
        ),
        "network" => (
            engine
                .list_networks(bound)
                .map_err(|error| Error::Docker(error.to_string()))?,
            "Id",
            "/Labels",
        ),
        "image" => (
            match crate::engine::container_engine::active_engine() {
                Some(arc) => engine_list_images(arc, bound)?,
                None => engine
                    .list_images(bound)
                    .map_err(|error| Error::Docker(error.to_string()))?,
            },
            "Id",
            "/Config/Labels",
        ),
        _ => return Err(Error::Docker(format!("unsupported list kind: {kind}"))),
    };
    let mut out = Vec::new();
    for item in items {
        let labels = item
            .pointer(labels_ptr)
            .or_else(|| item.get("Labels"))
            .and_then(serde_json::Value::as_object);
        let matches = required.iter().all(|(k, v)| {
            labels
                .and_then(|map| map.get(*k))
                .and_then(serde_json::Value::as_str)
                == Some(*v)
        });
        if matches {
            if let Some(id) = item.get(id_key).and_then(serde_json::Value::as_str) {
                out.push(id.to_owned());
            }
        }
    }
    Ok(out)
}

pub(crate) fn configured_image_references(names: &[String]) -> Result<Vec<String>> {
    let mut protected = names.to_vec();
    protected.extend(inspect_images(names)?.into_iter().map(|image| image.id));
    Ok(protected)
}

pub(crate) fn inspect_images(references: &[String]) -> Result<Vec<ImageInfo>> {
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        let bound = Duration::from_secs(READ_BOUND);
        let mut raw = Vec::new();
        for reference in references {
            if let Some(found) = engine
                .inspect_image(reference, bound)
                .map_err(|error| Error::Docker(error.to_string()))?
            {
                raw.push(found);
            }
        }
        let json = serde_json::to_string(&raw).map_err(|error| Error::Docker(error.to_string()))?;
        return parse_image_inspection(&json)
            .map_err(|_invalid_json| Error::Docker("invalid image inspection JSON".into()));
    }
    inspect_inventory("image", references, |refs| {
        parse_image_inspection(&inventory_text("image", &[], refs)?)
            .map_err(|_invalid_json| Error::Docker("invalid image inspection JSON".into()))
    })
}

fn inventory_text(kind: &str, flags: &[&str], ids: &[String]) -> Result<String> {
    let out = output(
        Command::new("docker")
            .args([kind, "inspect"])
            .args(flags)
            .args(ids),
        Duration::from_secs(READ_BOUND),
    )
    .map_err(|error| Error::Docker(error.to_string()))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    if inventory_not_found(kind, &String::from_utf8_lossy(&out.stderr)) {
        return Err(Error::Docker(format!("no such {kind}")));
    }
    Err(Error::Docker(out.status.to_string()))
}

pub(crate) fn inspect_inventory<T>(
    kind: &str,
    ids: &[String],
    mut inspect: impl FnMut(&[String]) -> Result<Vec<T>>,
) -> Result<Vec<T>> {
    let batches = ids.chunks(INVENTORY_BATCH.get().get());
    let total = batches.len();
    let mut records = Vec::new();
    for (index, batch) in (1..=total).zip(batches) {
        INVENTORY_PROGRESS.with_borrow(|progress| {
            if let Some(progress) = progress {
                let _sent = progress.send((index, total));
            }
        });
        records.extend(inspect_batch(kind, batch, &mut inspect).map_err(|error| {
            Error::Docker(format!(
                "docker {kind} inspect batch {index} of {total} (first ID {}): {error}",
                batch.first().expect("nonempty inspection batch")
            ))
        })?);
    }
    Ok(records)
}

fn inspect_batch<T>(
    kind: &str,
    ids: &[String],
    inspect: &mut impl FnMut(&[String]) -> Result<Vec<T>>,
) -> Result<Vec<T>> {
    match inspect(ids).or_else(|_| inspect(ids)) {
        Ok(records) => Ok(records),
        Err(Error::Docker(message)) if inventory_not_found(kind, &message) => {
            // Engines need not return usable partial output for a vanished id. Split only
            // failed batches; reaching a single missing id preserves the old skip rule.
            if ids.len() > 1 {
                let (left, right) = ids.split_at(ids.len() / 2);
                let mut records = inspect_batch(kind, left, inspect)?;
                records.extend(inspect_batch(kind, right, inspect)?);
                Ok(records)
            } else {
                if let Some(id) = ids.first() {
                    eprintln!("wrq: {kind} {id} already gone");
                }
                Ok(Vec::new())
            }
        }
        Err(error) => Err(error),
    }
}

fn inventory_not_found(kind: &str, message: &str) -> bool {
    if kind == "image" {
        image_not_found(message)
    } else {
        message.to_lowercase().contains("no such container")
    }
}

pub(crate) fn object_missing(kind: &str, id: &str, error: &Error) -> bool {
    let Error::Docker(message) = error else {
        return false;
    };
    let message = message.to_ascii_lowercase();
    let id_lower = id.to_ascii_lowercase();
    let missing = message.contains(&format!("no such {kind}"))
        || (kind == "image" && image_not_found(&message))
        || (kind == "network" && message.contains(&format!("network {id_lower} not found")));
    if missing {
        eprintln!("wrq: {kind} {id} already gone: {}", message.trim());
    }
    missing
}

// These daemon replies reject removal synchronously. Unknown errors (including a CLI
// timeout) do not establish that the daemon is done with this reusable name.
pub(crate) fn volume_in_use(name: &str, error: &Error) -> bool {
    let Error::Docker(message) = error else {
        return false;
    };
    message.contains(&format!("remove {name}: volume is in use - ["))
        || message.contains(&format!(
            "volume {name} is being used by the following container(s):"
        ))
}

pub(crate) fn image_not_found(message: &str) -> bool {
    let message = message.to_lowercase();
    message.contains("no such image") || message.contains("image not known")
}

pub(crate) fn parse_image_inspection(output: &str) -> Result<Vec<ImageInfo>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Created {
        Text(String),
        Epoch(i64),
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Record {
        id: String,
        #[serde(default)]
        size: u64,
        #[serde(default)]
        created: Option<Created>,
        repo_tags: Option<Vec<String>>,
        #[serde(default)]
        repo_digests: Option<Vec<String>>,
        #[serde(default)]
        labels: Option<BTreeMap<String, String>>,
        #[serde(default)]
        config: Option<Config>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Config {
        labels: Option<BTreeMap<String, String>>,
    }
    let records: Vec<Record> = serde_json::from_str(output)?;
    Ok(records
        .into_iter()
        .map(|r| {
            let created = r.created.map(|c| match c {
                Created::Text(s) => s,
                Created::Epoch(secs) => chrono::DateTime::from_timestamp(secs, 0)
                    .map_or_else(|| secs.to_string(), |dt| dt.to_rfc3339()),
            });
            let labels = r
                .config
                .and_then(|c| c.labels)
                .or(r.labels)
                .unwrap_or_default();
            ImageInfo {
                id: r.id,
                size: r.size,
                created,
                repo_tags: r
                    .repo_tags
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|tag| tag != "<none>:<none>")
                    .collect(),
                repo_digests: r.repo_digests.unwrap_or_default(),
                labels,
            }
        })
        .collect())
}

pub(crate) fn container_image_references<'a>(
    lines: impl Iterator<Item = &'a str>,
    resolve: impl FnOnce(&[String]) -> Result<Vec<String>>,
) -> Result<BTreeSet<String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Record {
        #[serde(default)]
        image: Option<String>,
        #[serde(default, rename = "ImageID")]
        image_id: Option<String>,
        #[serde(default)]
        config: Option<Config>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Config {
        #[serde(default)]
        image: Option<String>,
    }
    let mut used = BTreeSet::new();
    let mut names = BTreeSet::new();
    for line in lines {
        let record: Record = serde_json::from_str(line)?;
        if let Some(image_id) = record.image_id.filter(|s| !s.is_empty()) {
            used.insert(image_id);
        }
        if let Some(image) = record.image.filter(|s| !s.is_empty()) {
            if !image.starts_with("sha256:") {
                names.insert(image.clone());
            }
            used.insert(image);
        }
        if let Some(image) = record
            .config
            .and_then(|c| c.image)
            .filter(|s| !s.is_empty())
        {
            names.insert(image);
        }
    }
    let names: Vec<_> = names.into_iter().collect();
    used.extend(resolve(&names)?);
    used.extend(names);
    Ok(used)
}

#[cfg(test)]
pub(crate) fn parse_container_images(output: &str) -> Result<BTreeSet<String>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Record {
        image: String,
    }
    output
        .lines()
        .map(|line| {
            serde_json::from_str::<Record>(line)
                .map(|record| record.image)
                .map_err(Into::into)
        })
        .collect()
}

/// The labels of an inspected object, an image's `wrq.image.` labels under the names a container's
/// carry. `Null` when it has none.
pub(crate) fn labels_of(kind: &str, inspected: &serde_json::Value) -> serde_json::Value {
    let labels = if kind == "container" || kind == "image" {
        inspected.pointer("/0/Config/Labels")
    } else {
        inspected.pointer("/0/Labels")
    };
    match labels {
        Some(labels) if kind == "image" => serde_json::json!({
            "wrq.job": labels["wrq.image.job"],
            "wrq.created": labels["wrq.image.created"],
            "wrq.host": labels["wrq.image.host"],
            "wrq.runner": labels["wrq.image.runner"]
        }),
        Some(labels) => labels.clone(),
        None => serde_json::Value::Null,
    }
}

/// The objects of `kind` that this runner owns, with their labels: those the listing named whose own
/// inspected labels carry this runner's id and host (and, with a `job`, that job). A listing is not
/// trusted, and an object with no wrq label at all, another runner's or a legacy one without an id is
/// never in the result, so nothing here is removed, stopped or read by a name pattern or the host alone.
pub(crate) fn owned_objects(
    daemon: &dyn Docker,
    kind: &str,
    instance: &str,
    host: &str,
    job: Option<&str>,
) -> Result<Vec<(String, serde_json::Value)>> {
    let mut objects = Vec::new();
    for id in daemon.list_runner(kind, instance, job)? {
        let Some(labels) = inspected_labels(daemon, kind, &id)? else {
            continue;
        };
        if owned(Some(&labels), instance, host)
            && job.is_none_or(|job| labels.get("wrq.job").is_some_and(|value| value == job))
        {
            objects.push((id, labels));
        }
    }
    Ok(objects)
}

/// The labels of an object as it is now; none when it is gone between a listing and this inspect, so
/// not there to act on.
pub(crate) fn inspected_labels(
    daemon: &dyn Docker,
    kind: &str,
    id: &str,
) -> Result<Option<serde_json::Value>> {
    match daemon.inspect(kind, id) {
        Ok(inspected) => Ok(Some(labels_of(kind, &inspected))),
        Err(error) if object_missing(kind, id, &error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The ids of the objects of `kind` that a job's own processes made: those whose inspected labels say
/// `wrq.managed=true` and `wrq.ci.run=<job>`, the CI shim's label on whatever a test creates (the CI
/// recipes run under their wrq job id). They carry the labels of the test's runner, not of the job's,
/// so [`owned_objects`] never finds them. The job id is unique per submission, so the label is
/// ownership. A declared persistent volume is never in the result.
pub(crate) fn made_by_job(daemon: &dyn Docker, kind: &str, job: &str) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for id in daemon.list_label(kind, "wrq.ci.run", job)? {
        let Some(labels) = inspected_labels(daemon, kind, &id)? else {
            continue;
        };
        if job_made(&labels, job) {
            ids.push(id);
        }
    }
    Ok(ids)
}

pub(crate) fn job_made(labels: &serde_json::Value, job: &str) -> bool {
    let has = |key: &str, value: &str| labels.get(key).is_some_and(|label| label == value);
    has("wrq.ci.run", job) && has("wrq.managed", "true") && !has("wrq.persistent", "true")
}

/// The ids of [`owned_objects`].
pub(crate) fn owned_ids(
    daemon: &dyn Docker,
    kind: &str,
    instance: &str,
    host: &str,
    job: Option<&str>,
) -> Result<Vec<String>> {
    let objects = owned_objects(daemon, kind, instance, host, job)?;
    Ok(objects.into_iter().map(|(id, _)| id).collect())
}

/// Images keep their labels apart from the containers built from them.
fn label_prefix(kind: &str) -> &'static str {
    if kind == "image" {
        "wrq.image"
    } else {
        "wrq"
    }
}

fn ls(kind: &str, filters: &[String]) -> Result<Vec<String>> {
    let mut args = words(&[kind, "ls", "--quiet"]);
    for filter in filters {
        args.extend(words(&["--filter"]));
        args.push(filter.clone());
    }
    if kind == "container" {
        args.push("--all".into());
        args.push("--no-trunc".into());
    }
    if kind == "image" && !filters.is_empty() {
        args.push("--all".into());
    }
    if matches!(kind, "image" | "network") {
        args.push("--no-trunc".into());
    }
    let seconds = if cfg!(debug_assertions) && kind == "image" {
        std::env::var("WRQ_TEST_IMAGE_LIST_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(READ_BOUND)
    } else {
        READ_BOUND
    };
    let mut ids: Vec<String> = text_within(seconds, &args)?
        .lines()
        .map(str::to_owned)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

pub(crate) fn remove(kind: &str, id: &str) -> Result<()> {
    let mut args = words(&[kind, "rm"]);
    if kind == "container" {
        args.extend(words(&["--force", "--volumes"]));
    } else if kind == "image" {
        // Removing a child must not implicitly prune a configured parent.
        args.push("--no-prune".into());
    }
    args.push(id.into());
    command(&args)?;
    Ok(())
}

pub(crate) fn remove_image(id: &str, claims: &crate::Claims) -> Result<bool> {
    let engine = require_engine()?;
    remove_unused_image(id, || {
        Ok(claims
            .with_sweep_removal(id, || {
                match engine.delete_image(id, Duration::from_secs(READ_BOUND)) {
                    Ok(_) => Ok(true),
                    Err(error) => {
                        let err = Error::Docker(error.to_string());
                        if object_missing("image", id, &err) {
                            Ok(true)
                        } else {
                            image_removal_error(err)
                        }
                    }
                }
            })?
            .unwrap_or(false))
    })
}

fn remove_unused_image_via_engine(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    id: &str,
    remove: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    let bound = Duration::from_secs(READ_BOUND);
    let Some(image) = engine
        .inspect_image(id, bound)
        .map_err(|error| Error::Docker(error.to_string()))?
    else {
        return Ok(true);
    };
    if image
        .get("RepoTags")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|tags| tags.len() > 1)
    {
        return Ok(false);
    }
    let img_id = image
        .get("Id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(id);
    let containers = engine
        .list_containers(true, bound)
        .map_err(|error| Error::Docker(error.to_string()))?;
    let tags: Vec<&str> = image
        .get("RepoTags")
        .and_then(serde_json::Value::as_array)
        .map(|arr| arr.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    let in_use = containers.iter().any(|c| {
        c.get("ImageID").and_then(serde_json::Value::as_str) == Some(img_id)
            || c.get("Image").and_then(serde_json::Value::as_str) == Some(img_id)
            || c.get("Image")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|img| img == id || tags.contains(&img))
            || c.pointer("/Config/Image")
                .and_then(serde_json::Value::as_str)
                == Some(id)
    });
    if in_use {
        return Ok(false);
    }
    remove()
}

pub(crate) fn remove_unused_image(id: &str, remove: impl FnOnce() -> Result<bool>) -> Result<bool> {
    let engine = require_engine()?;
    remove_unused_image_via_engine(engine.as_ref(), id, remove)
}

pub(crate) fn image_removal_refused(error: &Error) -> bool {
    matches!(error, Error::Docker(message) if message.contains("dependent child images")
        || message.contains("image is in use by a container")
        || (message.contains("conflict: unable to delete")
            && (message.contains("image is being used by running container ")
                || message.contains("image is being used by stopped container ")))
        || message.contains("referenced in multiple repositories")
        || message.contains("by ID with more than one tag")
        || message.contains("by digest with more than one tag"))
}

pub(crate) fn image_removal_error(error: Error) -> Result<bool> {
    if image_removal_refused(&error) {
        Ok(false)
    } else {
        Err(error)
    }
}

//! Filtering of a stopped model check's state archive.
use std::{
    io::{self, Read},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

#[cfg(test)]
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
};

#[cfg(test)]
pub(crate) fn pointer_is_legacy(pointer: &[u8]) -> io::Result<bool> {
    let pointer: serde_json::Value = serde_json::from_slice(pointer)?;
    match pointer.get("format") {
        None => Ok(true),
        Some(value) if value.as_u64() == Some(2) => Ok(false),
        Some(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported snapshot format",
        )),
    }
}

#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct Selection {
    pub confirmed: Option<PathBuf>,
    pub published: Option<PathBuf>,
    pub preserve_everything: bool,
}

#[cfg(test)]
impl Selection {
    pub(crate) fn preserve_all() -> Self {
        Self {
            preserve_everything: true,
            ..Self::default()
        }
    }

    pub(crate) fn keep(&self, path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix("state") else {
            return false;
        };
        if relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return false;
        }
        if self.preserve_everything {
            return true;
        }
        let mut parts = relative.components();
        let Some(Component::Normal(first)) = parts.next() else {
            return true;
        };
        if first == "scratch" {
            return [&self.confirmed, &self.published]
                .into_iter()
                .flatten()
                .any(|chosen| {
                    chosen.starts_with("scratch")
                        && (relative.starts_with(chosen) || chosen.starts_with(relative))
                });
        }
        let first = first.to_string_lossy();
        if first == "snapshot.new" {
            return false;
        }
        if first.starts_with("snapshot-") {
            let generation = Path::new(first.as_ref());
            return [&self.confirmed, &self.published]
                .into_iter()
                .flatten()
                .any(|chosen| chosen == generation);
        }
        true
    }
}

#[cfg(test)]
struct DeadlineReader<R> {
    input: R,
    deadline: Instant,
}

#[cfg(test)]
impl<R: Read> Read for DeadlineReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if Instant::now() >= self.deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "state archive deadline reached",
            ));
        }
        self.input.read(buffer)
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct LegacyIndex {
    sources: BTreeMap<PathBuf, Vec<PathBuf>>,
    links: BTreeMap<PathBuf, PathBuf>,
}

/// Index hard links without retaining file data or writing anything.
#[cfg(test)]
pub(crate) fn index_legacy<R: Read>(
    input: R,
    selection: &Selection,
    deadline: Instant,
) -> io::Result<LegacyIndex> {
    let mut archive = tar::Archive::new(DeadlineReader { input, deadline });
    let mut all_links = BTreeMap::new();
    let mut selected_links = BTreeMap::new();
    for entry in archive.entries()? {
        let entry = entry?;
        if !entry.header().entry_type().is_hard_link() {
            continue;
        }
        let path = entry.path()?.into_owned();
        let selected = selection.keep(&path);
        let Some(target) = entry.link_name()? else {
            if selected {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "hard link has no target",
                ));
            }
            continue;
        };
        let target = target.into_owned();
        if selected {
            if !safe_archive_path(&path) || !safe_archive_path(&target) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unsafe hard link",
                ));
            }
            selected_links.insert(path.clone(), target.clone());
        }
        if safe_archive_path(&path) {
            all_links.insert(path, target);
        }
    }
    let mut sources: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for (destination, target) in &selected_links {
        let mut source = target;
        let mut visited = BTreeSet::new();
        while let Some(next) = all_links.get(source) {
            if !safe_archive_path(next) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unsafe hard-link target",
                ));
            }
            if !visited.insert(source.clone()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "hard-link cycle",
                ));
            }
            source = next;
        }
        sources
            .entry(source.clone())
            .or_default()
            .push(destination.clone());
    }
    Ok(LegacyIndex {
        sources,
        links: selected_links,
    })
}

#[cfg(test)]
fn safe_archive_path(path: &Path) -> bool {
    path.starts_with("state")
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

/// Copy a state archive without buffering it in memory, with a deadline shared by Docker and extraction.
#[cfg(test)]
pub(crate) fn copy_state(source: &str, output: &Path, cap: u64, bound: Duration) -> io::Result<()> {
    copy_selected(source, output, Selection::preserve_all(), None, cap, bound)
}

#[cfg(test)]
pub(crate) fn copy_selected(
    source: &str,
    output: &Path,
    selection: Selection,
    pointer: Option<&[u8]>,
    cap: u64,
    bound: Duration,
) -> io::Result<()> {
    let start = Instant::now();
    let deadline = start
        .checked_add(bound)
        .ok_or_else(|| io::Error::other("state copy deadline overflow"))?;
    let legacy = !selection.preserve_everything
        && pointer.map(pointer_is_legacy).transpose()?.unwrap_or(true);
    let index = if legacy {
        let scan_deadline = start
            .checked_add(bound / 3)
            .ok_or_else(|| io::Error::other("state copy deadline overflow"))?;
        let selected = selection.clone();
        run_stream(source, scan_deadline, move |stdout, deadline| {
            index_legacy(stdout, &selected, deadline)
        })?
    } else {
        LegacyIndex::default()
    };
    let target = output.to_owned();
    run_stream(source, deadline, move |stdout, deadline| {
        if legacy {
            filter_indexed(stdout, &target, &selection, &index, cap, deadline)
        } else {
            filter(stdout, &target, &selection, cap, deadline)
        }
    })?;
    Ok(())
}

pub(crate) fn run_stream<T: Send + 'static>(
    source: &str,
    deadline: Instant,
    process: impl FnOnce(Box<dyn Read + Send>, Instant) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        if let Some((container, path)) = source.split_once(':') {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let reader = engine
                .copy_from_container_stream(container, path, remaining)
                .map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("docker cp {source} exited 1: {error}"),
                    )
                })?;
            let result = process(reader, deadline);
            #[cfg(test)]
            if let Err(ref error) = result {
                if error.kind() == io::ErrorKind::FileTooLarge
                    && crate::bounded::FORCE_UNREAPED.with(std::cell::Cell::get)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        crate::bounded::OverLimit { unreaped: true },
                    ));
                }
            }
            return result;
        }
    }
    run_command(&["cp", source, "-"], deadline, move |stdout, dl| {
        process(Box::new(stdout), dl)
    })
}

pub(crate) fn run_command<T: Send + 'static>(
    args: &[&str],
    deadline: Instant,
    process: impl FnOnce(std::process::ChildStdout, Instant) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let mut child = Command::new("docker")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing Docker output"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing Docker diagnostics"))?;
    let (send, receive) = mpsc::channel();
    crate::spawn_named("archive-stdout", move || {
        let result = process(stdout, deadline);
        let _sent = send.send(result);
    });
    let (error_send, error_receive) = mpsc::channel();
    crate::spawn_named("archive-stderr", move || {
        let mut stderr = stderr;
        let mut bytes = Vec::new();
        let result = stderr
            .by_ref()
            .take(64 * 1024)
            .read_to_end(&mut bytes)
            .and_then(|_| io::copy(&mut stderr, &mut io::sink()));
        let _sent = error_send.send(result.map(|_| bytes));
    });
    let result = receive.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    let (result, reader_finished) = match result {
        Ok(result) => (result, true),
        Err(mpsc::RecvTimeoutError::Timeout) => (
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "state archive copy timed out",
            )),
            false,
        ),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            (Err(io::Error::other("state archive reader stopped")), true)
        }
    };
    let value = match result {
        Ok(value) => value,
        Err(error) => {
            let _killed = child.kill();
            let reap_started = Instant::now();
            let reap_bound = Duration::from_secs(2);
            let reaped = crate::bounded::wait_for_reap(reap_bound, || {
                child.try_wait().map(|status| status.is_some())
            })
            .unwrap_or(false);
            #[cfg(test)]
            let reaped = reaped && !crate::bounded::FORCE_UNREAPED.with(std::cell::Cell::get);
            let reader_finished = reader_finished
                || receive
                    .recv_timeout(reap_bound.saturating_sub(reap_started.elapsed()))
                    .is_ok();
            if !reaped {
                crate::spawn_named("child-reap", move || child.wait());
            }
            if !(reaped && reader_finished) {
                return if error.kind() == io::ErrorKind::FileTooLarge {
                    Err(io::Error::new(
                        io::ErrorKind::FileTooLarge,
                        crate::bounded::OverLimit { unreaped: true },
                    ))
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        crate::bounded::Unreaped,
                    ))
                };
            }
            return Err(error);
        }
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    let reaped = crate::bounded::wait_for_reap(remaining, || {
        child.try_wait().map(|status| status.is_some())
    })
    .unwrap_or(false);
    if !reaped {
        let _killed = child.kill();
        crate::spawn_named("child-reap", move || child.wait());
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            crate::bounded::Unreaped,
        ));
    }
    let status = child.wait()?;
    if !status.success() {
        let error = error_receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "Docker diagnostics timed out")
            })??;
        let command = args.strip_suffix(&["-"]).unwrap_or(args).join(" ");
        let code = status
            .code()
            .map_or_else(|| status.to_string(), |code| code.to_string());
        let detail = String::from_utf8_lossy(&error);
        let detail = if detail.trim().is_empty() {
            "no output"
        } else {
            detail.trim()
        };
        return Err(io::Error::other(format!(
            "docker {command} exited {code}: {detail}"
        )));
    }
    Ok(value)
}

#[cfg(test)]
pub(crate) fn filter<R: Read>(
    input: R,
    target: &Path,
    selection: &Selection,
    cap: u64,
    deadline: Instant,
) -> io::Result<u64> {
    filter_indexed(
        input,
        target,
        selection,
        &LegacyIndex::default(),
        cap,
        deadline,
    )
}

#[cfg(test)]
pub(crate) fn filter_indexed<R: Read>(
    input: R,
    target: &Path,
    selection: &Selection,
    index: &LegacyIndex,
    cap: u64,
    deadline: Instant,
) -> io::Result<u64> {
    let mut archive = tar::Archive::new(DeadlineReader { input, deadline });
    let mut sources = index.sources.clone();
    let mut links = index.links.clone();
    let mut written = 0_u64;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if let Some(expected) = links.remove(&path) {
            if !entry.header().entry_type().is_hard_link()
                || entry.link_name()?.as_deref() != Some(expected.as_path())
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "checkpoint hard link changed between passes",
                ));
            }
            continue;
        }
        if let Some(mut destinations) = sources.remove(&path) {
            if !entry.header().entry_type().is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "hard-link source is not a file",
                ));
            }
            if selection.keep(&path) && !destinations.contains(&path) {
                destinations.push(path);
            }
            for _ in &destinations {
                written = add_size(written, entry.size(), cap)?;
            }
            materialize(&mut entry, target, &destinations)?;
        } else if selection.keep(&path) {
            let size = if entry.header().entry_type().is_hard_link() {
                let link = entry.link_name()?.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "hard link has no target")
                })?;
                hardlink_size(target, &link)?
            } else {
                entry.size()
            };
            written = add_size(written, size, cap)?;
            // Normalized paths only; unpack_in also refuses symlink traversal.
            let _unpacked = entry.unpack_in(target)?;
        }
    }
    if !sources.is_empty() || !links.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "checkpoint hard-link source is missing",
        ));
    }
    Ok(written)
}

#[cfg(test)]
#[expect(
    clippy::indexing_slicing,
    reason = "Read returns at most the buffer length"
)]
pub(crate) fn materialize<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    root: &Path,
    destinations: &[PathBuf],
) -> io::Result<()> {
    let mut files = Vec::new();
    let mode = entry.header().mode()? & 0o777;
    for path in destinations {
        if !safe_archive_path(path) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsafe checkpoint path",
            ));
        }
        let mut parent = root.to_path_buf();
        let parent_path = path.parent().unwrap_or(Path::new(""));
        for part in parent_path.components() {
            parent.push(part.as_os_str());
            match fs::symlink_metadata(&parent) {
                Ok(metadata) if metadata.is_dir() => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&parent)?,
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "checkpoint parent is not a directory",
                    ))
                }
                Err(error) => return Err(error),
            }
        }
        files.push(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(root.join(path))?,
        );
    }
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        let count = entry.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        for file in &mut files {
            file.write_all(&buffer[..count])?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn hardlink_size(root: &Path, source: &Path) -> io::Result<u64> {
    if !safe_archive_path(source) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe hard-link target",
        ));
    }
    let path = root.join(source);
    if !fs::canonicalize(&path)?.starts_with(fs::canonicalize(root)?) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "hard-link target escapes state",
        ));
    }
    let metadata = fs::symlink_metadata(path)?;
    Ok(if metadata.is_file() {
        metadata.len()
    } else {
        0
    })
}

pub(crate) fn add_size(written: u64, size: u64, cap: u64) -> io::Result<u64> {
    let sum = written
        .checked_add(size)
        .ok_or_else(|| io::Error::new(io::ErrorKind::FileTooLarge, "state archive exceeds cap"))?;
    if sum > cap {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            "state archive exceeds cap",
        ));
    }
    Ok(sum)
}

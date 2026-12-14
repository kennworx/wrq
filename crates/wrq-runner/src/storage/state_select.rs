//! Bounded copies of selected model-check state from a stopped container.
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

pub(crate) fn missing(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::NotFound {
        return true;
    }
    let text = error.to_string();
    (text.starts_with("docker cp ") || text.starts_with("docker cp: "))
        && (text.contains("Could not find the file")
            || text.to_lowercase().contains("no such file or directory"))
}

fn validate_archive_path(path: &Path, name: &str) -> io::Result<()> {
    if !path.starts_with(name)
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe state archive path",
        ));
    }
    Ok(())
}

pub(crate) fn extract<R: Read>(
    mut input: R,
    parent: &Path,
    name: &str,
    cap: u64,
) -> io::Result<u64> {
    let mut count = 0;
    for entry in tar::Archive::new(&mut input).entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        validate_archive_path(&path, name)?;
        let size = if entry.header().entry_type().is_hard_link() {
            selected_link_size(&entry, parent, name)?
        } else {
            entry.size()
        };
        count = crate::state_archive::add_size(count, size, cap)?;
        let _unpacked = entry.unpack_in(parent)?;
    }
    // The tar reader stops at the end marker. Keep the pipe open for the producer's
    // trailing padding; run_stream bounds the drain by the same copy deadline.
    io::copy(&mut input, &mut io::sink())?;
    Ok(count)
}

fn selected_link_size<R: Read>(
    entry: &tar::Entry<'_, R>,
    parent: &Path,
    name: &str,
) -> io::Result<u64> {
    let link = entry
        .link_name()?
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing link target"))?;
    if !link.starts_with(name)
        || link
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe link target",
        ));
    }
    let target = parent.join(link);
    if !fs::canonicalize(&target)?.starts_with(fs::canonicalize(parent)?) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "link target escapes state",
        ));
    }
    Ok(fs::metadata(target)?.len())
}

#[cfg(test)]
pub(crate) fn fetch(
    source: &str,
    state: &Path,
    relative: &str,
    deadline: Instant,
    left: &mut u64,
) -> io::Result<bool> {
    fetch_with_delays(source, state, relative, deadline, left, [Duration::ZERO; 2])
}

fn fetch_with_delays(
    source: &str,
    state: &Path,
    relative: &str,
    deadline: Instant,
    left: &mut u64,
    delays: [Duration; 2],
) -> io::Result<bool> {
    let path = Path::new(relative);
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsafe selected path",
        ));
    }
    let parent = state.join(path.parent().unwrap_or(Path::new("")));
    fs::create_dir_all(&parent)?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid selected path"))?
        .to_owned();
    // Docker archives only this subtree: hard links within it remain links, while
    // links to files outside it are archived as regular files.
    let source = format!("{source}/{relative}");
    let cap = *left;
    for attempt in 1..=3 {
        let temporary = tempfile::tempdir_in(&parent)?;
        let target = temporary.path().to_owned();
        let entry_name = name.clone();
        let result = crate::state_archive::run_stream(&source, deadline, move |stdout, _| {
            extract(stdout, &target, &entry_name, cap)
        });
        if result.as_ref().is_err_and(unreaped) {
            let _kept = temporary.keep();
            return result.map(|_| false);
        }
        match result {
            Ok(count) => {
                fs::rename(temporary.path().join(&name), parent.join(&name))?;
                *left -= count;
                return Ok(true);
            }
            // A definite missing path is final, including legacy facts: only silent faults retry.
            Err(error) if missing(&error) => {
                if relative == "facts.json" {
                    let text = error.to_string();
                    let (prefix, detail) = text.split_once(": ").unwrap_or((&text, "no output"));
                    fs::write(
                        state.join(".facts-copy-error"),
                        format!("{prefix} after 1 attempt: {detail}"),
                    )?;
                }
                return Ok(false);
            }
            Err(error) if error.to_string().starts_with("docker cp ") => {
                if attempt == 3 {
                    let text = error.to_string();
                    let (prefix, detail) = text.split_once(": ").unwrap_or((&text, "no output"));
                    return Err(io::Error::other(format!(
                        "{prefix} after {attempt} attempts: {detail}"
                    )));
                }
                let wait = if attempt == 1 { delays[0] } else { delays[1] };
                if deadline.saturating_duration_since(Instant::now()) <= wait {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "state archive copy timed out",
                    ));
                }
                std::thread::sleep(wait);
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("three attempts return a result")
}

pub(crate) fn scan_diff_reader(reader: impl io::BufRead, prefix: &str) -> io::Result<PathBuf> {
    let mut best: Option<(u8, PathBuf)> = None;
    for line in reader.lines() {
        let line = line?;
        if !(line.starts_with("A ") || line.starts_with("C ")) {
            continue;
        }
        let Some(candidate) = line
            .get(2..)
            .and_then(|rest| rest.strip_prefix(prefix))
            .and_then(discovery_candidate)
        else {
            continue;
        };
        if best.as_ref().is_none_or(|cur| candidate < *cur) {
            best = Some(candidate);
        }
    }
    best.map(|(_, path)| path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no recoverable state"))
}

pub(crate) fn discover(source: &str, deadline: Instant) -> io::Result<PathBuf> {
    let (container, root) = source
        .split_once(':')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid container source"))?;
    let prefix = format!("{root}/");
    if let Some(engine) = crate::engine::container_engine::active_engine() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let bytes = engine.container_diff(container, remaining)?;
        return scan_diff_reader(io::Cursor::new(bytes), &prefix);
    }
    crate::state_archive::run_command(&["diff", container], deadline, move |stdout, _| {
        scan_diff_reader(io::BufReader::new(stdout), &prefix)
    })
}

fn discovery_candidate(path: &str) -> Option<(u8, PathBuf)> {
    let parts: Vec<_> = Path::new(path).components().collect();
    if parts.iter().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    match parts.as_slice() {
        [Component::Normal(s), Component::Normal(c), Component::Normal(m)]
            if *s == "scratch" && *c == "checkpoint" && *m == "MANIFEST" =>
        {
            Some((0, "scratch/checkpoint".into()))
        }
        [Component::Normal(s), Component::Normal(run), Component::Normal(q)]
            if *s == "scratch" && *q == "queue.chkpt" =>
        {
            Some((1, Path::new("scratch").join(run)))
        }
        [Component::Normal(r), Component::Normal(c), Component::Normal(m)]
            if *r == "recover" && *c == "checkpoint" && *m == "MANIFEST" =>
        {
            Some((2, "recover".into()))
        }
        [Component::Normal(r), Component::Normal(q)] if *r == "recover" && *q == "queue.chkpt" => {
            Some((2, "recover".into()))
        }
        _ => None,
    }
}

/// Copy selected state, discovering legacy checkpoints when records are absent.
/// If none is recoverable, publish the small files before reporting that fact; all other copy
/// errors leave the staged files unpublished (unless an unreaped process still holds them).
#[cfg(test)]
pub(crate) fn copy(source: &str, output: &Path, cap: u64, bound: Duration) -> io::Result<()> {
    copy_with_delays(source, output, cap, bound, [Duration::ZERO; 2])
}

pub(crate) fn copy_with_delays(
    source: &str,
    output: &Path,
    cap: u64,
    bound: Duration,
    delays: [Duration; 2],
) -> io::Result<()> {
    let deadline = Instant::now()
        .checked_add(bound)
        .ok_or_else(|| io::Error::other("state copy deadline overflow"))?;
    let before = inspect_stopped(source, deadline)?;
    let staging = staging(output)?;
    let result = copy_staged(
        source,
        output,
        staging.path(),
        cap,
        deadline,
        delays,
        &before,
    );
    if let Err(error) = &result {
        if unreaped(error) {
            let _kept = staging.keep();
        } else if let Ok(bytes) = fs::read(staging.path().join("state/facts.json")) {
            if serde_json::from_slice::<crate::ExecFacts>(&bytes).is_ok() {
                ensure_unchanged(source, deadline, &before)?;
                let state = output.join("state");
                fs::create_dir_all(&state)?;
                fs::write(state.join("facts.json"), bytes)?;
            }
        }
    }
    result
}

fn unreaped(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|cause| {
        cause.is::<crate::bounded::Unreaped>()
            || cause
                .downcast_ref::<crate::bounded::OverLimit>()
                .is_some_and(|limit| limit.unreaped)
    })
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct ContainerState {
    running: bool,
    started_at: String,
    finished_at: String,
}

pub(crate) fn inspect_stopped(source: &str, deadline: Instant) -> io::Result<ContainerState> {
    let (container, _) = source
        .split_once(':')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid container source"))?;
    let engine = crate::engine::container_engine::active_engine()
        .ok_or_else(|| io::Error::other("no container engine socket available"))?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    let bytes = engine
        .inspect_container(container, remaining)?
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {container}"),
            )
        })?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    let state = value
        .get("State")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing container state"))?;
    let state = serde_json::from_value::<ContainerState>(state.clone()).map_err(io::Error::from)?;
    if state.running {
        return Err(io::Error::other(format!(
            "state transfer {source}: container is running: {state:?}"
        )));
    }
    Ok(state)
}

fn ensure_unchanged(source: &str, deadline: Instant, before: &ContainerState) -> io::Result<()> {
    let after = inspect_stopped(source, deadline).map_err(|error| {
        io::Error::other(format!(
            "state transfer {source}: before {before:?}, after inspection failed: {error}"
        ))
    })?;
    if before != &after {
        return Err(io::Error::other(format!(
            "state transfer {source}: container changed: before {before:?}, after {after:?}"
        )));
    }
    Ok(())
}

fn copy_staged(
    source: &str,
    output: &Path,
    staging: &Path,
    cap: u64,
    deadline: Instant,
    delays: [Duration; 2],
    before: &ContainerState,
) -> io::Result<()> {
    let state = staging.join("state");
    let mut left = cap;
    let (has_pointer, has_tlc_pointer, has_facts) =
        fetch_records(source, &state, deadline, &mut left, delays)?;
    let (discovered, no_recoverable) = if !has_pointer && !has_tlc_pointer && !has_facts {
        match discover(source, deadline) {
            Ok(path) => (Some(path), None),
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && error.to_string() == "no recoverable state" =>
            {
                (None, Some(error))
            }
            Err(error) => return Err(error),
        }
    } else {
        (None, None)
    };
    let mut chosen = BTreeSet::<PathBuf>::new();
    chosen.extend(discovered);
    if has_tlc_pointer {
        chosen.extend(published(&state, "tlc-snapshot.json")?);
    } else {
        if has_pointer {
            chosen.extend(published(&state, "snapshot.json")?);
        }
        if has_facts {
            chosen.extend(confirmed(&state)?);
        }
    }
    transfer(source, &state, chosen, deadline, &mut left, delays)?;
    fs::create_dir_all(state.join("scratch"))?;
    ensure_unchanged(source, deadline, before)?;
    fs::rename(&state, output.join("state"))?;
    no_recoverable.map_or(Ok(()), Err)
}

fn staging(output: &Path) -> io::Result<tempfile::TempDir> {
    fs::create_dir_all(output)?;
    let staging = tempfile::tempdir_in(output)?;
    fs::create_dir_all(staging.path().join("state"))?;
    Ok(staging)
}

fn fetch_records(
    source: &str,
    state: &Path,
    deadline: Instant,
    left: &mut u64,
    delays: [Duration; 2],
) -> io::Result<(bool, bool, bool)> {
    let facts = fetch_with_delays(source, state, "facts.json", deadline, left, delays)?;
    let pointer = fetch_with_delays(source, state, "snapshot.json", deadline, left, delays)?;
    let tlc_pointer =
        fetch_with_delays(source, state, "tlc-snapshot.json", deadline, left, delays)?;
    Ok((pointer, tlc_pointer, facts))
}

fn published(state: &Path, pointer: &str) -> io::Result<Option<PathBuf>> {
    let bytes = fs::read(state.join(pointer))?;
    crate::state_archive::pointer_is_legacy(&bytes)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
    Ok(value
        .get("generation")
        .and_then(serde_json::Value::as_u64)
        .map(|generation| format!("snapshot-{generation}").into()))
}

fn confirmed(state: &Path) -> io::Result<Option<PathBuf>> {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(state.join("facts.json"))?)?;
    let Some(path) = value
        .get("tla")
        .and_then(|v| v.get("checkpoint"))
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(None);
    };
    let path = PathBuf::from(path);
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
        || !(path.starts_with("scratch")
            || path.starts_with("recover")
            || path.to_string_lossy().starts_with("snapshot-"))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid checkpoint path",
        ));
    }
    Ok(Some(if path == Path::new("scratch") {
        path.join("checkpoint")
    } else {
        path
    }))
}

fn transfer(
    source: &str,
    state: &Path,
    chosen: BTreeSet<PathBuf>,
    deadline: Instant,
    left: &mut u64,
    delays: [Duration; 2],
) -> io::Result<()> {
    for name in ["engine.log", "prepare.log", "series.facts.jsonl", "emit"] {
        fetch_with_delays(source, state, name, deadline, left, delays)?;
    }
    for path in chosen {
        let name = path
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 checkpoint"))?;
        if !fetch_with_delays(source, state, name, deadline, left, delays)? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "selected checkpoint is missing",
            ));
        }
    }
    Ok(())
}

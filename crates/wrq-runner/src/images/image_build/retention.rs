//! Retained build results and output records.
//! Expires completed keys and compacts bounded logs without dropping active generations.

use super::{
    build_key, fs, io, lock, shared_image, Arc, BTreeMap, BufRead, Build, BuildInputs, Builds,
    Duration, Error, Instant, Path, PreparedBase, Read, Result, VecDeque, Write,
};

impl Builds {
    pub(crate) fn expire(
        &self,
        age: Duration,
        floor: u64,
        mut free_disk: impl FnMut() -> Result<u64>,
        mut evict_image: impl FnMut(&str) -> Result<bool>,
    ) -> Result<()> {
        let mut registry = lock(&self.registry);
        registry.failures.retain(|_, build| {
            lock(&build.0)
                .ended
                .is_some_and(|ended| ended.elapsed() < age)
        });
        // A reservation can fail before it can create a log; age those results in memory.
        registry.entries.retain(|_, build| {
            let state = lock(&build.0);
            state.log_ready || state.ended.is_none_or(|ended| ended.elapsed() < age)
        });
        registry.joined.retain(|_, build| build.strong_count() != 0);
        let entries = match fs::read_dir(&self.directory) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        let mut finished = Vec::new();
        let now = Instant::now();
        let wall = std::time::SystemTime::now();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            // The compaction temporary belongs to the same in-flight build as its log.
            let key = Path::new(&name)
                .file_stem()
                .unwrap_or(&name)
                .to_string_lossy();
            let build = registry.entries.get(key.as_ref());
            let completion_age = match build {
                Some(build) => match lock(&build.0).ended {
                    Some(ended) => Some(now.saturating_duration_since(ended)),
                    None => continue,
                },
                None => None,
            };
            let metadata = match entry.metadata() {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            let elapsed = match completion_age {
                Some(elapsed) => elapsed,
                None => wall
                    .duration_since(metadata.modified()?)
                    .unwrap_or_default(),
            };
            finished.push((
                elapsed,
                entry.path(),
                key.into_owned(),
                build.cloned(),
                metadata.is_dir(),
            ));
        }
        drop(registry);
        // At equal age, remove sidecars before their log retires the registry entry.
        finished.sort_unstable_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.extension().is_none().cmp(&b.1.extension().is_none()))
                .then_with(|| a.1.cmp(&b.1))
        });
        let mut free = free_disk()?;
        for (elapsed, path, key, previous, directory) in finished {
            if free >= floor && elapsed < age {
                break;
            }
            let mut registry = lock(&self.registry);
            // A request may have replaced this build while we measured free space.
            let identity = |build: &Build| Arc::as_ptr(&build.0);
            if previous.as_ref().map(identity) != registry.entries.get(&key).map(identity)
                || registry.evicting.contains(&key)
            {
                continue;
            }
            if has_cached_image(&path, &key, previous.as_ref()) {
                // Keep this key from being rebuilt until its image and index are retired.
                registry.evicting.insert(key.clone());
                drop(registry);
                let evicted = evict_or_report(&mut evict_image, &key);
                registry = lock(&self.registry);
                registry.evicting.remove(&key);
                self.eviction_done.notify_all();
                if !evicted {
                    continue;
                }
            }
            if !remove_retained(&path, directory)? {
                continue;
            }
            if path.extension().is_none() {
                registry.retire(key, elapsed < age);
            }
            drop(registry);
            free = free_disk()?;
        }
        Ok(())
    }

    // Keep the log as the durable index until the image is gone or was not ours.
    pub(crate) fn evict_image(
        &self,
        key: &str,
        protected: &std::collections::BTreeSet<String>,
        configured: &[String],
    ) -> Result<bool> {
        use crate::docker;
        if protected.contains(key) {
            return Ok(false);
        }
        let tag = shared_image(&self.instance, key);
        let output = match docker::text(&docker::words(&["image", "inspect", &tag])) {
            Ok(output) => output,
            Err(Error::Docker(message)) if docker::image_not_found(&message) => return Ok(true),
            Err(error) => return Err(error),
        };
        for image in docker::parse_image_inspection(&output)? {
            if image.labels.get("wrq.image.runner") == Some(&self.instance)
                && image
                    .labels
                    .get("wrq.component")
                    .is_some_and(|value| value == "job")
                && image.repo_tags.contains(&tag)
            {
                if image.configured(&docker::configured_image_references(configured)?) {
                    return Ok(false);
                }
                return docker::remove_unused_image(&image.id, || {
                    let mut removed = false;
                    self.claims.sweep_unclaimed(&image.id, || {
                        crate::image_sweep::remove_by_id(&image.id)?;
                        removed = true;
                        Ok(())
                    })?;
                    Ok(removed)
                });
            }
        }
        Ok(true)
    }

    /// Read the live or retained build log; it is separate from any attempt log.
    pub fn log(&self, inputs: &BuildInputs) -> io::Result<String> {
        if !self.log_ready(inputs.key()) {
            return Ok(String::new());
        }
        let raw = fs::read_to_string(self.directory.join(inputs.key()))?;
        Ok(if raw.starts_with("wrq-build ") {
            raw.lines()
                .skip(1)
                .filter_map(record)
                .map(|(_, text, _)| format!("{text}\n"))
                .collect()
        } else {
            raw
        })
    }

    pub(super) fn log_ready(&self, key: &str) -> bool {
        lock(&self.registry)
            .entries
            .get(key)
            .is_none_or(|build| lock(&build.0).log_ready)
    }

    /// Read complete retained records after the acknowledged sequence of this build generation.
    /// An omitted interval is represented by a marker at its final sequence.
    pub fn records(
        &self,
        key: &str,
        base: Option<&PreparedBase>,
        cursors: &BTreeMap<String, u64>,
    ) -> io::Result<Option<(String, Vec<crate::LogLine>)>> {
        if !build_key(key) {
            return Ok(None);
        }
        let path = self.directory.join(key);
        let joined = base.and_then(|base| base.generation);
        if joined.is_none() && !self.log_ready(key) {
            return Ok(None);
        }
        let read = || {
            let current = fs::read(&path);
            let Some(joined) = joined else { return current };
            let prefix = format!("wrq-build {joined}/");
            match current {
                Ok(raw) if raw.starts_with(prefix.as_bytes()) => Ok(raw),
                Ok(_) => fs::read(path.with_extension(format!("failed-{joined}"))),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    fs::read(path.with_extension(format!("failed-{joined}")))
                }
                Err(error) => Err(error),
            }
        };
        let raw = match read() {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let end = raw
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |at| at + 1);
        let mut lines = std::str::from_utf8(&raw[..end])
            .map_err(io::Error::other)?
            .lines();
        let Some(generation) = lines
            .next()
            .and_then(|line| line.strip_prefix("wrq-build "))
        else {
            return Ok(None);
        };
        let identity = format!("{key}/{generation}");
        let after = match cursors.get(&identity) {
            Some(&after) => after,
            None if cursors.contains_key("") => return Ok(None),
            None => 0,
        };
        let records = lines
            .filter_map(record)
            .filter(|(seq, _, _)| *seq > after)
            .map(|(sequence, text, omitted)| crate::LogLine {
                sequence,
                text: text.into(),
                service: "build:".into(),
                newline: true,
                timestamp_ms: 0,
                stream: if omitted {
                    crate::Stream::Marker
                } else {
                    crate::Stream::Stdout
                },
            })
            .collect();
        Ok(Some((identity, records)))
    }
}

pub(super) fn evict_or_report(evict: impl FnOnce(&str) -> Result<bool>, key: &str) -> bool {
    evict(key).unwrap_or_else(|error| {
        eprintln!("wrq: could not evict shared image {key}: {error}");
        false
    })
}

pub(super) fn remove_retained(path: &Path, directory: bool) -> io::Result<bool> {
    let result = if directory {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result.map(|()| true),
    }
}

pub(super) fn has_cached_image(path: &Path, key: &str, build: Option<&Build>) -> bool {
    path.extension().is_none()
        && build_key(key)
        && !build.is_some_and(|build| matches!(build.result(), Some(Err(_))))
}

pub(super) fn retain(
    mut reader: impl BufRead,
    build: &Build,
    path: &Path,
    cap: usize,
    tail: &mut VecDeque<String>,
    mut sequence: u64,
) -> io::Result<u64> {
    let limit = (cap / 8).min(16 * 1024);
    let mut size = usize::try_from(fs::metadata(path)?.len()).map_err(io::Error::other)?;
    let mut line = Vec::new();
    while reader
        .by_ref()
        .take(limit as u64)
        .read_until(b'\n', &mut line)?
        != 0
    {
        lock(&build.0).output = Instant::now();
        let mut suffix = "";
        if !line.ends_with(b"\n") {
            if reader
                .fill_buf()?
                .first()
                .is_some_and(|&byte| byte != b'\n')
            {
                suffix = " [truncated]";
                if let Some(chunk) = line.utf8_chunks().last() {
                    if std::str::from_utf8(chunk.invalid())
                        .is_err_and(|error| error.error_len().is_none())
                    {
                        line.truncate(line.len() - chunk.invalid().len());
                    }
                }
            }
            reader.skip_until(b'\n')?;
        }
        let text = String::from_utf8_lossy(&line);
        let text = format!("{}{suffix}", text.trim_end_matches(['\r', '\n']));
        if tail.len() == 50 {
            tail.pop_front();
        }
        tail.push_back(text.clone());
        sequence += 1;
        let entry = format!("{sequence:016x}\t{text}\n");
        if size + entry.len() > cap {
            size = compact(path, cap)?;
        }
        fs::OpenOptions::new()
            .append(true)
            .open(path)?
            .write_all(entry.as_bytes())?;
        size += entry.len();
        line.clear();
    }
    Ok(sequence)
}

pub(super) const OMITTED: &str = "wrq: build log output omitted";

pub(super) fn record(line: &str) -> Option<(u64, &str, bool)> {
    let (sequence, text) = line.split_once('\t')?;
    let omitted = sequence.ends_with('!');
    Some((
        u64::from_str_radix(sequence.trim_end_matches('!'), 16).ok()?,
        text,
        omitted,
    ))
}

pub(super) fn compact(path: &Path, cap: usize) -> io::Result<usize> {
    let log = fs::read_to_string(path)?;
    let boundary = log
        .bytes()
        .take(cap / 4)
        .rposition(|byte| byte == b'\n')
        .map_or(0, |at| at + 1);
    let header = log.find('\n').map_or(0, |at| at + 1);
    let head = log
        .split_inclusive('\n')
        .scan(0, |at, line| {
            let start = *at;
            *at += line.len();
            Some((start, line))
        })
        .find(|(_, line)| record(line).is_some_and(|(_, _, omitted)| omitted))
        .map_or(boundary, |(at, _)| at.min(boundary))
        .max(header);
    let cutoff = log.len().saturating_sub(cap / 4);
    let tail = log
        .bytes()
        .enumerate()
        .skip(cutoff)
        .find_map(|(at, byte)| (byte == b'\n').then_some(at + 1))
        .unwrap_or(log.len());
    let kept_tail = log.get(tail..).unwrap_or_default();
    let last_omitted = log[..tail]
        .lines()
        .next_back()
        .and_then(record)
        .map_or(0, |(seq, _, _)| seq);
    let kept = format!(
        "{}{last_omitted:016x}!\t{OMITTED}\n{kept_tail}",
        &log[..head]
    );
    let temp = path.with_extension("new");
    fs::write(&temp, &kept)?;
    fs::rename(temp, path)?;
    Ok(kept.len())
}

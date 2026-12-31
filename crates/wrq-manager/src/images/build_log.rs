//! The coordinator's bounded mirror of selected runners' image build records.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use wrq_core::UnixMillis;
use wrq_runner::{LogLine, Stream};

#[cfg(test)]
#[path = "tests/build_log_tests.rs"]
mod tests;

pub(crate) type Cursors = BTreeMap<String, u64>;
pub(crate) type Batches = Vec<(String, Vec<LogLine>)>;

// Build records retain their job-level sequence. Attempt records use the upper range.
// Both ranges fit in JSON's exact integer range at any practical log size.
pub(crate) const ATTEMPT_BASE: u64 = 1 << 52;
// An expired attempt cannot produce further records. Give its one notice a stable cursor.
pub(crate) const EXPIRED: u64 = (1 << 53) - 1;

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct BuildLog {
    pub cursors: Cursors,
    pub lines: Vec<LogLine>,
    #[serde(default)]
    cap: usize,
    #[serde(default)]
    generations_omitted: bool,
    #[serde(default)]
    pub(crate) retention_age_secs: Option<u64>,
}

pub(crate) fn path(root: &Path, id: &str) -> PathBuf {
    root.join("attempts/image-builds")
        .join(format!("{id}.job-build"))
}

pub(crate) fn retained(root: &Path, id: &str) -> bool {
    path(root, id).is_file()
}

/// Bounded display window of the coordinator's retained build records. With no offset, follow the tail.
pub(crate) fn window(
    root: &Path,
    job: &crate::Job,
    from: Option<usize>,
) -> Result<serde_json::Value> {
    const LINES: usize = 100;
    let records = records(root, job)?;
    let total = records.len();
    let tail = total.saturating_sub(LINES);
    let from = from.unwrap_or(tail).min(tail);
    let lines: Vec<_> = records
        .into_iter()
        .skip(from)
        .take(LINES)
        .map(|line| line.text)
        .collect();
    Ok(serde_json::json!({"from": from, "total": total, "lines": lines}))
}

/// A pre-admission failure from an older runner may have only its retained tail.
pub(crate) fn records(root: &Path, job: &crate::Job) -> Result<Vec<LogLine>> {
    let lines = BuildLog::read(root, &job.id)?.lines;
    if !lines.is_empty() || job.attempt.is_some() || !crate::image_admission::failed(job) {
        return Ok(lines);
    }
    let mut page = crate::image_admission::failure_page(root, job, 0)?;
    for line in &mut page.lines {
        line.service = "build:".into();
    }
    Ok(page.lines)
}

impl BuildLog {
    pub(crate) fn read(root: &Path, id: &str) -> Result<Self> {
        match fs::read(path(root, id)) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn resume_cursors(self) -> Cursors {
        let mut cursors = self.cursors;
        if self.generations_omitted {
            cursors.insert(String::new(), 0);
        }
        cursors
    }

    pub(crate) fn save(
        &mut self,
        root: &Path,
        id: &str,
        batches: Batches,
        cap: usize,
    ) -> Result<()> {
        if batches.is_empty() && self.retention_age_secs.is_none() {
            return Ok(());
        }
        if self.cap == 0 {
            self.cap = cap;
        }
        let mut metadata = serde_json::to_vec(&Self {
            cap: self.cap,
            retention_age_secs: self.retention_age_secs,
            ..Self::default()
        })?
        .len();
        for key in self.cursors.keys() {
            metadata += cursor_bytes(key)?;
        }
        let mut seq = self.lines.last().map_or(0, |line| line.sequence);
        for (key, lines) in batches {
            if !self.cursors.contains_key(&key) {
                let bytes = cursor_bytes(&key)?;
                // Keep known cursors rather than evicting them and replaying duplicate records.
                if self.generations_omitted || metadata.saturating_add(bytes) > self.cap / 2 {
                    if !self.generations_omitted {
                        self.generations_omitted = true;
                        seq += 1;
                        self.lines.push(omission(seq));
                    }
                    continue;
                }
                metadata += bytes;
            }
            let after = self.cursors.entry(key).or_default();
            for mut line in lines {
                if line.sequence <= *after {
                    continue;
                }
                *after = line.sequence;
                seq += 1;
                line.sequence = seq;
                self.lines.push(line);
            }
        }
        let sequences: Vec<_> = self.lines.iter().map(|line| line.sequence).collect();
        let mut omitted = 0;
        // The shared bound reserves 256 bytes; our fixed marker and separators fit in 192.
        let line_cap = self.cap.saturating_sub(metadata).saturating_add(64);
        wrq_runner::bound_log(&mut self.lines, &mut omitted, line_cap)?;
        if omitted > 0 {
            let at = self
                .lines
                .iter()
                .zip(sequences)
                .take_while(|(line, before)| line.sequence == *before)
                .count();
            let sequence = self.lines.get(at).map_or(seq, |line| line.sequence - 1);
            self.lines.insert(at, omission(sequence));
        }
        let path = path(root, id);
        fs::create_dir_all(root.join("attempts/image-builds"))?;
        let staging = path.with_extension("job-build-new");
        fs::write(&staging, serde_json::to_vec(self)?)?;
        fs::rename(staging, &path)?;
        wrq_runner::publish_log(&path, seq);
        Ok(())
    }
}

pub(crate) fn wait_page(
    root: &Path,
    job: &crate::Job,
    after: u64,
    log_page: &dyn Fn(&crate::Job, u64) -> Result<wrq_runner::LogPage>,
) -> Result<wrq_runner::LogPage> {
    let mut lines = if after < ATTEMPT_BASE {
        records(root, job)?
            .into_iter()
            .filter(|line| line.sequence > after)
            .collect()
    } else {
        Vec::new()
    };
    let mut cursor = lines.last().map_or(after, |line| line.sequence);
    if job.attempt.is_some() && after < EXPIRED {
        let attempt_after = after.saturating_sub(ATTEMPT_BASE);
        let mut page = log_page(job, attempt_after)?;
        if let [notice] = page.lines.as_mut_slice() {
            if notice.sequence == 0 && page.cursor == attempt_after {
                notice.sequence = EXPIRED;
                lines.extend(page.lines);
                return Ok(wrq_runner::LogPage {
                    lines,
                    cursor: EXPIRED,
                });
            }
        }
        if attempt_after == 0 {
            page = page.sequence_initial_omissions();
        }
        if page.cursor != 0 {
            cursor = ATTEMPT_BASE + page.cursor;
        }
        lines.extend(page.lines.into_iter().map(|mut line| {
            line.sequence += ATTEMPT_BASE;
            line
        }));
    }
    Ok(wrq_runner::LogPage { lines, cursor })
}

fn omission(sequence: u64) -> LogLine {
    LogLine {
        sequence,
        text: "wrq: build log output omitted".into(),
        service: "build:".into(),
        stream: Stream::Marker,
        timestamp_ms: 0,
        newline: true,
    }
}

fn cursor_bytes(key: &str) -> Result<usize> {
    // Serialized key, colon, comma, and the longest decimal u64 cursor.
    Ok(serde_json::to_vec(key)?.len() + 22)
}

fn failure_age(dir: &Path, id: &str) -> Option<Duration> {
    let bytes = fs::read(dir.join(format!("{id}.job-tail"))).ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()?
        .get("retention_age_secs")?
        .as_u64()
        .map(Duration::from_secs)
}

pub(crate) fn expire<S: crate::Store>(coordinator: &crate::Manager<S>, now: u64) {
    let now = UnixMillis::from_millis(now);
    let root = &coordinator.root;
    let dir = root.join("attempts/image-builds");
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some("job-build" | "job-tail" | "job-build-new" | "job-tail-new") =
            path.extension().and_then(|ext| ext.to_str())
        else {
            continue;
        };
        let job = path
            .file_stem()
            .and_then(|id| id.to_str())
            .and_then(|id| coordinator.state.jobs.get(id));
        let expired = job.is_none_or(|job| {
            let Some(ended) = job.ended_ms.map(UnixMillis::from_millis) else {
                return false;
            };
            let age = BuildLog::read(root, &job.id)
                .ok()
                .and_then(|feed| feed.retention_age_secs)
                .map(Duration::from_secs)
                .or_else(|| failure_age(&dir, &job.id))
                .unwrap_or(Duration::from_hours(168));
            now.saturating_duration_since(ended) >= age
        });
        if expired {
            let _removed = fs::remove_file(path);
        }
    }
}

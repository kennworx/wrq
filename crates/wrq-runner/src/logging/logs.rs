//! Timestamped Docker output and CI step markers. Replay counts are kept independently for
//! each container and stream. Retention leaves those positions intact; a replaced engine log
//! starts new counts without changing the durable sequence of captured output.
#![allow(
    missing_docs,
    reason = "the public records describe Docker lines and parsed marker fields directly"
)]

use crate::{docker, docker_logs, model::Attempt, runner::Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stream {
    Stdout,
    Stderr,
    Marker,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    /// Durable sequence in this attempt; a gap marker acknowledges its last omitted sequence.
    #[serde(default)]
    pub sequence: u64,
    /// Whether the job terminated this record with a newline.
    pub newline: bool,
    #[serde(rename = "timestamp", with = "wrq_core::utc_millis")]
    pub timestamp_ms: u64,
    pub service: String,
    pub stream: Stream,
    pub text: String,
}

impl LogLine {
    /// Parse a task ID and repository from a one-job log record.
    pub fn forgejo_task(&self) -> Option<(u64, &str)> {
        if self.service != "job" || self.stream == Stream::Marker {
            return None;
        }
        let line = self.text.as_str();
        let text = if line.starts_with("time=\"") {
            line.split_once(" msg=\"")?.1.strip_suffix('"')?
        } else {
            line
        };
        let mut words = text.split_whitespace();
        if words.next()? != "task" {
            return None;
        }
        let id = words.next()?.parse::<u64>().ok().filter(|id| *id > 0)?;
        if words.next()? != "repo" || words.next()? != "is" {
            return None;
        }
        let repo = words.next()?;
        let (owner, name) = repo.split_once('/')?;
        let valid = |part: &str| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        };
        (repo.len() <= 255 && valid(owner) && valid(name)).then_some((id, repo))
    }
}

/// Retained output after a cursor, including new omission or expiration notices.
#[derive(Debug)]
pub struct LogPage {
    pub lines: Vec<LogLine>,
    pub cursor: u64,
}

impl LogPage {
    /// Replace the legacy first page's aggregate marker with one per omitted span.
    /// Call only on a first page of retained output, not an expiration notice.
    pub fn sequence_initial_omissions(self) -> Self {
        sequenced_page(
            self.lines.into_iter().filter(|line| line.sequence != 0),
            self.cursor,
            0,
        )
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LogCursor {
    #[serde(rename = "last_at", with = "wrq_core::utc_millis")]
    pub(crate) last_ms: u64,
    pub(crate) count_at_last_ms: usize,
}

impl LogCursor {
    pub(crate) fn is_active(self) -> bool {
        self.last_ms > 0 || self.count_at_last_ms > 0
    }

    pub(crate) fn since_secs(self) -> Option<u64> {
        (self.last_ms >= 1000).then(|| (self.last_ms / 1000).saturating_sub(1))
    }

    fn advance(&mut self, timestamp_ms: u64) {
        if timestamp_ms > self.last_ms {
            self.last_ms = timestamp_ms;
            self.count_at_last_ms = 1;
        } else if timestamp_ms == self.last_ms {
            self.count_at_last_ms += 1;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    #[serde(rename = "timestamp", with = "wrq_core::utc_millis")]
    pub timestamp_ms: u64,
    pub depth: u32,
    pub name: String,
    pub status: String,
}

pub(crate) fn capture(
    attempt: &mut Attempt,
    containers: &[docker::Container],
    job_logs: &crate::job_logs::JobLogs,
    cap: usize,
    retry_interval: std::time::Duration,
    timeout: std::time::Duration,
) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    let mut timed_out = false;
    let mut pending = Vec::new();
    let mut omitted = 0;
    let mut truncated_lines = 0;
    for container in containers {
        // Forgejo owns the task containers and can remove them before the next log read.
        // wrq captures the one-job log; Forgejo retains the workflow output.
        if attempt.forgejo_cleanup.is_some()
            && container
                .config
                .labels
                .get(wrq_core::LABEL_COMPONENT)
                .is_some_and(|component| component == wrq_core::COMPONENT_CI_TASK)
        {
            continue;
        }
        let service = container
            .config
            .labels
            .get("com.docker.compose.service")
            .cloned()
            .unwrap_or_default();
        let counts = attempt.seen.get(&container.id).copied().unwrap_or_default();
        let cursors = attempt
            .log_cursors
            .get(&container.id)
            .copied()
            .unwrap_or_default();
        let previous = attempt.log_generations.get(&container.id).copied();
        let captured = job_logs.read(&attempt.id, &service, |generation| {
            let rolled = previous
                .zip(generation)
                .is_some_and(|(old, new)| old != new);
            let counts = if rolled { [0; 2] } else { counts };
            let cursors = if rolled {
                [LogCursor::default(); 2]
            } else {
                cursors
            };
            let streams = docker_logs::collect(
                container,
                &service,
                counts,
                cursors,
                cap,
                retry_interval,
                deadline,
            );
            (generation, rolled, counts, cursors, streams)
        })?;
        let Some((retried, (generation, rolled, mut next, mut next_cursors, streams))) = captured
        else {
            pending.push(capture_notice(
                &service,
                "wrq: engine log changed during capture; output may have been lost",
            ));
            continue;
        };
        if rolled || retried {
            pending.push(capture_notice(
                &service,
                "wrq: engine log rolled over; unread output may have been lost",
            ));
        }
        if let Some(generation) = generation {
            attempt
                .log_generations
                .insert(container.id.clone(), generation);
        }
        for ((next_count, next_cursor), result) in
            next.iter_mut().zip(next_cursors.iter_mut()).zip(streams)
        {
            let stream = match result {
                Ok(stream) => stream,
                Err(error) => {
                    let note = if matches!(error, crate::Error::LogHttp(404)) {
                        format!(
                            "log capture failed: container {} was removed before its log was read (HTTP 404)",
                            container.id
                        )
                    } else {
                        format!("log capture failed: {error} (container {})", container.id)
                    };
                    if !attempt.diagnostics.contains(&note) {
                        attempt.diagnostics.push(note);
                    }
                    continue;
                }
            };
            timed_out |= stream.timed_out;
            *next_count = (*next_count).max(stream.count);
            if stream.cursor.is_active() {
                *next_cursor = stream.cursor;
            }
            attempt.last_output_ms = attempt.last_output_ms.max(stream.last_output_ms);
            attempt.steps.extend(stream.steps);
            if attempt.forgejo_cleanup.is_some() && attempt.forgejo_task.is_none() {
                attempt.forgejo_task = stream.forgejo_task;
            }
            pending.extend(stream.lines);
            omitted += stream.omitted;
            truncated_lines += stream.truncated_lines;
        }
        attempt.seen.insert(container.id.clone(), next);
        attempt
            .log_cursors
            .insert(container.id.clone(), next_cursors);
    }
    if timed_out {
        pending.push(capture_notice(
            "wrq",
            "wrq: log capture truncated after deadline",
        ));
    }
    append(attempt, pending, omitted, truncated_lines, cap)?;
    Ok(())
}

fn capture_notice(service: &str, text: &str) -> LogLine {
    LogLine {
        sequence: 0,
        newline: true,
        timestamp_ms: crate::runner::now(),
        service: service.into(),
        stream: Stream::Marker,
        text: text.into(),
    }
}

pub(crate) fn append(
    attempt: &mut Attempt,
    mut lines: Vec<LogLine>,
    omitted: u64,
    truncated_lines: u64,
    cap: usize,
) -> Result<()> {
    if let Some(count) = &mut attempt.truncated_lines {
        *count += truncated_lines;
    }
    // Output dropped while reading a large batch also occupies cursor positions. Otherwise a
    // client reconnecting after an earlier batch could never detect that new output was lost.
    attempt.omitted += omitted;
    attempt.next_log_sequence += omitted;
    lines.sort_by_key(|line| line.timestamp_ms);
    for mut line in lines {
        attempt.next_log_sequence += 1;
        line.sequence = attempt.next_log_sequence;
        attempt.log.push(line);
    }
    attempt.remember_forgejo_task();
    bound(&mut attempt.log, &mut attempt.omitted, cap)
}

#[derive(Default)]
pub(crate) struct Collected {
    pub timed_out: bool,
    pub lines: Vec<LogLine>,
    pub steps: Vec<Step>,
    pub last_output_ms: Option<u64>,
    pub count: usize,
    pub cursor: LogCursor,
    pub omitted: u64,
    pub truncated_lines: u64,
    pub(crate) forgejo_task: Option<(u64, String)>,
}

impl Collected {
    fn remember_forgejo_task(
        &mut self,
        raw: &[u8],
        service: &str,
        stream: Stream,
        truncated: bool,
    ) {
        // Count raw records: the retained log may already have omitted most of this capture.
        if self.count < 64 && self.forgejo_task.is_none() && !truncated && raw.ends_with(b"\n") {
            self.forgejo_task = parse(
                String::from_utf8_lossy(raw).trim_end_matches('\n'),
                service,
                stream,
            )
            .and_then(|line| line.forgejo_task().map(|(id, repo)| (id, repo.to_owned())));
        }
    }
}

/// Bound both the line buffer and retained records while reading Docker output streams. Only
/// complete lines advance a live stream's cursor: a partial line may grow before the next poll.
#[cfg(test)]
pub(crate) fn read_stream(
    reader: impl Read,
    service: &str,
    stream: Stream,
    seen: usize,
    cap: usize,
    ended: bool,
) -> Result<Collected> {
    let (collected, error) = read_stream_partial(
        reader,
        service,
        stream,
        seen,
        LogCursor::default(),
        cap,
        ended,
    );
    if let Some(error) = error {
        return Err(error);
    }
    Ok(collected)
}

pub(crate) fn read_stream_partial(
    reader: impl Read,
    service: &str,
    stream: Stream,
    seen: usize,
    cursor: LogCursor,
    cap: usize,
    ended: bool,
) -> (Collected, Option<crate::Error>) {
    let mut collected = Collected {
        cursor,
        ..Collected::default()
    };
    let result = read_stream_inner(
        reader,
        service,
        stream,
        seen,
        cursor,
        cap,
        ended,
        &mut collected,
    );
    (collected, result.err())
}

fn read_stream_inner(
    reader: impl Read,
    service: &str,
    stream: Stream,
    seen: usize,
    cursor: LogCursor,
    cap: usize,
    ended: bool,
    collected: &mut Collected,
) -> Result<()> {
    let mut reader = BufReader::new(reader);
    let mut raw = Vec::new();
    let mut chunk = Vec::new();
    let mut truncated = false;
    let mut retained_size = 0;
    let line_limit = (cap / 8).max(128);
    let use_cursor = cursor.is_active();
    let mut skipped_at_last = 0usize;
    loop {
        chunk.clear();
        let size = reader.by_ref().take(4096).read_until(b'\n', &mut chunk)?;
        raw.extend_from_slice(&chunk);
        collected.remember_forgejo_task(&raw, service, stream, truncated);
        if raw.len() > line_limit {
            raw.drain(line_limit / 2..raw.len() - line_limit / 2);
            truncated = true;
        }
        if size == 0 || chunk.last() == Some(&b'\n') {
            if raw.is_empty() {
                break;
            }
            let complete = size != 0 || ended;
            if let Some(mut line) = parse(
                String::from_utf8_lossy(&raw).trim_end_matches('\n'),
                service,
                stream,
            ) {
                line.newline = size != 0;
                collected.last_output_ms = collected.last_output_ms.max(Some(line.timestamp_ms));
                let is_new = if !complete {
                    false
                } else if use_cursor {
                    if line.timestamp_ms < cursor.last_ms {
                        false
                    } else if line.timestamp_ms == cursor.last_ms
                        && skipped_at_last < cursor.count_at_last_ms
                    {
                        skipped_at_last += 1;
                        false
                    } else {
                        collected.cursor.advance(line.timestamp_ms);
                        true
                    }
                } else {
                    collected.cursor.advance(line.timestamp_ms);
                    collected.count >= seen
                };
                if is_new {
                    if truncated {
                        // The omission marker is also retained when one line alone exceeds the cap.
                        let middle = line
                            .text
                            .char_indices()
                            .nth(line.text.chars().count() / 2)
                            .map_or(0, |(i, _)| i);
                        line.text
                            .insert_str(middle, " [wrq: middle of long line omitted] ");
                        collected.omitted += 1;
                        collected.truncated_lines += 1;
                    }
                    if let Some(step) = step(&line) {
                        collected.steps.push(step);
                    }
                    retained_size += line.text.len() + service.len() + 100;
                    collected.lines.push(line);
                    if retained_size > cap.saturating_mul(2) {
                        bound(&mut collected.lines, &mut collected.omitted, cap)?;
                        retained_size = 0;
                    }
                }
            }
            if complete {
                collected.count += 1;
            }
            raw.clear();
            truncated = false;
            if size == 0 {
                break;
            }
        }
    }
    bound(&mut collected.lines, &mut collected.omitted, cap)?;
    Ok(())
}

pub(crate) fn parse(raw: &str, service: &str, stream: Stream) -> Option<LogLine> {
    let (timestamp, text) = raw.split_once(' ')?;
    let timestamp = chrono::DateTime::parse_from_rfc3339(timestamp)
        .ok()?
        .timestamp_millis();
    Some(LogLine {
        sequence: 0,
        newline: true,
        timestamp_ms: u64::try_from(timestamp).ok()?,
        service: service.into(),
        stream,
        text: text.into(),
    })
}

/// Parse a complete CI step marker from one retained output record.
pub fn step(line: &LogLine) -> Option<Step> {
    let marker = line.text.strip_prefix("[step ")?.strip_suffix(']')?;
    let (depth, rest) = marker.split_once(' ')?;
    let (name, status) = rest.rsplit_once(": ")?;
    if name.is_empty() || !valid_status(status) {
        return None;
    }
    Some(Step {
        timestamp_ms: line.timestamp_ms,
        depth: depth.parse().ok()?,
        name: name.into(),
        status: status.into(),
    })
}

fn valid_status(status: &str) -> bool {
    if status == "started" {
        return true;
    }
    if let Some(seconds) = status
        .strip_prefix("passed in ")
        .and_then(|s| s.strip_suffix('s'))
    {
        return seconds.parse::<u64>().is_ok();
    }
    let Some((code, seconds)) = status
        .strip_prefix("failed (exit ")
        .and_then(|s| s.split_once(") in "))
    else {
        return false;
    };
    code.parse::<i32>().is_ok()
        && seconds
            .strip_suffix('s')
            .is_some_and(|s| s.parse::<u64>().is_ok())
}

/// Retain a head and tail of sequenced records, reserving room for an omission marker.
pub fn bound(lines: &mut Vec<LogLine>, omitted: &mut u64, cap: usize) -> Result<()> {
    // Reserve the omission marker, including metadata, inside the configured log cap.
    let available = cap.saturating_sub(256);
    let upper_bound: usize = lines
        .iter()
        .map(|line| line.text.len().saturating_mul(2) + line.service.len() + 160)
        .fold(0usize, usize::saturating_add);
    if upper_bound <= available {
        return Ok(());
    }
    let sizes: Vec<usize> = lines
        .iter()
        .map(|line| serde_json::to_vec(line).map(|s| s.len() + 1))
        .collect::<std::result::Result<_, _>>()?;
    let mut head = 0;
    let mut used = 0;
    for size in &sizes {
        if used + size > available / 2 {
            break;
        }
        used += size;
        head += 1;
    }
    let mut tail = sizes.len();
    for size in sizes.iter().skip(head).rev() {
        if used + size > available {
            break;
        }
        used += size;
        tail -= 1;
    }
    if tail > head {
        *omitted += u64::try_from(tail - head).unwrap_or(u64::MAX);
        lines.drain(head..tail);
    }
    Ok(())
}

pub(crate) fn with_marker(mut lines: Vec<LogLine>, omitted: u64) -> Vec<LogLine> {
    if omitted > 0 {
        // The first gap in retained timestamps is not necessarily the middle by line count.
        // The marker is metadata; the retained records keep their own original timestamps.
        lines.insert(lines.len() / 2, omission(0, omitted));
    }
    lines
}

fn omission(sequence: u64, count: u64) -> LogLine {
    LogLine {
        sequence,
        newline: true,
        timestamp_ms: 0,
        service: "wrq".into(),
        stream: Stream::Marker,
        text: format!("wrq: {count} log records omitted (head and tail retained)"),
    }
}

/// Reserved log cursor for checking that retained output exists without reading its records.
/// Older runners can also accept it: no output record can follow this cursor.
pub const CHECK_LOG_RETENTION: u64 = u64::MAX;

/// Check whether the attempt is retained in `attempts.sqlite` without reading log records. A
/// published expiry marker wins even while retention is still removing the attempt directory.
pub fn log_retained(attempts: &std::path::Path, id: &str) -> Result<bool> {
    crate::runner::valid_id(id)?;
    if attempts.join("expired").join(id).try_exists()? {
        return Ok(false);
    }
    if crate::attempt_db::attempt_version_readonly(attempts, id).is_some() {
        Ok(true)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("attempt {id} not found in attempts.sqlite"),
        )
        .into())
    }
}

pub(crate) fn page(attempt: &Attempt, after: u64) -> LogPage {
    if after == 0 {
        return LogPage {
            lines: with_marker(attempt.log.clone(), attempt.omitted),
            cursor: attempt.next_log_sequence,
        };
    }
    sequenced_page(
        attempt
            .log
            .iter()
            .filter(|line| line.sequence > after)
            .cloned(),
        attempt.next_log_sequence,
        after,
    )
}

pub(crate) fn page_from_rows(
    meta: crate::attempt_db::AttemptLogMeta,
    lines: Vec<LogLine>,
    after: u64,
) -> LogPage {
    if after == 0 {
        return LogPage {
            lines: with_marker(lines, meta.omitted),
            cursor: meta.next_log_sequence,
        };
    }
    sequenced_page(lines.into_iter(), meta.next_log_sequence, after)
}

fn sequenced_page(retained: impl Iterator<Item = LogLine>, last: u64, after: u64) -> LogPage {
    let mut lines = Vec::new();
    let mut cursor = after;
    for line in retained {
        if line.sequence > cursor.saturating_add(1) {
            lines.push(omission(line.sequence - 1, line.sequence - cursor - 1));
        }
        cursor = line.sequence;
        lines.push(line);
    }
    if last > cursor {
        lines.push(omission(last, last - cursor));
        cursor = last;
    }
    LogPage { lines, cursor }
}

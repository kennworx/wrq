//! Stream retained attempt and failure records one SQLite row at a time.
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{path::Path, time::Instant};
use wrq_runner::{LogLine, Stream};

#[derive(Debug, thiserror::Error)]
#[error("logs expired")]
pub(crate) struct Expired;

#[derive(Default)]
pub(crate) struct Facts {
    pub(crate) total: u64,
    pub(crate) ended: bool,
}

#[cfg(test)]
pub(crate) static OPEN_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) static SCAN_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[derive(Debug)]
pub(crate) enum LogSource {
    Db {
        attempts: std::path::PathBuf,
        id: String,
        version: (u64, u64),
    },
    Tail(crate::build_log::Tail),
}

pub(crate) fn open(root: &Path, id: &str) -> Result<Option<LogSource>> {
    #[cfg(test)]
    OPEN_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let attempts = root.join("attempts");
    if wrq_runner::expired::contains(&attempts, id)? {
        return Err(Expired.into());
    }
    if let Some(version) = wrq_runner::try_attempt_version_readonly(&attempts, id)? {
        return Ok(Some(LogSource::Db {
            attempts,
            id: id.to_owned(),
            version,
        }));
    }
    Ok(crate::build_log::Tail::open(&attempts, id)?.map(LogSource::Tail))
}

/// How many lines the log of attempt `id` shows, counted once as the attempt ends; none where its
/// file is gone or unreadable.
pub(crate) fn count(root: &Path, id: &str) -> Option<u64> {
    let source = open(root, id).ok()??;
    scan_reusing(&source, |_, _| Ok(()))
        .ok()
        .map(|facts| facts.total)
}

pub(crate) fn scan_reusing(
    source: &LogSource,
    mut visit: impl FnMut(u64, &LogLine) -> Result<()>,
) -> Result<Facts> {
    #[cfg(test)]
    SCAN_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match source {
        LogSource::Db { attempts, id, .. } => {
            let mut total = 0_u64;
            let mut sequence = 0_u64;
            let mut emit = |line: &LogLine| -> Result<()> {
                visit(total, line)?;
                total += 1;
                Ok(())
            };
            let db_meta = wrq_runner::visit_logs_readonly(attempts, id, |line| {
                if line.sequence > sequence.saturating_add(1) {
                    emit(&LogLine {
                        sequence: line.sequence - 1,
                        newline: true,
                        timestamp_ms: line.timestamp_ms,
                        service: String::new(),
                        stream: Stream::Marker,
                        text: "wrq: output omitted by retention".into(),
                    })?;
                }
                sequence = line.sequence;
                emit(line)
            })?;
            let meta = db_meta.context("attempt missing from database")?;
            if meta.next_log_sequence > sequence {
                emit(&LogLine {
                    sequence: meta.next_log_sequence,
                    newline: true,
                    timestamp_ms: 0,
                    service: String::new(),
                    stream: Stream::Marker,
                    text: "wrq: output omitted by retention".into(),
                })?;
            }
            Ok(Facts {
                total,
                ended: meta.ended,
            })
        }
        LogSource::Tail(tail) => Ok(Facts {
            total: tail.visit(visit)?,
            ended: true,
        }),
    }
}

/// Which lines a log request wants: one stream (or `none`) and one service. Markers always pass.
#[derive(Debug, Default)]
pub(crate) struct Filter {
    pub stream: Option<String>,
    pub service: Option<String>,
}

pub(crate) fn window_stream(
    file: Option<&LogSource>,
    from: u64,
    count: u64,
    after: Option<u64>,
    filter: &Filter,
) -> Result<Value> {
    let mut lines = Vec::new();
    let mut streams = Vec::new();
    let mut services = Vec::new();
    // Lines per service that pass the stream filter, whichever service is asked for.
    let mut by_service = std::collections::BTreeMap::<String, u64>::new();
    let mut sequences = Vec::new();
    let mut newlines = Vec::new();
    let mut start = from;
    let mut total = 0_u64;
    let facts = file.map_or_else(
        || Ok(Facts::default()),
        |file| {
            scan_reusing(file, |_index, line| {
                let marker = line.stream == Stream::Marker;
                if filter.stream.as_deref().is_some_and(|wanted| {
                    wanted != stream(line.stream) && (wanted == "none" || !marker)
                }) {
                    return Ok(());
                }
                if !marker {
                    if let Some(count) = by_service.get_mut(&line.service) {
                        *count += 1;
                    } else {
                        by_service.insert(line.service.clone(), 1);
                    }
                }
                if filter
                    .service
                    .as_deref()
                    .is_some_and(|wanted| !marker && wanted != line.service)
                {
                    return Ok(());
                }
                let index = total;
                total += 1;
                let wanted = after.map_or(index >= from, |after| line.sequence > after);
                if wanted && (lines.len() as u64) < count {
                    if lines.is_empty() {
                        start = index;
                    }
                    lines.push(line.text.clone());
                    streams.push(stream(line.stream));
                    services.push(line.service.clone());
                    sequences.push(line.sequence);
                    newlines.push(line.newline);
                }
                Ok(())
            })
        },
    )?;
    let reset = after.is_some_and(|after| {
        start != from
            || from > total
            || (filter.stream.is_none()
                && filter.service.is_none()
                && sequences
                    .first()
                    .is_some_and(|sequence| *sequence > after.saturating_add(1)))
    });
    Ok(
        json!({"from":start.min(total), "count":lines.len(), "total":total, "lines":lines,
        "streams":streams, "services":services, "service_counts":by_service, "sequences":sequences, "newlines":newlines, "ended":facts.ended,"reset":reset}),
    )
}

pub(crate) fn search(file: Option<&LogSource>, query: &str, limit: usize) -> Result<Value> {
    let started = Instant::now();
    let q = query.to_lowercase();
    let mut matches = Vec::new();
    let mut total = 0_u64;
    let facts = file.map_or_else(
        || Ok(Facts::default()),
        |file| {
            scan_reusing(file, |index, line| {
                if !q.is_empty() && line.text.to_lowercase().contains(&q) {
                    total += 1;
                    if matches.len() < limit {
                        matches.push(index);
                    }
                }
                Ok(())
            })
        },
    )?;
    Ok(
        json!({"q":q, "matches":matches, "total_matches":total, "scanned":facts.total, "ms":started.elapsed().as_millis()}),
    )
}

pub(crate) fn stream(stream: Stream) -> &'static str {
    match stream {
        Stream::Stdout => "stdout",
        Stream::Stderr => "stderr",
        Stream::Marker => "marker",
    }
}

//! Bounded, resumable reads of retained output records.
use crate::{
    build_log::{records, ATTEMPT_BASE},
    replay_index::ReplayIndexes,
};
use anyhow::{Context, Result};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use wrq_api::types::{ClientReplay, ClientWaitResult, ReplayCursor, ReplayJob};
use wrq_runner::Stream;

const CHUNK: usize = 128 * 1024;
/// Maximum time client wait checks for a phase change.
pub(crate) const WAIT_POLL_BOUND: Duration = Duration::from_millis(250);
const REPLAY_WAIT_BOUND: Duration = Duration::from_secs(1);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Default)]
pub(crate) struct PollClock {
    #[cfg(test)]
    pub(crate) control: PollClockControl,
    #[cfg(test)]
    pub(crate) wait_parked: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(crate) replay_checks: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(crate) replay_parked: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(crate) publication_wakes: std::sync::atomic::AtomicUsize,
}

#[cfg(test)]
pub(crate) type PollClockControl = std::sync::Arc<std::sync::Mutex<Option<TestPollTime>>>;

#[cfg(test)]
pub(crate) struct TestPollTime {
    pub(crate) now: Instant,
    pub(crate) pending: Option<std::sync::mpsc::Sender<Duration>>,
}

impl PollClock {
    fn now(&self) -> Instant {
        #[cfg(not(test))]
        let _ = self;
        #[cfg(test)]
        if let Some(time) = self.control.lock().unwrap().as_ref() {
            return time.now;
        }
        Instant::now()
    }

    fn deadline(&self) -> Instant {
        self.now() + WAIT_POLL_BOUND
    }

    fn remaining(&self, until: Instant) -> Duration {
        until.saturating_duration_since(self.now())
    }

    #[cfg(test)]
    pub(crate) fn signal_pending(&self, until: Instant, remaining: Duration) {
        if let Some(time) = self.control.lock().unwrap().as_mut() {
            // A sample taken before the clock advanced cannot acknowledge its new time.
            if remaining == until.saturating_duration_since(time.now) {
                if let Some(sender) = time.pending.take() {
                    let _sent = sender.send(remaining);
                }
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("no such job")]
pub(crate) struct NoSuchJob;

pub(crate) fn wait(context: &crate::http::ContextData, id: &str) -> Result<ClientWaitResult> {
    let clock = &context.poll_clock;
    let until = clock.deadline();
    let mut initial_phase = None;
    loop {
        let job = context.job(id)?;
        let changed = initial_phase
            .as_ref()
            .is_some_and(|phase| *phase != job.phase);
        initial_phase.get_or_insert(job.phase);
        let remaining = clock.remaining(until);
        if job.outcome.is_some() || changed || remaining.is_zero() {
            return wait_result(&job);
        }
        #[cfg(test)]
        clock.signal_pending(until, remaining);
        std::thread::sleep(POLL_INTERVAL.min(clock.remaining(until)));
    }
}

pub(crate) fn wait_result(job: &crate::Job) -> Result<ClientWaitResult> {
    Ok(ClientWaitResult {
        ended: job.outcome.is_some(),
        exit_code: job.outcome.as_ref().map(wrq_runner::Outcome::exit_code),
        outcome: serde_json::from_value(serde_json::to_value(&job.outcome)?)?,
        original_selection: job.saved_selection(),
    })
}

pub(crate) async fn replay(
    context: Arc<crate::http::ContextData>,
    id: String,
    position: Position,
    mut verdict_only: bool,
    timing: Option<&crate::replay_http::Parked>,
    direct: Option<&crate::replay_listener::Direct>,
) -> Result<ClientReplay> {
    let until = tokio::time::Instant::now() + REPLAY_WAIT_BOUND;
    let mut waited = Duration::ZERO;
    let mut deadline = false;
    loop {
        let (ready, mut signal) = tokio::sync::mpsc::channel(1);
        let reply = {
            let (context, id) = (Arc::clone(&context), id.clone());
            let ready = (!deadline).then(|| ready.clone());
            let verdict = std::mem::take(&mut verdict_only);
            if let Some(direct) = direct {
                direct_read(context, id, position, verdict, ready, direct).await?
            } else {
                tokio::task::spawn_blocking(move || {
                    watch_view(&context, &id, position, ready.as_ref());
                    read_replay(&context, &id, position, verdict, ready.as_ref(), None)
                })
                .await??
            }
        };
        if !empty(&reply) || deadline || tokio::time::Instant::now() >= until {
            if let Some(timing) = timing {
                timing.set(waited, empty(&reply));
            }
            return Ok(reply);
        }

        let parked = Instant::now();
        #[cfg(test)]
        context
            .poll_clock
            .replay_parked
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        deadline = tokio::time::timeout_at(until, signal.recv()).await.is_err();
        #[cfg(test)]
        if !deadline {
            context
                .poll_clock
                .publication_wakes
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        waited = (waited + parked.elapsed()).min(REPLAY_WAIT_BOUND);
        if let Some(timing) = timing {
            timing.set(waited, false);
        }
        // A snapshot may make an attempt readable before it contains records.
        // Re-register after advisory wakes without ever returning an early empty reply.
    }
}

fn empty(reply: &ClientReplay) -> bool {
    !reply.ended && reply.stream.is_none() && !reply.gap && reply.attempt_changed != Some(true)
}

async fn direct_read(
    context: Arc<crate::http::ContextData>,
    id: String,
    position: Position,
    verdict: bool,
    ready: Option<tokio::sync::mpsc::Sender<()>>,
    direct: &crate::replay_listener::Direct,
) -> Result<ClientReplay> {
    if let Some(ready) = ready.as_ref().filter(|_| position.build_feed) {
        let key = attempt_view_key(&context.root, &id);
        let ready = ready.clone();
        direct
            .blocking(&context.replay_reads, move || {
                wrq_runner::watch_log(key, 1, &ready)
            })
            .await?;
    }
    let job = if let Some(job) = published_continuation(&context, &id, position) {
        (job, None)
    } else {
        let (job, state) = context.replay_job_at(id.clone(), direct.peer).await?;
        (job, Some(state))
    };
    let reads = Arc::clone(&context.replay_reads);
    direct
        .blocking(&reads, move || {
            read_replay(&context, &id, position, verdict, ready.as_ref(), Some(job))
        })
        .await?
}

fn watch_view(
    context: &crate::http::ContextData,
    id: &str,
    position: Position,
    ready: Option<&tokio::sync::mpsc::Sender<()>>,
) {
    if let Some(ready) = ready.filter(|_| position.build_feed) {
        // Register before reading the job view, not after deciding the file is invisible.
        wrq_runner::watch_log(attempt_view_key(&context.root, id), 1, ready);
    }
}

fn read_replay(
    context: &crate::http::ContextData,
    id: &str,
    position: Position,
    verdict: bool,
    ready: Option<&tokio::sync::mpsc::Sender<()>>,
    resolved: Option<(Arc<crate::Job>, Option<Arc<crate::State>>)>,
) -> Result<ClientReplay> {
    #[cfg(test)]
    context
        .poll_clock
        .replay_checks
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (job, state) = if let Some(resolved) = resolved {
        resolved
    } else if let Some(job) = published_continuation(context, id, position) {
        (job, None)
    } else {
        let (job, state) = context.job_with_state(id)?;
        (job, Some(state))
    };
    if let Some(state) = state.as_deref().filter(|_| verdict) {
        if let Some(reply) = ended_verdict(&context.root, state, &job)? {
            return Ok(reply);
        }
    }
    if let Some(ready) = ready {
        let base = if position.build_feed { ATTEMPT_BASE } else { 0 };
        if position.seq < base {
            wrq_runner::watch_log(
                crate::build_log::path(&context.root, id),
                position.seq.max(1),
                ready,
            );
        }
        if !position.build_feed || job.attempt.is_some() {
            let path = context.root.join("attempts").join(job.attempt_id());
            wrq_runner::watch_log(path, position.seq.saturating_sub(base).max(1), ready);
        }
    }
    replay_once(
        &context.root,
        &job,
        || state.and_then(|state| state.memory_cap(&job)),
        position,
        &context.replay_indexes,
    )
}

// A notification key only, not an on-disk file.
pub(crate) fn attempt_view_key(root: &Path, id: &str) -> std::path::PathBuf {
    root.join("replay-attempt-view").join(id)
}

#[derive(Clone, Copy)]
pub(crate) struct Position {
    pub(crate) seq: u64,
    pub(crate) offset: u64,
    pub(crate) attempt: Option<u64>,
    pub(crate) build_feed: bool,
}

fn published_continuation(
    context: &crate::http::ContextData,
    id: &str,
    position: Position,
) -> Option<std::sync::Arc<crate::Job>> {
    // Initial or changed-attempt replies may need the full job detail and the memory cap.
    if position.seq == 0 && position.offset == 0 {
        return None;
    }
    let snapshot = context.host_snapshot.load();
    let job = snapshot.as_ref()?.replay_jobs.get(id)?;
    position
        .attempt
        .is_none_or(|attempt| attempt == job.attempt_number.saturating_add(1))
        .then(|| std::sync::Arc::clone(job))
}

fn ended_verdict(
    root: &Path,
    state: &crate::State,
    job: &crate::Job,
) -> Result<Option<ClientReplay>> {
    let Some(outcome) = job
        .outcome
        .as_ref()
        .filter(|_| job.phase == wrq_runner::Phase::Ended)
    else {
        return Ok(None);
    };
    let expired = job.attempt.is_some()
        && !wrq_runner::log_retained(&root.join("attempts"), &job.attempt_id())?;
    Ok(Some(ClientReplay {
        next: ReplayCursor {
            seq: u64::from(expired),
            offset: 0,
        },
        text: if expired {
            format!("wrq: job {} logs expired by host retention\n", job.id)
        } else {
            String::new()
        },
        stream: expired.then(|| "marker".into()),
        service: None,
        gap: false,
        ended: true,
        exit_code: Some(outcome.exit_code()),
        wait_job: Some(verdict_job(state, job)?),
        phase: Some("ended".into()),
        more: Some(false),
        attempt: Some(job.attempt_number.saturating_add(1)),
        attempt_changed: None,
    }))
}

// Keep just the job fields used for outcome wording and timing, independently of the full
// replay job's size. Fill the existing wire shape with Job's defaults for the other fields.
fn verdict_job(state: &crate::State, job: &crate::Job) -> Result<ReplayJob> {
    use serde_json::json;
    let attempt = job.attempt.as_ref().map(|a| {
        let facts = a.facts.as_ref().map(|f| json!({
            "exit_status": f.exit_status, "elapsed_ms": 0, "cap_exhausted": false,
            "tla": {"errors": f.tla.errors.first().into_iter().collect::<Vec<_>>(),
                    "probe": f.tla.probe, "out_of_memory": false}
        }));
        json!({"host":"", "started_at":"1970-01-01T00:00:00.000Z", "memory_limit":0, "usage":wrq_runner::ResourceUse::default(),
            "steps":[], "diagnostics":[], "oom_reason":a.oom_reason, "overload_freeze":a.overload_freeze,
            "facts":facts})
    });
    let mut compact = json!({
        "id":job.id, "name":job.name, "source":{"project":"", "worktree":"", "agent":null},
        "job_file":"", "args":[], "tree":"", "phase":job.phase, "outcome":job.outcome,
        "submitted_at":wrq_core::UnixMillis::from_millis(job.submitted_ms).to_utc_text(), "ended_at":job.ended_at().and_then(wrq_core::UnixMillis::to_utc_text), "cpu_ids":[], "lease_until":"1970-01-01T00:00:00.000Z",
        "size":job.size, "tla":job.tla, "checkpoint":job.checkpoint,
        "checkpoint_workers":job.tlc_checkpoint_cpus().ok().flatten(),
        "expectation":job.expectation, "attempt":attempt, "progress":crate::Progress {
            memory_cap: state.memory_cap(job), ..crate::Progress::default()
        }
    });
    bound_verdict_text(&mut compact);
    let mut public: crate::Job = serde_json::from_value(compact)?;
    // Keep the selection exact, or omit it when it would exceed the compact reply's bound.
    public.original_selection = job.selection_within(8 * 1024);
    Ok(serde_json::from_value(
        json!({"main_service":null, "job":public}),
    )?)
}

fn bound_verdict_text(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(text) if text.len() > 512 => {
            text.truncate(text.floor_char_boundary(509));
            text.push_str("…");
        }
        Value::Object(fields) => fields.values_mut().for_each(bound_verdict_text),
        Value::Array(values) => values.iter_mut().for_each(bound_verdict_text),
        _ => {}
    }
}

pub(crate) fn replay_once(
    root: &Path,
    job: &crate::Job,
    memory_cap: impl FnOnce() -> Option<wrq_core::MemoryCap>,
    position: Position,
    indexes: &ReplayIndexes,
) -> Result<ClientReplay> {
    let Position {
        seq,
        offset,
        attempt,
        build_feed,
    } = position;
    let current = job.attempt_number.saturating_add(1);
    let changed = attempt.is_some_and(|attempt| attempt != current);
    // Build cursors belong to the job; only attempt cursors reset on a new attempt.
    let (seq, offset) = if changed && !build_feed {
        (0, 0)
    } else if changed && seq >= ATTEMPT_BASE {
        (ATTEMPT_BASE + 1, 0)
    } else {
        (seq, offset)
    };
    let mut reply = ClientReplay {
        next: ReplayCursor { seq, offset },
        text: String::new(),
        stream: None,
        service: None,
        gap: false,
        ended: false,
        exit_code: None,
        wait_job: None,
        phase: Some(
            match job.phase {
                wrq_runner::Phase::Queued => "queued",
                wrq_runner::Phase::Running | wrq_runner::Phase::Stopping => "running",
                wrq_runner::Phase::Paused | wrq_runner::Phase::Ended => "ended",
            }
            .into(),
        ),
        more: Some(false),
        attempt: Some(current),
        attempt_changed: Some(changed),
    };
    let more = if build_feed && read_build(root, job, &mut reply)? {
        reply.more == Some(true)
    } else if !build_feed || job.attempt.is_some() {
        read_attempt(root, job, &mut reply, build_feed, indexes)?
    } else {
        false
    };
    reply.more = Some(more);
    if !more {
        reply.exit_code = job.outcome.as_ref().map(wrq_runner::Outcome::exit_code);
        reply.ended = reply.exit_code.is_some();
    }
    if (seq == 0 && offset == 0) || reply.ended {
        reply.wait_job = replay_job(memory_cap(), job);
    }
    Ok(reply)
}

fn read_build(root: &Path, job: &crate::Job, reply: &mut ClientReplay) -> Result<bool> {
    let seq = reply.next.seq;
    if seq >= ATTEMPT_BASE {
        return Ok(false);
    }
    let mut lines = records(root, job)?
        .into_iter()
        .filter(|line| line.sequence >= seq);
    let Some(line) = lines.next() else {
        return Ok(false);
    };
    reply.gap = line.stream == Stream::Marker || (seq != 0 && line.sequence > seq);
    let offset = reply.next.offset;
    let partial = read_record(reply, &line, seq, offset)?;
    reply.more = Some(partial || lines.next().is_some() || job.attempt.is_some());
    Ok(true)
}

fn read_attempt(
    root: &Path,
    job: &crate::Job,
    reply: &mut ClientReplay,
    build_feed: bool,
    indexes: &ReplayIndexes,
) -> Result<bool> {
    let base = if build_feed { ATTEMPT_BASE } else { 0 };
    let seq = reply.next.seq.saturating_sub(base);
    let offset = if reply.next.seq < base {
        0
    } else {
        reply.next.offset
    };
    let file = match crate::http_logs::open(root, &job.attempt_id()) {
        Err(error) if error.is::<crate::http_logs::Expired>() && job.outcome.is_some() => {
            if reply.next.seq < crate::build_log::EXPIRED {
                reply.next = ReplayCursor {
                    seq: crate::build_log::EXPIRED,
                    offset: 0,
                };
                reply.stream = Some("marker".into());
                reply.text = format!("wrq: job {} logs expired by host retention\n", job.id);
            }
            return Ok(false);
        }
        result => result?,
    };
    let mut more = false;
    let mut next_raw_seq = seq;
    if let Some(file) = file {
        indexes.visit(file, seq, |line| {
            if line.stream == Stream::Marker {
                if reply.stream.is_none() {
                    reply.gap = true;
                    next_raw_seq = line.sequence.saturating_add(1);
                    reply.next = ReplayCursor {
                        seq: base + next_raw_seq,
                        offset: 0,
                    };
                } else {
                    more = true;
                }
                return Ok(more);
            }
            if reply.stream.is_some() {
                if can_batch(reply, line, next_raw_seq) {
                    next_raw_seq = line.sequence.saturating_add(1);
                    append_batched(reply, line, base);
                    return Ok(false);
                }
                more = true;
                return Ok(true);
            }
            if line.sequence > seq && seq != 0 {
                reply.gap = true;
            }
            more = read_record(reply, line, seq, offset)?;
            next_raw_seq = reply.next.seq;
            reply.next.seq += base;
            Ok(more)
        })?;
    } else if job.attempt.is_some() {
        return Err(std::io::Error::other("retained log is missing").into());
    }
    Ok(more)
}

fn can_batch(reply: &ClientReplay, line: &wrq_runner::LogLine, expected_seq: u64) -> bool {
    line.stream != Stream::Marker
        && line.sequence == expected_seq
        && reply.stream.as_deref() == Some(crate::http_logs::stream(line.stream))
        && reply.service.as_deref() == Some(line.service.as_str())
        && line.text.len().saturating_add(usize::from(line.newline))
            <= CHUNK.saturating_sub(reply.text.len())
}

fn append_batched(reply: &mut ClientReplay, line: &wrq_runner::LogLine, base: u64) {
    reply.text.push_str(&line.text);
    if line.newline {
        reply.text.push('\n');
    }
    reply.next = ReplayCursor {
        seq: base + line.sequence.saturating_add(1),
        offset: 0,
    };
}

fn read_record(
    reply: &mut ClientReplay,
    line: &wrq_runner::LogLine,
    seq: u64,
    offset: u64,
) -> Result<bool> {
    let text = &line.text;
    let len = text.len().saturating_add(usize::from(line.newline));
    // An omission marker can replace the very record whose prefix the client read.
    let start = if line.sequence == seq && line.stream != Stream::Marker {
        usize::try_from(offset)?
    } else {
        0
    };
    anyhow::ensure!(
        start <= len && text.is_char_boundary(start.min(text.len())),
        "invalid record offset"
    );
    let end = start.saturating_add(CHUNK).min(len);
    let text_end = text.floor_char_boundary(end.min(text.len()));
    text.get(start.min(text.len())..text_end)
        .context("invalid record range")?
        .clone_into(&mut reply.text);
    let end = if end > text.len() {
        if start < end {
            reply.text.push('\n');
        }
        end
    } else {
        text_end
    };
    reply.stream = Some(crate::http_logs::stream(line.stream).to_owned());
    reply.service = Some(line.service.clone());
    let partial = end < len;
    reply.next = if partial {
        ReplayCursor {
            seq: line.sequence,
            offset: end as u64,
        }
    } else {
        ReplayCursor {
            seq: line.sequence.saturating_add(1),
            offset: 0,
        }
    };
    Ok(partial)
}

fn replay_job(memory_cap: Option<wrq_core::MemoryCap>, job: &crate::Job) -> Option<ReplayJob> {
    let mut public = job.public();
    public.progress = Some(crate::Progress {
        memory_cap,
        ..crate::Progress::default()
    });
    if let Some(reference) = job
        .references
        .iter()
        .filter(|reference| reference.source.worktree == job.source.worktree)
        .max_by_key(|reference| reference.submitted_ms.unwrap_or(job.submitted_ms))
    {
        public.source = job.source.with_reference(&reference.source);
        public.name.clone_from(&reference.name);
    }
    let main_service = wrq_core::JobFile::parse_saved(&job.job_file)
        .ok()
        .and_then(|file| {
            file.job(&job.name).ok().and_then(|declaration| {
                (!declaration.sidecars.is_empty()).then(|| declaration.service.clone())
            })
        });
    let value = serde_json::json!({"main_service": main_service, "job": public});
    let remaining = 65_536_usize.checked_sub(serde_json::to_vec(&value).ok()?.len())?;
    let mut reply: ReplayJob = serde_json::from_value(value).ok()?;
    reply.job.original_selection =
        job.selection_within(remaining.saturating_sub(",\"original_selection\":".len()));
    Some(reply)
}

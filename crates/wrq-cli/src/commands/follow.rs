//! Follow bounded output replay.
use anyhow::{Context, Result};
use std::{
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
/// Position of the next byte of retained output to replay.
pub(crate) struct Cursor {
    pub seq: u64,
    pub offset: u64,
}

/// One bounded replay response, including stream and completion information.
pub(crate) struct Chunk {
    pub text: String,
    pub stream: Option<wrq_runner::Stream>,
    pub service: Option<String>,
    pub next: Cursor,
    pub gap: bool,
    pub ended: bool,
    pub exit_code: Option<i32>,
    pub phase: String,
    pub more: bool,
}

/// Source of replay responses at a durable cursor.
pub(crate) trait ReplayClient {
    fn replay(&mut self, id: &str, cursor: Cursor) -> Result<Chunk>;
    fn attempt(&self) -> (Option<u64>, bool) {
        (None, false)
    }
    /// Current progress, when the client can provide it.
    fn progress(&mut self, _id: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

pub(crate) struct HttpReplay {
    pub(crate) base: String,
    pub(crate) transport: crate::http_transport::UreqTransport,
    pub(crate) wait_job: Option<wrq_api::types::ReplayJob>,
    attempt: Option<u64>,
    attempt_changed: bool,
}

impl HttpReplay {
    pub(crate) fn new(base: String, timeout: Duration) -> Self {
        Self {
            base,
            transport: crate::http_transport::UreqTransport::new(timeout),
            wait_job: None,
            attempt: None,
            attempt_changed: false,
        }
    }
}

impl ReplayClient for HttpReplay {
    fn replay(&mut self, id: &str, cursor: Cursor) -> Result<Chunk> {
        use wrq_api::client::{self, wrq::client_replay};
        let request = client_replay::Request {
            id: Some(id.to_owned()),
            seq: Some(cursor.seq.to_string()),
            offset: Some(cursor.offset.to_string()),
            attempt: self.attempt.map(|n| n.to_string()),
        };
        let result = pollster::block_on(client_replay::send(&self.transport, &self.base, &request));
        let reply = match result {
            Ok(reply) => reply,
            Err(client::Error::Transport(error)) => {
                if error.0.downcast_ref::<ureq::Transport>().is_some_and(|e| {
                    matches!(
                        e.kind(),
                        ureq::ErrorKind::ConnectionFailed | ureq::ErrorKind::Dns
                    )
                }) {
                    return Err(crate::transport::ConnectionFault(format!(
                        "HTTP request failed: {error}"
                    ))
                    .into());
                }
                return Err(
                    crate::transport::HttpFault(format!("HTTP request failed: {error}")).into(),
                );
            }
            Err(client::Error::Unlisted { status, body })
                if matches!(status.as_u16(), 502..=504) =>
            {
                return Err(crate::transport::HttpFault(format!(
                    "HTTP replay: {status}: {}",
                    String::from_utf8_lossy(&body)
                ))
                .into());
            }
            Err(client::Error::Unlisted { status, body }) => {
                if let Ok(response) = serde_json::from_slice::<wrq_coordinator::Response>(&body) {
                    if let Some(message) = response.error {
                        return Err(crate::transport::RemoteFault {
                            code: response.code,
                            message,
                        }
                        .into());
                    }
                }
                if status.as_u16() == 404 {
                    return Err(crate::transport::HttpFault(format!(
                        "HTTP replay failed: {status}"
                    ))
                    .into());
                }
                return Err(crate::transport::RemoteFault {
                    code: if status.is_server_error() { 70 } else { 64 },
                    message: format!("HTTP replay failed: {status}"),
                }
                .into());
            }
            Err(client::Error::Decode {
                status, message, ..
            }) => {
                return Err(crate::transport::decode_fault(
                    "HTTP replay response",
                    status,
                    &message,
                ));
            }
            Err(error) => anyhow::bail!("HTTP replay failed: {error}"),
        };
        self.attempt = reply.attempt;
        self.attempt_changed = reply.attempt_changed.unwrap_or(false);
        if reply.ended || reply.wait_job.is_some() {
            self.wait_job = reply.wait_job.clone();
        }
        let stream = match reply.stream.as_deref() {
            None => None,
            Some("stdout") => Some(wrq_runner::Stream::Stdout),
            Some("stderr") => Some(wrq_runner::Stream::Stderr),
            Some("marker") => Some(wrq_runner::Stream::Marker),
            Some(value) => anyhow::bail!("unknown replay stream: {value}"),
        };
        // Older servers omit both fields: output may have more behind it, but a
        // queued-to-running transition cannot be detected without a phase.
        let more = reply.more.unwrap_or(!reply.text.is_empty());
        Ok(Chunk {
            text: reply.text,
            stream,
            service: reply.service,
            next: Cursor {
                seq: reply.next.seq,
                offset: reply.next.offset,
            },
            gap: reply.gap,
            ended: reply.ended,
            exit_code: reply.exit_code,
            phase: reply.phase.unwrap_or_default(),
            more,
        })
    }

    fn attempt(&self) -> (Option<u64>, bool) {
        (self.attempt, self.attempt_changed)
    }
}

const FAST_INTERVAL: Duration = Duration::from_secs(1);
const MEDIUM_INTERVAL: Duration = Duration::from_secs(5);
const SLOW_INTERVAL: Duration = Duration::from_secs(10);
const MEDIUM_AFTER: Duration = Duration::from_secs(60);
const SLOW_AFTER: Duration = Duration::from_secs(300);

#[derive(Default)]
struct Pace {
    failures: u32,
}

impl Pace {
    fn next_sleep(
        &mut self,
        now: Duration,
        last_event: Duration,
        more: bool,
        failed: bool,
    ) -> Duration {
        if failed {
            let seconds = 1_u64 << self.failures.min(4);
            self.failures = self.failures.saturating_add(1);
            return Duration::from_secs(seconds.min(10));
        }
        self.failures = 0;
        if more {
            return Duration::ZERO;
        }
        let silence = now.saturating_sub(last_event);
        if silence < MEDIUM_AFTER {
            FAST_INTERVAL
        } else if silence < SLOW_AFTER {
            MEDIUM_INTERVAL
        } else {
            SLOW_INTERVAL
        }
    }
}

fn is_event(previous_phase: Option<&str>, chunk: &Chunk, cursor: Cursor) -> bool {
    (previous_phase == Some("queued") && chunk.phase == "running")
        || (chunk.next > cursor && !chunk.text.is_empty())
}

pub(crate) trait Sleeper {
    fn now(&self) -> Instant;
    fn sleep(&mut self, duration: Duration);
}

impl<F: FnMut(Duration)> Sleeper for F {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&mut self, duration: Duration) {
        self(duration);
    }
}

pub(crate) fn sleep_interruptibly(
    mut duration: Duration,
    stop: &AtomicBool,
    sleep: &mut impl FnMut(Duration),
) {
    while !duration.is_zero() && !stop.load(Ordering::Relaxed) {
        let slice = duration.min(Duration::from_millis(100));
        sleep(slice);
        duration = duration.saturating_sub(slice);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "retry uses the follower's clock and state"
)]
fn retry_fault(
    error: anyhow::Error,
    lost: &mut Option<Instant>,
    failures: &mut u64,
    pace: &mut Pace,
    started: Instant,
    last_event: Duration,
    err: &mut impl Write,
    sleep: &mut impl Sleeper,
) -> Result<()> {
    if !error.is::<crate::transport::HttpFault>()
        && !error.is::<crate::transport::ConnectionFault>()
    {
        return Err(error);
    }
    let wait = crate::transport::number("WRQ_RECONNECT_SECS", crate::transport::RECONNECT_SECONDS)?;
    if lost.is_none() {
        writeln!(err, "{}", crate::transport::reconnecting(wait))?;
    }
    let start = *lost.get_or_insert_with(|| sleep.now());
    *failures = failures.saturating_add(1);
    if sleep.now().saturating_duration_since(start) >= Duration::from_secs(wait) {
        return Err(
            crate::transport::ConnectionFault(crate::transport::exhausted(
                &error.to_string(),
                wait,
                *failures,
            ))
            .into(),
        );
    }
    let delay = pace.next_sleep(
        sleep.now().saturating_duration_since(started),
        last_event,
        false,
        true,
    );
    sleep.sleep(delay);
    Ok(())
}

fn reset_progress_fault(reset: bool, lost: &mut Option<Instant>, failures: &mut u64) {
    if reset {
        *lost = None;
        *failures = 0;
    }
}

fn announce_attempt(
    client: &impl ReplayClient,
    seen: &mut Option<u64>,
    cursor: &mut Cursor,
    err: &mut impl Write,
) -> Result<()> {
    let (attempt, changed) = client.attempt();
    if let Some(number) = attempt {
        if changed {
            writeln!(err, "wrq: attempt {number} started")?;
            *cursor = Cursor { seq: 0, offset: 0 };
        } else if seen.is_none() && number > 1 {
            writeln!(err, "wrq: attempt {number}")?;
        }
        *seen = Some(number);
    }
    Ok(())
}

/// Print replay until completion, returning its exit code. An interrupt returns an I/O
/// `Interrupted` error; an exhausted reconnect window returns a `ConnectionFault`.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "the follower coordinates streams, cancellation, progress and polling"
)]
pub(crate) fn follow_job(
    client: &mut impl ReplayClient,
    id: &str,
    mut cursor: Cursor,
    main: Option<&str>,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
    _idle: Duration,
    sleep: &mut impl Sleeper,
) -> Result<i32> {
    let mut lost = None;
    let mut failures = 0_u64;
    let mut progress_lost = None;
    let mut progress_failures = 0_u64;
    let interval = Duration::from_secs(crate::transport::number("WRQ_PROGRESS_SECS", 10)?);
    let started = sleep.now();
    let mut progress = None;
    let mut last_event = Duration::ZERO;
    let mut previous_phase = None;
    let mut pace = Pace::default();
    let mut seen_attempt = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
        }
        let chunk = match client.replay(id, cursor) {
            Ok(chunk) => chunk,
            Err(error) => {
                retry_fault(
                    error,
                    &mut lost,
                    &mut failures,
                    &mut pace,
                    started,
                    last_event,
                    err,
                    sleep,
                )?;
                continue;
            }
        };
        lost = None;
        failures = 0;
        let offset = cursor.offset;
        announce_attempt(client, &mut seen_attempt, &mut cursor, err)?;
        let now = sleep.now().saturating_duration_since(started);
        if is_event(previous_phase.as_deref(), &chunk, cursor) {
            last_event = now;
        }
        previous_phase = Some(chunk.phase.clone());
        let advanced = chunk.next > cursor;
        if advanced {
            print_chunk(&chunk, offset, main, out, err)?;
            cursor = chunk.next;
        }
        if chunk.ended {
            return chunk.exit_code.context("ended replay has no exit code");
        }
        let previous_progress = progress;
        let progress_time = match report_progress(
            client,
            id,
            &chunk.phase,
            err,
            &mut progress,
            interval,
            sleep,
        ) {
            Ok(time) => time,
            Err(error) => {
                retry_fault(
                    error,
                    &mut progress_lost,
                    &mut progress_failures,
                    &mut pace,
                    started,
                    last_event,
                    err,
                    sleep,
                )?;
                continue;
            }
        };
        reset_progress_fault(
            progress != previous_progress,
            &mut progress_lost,
            &mut progress_failures,
        );
        let delay = pace
            .next_sleep(now, last_event, chunk.more, false)
            .saturating_sub(progress_time);
        if !delay.is_zero() {
            let previous_progress = progress;
            let result = sleep_with_progress(
                client,
                id,
                &chunk.phase,
                err,
                &mut progress,
                interval,
                delay,
                stop,
                sleep,
            );
            reset_progress_fault(
                progress != previous_progress,
                &mut progress_lost,
                &mut progress_failures,
            );
            if let Err(error) = result {
                retry_fault(
                    error,
                    &mut progress_lost,
                    &mut progress_failures,
                    &mut pace,
                    started,
                    last_event,
                    err,
                    sleep,
                )?;
            }
        }
    }
}

fn print_chunk(
    chunk: &Chunk,
    offset: u64,
    main: Option<&str>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<()> {
    let build = chunk.service.as_deref() == Some("build:");
    if chunk.gap && !build {
        writeln!(err, "wrq: output omitted by retention")?;
    }
    if !build
        && chunk.stream != Some(wrq_runner::Stream::Marker)
        && main.is_some_and(|name| chunk.service.as_deref() != Some(name))
    {
        return Ok(());
    }
    let target: &mut dyn Write = if chunk.stream == Some(wrq_runner::Stream::Stdout) {
        out
    } else {
        err
    };
    if build && (offset == 0 || chunk.gap) {
        write!(target, "build: ")?;
    }
    write!(target, "{}", chunk.text)?;
    if (build || chunk.stream == Some(wrq_runner::Stream::Stderr))
        && chunk.next.offset == 0
        && !chunk.text.ends_with('\n')
    {
        writeln!(target)?;
    }
    Ok(target.flush()?)
}

#[expect(
    clippy::too_many_arguments,
    reason = "the sleep retains the follower's clock, progress and cancellation"
)]
fn sleep_with_progress(
    client: &mut impl ReplayClient,
    id: &str,
    phase: &str,
    err: &mut impl Write,
    last: &mut Option<Instant>,
    interval: Duration,
    mut remaining: Duration,
    stop: &AtomicBool,
    sleep: &mut impl Sleeper,
) -> Result<()> {
    if phase != "queued" || interval.is_zero() {
        sleep.sleep(remaining);
        return Ok(());
    }
    while !remaining.is_zero() && !stop.load(Ordering::Relaxed) {
        let now = sleep.now();
        let due_in = last.map_or(Duration::ZERO, |last| {
            interval.saturating_sub(now.saturating_duration_since(last))
        });
        if due_in.is_zero() {
            let elapsed = report_progress(client, id, phase, err, last, interval, sleep)?;
            remaining = remaining.saturating_sub(elapsed);
        } else {
            let slice = remaining.min(due_in);
            sleep.sleep(slice);
            let elapsed = sleep.now().saturating_duration_since(now);
            remaining = remaining.saturating_sub(slice.max(elapsed));
        }
    }
    Ok(())
}

pub(crate) fn progress_due(last: Option<Instant>, interval: Duration, now: Instant) -> bool {
    last.is_none_or(|last| now.saturating_duration_since(last) >= interval)
}

fn report_progress(
    client: &mut impl ReplayClient,
    id: &str,
    phase: &str,
    err: &mut impl Write,
    last: &mut Option<Instant>,
    interval: Duration,
    sleep: &impl Sleeper,
) -> Result<Duration> {
    let now = sleep.now();
    if phase == "queued" && progress_due(*last, interval, now) {
        if let Some(line) = client.progress(id)? {
            writeln!(err, "wrq: job {id} {line}")?;
        }
        let finished = sleep.now();
        *last = Some(finished);
        return Ok(finished.saturating_duration_since(now));
    }
    Ok(Duration::ZERO)
}

#[cfg(test)]
#[path = "tests/follow_tests.rs"]
mod tests;

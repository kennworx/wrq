//! HTTP job replay and foreground lease ownership.
//! Keeps replay cursors, service filtering and final job details together.

use super::{
    interrupted, job_explanation, now_ms, source, transport, AtomicBool, Context, Duration,
    LogLine, Ordering, Request, Result, Stream, Write,
};

/// The service that runs a job's command when the job starts sidecars; none for a job without.
pub(crate) fn main_service(job: &wrq_manager::Job) -> Option<String> {
    if let Some(service) = &job.main_service {
        return (!service.is_empty()).then(|| service.clone());
    }
    let file = wrq_core::JobFile::parse_saved(&job.job_file).ok()?;
    let container = file.job(&job.name).ok()?;
    (!container.sidecars.is_empty()).then(|| container.service.clone())
}

/// Print output records on the stream they came from, leaving out the lines of every service but
/// `main` when it is given. A marker is wrq's own, not a service's, and always prints.
pub(crate) fn replay(
    logs: Vec<LogLine>,
    main: Option<&str>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Result<()> {
    let mut stderr_unterminated = false;
    for line in logs {
        let build = line.service == "build:";
        if !build && line.stream != Stream::Marker && main.is_some_and(|main| main != line.service)
        {
            continue;
        }
        let target: &mut dyn Write = if line.stream == Stream::Stdout {
            out
        } else {
            err
        };
        if build {
            write!(target, "build: ")?;
        }
        write!(target, "{}", line.text)?;
        if line.newline || build {
            writeln!(target)?;
        }
        if line.stream != Stream::Stdout {
            stderr_unterminated = !line.newline && !build;
        }
    }
    if stderr_unterminated {
        writeln!(err)?;
    }
    Ok(())
}

pub(crate) fn wait_request(
    id: &str,
    lease: Option<String>,
    directory: &std::path::Path,
) -> Result<Request> {
    let mut request = Request::new("wait");
    request.id = Some(id.into());
    request.build_feed = lease.is_none();
    if lease.is_some() {
        request.worktree = Some(source::identify(directory)?.1.worktree);
    }
    request.lease = lease;
    Ok(request)
}

pub(crate) fn http_wait_allowed(url: &str) -> bool {
    !url.is_empty()
}

#[derive(Debug)]
pub(crate) struct LeaseFailure(pub(crate) anyhow::Error);
impl std::fmt::Display for LeaseFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}
impl std::error::Error for LeaseFailure {}

pub(crate) struct FirstReplay {
    pub(crate) first: Option<Result<crate::follow::Chunk>>,
    pub(crate) client: crate::follow::HttpReplay,
    pub(crate) lease: Option<crate::lease::LeaseGuard>,
}

impl crate::follow::ReplayClient for FirstReplay {
    fn replay(&mut self, id: &str, cursor: crate::follow::Cursor) -> Result<crate::follow::Chunk> {
        if let Some(lease) = &self.lease {
            lease.check().map_err(LeaseFailure)?;
        }
        self.first
            .take()
            .unwrap_or_else(|| self.client.replay(id, cursor))
    }

    fn attempt(&self) -> (Option<u64>, bool) {
        self.client.attempt()
    }

    fn progress(&mut self, id: &str) -> Result<Option<String>> {
        if let Some(lease) = &self.lease {
            lease.check().map_err(LeaseFailure)?;
        }
        let job = http_job_once(id, &self.client.base, &self.client.transport)?;
        if job.phase != wrq_runner::Phase::Queued {
            return Ok(None);
        }
        Ok(Some(
            job.progress
                .clone()
                .unwrap_or_default()
                .line(&job, now_ms()),
        ))
    }
}

fn http_job(id: &str, http: &crate::http_transport::UreqTransport) -> Result<wrq_manager::Job> {
    http_job_with(id, |request| {
        transport::call_with_transport(request, Some(http))
    })
}

fn http_job_once(
    id: &str,
    base: &str,
    http: &crate::http_transport::UreqTransport,
) -> Result<wrq_manager::Job> {
    http_job_with(id, |request| {
        let reply = if request.verb == "status" {
            let seconds = transport::request_call_seconds(request, false)?;
            crate::http_reads::read(base, request, Duration::from_secs(seconds), false)?
        } else {
            crate::http_reads::read_with_transport(base, request, http, false)?
        };
        reply.context("HTTP progress request unavailable")
    })
}

pub(crate) fn http_job_with(
    id: &str,
    mut call: impl FnMut(&Request) -> Result<wrq_manager::Response>,
) -> Result<wrq_manager::Job> {
    let mut listing = Request::new("ls");
    listing.id = Some(id.to_owned());
    let listed = call(&listing)?;
    let job = listed
        .jobs
        .iter()
        .find(|job| job.id == id)
        .context("coordinator did not return the waited job")?;
    if job.main_service.is_some() {
        return Ok(job.clone());
    }
    let mut status = Request::new("status");
    status.worktree = Some(job.source.worktree.clone());
    let details = call(&status)?;
    if details.truncated {
        eprintln!("wrq: status: level series omitted; use the job page for full progress");
    }
    details
        .jobs
        .into_iter()
        .find(|job| job.id == id)
        .context("coordinator did not return the waited job")
}

fn replay_job(client: &crate::follow::HttpReplay) -> Option<wrq_manager::Job> {
    let value = serde_json::to_value(&client.wait_job.as_ref()?.job).ok()?;
    serde_json::from_value(value).ok()
}

fn replay_main_service(
    sidecars: bool,
    client: &crate::follow::HttpReplay,
    replay_has_job: bool,
    job: Option<&wrq_manager::Job>,
) -> Option<String> {
    if sidecars {
        None
    } else if replay_has_job {
        client
            .wait_job
            .as_ref()
            .and_then(|info| info.main_service.clone())
    } else {
        job.and_then(main_service)
    }
}

#[cfg(test)]
pub(crate) fn http_wait(
    base: &str,
    id: &str,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
) -> Result<Option<u8>> {
    http_wait_with_lease(base, id, sidecars, out, err, stop, None)
}

#[cfg(test)]
pub(crate) fn http_wait_with_lease(
    base: &str,
    id: &str,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
    request: Option<&Request>,
) -> Result<Option<u8>> {
    http_wait_with_lease_inner(base, id, sidecars, out, err, stop, request, None)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal HTTP follow entry threading optional captured job slot"
)]
pub(super) fn http_wait_with_lease_inner(
    base: &str,
    id: &str,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
    request: Option<&Request>,
    captured_job: Option<&mut Option<wrq_manager::Job>>,
) -> Result<Option<u8>> {
    use crate::follow::{Cursor, HttpReplay, ReplayClient};
    let foreground = request.filter(|request| request.lease.is_some());
    let verdict_only = request.is_some_and(|request| request.verdict_only);
    if stop.load(Ordering::Relaxed) {
        return Ok(Some(interrupted(id, foreground.is_some())));
    }
    let mut client = HttpReplay::new(
        base.to_owned(),
        Duration::from_secs(transport::call_seconds()?),
    );
    client.transport = client.transport.with_build_feed(foreground.is_none());
    client.transport.set_verdict_only(verdict_only);
    let cursor = Cursor { seq: 0, offset: 0 };
    // Once replay has returned output, switching to exec would lose the byte offset and replay it.
    let initial = client.replay(id, cursor);
    client.transport.set_verdict_only(false);
    let first = match initial {
        Ok(chunk) => Ok(chunk),
        Err(error) if error.is::<transport::ConnectionFault>() => return Ok(None),
        Err(error) if error.is::<transport::HttpFault>() => Err(error),
        Err(error) => return Err(error),
    };
    let lease = match foreground {
        Some(request) if !first.as_ref().is_ok_and(|chunk| chunk.ended) => {
            Some(crate::lease::LeaseGuard::start_with_transport(
                base.into(),
                id.into(),
                request
                    .worktree
                    .clone()
                    .context("missing foreground worktree")?,
                request.lease.clone().context("missing foreground lease")?,
                Duration::from_millis(transport::number("WRQ_POLL_MS", 500)?),
                client.transport.clone(),
                Duration::from_secs(transport::number(
                    "WRQ_RECONNECT_SECS",
                    transport::RECONNECT_SECONDS,
                )?),
            ))
        }
        _ => None,
    };
    let initial_job = replay_job(&client);
    let replay_has_job = initial_job.is_some();
    let job = if sidecars || replay_has_job {
        initial_job
    } else {
        Some(http_job(id, &client.transport)?)
    };
    let main = replay_main_service(sidecars, &client, replay_has_job, job.as_ref());
    let finished_job =
        job.filter(|job| job.outcome.is_some() && first.as_ref().is_ok_and(|chunk| chunk.ended));
    let mut client = FirstReplay {
        first: Some(first),
        client,
        lease,
    };
    let result = crate::follow::follow_job(
        &mut client,
        id,
        cursor,
        main.as_deref(),
        out,
        err,
        stop,
        Duration::from_millis(transport::number("WRQ_POLL_MS", 500)?),
        &mut |duration| crate::follow::sleep_interruptibly(duration, stop, &mut std::thread::sleep),
    );
    if result.is_err() && stop.load(Ordering::Relaxed) {
        return Ok(Some(interrupted(id, foreground.is_some())));
    }
    client
        .lease
        .take()
        .map(crate::lease::LeaseGuard::finish)
        .transpose()?;
    finish_http_follow(result, id, finished_job, &client.client, err, captured_job)
}

fn finish_http_follow(
    result: Result<i32>,
    id: &str,
    finished_job: Option<wrq_manager::Job>,
    client: &crate::follow::HttpReplay,
    err: &mut impl Write,
    captured_job: Option<&mut Option<wrq_manager::Job>>,
) -> Result<Option<u8>> {
    match result {
        Ok(code) => {
            let job = finished_job
                .or_else(|| replay_job(client))
                // Optional details must not restart the reconnect timer after the job ended.
                .or_else(|| http_job_once(id, &client.base, &client.transport).ok());
            if let Some(job) = &job {
                crate::http_transport::record_job_timing(job.submitted_ms, job.ended_ms);
            }
            if let Some(slot) = captured_job {
                *slot = job.clone();
            }
            match job.and_then(|job| job.outcome.clone().map(|outcome| (job, outcome))) {
                Some((job, outcome)) => {
                    writeln!(err, "wrq: job {id} {}", job_explanation(&job, &outcome))?;
                }
                None => writeln!(err, "wrq: job {id}: outcome unavailable")?,
            }
            Ok(Some(u8::try_from(code).unwrap_or(70)))
        }
        Err(error) => match error.downcast::<LeaseFailure>() {
            Ok(failure) => Err(failure.0),
            Err(error) => Err(error),
        },
    }
}

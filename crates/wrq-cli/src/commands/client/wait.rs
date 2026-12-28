//! Foreground and explicit wait commands.
//! Streams HTTP or exec replies and cancels foreground jobs on interruption.

use super::{
    build_tla_summary, config, http_wait_allowed, http_wait_with_lease_inner, job_explanation,
    main_service, replay, source, transport, wait_request, AtomicBool, Context, Duration, Instant,
    Ordering, Request, Result, Write,
};

pub(super) fn wait_command(
    id: &str,
    replay: bool,
    sidecars: bool,
    summary: bool,
    json: bool,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    let mut request = wait_request(id, None, &std::env::current_dir()?)?;
    if !summary {
        request.verdict_only = !replay;
        return wait_with_request(id, sidecars, out, &mut std::io::stderr(), stop, request);
    }
    request.verdict_only = false;
    let mut captured = Vec::new();
    let mut captured_err = Vec::new();
    let mut captured_job = None;
    let code = wait_with_request_inner(
        id,
        sidecars,
        &mut captured,
        &mut captured_err,
        stop,
        request,
        Some(&mut captured_job),
    )?;
    if stop.load(Ordering::Relaxed) {
        return Ok(code);
    }
    let log_text = String::from_utf8_lossy(&captured);
    let summary_val = build_tla_summary(id, captured_job.as_ref(), i32::from(code), &log_text);
    if json {
        serde_json::to_writer(&mut *out, &summary_val)?;
        writeln!(out)?;
    } else {
        write!(out, "{}", wrq_runner::format_tla_summary_text(&summary_val))?;
    }
    Ok(code)
}

pub(crate) fn wait(
    id: &str,
    lease: Option<String>,
    sidecars: bool,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    wait_with_err(id, lease, sidecars, out, &mut std::io::stderr(), stop)
}

pub(crate) fn wait_with_err(
    id: &str,
    lease: Option<String>,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    let request = wait_request(id, lease, &std::env::current_dir()?)?;
    wait_with_request(id, sidecars, out, err, stop, request)
}

fn wait_with_request(
    id: &str,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
    request: Request,
) -> Result<u8> {
    wait_with_request_inner(id, sidecars, out, err, stop, request, None)
}

pub(super) fn wait_with_request_inner(
    id: &str,
    sidecars: bool,
    out: &mut impl Write,
    err: &mut impl Write,
    stop: &AtomicBool,
    mut request: Request,
    mut captured_job: Option<&mut Option<wrq_manager::Job>>,
) -> Result<u8> {
    crate::http_transport::begin_job_timing();
    let settings = config::effective()?;
    if http_wait_allowed(&settings.url.value) {
        if let Some(code) = http_wait_with_lease_inner(
            &settings.url.value,
            id,
            sidecars,
            out,
            err,
            stop,
            Some(&request),
            captured_job.as_deref_mut(),
        )? {
            return Ok(code);
        }
    }
    let interval = Duration::from_secs(transport::number("WRQ_PROGRESS_SECS", 10)?);
    let mut progress = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(interrupted(id, request.lease.is_some()));
        }
        let reply = match transport::call(&request) {
            Ok(reply) => reply,
            Err(_) if stop.load(Ordering::Relaxed) => {
                return Ok(interrupted(id, request.lease.is_some()))
            }
            Err(error) => return Err(error),
        };
        let main = if sidecars {
            None
        } else {
            reply.jobs.first().and_then(main_service)
        };
        replay(reply.logs, main.as_deref(), out, err)?;
        out.flush()?;
        request.after = reply.cursor;
        request.verdict_only = false;
        let job = reply
            .jobs
            .first()
            .context("coordinator did not return the waited job")?;
        if let Some(outcome) = &job.outcome {
            crate::http_transport::record_job_timing(job.submitted_ms, job.ended_ms);
            if let Some(slot) = captured_job {
                *slot = Some(job.clone());
            }
            writeln!(err, "wrq: job {id} {}", job_explanation(job, outcome))?;
            return Ok(u8::try_from(outcome.exit_code()).unwrap_or(70));
        }
        let now = Instant::now();
        if job.phase == wrq_runner::Phase::Queued
            && crate::follow::progress_due(progress, interval, now)
        {
            writeln!(err, "wrq: job {id} {}", reply.progress)?;
            progress = Some(now);
        }
        std::thread::sleep(Duration::from_millis(transport::number(
            "WRQ_POLL_MS",
            500,
        )?));
    }
}

pub(super) fn interrupted(id: &str, foreground: bool) -> u8 {
    if foreground {
        let mut cancel = Request::new("cancel");
        cancel.id = Some(id.into());
        let result = std::env::current_dir()
            .map_err(Into::into)
            .and_then(|dir| source::identify(&dir))
            .and_then(|(_, source)| {
                cancel.worktree = Some(source.worktree);
                transport::call(&cancel)
            });
        if let Err(error) = result {
            eprintln!("wrq: job {id}: cancellation could not be delivered: {error}; the foreground lease will expire");
        }
    }
    eprintln!("wrq: job {id}: client interrupted");
    130
}

//! TLA controls, standalone checks and retained-log summaries.
//! Translates model commands into manager requests and structured results.

use super::{
    config, manager_credential, source, transport, wait_command, wait_request,
    wait_with_request_inner, AtomicBool, Duration, Ordering, Outcome, Path, Request, Result,
    TlaCommand, UnixMillis, Write,
};

pub(super) fn tla(command: &TlaCommand, out: &mut impl Write, stop: &AtomicBool) -> Result<u8> {
    let (verb, id) = match command {
        TlaCommand::Runs(args) => return crate::history::runs(args, out),
        TlaCommand::Series { run } => return crate::history::series(run, out),
        TlaCommand::Trace { id, json } => return tla_trace_command(id, *json, out, stop),
        TlaCommand::Check(args) => return tla_check_command(args, out, stop),
        TlaCommand::Sizes { json } => return crate::hosts::run_sizes(*json, out),
        TlaCommand::Resume { id, .. } => ("resume", id),
        TlaCommand::Pause { id, .. } => ("pause", id),
        TlaCommand::Freeze { id } => ("freeze", id),
        TlaCommand::Unfreeze { id } => ("unfreeze", id),
        TlaCommand::Hold { id, .. } => ("hold", id),
        TlaCommand::Release { id } => ("release", id),
    };
    let mut request = Request::new(verb);
    request.id = Some(id.clone());
    if let TlaCommand::Pause { manager, .. } | TlaCommand::Resume { manager, .. } = command {
        request.worktree = Some(source::identify(&std::env::current_dir()?)?.1.worktree);
        request.manager_credential = manager_credential(manager);
    }
    match command {
        TlaCommand::Resume {
            size,
            timeout,
            memory,
            ..
        } => {
            request.resume = Some(wrq_manager::Resume {
                size: *size,
                timeout_secs: timeout.map(|timeout| timeout.duration().as_secs()),
                memory_mib: memory.map(|memory| memory.bytes().div_ceil(1 << 20)),
            });
        }
        TlaCommand::Hold { reason, .. } => request.reason.clone_from(reason),
        _ => {}
    }
    transport::call(&request)?;
    // `resume` has always printed the id alone; the other controls say what was asked.
    if verb == "resume" {
        writeln!(out, "{id}")?;
    } else {
        writeln!(out, "{id} {verb}")?;
    }
    Ok(0)
}

fn resolve_check_source(spec: &Path, cwd: &Path) -> Result<wrq_manager::Source> {
    let spec_dir = spec
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(cwd);
    let mut source = source::identify(cwd)
        .or_else(|_| source::identify(spec_dir))
        .map(|(_, s)| s)
        .unwrap_or_else(|_| {
            let canonical =
                std::fs::canonicalize(spec_dir).unwrap_or_else(|_| spec_dir.to_path_buf());
            let project = canonical
                .file_name()
                .and_then(std::ffi::OsStr::to_str)
                .unwrap_or("tla")
                .to_owned();
            wrq_manager::Source {
                project,
                worktree: canonical.display().to_string(),
                agent: std::env::var("WRQ_AGENT").ok(),
                branch: None,
                repository: None,
                owner: None,
            }
        });
    let owner = config::effective()?.owner.value;
    source.owner = (!owner.is_empty()).then_some(owner);
    Ok(source)
}

fn tla_check_command(
    args: &crate::cli::TlaCheckArgs,
    out: &mut impl Write,
    stop: &AtomicBool,
) -> Result<u8> {
    let cwd = std::env::current_dir()?;
    let source = resolve_check_source(&args.spec, &cwd)?;
    let submission = crate::tla::prepare_check(args, &source)?;
    let id = submission.id.clone();
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    transport::call(&request)?;
    if args.wait || args.summary {
        return wait_command(&id, false, false, args.summary, args.json, out, stop);
    }
    writeln!(out, "{id}")?;
    Ok(0)
}

fn tla_trace_command(id: &str, json: bool, out: &mut impl Write, stop: &AtomicBool) -> Result<u8> {
    let mut request = wait_request(id, None, &std::env::current_dir()?)?;
    request.verdict_only = false;
    let mut captured = Vec::new();
    let mut captured_err = Vec::new();
    let code = wait_with_request_inner(
        id,
        false,
        &mut captured,
        &mut captured_err,
        stop,
        request,
        None,
    )?;
    if stop.load(Ordering::Relaxed) {
        return Ok(code);
    }
    let trace = wrq_runner::parse_tla_trace(&String::from_utf8_lossy(&captured));
    if json {
        serde_json::to_writer(&mut *out, &trace)?;
        writeln!(out)?;
    } else {
        write!(out, "{}", wrq_runner::format_tla_trace_text(&trace))?;
    }
    Ok(0)
}

pub(crate) fn build_tla_summary(
    id: &str,
    job: Option<&wrq_manager::Job>,
    exit_code: i32,
    log: &str,
) -> wrq_runner::TlaSummary {
    let parsed_facts = wrq_runner::summarize_tla_log(log);
    let stored_facts = job
        .and_then(|j| j.attempt.as_ref())
        .and_then(|a| a.facts.as_ref());
    let errors = stored_facts
        .map(|f| f.tla.errors.as_slice())
        .filter(|e| !e.is_empty())
        .unwrap_or(&parsed_facts.errors);
    let counts = stored_facts
        .and_then(|f| f.tla.counts)
        .or(parsed_facts.counts)
        .map(|c| {
            wrq_runner::TlaSummaryCounts::from_counts(
                c,
                wrq_runner::detect_optimization_reduced(log),
            )
        });
    let violation = wrq_runner::parse_tla_violation(errors);
    let parse_error = wrq_runner::parse_tla_parse_error(errors);
    let trace = wrq_runner::parse_tla_trace(log);
    let engine = job
        .and_then(|j| j.tla.as_ref())
        .and_then(|t| t.identity.split_whitespace().next())
        .map(str::to_owned);
    let outcome = job
        .and_then(|j| j.outcome.as_ref())
        .map_or_else(|| fallback_outcome_label(exit_code), outcome_kind_label);
    let running = job.map_or(Duration::ZERO, |j| {
        let attempt = stored_facts.map_or_else(
            || {
                j.attempt
                    .as_ref()
                    .and_then(|a| a.ended_ms.map(|end| (a.started_ms, end)))
                    .map_or(Duration::ZERO, |(start, end)| {
                        UnixMillis::from_millis(end)
                            .saturating_duration_since(UnixMillis::from_millis(start))
                    })
            },
            |f| Duration::from_millis(f.elapsed_ms),
        );
        Duration::from_millis(j.prior_running_ms).saturating_add(attempt)
    });
    wrq_runner::TlaSummary {
        id: id.to_owned(),
        engine,
        outcome,
        exit_code,
        violation_type: violation.as_ref().map(|v| v.kind.clone()),
        violation_name: violation.and_then(|v| v.name),
        parse_error,
        counts,
        running_ms: u64::try_from(running.as_millis()).unwrap_or(u64::MAX),
        trace_length: trace.states.len(),
        actions: trace.actions,
        lasso: trace.lasso,
    }
}

fn fallback_outcome_label(exit_code: i32) -> String {
    match exit_code {
        0 => "passed",
        70 => "error",
        75 => "paused",
        124 => "timeout",
        130 => "cancelled",
        137 => "oom",
        _ => "failed",
    }
    .to_owned()
}

fn outcome_kind_label(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Passed => "passed",
        Outcome::Unexpected => "unexpected",
        Outcome::Failed(_) => "failed",
        Outcome::Oom => "oom",
        Outcome::Timeout => "timeout",
        Outcome::Cancelled => "cancelled",
        Outcome::Paused(_) => "paused",
        Outcome::Error(_) => "error",
    }
    .to_owned()
}

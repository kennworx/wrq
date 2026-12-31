//! Job list and status reads and rendering.
//! Preserves scope, pagination, progress and attempt details across transports.

use super::{
    now, queue_hold_note, runner_usage, source, span, transport, Cow, Duration, LsArgs, Outcome,
    PauseKind, Request, Result, UnixMillis, Write,
};

const CPU_READING_STALE: Duration = Duration::from_secs(40);

/// `wrq status`: the jobs, or with `--runner` what the runner uses of its own.
pub(super) fn status(args: &crate::cli::StatusArgs, out: &mut impl Write) -> Result<u8> {
    if args.runner {
        let reply = transport::call(&Request::new("version"))?;
        if args.scope.json {
            serde_json::to_writer(&mut *out, &reply)?;
            writeln!(out)?;
            Ok(0)
        } else {
            runner_usage(out, &reply)
        }
    } else {
        list("status", &args.scope, None, args.id.as_deref(), out)
    }
}

pub(crate) fn write_image_reports(
    out: &mut impl Write,
    reports: &std::collections::BTreeMap<String, wrq_core::ImageReport>,
) -> Result<()> {
    for (host, report) in reports {
        writeln!(out, "{host} images: {} ({} wrq-produced), {} bytes estimated (shared layers may count more than once)", report.count, report.wrq_count, report.total_bytes)?;
        let note = report
            .sweep_error
            .as_deref()
            .map_or_else(String::new, |error| format!("; {error}"));
        let (sweep_ms, removed) = (report.sweep_ms, report.removed);
        writeln!(
            out,
            "  last sweep: {sweep_ms} Unix ms; removed {removed}{note}"
        )?;
        if report.warn {
            writeln!(
                out,
                "  warning: image count {} exceeds image_count_warn ({})",
                report.count, report.count_warn
            )?;
        }
        if let Some(dangling) = report.dangling {
            writeln!(out, "  dangling: {dangling}")?;
        }
        if let Some(passes) = report.no_progress_passes {
            writeln!(
                out,
                "  consecutive over-limit sweeps with no removals: {passes}"
            )?;
        }
        for (reason, count) in &report.kept {
            writeln!(out, "  kept {count}: {reason}")?;
        }
    }
    Ok(())
}

fn write_status_image_reports(
    out: &mut impl Write,
    scope: &crate::cli::Scope,
    reply: &wrq_manager::Response,
) -> Result<()> {
    // Keep the machine-readable job list on stdout unchanged.
    if scope.json {
        write_image_reports(&mut std::io::stderr().lock(), &reply.image_reports)
    } else {
        write_image_reports(out, &reply.image_reports)
    }
}

pub(super) fn list(
    verb: &str,
    scope: &crate::cli::Scope,
    filter: Option<&LsArgs>,
    id: Option<&str>,
    out: &mut impl Write,
) -> Result<u8> {
    let mut request = Request::new(verb);
    request.id = id.map(str::to_owned);
    if !scope.all {
        request.worktree = Some(source::identify(&std::env::current_dir()?)?.1.worktree);
    }
    if let Some(args) = filter {
        request.limit = args.limit.map(|limit| {
            if limit > 200 {
                eprintln!("wrq: limit {limit} capped at 200");
            }
            limit.min(200)
        });
        request.before.clone_from(&args.before);
    }
    let mut reply = transport::call(&request)?;
    if let Some(jobs) = reply.recovering {
        eprintln!("{}", recovering_note(jobs, reply.recovery_checked));
    }
    if verb == "status" {
        write_status_image_reports(out, scope, &reply)?;
        if let Some(status) = &reply.forgejo_status {
            eprintln!("{}", forgejo_note(status));
        }
        if let Some(hold) = &reply.queue_hold {
            eprintln!("wrq: {}", queue_hold_note(hold, now()));
        }
        if let Some(omitted) = reply.omitted {
            let prefix = if scope.all { "wrq ls --all" } else { "wrq ls" };
            let hint = reply.next.as_ref().map_or_else(
                || prefix.to_owned(),
                |cursor| format!("{prefix} --before='{}'", cursor.replace('\'', "'\\''")),
            );
            eprintln!("wrq: status: {omitted} jobs omitted (output too large); use {hint}");
        } else if reply.truncated {
            eprintln!("wrq: status: level series omitted; use the job page for full progress");
        }
        if let Some(counts) = &reply.job_counts {
            let total: u64 = counts.values().sum();
            if total > reply.jobs.len() as u64 {
                eprintln!(
                    "wrq: status is truncated: showing {} of {total} jobs",
                    reply.jobs.len()
                );
            }
        }
    }
    let all_pages = filter.is_some_and(|args| args.all_pages);
    let mut snapshot_age = reply.snapshot_age_ms.map(Duration::from_millis);
    let mut jobs = std::mem::take(&mut reply.jobs);
    let mut seen = std::collections::HashSet::new();
    while all_pages && reply.next.is_some() {
        let next = reply.next.take().expect("continuation exists");
        anyhow::ensure!(
            seen.insert(next.clone()),
            "job-list cursor repeated: {next}"
        );
        request.before = Some(next);
        reply = transport::call(&request)?;
        snapshot_age = snapshot_age.max(reply.snapshot_age_ms.map(Duration::from_millis));
        jobs.append(&mut reply.jobs);
    }
    if let ("ls", Some(age)) = (verb, snapshot_age) {
        eprintln!("wrq: queue snapshot: {}s old", age.as_secs());
    }
    let jobs: Vec<_> = jobs
        .into_iter()
        .filter(|job| id.is_none_or(|id| job.id == id))
        .filter(|job| filter.is_none_or(|args| listed(job, args)))
        .collect();
    write_listed_jobs(&jobs, verb, scope, id.is_some(), out)?;
    if let (Some(args), Some(next)) = (filter, &reply.next) {
        let more = format!("more: {}", next_ls_command(scope, args, next));
        if scope.json {
            eprintln!("{more}");
        } else {
            writeln!(out, "{more}")?;
        }
    }
    Ok(0)
}

pub(crate) fn next_ls_command(scope: &crate::cli::Scope, args: &LsArgs, next: &str) -> String {
    use std::fmt::Write as _;
    let mut command = String::from("wrq ls");
    for (enabled, flag) in [
        (scope.all, " --all"),
        (scope.json, " --json"),
        (args.paused, " --paused"),
        (args.at_cap, " --at-cap"),
    ] {
        if enabled {
            command.push_str(flag);
        }
    }
    if let Some(limit) = args.limit {
        write!(command, " --limit {}", limit.min(200)).expect("writing to a string");
    }
    if next
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "-_./".contains(ch))
        && !next.is_empty()
        && !next.starts_with('-')
    {
        write!(command, " --before {next}").expect("writing to a string");
    } else {
        write!(command, " --before='{}'", next.replace('\'', "'\\''"))
            .expect("writing to a string");
    }
    command
}

pub(crate) fn forgejo_note(status: &str) -> String {
    format!("wrq: forgejo: {status}")
}

/// Text `--paused` includes cap stops; keep the existing JSON filter for scripts.
pub(crate) fn listed(job: &wrq_manager::Job, args: &LsArgs) -> bool {
    match job.pause_kind() {
        _ if !args.paused && !args.at_cap => true,
        Some(PauseKind::Cap) => args.at_cap || (args.paused && !args.scope.json),
        Some(_) => args.paused,
        // A job in the paused phase with no pause for outcome (the memory limit stopped it with a
        // kept checkpoint) waits for the owner too; the page lists it under Paused.
        None => args.paused && job.phase == wrq_runner::Phase::Paused,
    }
}

/// The phase column: a paused job says what it waits for (`Paused`, `AtCap`, or the system's own
/// `Interrupted` and `ResumeFailed`), any other job the phase.
fn phase_word(job: &wrq_manager::Job) -> String {
    if job.cleaning_up {
        return "Cleaning up".into();
    }
    match job.pause_kind() {
        Some(PauseKind::Cap) => "AtCap".into(),
        Some(PauseKind::Interrupted) => "Interrupted".into(),
        Some(PauseKind::ResumeFailed) => "ResumeFailed".into(),
        Some(PauseKind::Requested) | None => format!("{:?}", job.phase),
    }
}

/// The outcome column: the outcome, a pause by its text alone (its kind is in the phase column).
fn outcome_word(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Paused(pause) => format!("Paused({:?})", pause.text),
        other => format!("{other:?}"),
    }
}

/// What `status` and `ls` say while the service reconciles its start: not an error, and the list
/// that follows is what the ledger last knew.
pub(crate) fn recovering_note(jobs: usize, checked: Option<usize>) -> String {
    let progress = checked.map_or_else(String::new, |checked| {
        format!(" ({checked} of {jobs} checked)")
    });
    format!(
        "wrq: recovering: checking {jobs} running job{} against Docker{progress}; the list is the ledger's and may change",
        if jobs == 1 { "" } else { "s" }
    )
}

fn source_text(job: &wrq_manager::Job) -> String {
    let Some(source) = &job.forgejo else {
        let owner = job
            .source
            .owner
            .as_ref()
            .map_or_else(String::new, |owner| format!(" owner={owner:?}"));
        return format!("{} {}{owner}", job.source.project, job.source.worktree);
    };
    let mut text = source.forge_name.as_ref().map_or_else(
        || format!("{} {}", source.forge, source.project),
        |name| format!("{} {name}: {}", source.forge, source.project),
    );
    if let Some(commit) = &source.commit {
        text.push_str(" @ ");
        text.push_str(commit);
    }
    if let Some(run) = source.run {
        text.push_str(" · run ");
        text.push_str(&run.to_string());
    }
    if let Some(reference) = &source.r#ref {
        text.push_str(" (");
        text.push_str(reference);
        text.push(')');
    }
    if let Some(workflow) = &source.workflow_id {
        text.push_str(" · workflow ");
        text.push_str(workflow);
    }
    text.push_str(" · actor ");
    text.push_str(source.actor.as_deref().unwrap_or("(unverified)"));
    text.push_str(" · event ");
    text.push_str(source.event.as_deref().unwrap_or("(unknown)"));
    text
}

#[cfg(test)]
pub(crate) fn write_jobs(
    jobs: &[wrq_manager::Job],
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    write_jobs_detail(jobs, json, false, out)
}

fn write_listed_jobs(
    jobs: &[wrq_manager::Job],
    verb: &str,
    scope: &crate::cli::Scope,
    with_waits: bool,
    out: &mut impl Write,
) -> Result<()> {
    let full = verb == "status";
    if scope.json {
        if full {
            return write_jobs_detail(jobs, true, true, out);
        }
        let summaries: Vec<wrq_api::types::ClientJobSummary> = jobs
            .iter()
            .map(|job| serde_json::from_value(serde_json::to_value(job)?))
            .collect::<std::result::Result<_, _>>()?;
        serde_json::to_writer(&mut *out, &summaries)?;
        writeln!(out)?;
        return Ok(());
    }
    for job in jobs {
        write_jobs_detail(std::slice::from_ref(job), false, full, out)?;
        if let Some(Outcome::Paused(pause)) = &job.outcome {
            let lines = job
                .next_steps
                .clone()
                .unwrap_or_else(|| job.pause_next_steps(pause));
            for line in lines {
                writeln!(out, "  {line}")?;
            }
        }
        if with_waits {
            write_attempt_waits(job, out)?;
        }
    }
    Ok(())
}

pub(crate) fn write_attempt_waits(job: &wrq_manager::Job, out: &mut impl Write) -> Result<()> {
    let mut write_wait =
        |end: Option<UnixMillis>, start: Option<UnixMillis>| -> std::io::Result<()> {
            if let (Some(end), Some(start)) = (end, start) {
                if start >= end {
                    writeln!(
                        out,
                        "  waited {}",
                        span(start.saturating_duration_since(end))
                    )?;
                }
            }
            Ok(())
        };
    for pair in job.attempts.windows(2) {
        let [first, second] = pair else { continue };
        if first.attempt.checked_add(1) == Some(second.attempt) {
            write_wait(first.ended_at, second.started_at)?;
        }
    }
    if let (Some(last), Some(current)) = (job.attempts.last(), job.attempt.as_ref()) {
        if u64::from(last.attempt) + 1 == job.attempt_number {
            write_wait(
                last.ended_at,
                Some(UnixMillis::from_millis(current.started_ms)),
            )?;
        }
    }
    Ok(())
}

pub(crate) fn attempt_timing(job: &wrq_manager::Job, now: UnixMillis) -> Option<String> {
    if job.attempt_number == 0 {
        return None;
    }
    let current = job
        .attempts
        .iter()
        .find(|row| u64::from(row.attempt) == job.attempt_number);
    let running = current
        .map(|row| Duration::from_secs(row.ran_s))
        .or_else(|| {
            job.attempt.as_ref().map(|attempt| {
                attempt
                    .ended_ms
                    .map_or(now, UnixMillis::from_millis)
                    .saturating_duration_since(UnixMillis::from_millis(attempt.started_ms))
            })
        })
        .or_else(|| (job.phase == wrq_runner::Phase::Queued).then_some(Duration::ZERO))?;
    let prior = job
        .attempts
        .iter()
        .filter(|row| u64::from(row.attempt) < job.attempt_number);
    let mut count = 0_u64;
    let mut prior_running = Duration::ZERO;
    let mut complete = true;
    for row in prior {
        complete &= u64::from(row.attempt) == count;
        count += 1;
        prior_running = prior_running.saturating_add(Duration::from_secs(row.ran_s));
    }
    let total = if complete && count == job.attempt_number {
        span(prior_running.saturating_add(running))
    } else {
        "unknown".to_owned()
    };
    Some(format!(
        "attempt {}, running {} (total {})",
        job.attempt_number + 1,
        span(running),
        total
    ))
}

fn distinct_wait_reason<'a>(
    entries: &[wrq_manager::ClientWaiting],
    mut reason: &'a str,
) -> Option<Cow<'a, str>> {
    let mut distinct = String::new();
    for entry in entries {
        let qualifier = format!(" on {}", entry.host);
        if entry.full.ends_with(reason)
            || reason
                .strip_suffix(&qualifier)
                .is_some_and(|text| entry.full.ends_with(text))
        {
            reason = "";
            break;
        }
        let separator = format!("{qualifier}; ");
        if let Some((text, rest)) = reason.split_once(&separator) {
            // A differing host clause is kept, but must not prevent checking later hosts.
            if !entry.full.ends_with(text) {
                distinct.push_str(text);
                distinct.push_str(&separator);
            }
            reason = rest;
        }
    }
    if distinct.is_empty() {
        (!reason.is_empty()).then_some(Cow::Borrowed(reason))
    } else {
        if reason.is_empty() {
            distinct.truncate(distinct.len() - "; ".len());
        } else {
            distinct.push_str(reason);
        }
        Some(Cow::Owned(distinct))
    }
}

pub(crate) fn write_jobs_detail(
    jobs: &[wrq_manager::Job],
    json: bool,
    full: bool,
    out: &mut impl Write,
) -> Result<()> {
    if json {
        if full {
            status_json(jobs, now(), out)?;
        } else {
            serde_json::to_writer(&mut *out, jobs)?;
        }
        writeln!(out)?;
    } else {
        for job in jobs {
            writeln!(
                out,
                "{} {} {}{}{} {}{}{}{}{}{}{}{}{}{}{}{}",
                job.id,
                job.name,
                phase_word(job),
                if !job.cleaning_up
                    && job.pause_requested
                    && matches!(
                        job.phase,
                        wrq_runner::Phase::Running | wrq_runner::Phase::Stopping
                    )
                {
                    " pausing"
                } else {
                    ""
                },
                if job.frozen && !job.cleaning_up {
                    " frozen".to_owned()
                } else {
                    job.held
                        .as_ref()
                        .map_or_else(String::new, |reason| match reason.as_str() {
                            "" => " held".to_owned(),
                            reason => format!(" held ({reason})"),
                        })
                },
                source_text(job),
                job.attempt
                    .as_ref()
                    .and_then(|attempt| attempt.scratch_dir.as_ref())
                    .map_or_else(String::new, |path| format!(" scratch={}", path.display())),
                if matches!(
                    job.phase,
                    wrq_runner::Phase::Running
                        | wrq_runner::Phase::Stopping
                        | wrq_runner::Phase::Ended
                ) {
                    let bytes = if job.phase == wrq_runner::Phase::Ended {
                        job.written_bytes
                    } else {
                        job.attempt
                            .as_ref()
                            .and_then(|attempt| attempt.usage.written_bytes)
                    };
                    format!(
                        " written {}",
                        bytes.map_or_else(|| "unknown".into(), written_size)
                    )
                } else {
                    String::new()
                },
                job.host.as_ref().map_or_else(String::new, |host| {
                    job.host_state.as_ref().map_or_else(
                        || format!(" host={host}"),
                        |state| format!(" host={host} ({state})"),
                    )
                }),
                pool_status(job, full),
                if matches!(job.contact, wrq_core::JobContact::LostContact { .. }) {
                    job.grace_left_secs.map_or_else(
                        || " lost contact".to_owned(),
                        |secs| format!(" lost contact ({secs}s left)"),
                    )
                } else {
                    String::new()
                },
                job.outcome
                    .as_ref()
                    .map_or_else(String::new, |o| format!(" {}", outcome_word(o))),
                if job.privileged_services.is_empty() {
                    String::new()
                } else {
                    format!(" privileged={}", job.privileged_services.join(","))
                },
                job.admitted
                    .as_ref()
                    .and_then(|admitted| admitted.cpu_rounding.as_ref())
                    .map_or_else(String::new, |text| format!(" - {text}")),
                job.progress
                    .as_ref()
                    .and_then(|progress| {
                        let original = progress.waiting_for.as_deref();
                        let distinct = original.and_then(|reason| {
                            distinct_wait_reason(job.waiting.as_deref().unwrap_or_default(), reason)
                        });
                        if original == distinct.as_deref() {
                            progress.describe()
                        } else {
                            let mut separate = progress.clone();
                            separate.waiting_for = distinct.map(Cow::into_owned);
                            separate.describe()
                        }
                    })
                    .map_or_else(String::new, |text| format!(" - {text}")),
                {
                    use std::fmt::Write as _;
                    let mut text = String::new();
                    for entry in job.waiting.iter().flatten() {
                        write!(
                            text,
                            " - {}: {}{}",
                            entry.host,
                            entry.full,
                            if entry.truncated { " [truncated]" } else { "" }
                        )?;
                    }
                    if job.waiting_truncated {
                        text.push_str(" - waiting details truncated");
                    }
                    text
                },
                attempt_timing(job, now()).map_or_else(String::new, |text| {
                    job.attempt_lines.map_or_else(
                        || format!(" - {text}"),
                        |lines| format!(" - {text}, {lines} lines"),
                    )
                })
            )?;
            if full {
                write_status_cpu_note(job, out)?;
            }
        }
    }
    Ok(())
}

fn write_status_cpu_note(job: &wrq_manager::Job, out: &mut impl Write) -> Result<()> {
    let now = now().as_millis();
    if let Some(reason) = job.cpu_reading_reason(now) {
        if job.cpu_reading_partial(now) {
            writeln!(out, "  CPU: partial reading: {reason}")?;
        } else if let Some(age) = job.cpu_reading_age_ms(now).map(Duration::from_millis) {
            let label = if age > CPU_READING_STALE {
                "no reading, last"
            } else {
                "last reading"
            };
            writeln!(out, "  CPU: {label} {} s ago: {reason}", age.as_secs())?;
        } else {
            writeln!(out, "  CPU: no reading: {reason}")?;
        }
    }
    Ok(())
}

fn status_json(jobs: &[wrq_manager::Job], now: UnixMillis, out: &mut impl Write) -> Result<()> {
    use serde::ser::SerializeSeq as _;
    let now = now.as_millis();
    let mut serializer = serde_json::Serializer::new(out);
    let mut seq = serde::Serializer::serialize_seq(&mut serializer, Some(jobs.len()))?;
    for job in jobs {
        let age = job.cpu_reading_age_ms(now).map(Duration::from_millis);
        if let Some(reason) = job.cpu_reading_reason(now) {
            let mut value = serde_json::to_value(job)?;
            let fields = value.as_object_mut().expect("job is an object");
            if job.cpu_reading_partial(now) {
                fields.insert("cpu_reading_partial".into(), true.into());
            } else if age.is_none_or(|age| age > CPU_READING_STALE) {
                fields.remove("meter"); // Older clients default a missing meter.
            }
            fields.insert("cpu_reading_reason".into(), reason.into());
            if let Some(age) = age {
                fields.insert("cpu_reading_age_s".into(), age.as_secs().into());
            }
            seq.serialize_element(&value)?;
        } else {
            seq.serialize_element(job)?;
        }
    }
    seq.end()?;
    Ok(())
}

fn pool_status(job: &wrq_manager::Job, full: bool) -> String {
    use std::fmt::Write as _;
    let Some(admitted) = job.admitted.as_ref().filter(|a| a.pool_size.is_some()) else {
        return String::new();
    };
    let pool = if admitted.pool_lent {
        "lent pool"
    } else {
        "pool"
    };
    let cpus = admitted.cpus;
    let unit = if cpus == 1 { "CPU" } else { "CPUs" };
    let mut text = format!(" {pool} limit {cpus} {unit}");
    if admitted.pool_lent
        && full
        && matches!(
            job.phase,
            wrq_runner::Phase::Running | wrq_runner::Phase::Stopping
        )
    {
        let placement = match job.lent_placement.as_deref() {
            Some("pending") => "pending",
            Some("lent") => "confirmed on lent TLA CPUs",
            Some("tests") => "confirmed on tests pool CPUs",
            _ => "unknown",
        };
        write!(text, " reserved · CPU placement: {placement}").expect("writing to a string");
    }
    if let Some(moved) = job.lent_move.as_ref().filter(|_| full) {
        let ids = moved
            .cpu_ids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        write!(
            text,
            " · lent pool moved at {} Unix ms to CPUs {ids}",
            moved.at_ms
        )
        .expect("writing to a string");
    }
    text
}

pub(crate) fn written_size(bytes: u64) -> String {
    for (unit, size) in [
        ("TiB", 1_u64 << 40),
        ("GiB", 1 << 30),
        ("MiB", 1 << 20),
        ("KiB", 1 << 10),
    ] {
        if bytes >= size {
            let whole = bytes / size;
            let tenth = (bytes % size) * 10 / size;
            return if tenth == 0 {
                format!("{whole} {unit}")
            } else {
                format!("{whole}.{tenth} {unit}")
            };
        }
    }
    format!("{bytes} B")
}

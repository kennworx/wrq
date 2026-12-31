//! Runner version and process-use reports.
//! Renders retained runner measurements and startup information.

use super::{
    install, now, recovering_note, span, transport, write_image_reports, Context, Duration,
    Request, Result, UnixMillis, Write,
};

/// `wrq status --runner`: what the runner process uses of its own, as the runner reads it.
pub(super) fn runner_usage(out: &mut impl Write, reply: &wrq_manager::Response) -> Result<u8> {
    if let Some(version) = &reply.runner_version {
        writeln!(
            out,
            "runner {} (protocol {})",
            wrq_core::short_version(version),
            reply.version
        )?;
    }
    match reply.runner_usage {
        Some(usage) => writeln!(out, "{}", usage.line())?,
        None => writeln!(out, "runner use is not readable on this runner")?,
    }
    if let Some(cpu) = &reply.runner_cpu {
        writeln!(
            out,
            "CPU excluding child processes (thread samples may miss short-lived threads):"
        )?;
        write_cpu_time(out, "process total", &cpu.process)?;
        for thread in &cpu.threads {
            write_cpu_time(out, &thread.name, &thread.cpu)?;
        }
    } else {
        writeln!(
            out,
            "runner CPU report not available on this platform or runner"
        )?;
    }
    if let Some(rows) = &reply.http_route_costs {
        writeln!(
            out,
            "HTTP handler costs since start (latencies are approximate):"
        )?;
        write_route_costs(out, rows)?;
    }
    if let Some(minute) = &reply.runner_usage_minute {
        write_usage_minute(out, minute, now())?;
    }
    Ok(0)
}

fn write_usage_minute(
    out: &mut dyn Write,
    minute: &wrq_api::types::RunnerUsageMinute,
    now: UnixMillis,
) -> std::io::Result<()> {
    let ended = UnixMillis::from_utc_text(&minute.sampled_at)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid runner usage timestamp",
            )
        })?
        .saturating_add(Duration::from_mins(1));
    let age = span(now.saturating_duration_since(ended));
    let gauge = |value: Option<u64>| value.map_or_else(|| "unknown".into(), |n| n.to_string());
    writeln!(
        out,
        "Runner usage minute (ended {age} ago, build {}):",
        minute.build
    )?;
    writeln!(
        out,
        "process: {} CPU ms, {} MiB RSS, {} threads, {} open connections, {} waiting, {} running",
        minute.process_cpu_ms,
        gauge(minute.rss_mib),
        minute.threads,
        gauge(minute.open_connections),
        gauge(minute.queue_waiting),
        gauge(minute.queue_running)
    )?;
    for group in &minute.thread_groups {
        writeln!(
            out,
            "{}: {} CPU ms, {} threads",
            group.thread, group.cpu_ms, group.threads
        )?;
    }
    write_route_costs(out, &minute.paths)
}

fn write_route_costs(
    out: &mut dyn Write,
    rows: &[wrq_api::types::HttpRouteCost],
) -> std::io::Result<()> {
    writeln!(
        out,
        "{:<34} {:>6} {:>12} {:>14} {:>14} {:>12} {:>12}",
        "ROUTE", "CLASS", "REQUESTS", "CPU_US", "BYTES", "P50_US", "P99_US"
    )?;
    for row in rows {
        writeln!(
            out,
            "{:<34} {:>6} {:>12} {:>14} {:>14} {:>12} {:>12}",
            row.route,
            row.status_class,
            row.requests,
            row.cpu_us,
            row.response_bytes,
            row.p50_us,
            row.p99_us
        )?;
    }
    Ok(())
}

fn write_cpu_time(
    out: &mut impl Write,
    name: &str,
    cpu: &wrq_manager::CpuTime,
) -> std::io::Result<()> {
    let seconds = |ms| format!("{}.{:03} s", ms / 1000, ms % 1000);
    let minute = cpu.minute_cpu_millis.map_or_else(
        || "last minute unavailable".to_owned(),
        |ms| format!("{} last minute", seconds(ms)),
    );
    writeln!(
        out,
        "{name}: {} since start, {minute}",
        seconds(cpu.cpu_millis)
    )
}

/// `wrq version --runner`: the version the runner runs, and a note while it reconciles its start.
pub(super) fn runner_version(all: bool, long: bool, out: &mut impl Write) -> Result<u8> {
    let reply = transport::call(&Request::new(if all { "versions" } else { "version" }))?;
    let display = |full: String| {
        if long {
            full
        } else {
            wrq_core::short_version(&full).into_owned()
        }
    };
    let version = display(reply.runner_version.unwrap_or_default());
    writeln!(out, "runner {version} (protocol {})", reply.version)?;
    if !reply.progress.is_empty() {
        writeln!(out, "startup: {}", reply.progress)?;
    }
    write_image_reports(out, &reply.image_reports)?;
    if all {
        if let Some(note) = &reply.runner_pruning {
            writeln!(out, "{note}")?;
        }
        for entry in reply
            .runner_versions
            .context("runner does not report volume versions")?
        {
            let protocol = entry
                .protocol
                .map_or_else(|| "unknown".to_owned(), |v| v.to_string());
            let schema = entry
                .ledger_schema
                .map_or_else(|| "unknown".to_owned(), |v| v.to_string());
            let bad = entry
                .bad
                .map_or_else(String::new, |why| format!("; bad: {why}"));
            let skipped = entry
                .skipped
                .map_or_else(String::new, |why| format!("; skipped: {why}"));
            writeln!(
                out,
                "{} (protocol {protocol}, ledger_schema {schema}){bad}{skipped}",
                display(entry.version)
            )?;
        }
    }
    if let Some(jobs) = reply.recovering {
        eprintln!("{}", recovering_note(jobs, reply.recovery_checked));
    }
    if let Some(note) = reply
        .runner_sha256
        .as_deref()
        .and_then(install::behind_note)
    {
        eprintln!("{note}");
    }
    Ok(0)
}

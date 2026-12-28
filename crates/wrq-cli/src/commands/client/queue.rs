//! Queue hold controls and drain-view rendering.
//! Reports queue state and elastic group targets from manager replies.

use super::{now_ms, span, transport, QueueCommand, Request, Result, Write};

pub(super) fn queue(command: &QueueCommand, out: &mut impl Write) -> Result<u8> {
    let mut request = Request::new(match command {
        QueueCommand::Hold { .. } => "queue-hold",
        QueueCommand::Release => "queue-release",
        QueueCommand::Status => "queue-status",
    });
    if let QueueCommand::Hold { reason } = command {
        request.reason.clone_from(reason);
    }
    let reply = transport::call(&request)?;
    if *command == QueueCommand::Status {
        let drain = reply.drain.unwrap_or_default();
        write!(
            out,
            "{}",
            queue_status_text(reply.queue_hold.as_ref(), &drain, now_ms())
        )?;
        if !reply.progress.is_empty() {
            writeln!(out, "{}", reply.progress)?;
        }
        if let Some(reason) = reply.head_waiting {
            writeln!(out, "{reason}")?;
        }
        if let Some(memory) = reply.head_memory_split {
            writeln!(out, "queue head memory: {memory}")?;
        }
        if !reply.elastic_targets.is_empty() {
            write!(out, "{}", elastic_targets_text(&reply.elastic_targets))?;
        }
        return Ok(0);
    }
    match reply.queue_hold {
        Some(hold) => writeln!(out, "{}", queue_hold_note(&hold, now_ms())),
        None => writeln!(out, "queue released"),
    }?;
    Ok(0)
}

/// What `status` and `queue hold` say while the whole queue is held: since when (UTC), how long,
/// and why. The time of day is enough with the age beside it.
pub(crate) fn queue_hold_note(hold: &wrq_core::QueueHold, now_ms: u64) -> String {
    let since = hold.since_ms / 1000;
    let ago = (now_ms / 1000).saturating_sub(since);
    let age = match ago {
        0..=59 => format!("{ago}s"),
        60..=3599 => format!("{}m", ago / 60),
        _ => format!("{}h {}m", ago / 3600, ago % 3600 / 60),
    };
    let reason = if hold.reason.is_empty() {
        String::new()
    } else {
        format!(": {}", hold.reason)
    };
    format!(
        "queue held since {:02}:{:02}:{:02} UTC ({age} ago){reason}",
        since % 86400 / 3600,
        since % 3600 / 60,
        since % 60
    )
}

/// What `wrq queue status` prints: the hold, then what a restart waits for, the running jobs with
/// their time left against their cap. The cap is the longest a job runs, and most end sooner.
pub(crate) fn queue_status_text(
    hold: Option<&wrq_core::QueueHold>,
    drain: &wrq_manager::DrainView,
    now_ms: u64,
) -> String {
    let mut lines = vec![hold.map_or_else(
        || "queue not held".to_owned(),
        |hold| queue_hold_note(hold, now_ms),
    )];
    lines.push(if drain.jobs.is_empty() {
        "nothing is running: a restart loses no job".to_owned()
    } else if drain.jobs.iter().any(|job| job.cap_s == 0) {
        format!("{} running; no finite idle bound", drain.jobs.len())
    } else {
        format!(
            "{} running; the hosts are idle within {}",
            drain.jobs.len(),
            span(drain.idle_in_s)
        )
    });
    lines.extend(drain.jobs.iter().map(|job| {
        if job.cap_s == 0 {
            return format!(
                "{} {} on {}: ran {}, no time cap",
                job.id,
                job.name,
                job.host,
                span(job.running_s)
            );
        }
        format!(
            "{} {} on {}: ran {} of {}, {} left",
            job.id,
            job.name,
            job.host,
            span(job.running_s),
            span(job.cap_s),
            span(job.left_s)
        )
    }));
    lines.join("\n") + "\n"
}

/// Render dry-run elastic group sizing targets for `wrq queue status`.
pub(crate) fn elastic_targets_text(targets: &[wrq_api::types::ElasticGroupTarget]) -> String {
    let mut out = String::new();
    for target in targets {
        let mode = if target.dry_run { "dry-run" } else { "live" };
        let cap_note = if target.spending_cap_reached {
            ", cap reached"
        } else {
            ""
        };
        out.push_str(&format!(
            "elastic {} ({mode}): desired {} (serving {}, draining {}, bounds {}..={}, unmet {}, {:.1}/{}h{cap_note}, {})\n",
            target.group,
            target.desired_hosts,
            target.serving_hosts,
            target.draining_hosts,
            target.min_hosts,
            target.max_hosts,
            target.unmet_jobs,
            target.host_hours_used_today,
            target.max_host_hours_per_day,
            target.reason,
        ));
    }
    out
}

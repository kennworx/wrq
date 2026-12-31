//! Renders job detail, model progress, and recorded step events.
//! The job view calls these helpers only for the fields it needs.
use super::history::gib;
use crate::Job;
use serde_json::{json, Value};
use std::time::Duration;
use wrq_core::{Size, UnixMillis};

pub(super) fn job_detail(value: &mut Value, job: &Job, now: UnixMillis) {
    let attempt = job.attempt.as_ref();
    value["lent_move"] = json!(job.lent_move);
    value["attempt_number"] = json!(job.attempt_number);
    value["attempts"] = json!(job.attempts);
    value["attempt_started_at"] =
        json!(attempt.and_then(|attempt| attempt.started_at().to_utc_text()));
    if let Some(attempt) =
        attempt.filter(|attempt| !attempt.usage.container_written_bytes.is_empty())
    {
        value["container_written_bytes"] = json!(attempt.usage.container_written_bytes);
    }
    value["steps"] = json!(attempt.map_or_else(Vec::new, |attempt| steps(
        &attempt.steps,
        UnixMillis::from_millis(attempt.started_ms)
    )));
    value["series"] = json!(attempt.map_or_else(Vec::new, |attempt| {
        attempt
            .series
            .iter()
            .map(|sample| {
                json!({
                    "t":UnixMillis::from_millis(sample.timestamp_ms)
                        .saturating_duration_since(UnixMillis::from_millis(attempt.started_ms)).as_secs(),
                    "cpu":cpu(sample.cpu_millis), "mem_gib":gib(sample.memory),
                    "containers":sample.containers
                })
            })
            .collect::<Vec<_>>()
    }));
    value["last_output_s_ago"] = json!(attempt
        .and_then(|attempt| attempt.last_output_at)
        .map(|time| now.saturating_duration_since(time).as_secs()));
    value["peak_mem_gib"] = json!(attempt.map_or(0.0, |attempt| gib(attempt.usage.peak_memory)));
    value["oom_reason"] = json!(attempt.and_then(|attempt| attempt.oom_reason.as_deref()));
    if let Some(freeze) = attempt.and_then(|attempt| attempt.overload_freeze.as_ref()) {
        value["overload_frozen_ms"] =
            json!(freeze.elapsed_ms(job.ended_ms.unwrap_or_else(|| now.as_millis())));
    }
}

/// What the job page's progress panel draws for a TLA or Quint job: the levels as
/// `[running_s, depth, generated, distinct, queue, size, memory_gib, disk_gib]` rows (`size` is the
/// new distinct states of the level, the memory null before a sample), the run's id, configuration
/// and hashes, which key its comparison with earlier runs, the running seconds of each resume, the running time so far, the counters and estimate, the time cap
/// (a resume's own timeout replaces the size's), whether the latest level is coarse, the probe,
/// and the sentence that stands in for a withheld estimate.
pub(super) fn tla_panel(job: &Job, size_cap_s: u64, now: UnixMillis) -> Value {
    let attempt = job.attempt.as_ref();
    let disk = job.disk_use();
    let levels: Vec<_> = attempt
        .into_iter()
        .flat_map(|attempt| &attempt.level_series)
        .filter(|record| record.kind == "level" && record.counts_known)
        .collect();
    // Where each resume happened, in running seconds: the rate charts mark them.
    let resumes: Vec<_> = attempt
        .into_iter()
        .flat_map(|attempt| &attempt.level_series)
        .filter(|record| record.resumes > 0)
        .map(|record| record.running_ms / 1000)
        .collect();
    let progress = attempt.and_then(|attempt| wrq_runner::progress_tla(&attempt.level_series));
    let estimate_note = progress.and_then(|progress| match progress.estimate {
        wrq_runner::Estimate::Withheld { reason } => Some(reason.message()),
        wrq_runner::Estimate::Eta { .. } => None,
    });
    // The cap applies to running time across resumes, as the supervisor counts it: the earlier
    // attempts' plus this one's, and never behind the latest level.
    let elapsed = job
        .active_timestamps()
        .map_or(Duration::ZERO, |(start, end)| {
            end.unwrap_or(now).saturating_duration_since(start)
        });
    let last = Duration::from_millis(levels.last().map_or(0, |record| record.running_ms));
    let running = Duration::from_millis(job.prior_running_ms)
        .saturating_add(elapsed)
        .min(Duration::from_millis(u64::MAX))
        .max(last);
    json!({
        "running_s": running.as_secs(),
        "levels": levels.iter().map(|record| json!([
            record.running_ms / 1000, record.counts.depth, record.counts.generated,
            record.counts.distinct, record.counts.queue, record.size,
            record.resources.memory_current.or(record.resources.memory_peak).map(gib),
            gib(record.resources.disk_bytes),
        ])).collect::<Vec<_>>(),
        "run": json!({
            "id": job.run_id(),
            "configuration": job.tla.as_ref().map(|input| &input.configuration),
            "spec_hash": job.run.spec_hash,
            "config_hash": job.run.config_hash,
        }),
        "resumes": resumes,
        "progress": progress,
        "estimate_note": estimate_note,
        "coarse": levels.last().is_some_and(|record| record.coarse),
        "cap_s": attempt.and_then(|a| a.timeout_ms).map(|ms| ms / 1000)
            .or_else(|| job.resume.as_ref().and_then(|resume| resume.timeout_secs)).unwrap_or(size_cap_s),
        "disk_gib": disk.map(|disk| gib(disk.bytes)),
        "disk_cap_gib": disk.map(|disk| gib(disk.cap_bytes)),
        "probe": attempt.and_then(|attempt| attempt.facts.as_ref()).and_then(|facts| facts.tla.probe.as_ref()),
    })
}

/// What the list shows of a job stopped at its cap, for the owner's decision: the cap it stopped at,
/// the running time it used, the probe's verdict and the estimate. The level series stays on the
/// job page.
pub(super) fn cap_facts(job: &Job, size_cap_s: u64, now: UnixMillis) -> Value {
    let panel = tla_panel(job, size_cap_s, now);
    json!({
        "running_s": panel["running_s"], "cap_s": panel["cap_s"], "probe": panel["probe"],
        "progress": panel["progress"], "estimate_note": panel["estimate_note"],
    })
}

pub(crate) fn quint_size(job: &Job, declaration: &wrq_core::QuintJob) -> Size {
    job.size
        .or_else(|| job.tla.as_ref().and_then(|input| input.size))
        .or(declaration.size)
        .unwrap_or(Size::Small)
}

pub(crate) fn tla_size(job: &Job, declaration: &wrq_core::TlaJob) -> Size {
    let input = job.tla.as_ref();
    job.size
        .or_else(|| input.and_then(|input| input.size))
        .or_else(|| {
            input
                .and_then(|input| {
                    declaration
                        .cfgs
                        .iter()
                        .find(|cfg| cfg.name() == input.configuration)
                })
                .and_then(|cfg| cfg.settings(declaration).0)
        })
        .or(declaration.size)
        .unwrap_or(Size::Small)
}

fn steps(events: &[wrq_runner::Step], started_at: UnixMillis) -> Vec<Value> {
    let mut steps: Vec<Value> = Vec::new();
    let mut events: Vec<_> = events.iter().collect();
    events.sort_by_key(|event| (event.timestamp_ms, event.status != "started"));
    for event in events {
        let seconds_since_start = UnixMillis::from_millis(event.timestamp_ms)
            .saturating_duration_since(started_at)
            .as_secs();
        let previous = steps.iter_mut().rev().find(|step| {
            step["name"] == event.name && step["depth"] == event.depth && step["state"] == "running"
        });
        if event.status != "started" {
            if let Some(previous) = previous {
                previous["state"] = json!(step_state(&event.status));
                previous["duration_s"] =
                    json!(seconds_since_start
                        .saturating_sub(previous["started_s"].as_u64().unwrap_or(0)));
                continue;
            }
        }
        if let Some(timestamp) = UnixMillis::from_millis(event.timestamp_ms).to_utc_text() {
            steps.push(json!({"depth":event.depth,"name":event.name,"state":step_state(&event.status),
                "started_s":seconds_since_start,"duration_s":null,"timestamp":timestamp,"line":null}));
        }
    }
    steps
}

fn step_state(status: &str) -> &'static str {
    if status == "started" {
        "running"
    } else if status.starts_with("passed") {
        "passed"
    } else {
        "failed"
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "display values use fractional CPUs"
)]
pub(crate) fn cpu(millis: u64) -> f64 {
    millis as f64 / 1000.0
}

fn write_size(bytes: u64) -> String {
    for (unit, scale) in [
        ("TB", 1_000_000_000_000_u64),
        ("GB", 1_000_000_000),
        ("MB", 1_000_000),
        ("KB", 1_000),
    ] {
        if bytes >= scale {
            let whole = bytes / scale;
            let tenth = (bytes % scale) * 10 / scale;
            return if tenth == 0 {
                format!("{whole} {unit}")
            } else {
                format!("{whole}.{tenth} {unit}")
            };
        }
    }
    format!("{bytes} B")
}

pub(crate) fn disk_writes_view(
    policy: &wrq_core::DiskPolicy,
    reading: Option<&wrq_core::DiskWriteReading>,
) -> Option<Value> {
    let device = policy.device.as_deref()?;
    let reading = reading.filter(|value| value.device == device);
    let today = reading.and_then(|value| value.written_today_bytes);
    let last = reading.and_then(|value| value.written_24h_bytes);
    let warn_bytes = policy.daily_write_warn.saturating_mul(1_000_000_000_000);
    let level = today.map(|value| if value > warn_bytes { "warn" } else { "ok" });
    let short: String = device.chars().take(64).collect();
    let text = format!(
        "disk {short}: written today {} (warn at {}), last ~24 h {}, level {}",
        today.map_or_else(
            || "unknown".into(),
            |bytes| format!("{} (approx., from the sampled hours)", write_size(bytes))
        ),
        write_size(warn_bytes),
        last.map_or_else(|| "unknown".into(), write_size),
        level.unwrap_or("unknown")
    );
    let mut value = json!({"device":short,"written_today_bytes":today,"written_24h_bytes":last,"window":reading.and_then(|r| r.window).map(wrq_core::duration_text::format),"approximate":reading.and_then(|r| r.approximate),"warn_bytes":warn_bytes,"text":text});
    if let Some(level) = level {
        value["level"] = json!(level);
    }
    Some(value)
}

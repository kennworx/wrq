//! Read-only CPU overlays: the queue snapshot supplies identity and history, not freshness.

use crate::Job;
use serde_json::{json, Value};
use std::time::Duration;
use wrq_core::UnixMillis;
use wrq_runner::{LiveReading, Phase, Runner};

fn reading(runner: &Runner, job: &Job) -> Option<(LiveReading, Duration)> {
    let attempt = job.attempt.as_ref()?;
    if job.reported_phase() != Phase::Running || attempt.host != runner.config().host {
        return None;
    }
    let reading = runner.live_reading(&job.attempt_id())?;
    let sampled = UnixMillis::from_millis(reading.at_ms);
    let started = UnixMillis::from_millis(attempt.started_ms);
    let metered = UnixMillis::from_millis(job.meter.used_at_ms);
    if sampled < started || sampled <= metered {
        return None;
    }
    let elapsed = sampled.saturating_duration_since(started);
    Some((reading, elapsed))
}

pub(crate) fn status(runner: &Runner, job: &mut Job) {
    if let Some((live, _)) = reading(runner, job) {
        job.meter.used_at_ms = live.at_ms;
        if let Some(attempt) = &mut job.attempt {
            attempt.usage.cpu_sampled_at_ms = Some(live.at_ms);
            attempt.usage.cpu_millis = live.cpu_millis;
            attempt.usage.cpu_reading_partial = live.partial;
            attempt.usage.cpu_reading_reason = live.reason;
        }
    }
}

pub(crate) fn snapshot_page(
    runner: Option<&Runner>,
    snapshot: &crate::jobs::ListSnapshot,
    id: &str,
    detail: bool,
    value: &mut Value,
) {
    let Some(runner) = runner else { return };
    // The snapshot collects client jobs in BTreeMap key order.
    if let Ok(index) = snapshot
        .client_jobs
        .binary_search_by(|job| job.id.as_str().cmp(id))
    {
        if let Some(job) = snapshot.client_jobs.get(index) {
            page(runner, job, detail, value);
        }
    }
}

fn page(runner: &Runner, job: &Job, detail: bool, value: &mut Value) {
    let Some((live, elapsed)) = reading(runner, job) else {
        return;
    };
    let Some(fields) = value.as_object_mut() else {
        return;
    };
    fields.remove("cpu_reading_reason");
    fields.remove("cpu_reading_partial");
    if let Some(reason) = live.reason {
        fields.insert("cpu_reading_reason".into(), json!(reason));
    }
    if live.partial {
        fields.insert("cpu_reading_partial".into(), json!(true));
    }
    let t = elapsed.as_secs();
    let cpu = crate::http_views::cpu(live.cpu_millis);
    let (key, limit, point) = if detail {
        (
            "series",
            120,
            json!({"t": t, "cpu": cpu, "mem_gib": crate::http_views::gib(live.memory), "containers": {}}),
        )
    } else {
        ("cpu_series", 60, json!({"t": t, "cpu": cpu}))
    };
    if let Some(series) = fields
        .entry(key)
        .or_insert_with(|| json!([]))
        .as_array_mut()
    {
        let replace = series
            .last()
            .is_some_and(|last| last.get("t").and_then(Value::as_u64) == Some(t));
        let keep = series.len().saturating_sub(usize::from(replace));
        series.truncate(keep);
        drop(series.drain(..keep.saturating_sub(limit - 1)));
        series.push(point);
    }
}

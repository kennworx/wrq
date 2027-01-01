//! Dispatches legacy HTTP requests and reports the publication for snapshot reads.
//! Queue, log, and history handling are shared with the job routes.
use super::{
    job_page::{page_jobs, snapshot_record},
    job_routes::{
        attach_snapshot_status_fields, control, get_route, history_route, job_read_fault,
        job_route, queue_route,
    },
    response::{fault, LegacyRequest},
    ContextData,
};
use anyhow::Result;
use std::{collections::BTreeMap, sync::atomic::Ordering};

fn route(request: &LegacyRequest, context: &ContextData) -> Result<serde_json::Value> {
    let url = request.url.as_str();
    let method = request.method.as_str();
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let query: BTreeMap<String, String> = form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    if path == "/api/v1/status" && method == "GET" {
        // Recovery remains an atomic so it is visible while the next snapshot is prepared.
        let recovering = context.recovering.load(Ordering::Relaxed).checked_sub(1);
        let snapshot = context.host_snapshot.load_full();
        let queue_hold = snapshot.as_ref().and_then(|snapshot| {
            snapshot
                .pool
                .as_ref()
                .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
        });
        let version = crate::switch::running_version();
        let mut status = serde_json::json!({
            "recovering": recovering,
            "queue_hold": queue_hold,
            "version": version,
            "usage": crate::own_usage().map(|usage| usage.line()),
            "startup_fallback": crate::startup::fallback_notice(&context.root),
        });
        attach_snapshot_status_fields(&mut status, snapshot.as_deref());
        return Ok(status);
    }
    if let Some(history) = history_route(context, method, path, &query)? {
        return Ok(history);
    }
    if path == "/api/v1/queue" {
        if method != "GET" {
            return Err(fault(405, "method not allowed"));
        }
        let answer = context.queue()?;
        return Ok(serde_json::json!({ "queue_hold": answer.queue_hold, "drain": answer.drain }));
    }
    if let Some(verb) = path.strip_prefix("/api/v1/queue/") {
        return queue_route(request, context, verb);
    }
    if method == "GET" && path == "/api/v1/stats" {
        let window = query
            .get("window")
            .map_or(Some(crate::stats::Window::All), |text| {
                crate::stats::Window::parse(text)
            })
            .ok_or_else(|| fault(400, "window is 1h, 24h, 7d or all"))?;
        return stats_read(context, &query, window);
    }
    if method == "GET" {
        if let Some(id) = path
            .strip_prefix("/api/v1/jobs/")
            .filter(|id| !id.contains('/'))
        {
            let snapshot = context
                .host_snapshot
                .load_full()
                .ok_or_else(|| fault(503, "job snapshot not yet available"))?;
            if let Some(Ok(compact)) = snapshot.jobs.get(id).map(AsRef::as_ref) {
                if compact.detail.is_some() {
                    return snapshot_record(
                        context,
                        &snapshot,
                        compact,
                        crate::service::now_unix(),
                        true,
                    );
                }
            }
        }
    }
    if let Some(rest) = path.strip_prefix("/api/v1/jobs/") {
        return job_request(request, context, rest, &query);
    }
    if method != "GET" {
        return Err(fault(405, "method not allowed"));
    }
    // Only the configuration page displays run history disk usage.
    let state = context.state(None, path == "/api/v1/config")?;
    get_route(context, &state, path, &query)
}

fn job_request(
    request: &LegacyRequest,
    context: &ContextData,
    rest: &str,
    query: &BTreeMap<String, String>,
) -> Result<serde_json::Value> {
    let (id, suffix) = rest.split_once('/').unwrap_or((rest, ""));
    let method = request.method.as_str();
    let required = match suffix {
        "priority" => Some("PATCH"),
        "cancel" | "pause" | "resume" | "freeze" | "unfreeze" | "hold" | "release" => Some("POST"),
        _ => None,
    };
    if required.is_none() && method == "GET" {
        return job_route(context, id, suffix, query);
    }
    if required != Some(method) {
        context.job(id).map_err(job_read_fault)?;
        return Err(fault(405, "method not allowed"));
    }
    let state = context.state(None, false)?;
    if !state.jobs.contains_key(id) {
        return Err(fault(404, "no such job"));
    }
    control(request, context, &state, id, suffix)
}

fn stats_read(
    context: &ContextData,
    query: &BTreeMap<String, String>,
    window: crate::stats::Window,
) -> Result<serde_json::Value> {
    let snapshot = context
        .host_snapshot
        .load_full()
        .ok_or_else(|| fault(503, "stats snapshot not yet available"))?;
    let (input, choices) =
        context
            .ended_reader
            .read_stats(&snapshot, window, crate::service::now())?;
    let mut result = crate::stats::stats(&input, query, window);
    result["metrics"] = serde_json::Value::Null;
    result["totals"]["used_cpu_h"] = serde_json::json!(0.0);
    if let Some(store) = &context.figures_store {
        let store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = crate::service::now();
        crate::stats_metrics::apply(&store, &context.idle, &mut result, window.since(now), now)?;
        if let Some(usage) = store.runner_usage_stats(now, &context.idle)? {
            result["runner_usage"] = serde_json::to_value(usage)?;
        }
    }
    result["choices"] = serde_json::to_value(choices)?;
    Ok(result)
}

// Body, continuation and age of the snapshot from which the rows were read.
pub(super) type PageAnswer = (serde_json::Value, Option<String>, Option<u64>);
// When present, the publication stamp belongs to the snapshot used to form the body.
pub(super) type RouteAnswer = (PageAnswer, Option<String>);

pub(super) fn page_or_route(request: &LegacyRequest, context: &ContextData) -> Result<RouteAnswer> {
    let (path, query) = request.url.split_once('?').unwrap_or((&request.url, ""));
    let query: BTreeMap<String, String> = form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    if request.method == "GET" && path == "/api/v1/jobs" {
        let snapshot = context
            .host_snapshot
            .load_full()
            .ok_or_else(|| fault(503, "job snapshot not yet available"))?;
        let page = page_jobs(context, &snapshot, &query)?;
        Ok((page, Some(snapshot.publication_stamp())))
    } else if request.method == "GET" && matches!(path, "/api/v1/hosts" | "/api/v1/ledger") {
        let (body, stamp) = context.hosts()?;
        Ok(((body, None, None), Some(stamp)))
    } else {
        route(request, context).map(|value| ((value, None, None), None))
    }
}

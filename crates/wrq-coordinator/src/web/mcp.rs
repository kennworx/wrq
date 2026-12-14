//! HTTP Streamable MCP endpoint (`POST /mcp`) served by `wrq-coordinator`.
//!
//! Speaks JSON-RPC 2.0 over HTTP behind the coordinator's OIDC authentication middleware and
//! dispatches both read tools (`wrq_status`, `wrq_hosts`, `wrq_job`, `wrq_log`, `wrq_history`)
//! and job control tools (`wrq_cancel`, `wrq_pause`, `wrq_resume`) in-process against the
//! coordinator's Axum router.

use std::collections::BTreeMap;

use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
    response::Response,
    Router,
};
use serde_json::{json, Map, Value};

const REVISIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const INSTRUCTIONS: &str = "Inspect and control the wrq queue: list jobs and hosts, inspect a job and its logs or history, and cancel, pause, or resume jobs.";

const MAX_LINES: u64 = 200;
const MAX_LINE_CHARS: usize = 2000;
const MAX_LEVELS: usize = 20;
const MAX_ENDED: u64 = 50;
const MAX_RUNS: u64 = 50;
const MAX_MCP_BODY_BYTES: usize = 1024 * 1024;

const SUMMARY: [&str; 16] = [
    "id",
    "name",
    "kind",
    "state",
    "hold",
    "pause_requested",
    "outcome",
    "exit_code",
    "priority",
    "host",
    "cpus",
    "cpu_ids",
    "pool_size",
    "mem_gib",
    "size",
    "position",
];

/// Handles `POST /mcp` JSON-RPC 2.0 requests against `router`.
pub(crate) async fn handle_mcp(request: Request<Body>, router: Router) -> Response {
    if request.method() != Method::POST {
        return Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "POST")
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty()));
    }
    let bytes = match axum::body::to_bytes(request.into_body(), MAX_MCP_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return jsonrpc_response(
                StatusCode::BAD_REQUEST,
                &failure(&Value::Null, -32700, &format!("body read error: {error}")),
            );
        }
    };
    let message: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return jsonrpc_response(
                StatusCode::BAD_REQUEST,
                &failure(&Value::Null, -32700, &format!("parse error: {error}")),
            );
        }
    };
    match handle_message(&message, &router).await {
        Some(reply) => jsonrpc_response(StatusCode::OK, &reply),
        None => Response::builder()
            .status(StatusCode::ACCEPTED)
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty())),
    }
}

async fn handle_message(message: &Value, router: &Router) -> Option<Value> {
    let id = message.get("id")?;
    let params = message.get("params").and_then(Value::as_object);
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    let result = match method {
        "initialize" => Ok(initialize(params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => call_tool(params, router).await,
        _ => Err((-32601, format!("method not found: {method}"))),
    };
    Some(match result {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, text)) => failure(id, code, &text),
    })
}

fn initialize(params: Option<&Map<String, Value>>) -> Value {
    let asked = params
        .and_then(|params| params.get("protocolVersion"))
        .and_then(Value::as_str);
    let revision = REVISIONS
        .into_iter()
        .find(|revision| Some(*revision) == asked)
        .unwrap_or(REVISIONS[0]);
    json!({
        "protocolVersion": revision,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "wrq", "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    })
}

fn tool_definitions() -> Value {
    let status_props = json!({
        "project": { "type": "string", "description": "Only jobs of this project." },
        "worktree": { "type": "string", "description": "Only jobs submitted from this worktree." },
        "kind": { "type": "string", "enum": ["container", "tla", "quint"], "description": "Only jobs of this kind." },
        "ended": {
            "type": "integer", "minimum": 0, "maximum": MAX_ENDED, "default": 0,
            "description": "Also list this many of the most recently ended jobs.",
        },
    });
    let id_prop = json!({
        "id": { "type": "string", "description": "The job id, from wrq_status." },
    });
    json!([
        tool_def("wrq_status", "The queue now: queued, held, running, frozen, stopping, and paused jobs plus queue hold.", &status_props, &[], true),
        tool_def("wrq_hosts", "Each host: state, CPUs free and lent, memory usage, running and waiting jobs.", &json!({}), &[], true),
        tool_def("wrq_job", "One job in full: resources, steps, exit code, outcome, memory peak, and TLA/Quint progress.", &id_prop, &["id"], true),
        tool_def("wrq_log", "A window of a job's retained log (at most 200 records).", &json!({
            "id": { "type": "string", "description": "The job id." },
            "from": { "type": "integer", "minimum": 0, "default": 0 },
            "count": { "type": "integer", "minimum": 1, "maximum": MAX_LINES, "default": 100 },
            "stream": { "type": "string", "enum": ["stdout", "stderr"] },
            "service": { "type": "string" },
        }), &["id"], true),
        tool_def("wrq_history", "Earlier runs of one TLA or Quint configuration, newest first.", &json!({
            "project": { "type": "string" },
            "job": { "type": "string" },
            "configuration": { "type": "string" },
            "outcome": { "type": "string" },
            "complete": { "type": "boolean" },
            "engine": { "type": "string" },
            "comparable": { "type": "boolean" },
            "limit": { "type": "integer", "minimum": 1, "maximum": MAX_RUNS, "default": 10 },
        }), &["project", "job", "configuration"], true),
        tool_def("wrq_cancel", "Cancel a queued, held, paused, or running job by id.", &id_prop, &["id"], false),
        tool_def("wrq_pause", "Request a running TLA/Quint job to pause at its next checkpoint.", &id_prop, &["id"], false),
        tool_def("wrq_resume", "Resume a paused TLA/Quint job, optionally overriding size or timeout_secs.", &json!({
            "id": { "type": "string", "description": "The job id." },
            "size": { "type": "string", "enum": ["small", "medium", "big"] },
            "timeout_secs": { "type": "integer", "minimum": 1 },
        }), &["id"], false),
    ])
}

fn tool_def(
    name: &str,
    description: &str,
    properties: &Value,
    required: &[&str],
    read_only: bool,
) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        },
        "annotations": {
            "readOnlyHint": read_only,
            "destructiveHint": !read_only,
            "idempotentHint": read_only,
            "openWorldHint": false,
        },
    })
}

async fn call_tool(
    params: Option<&Map<String, Value>>,
    router: &Router,
) -> Result<Value, (i32, String)> {
    let name = params
        .and_then(|params| params.get("name"))
        .and_then(Value::as_str)
        .ok_or((-32602, "tools/call needs a tool name".to_owned()))?;
    let empty = Map::new();
    let arguments = match params.and_then(|params| params.get("arguments")) {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(arguments)) => arguments,
        Some(_) => return Err((-32602, "arguments must be an object".to_owned())),
    };
    let args = Args(arguments);
    let outcome = match name {
        "wrq_status" => status(router, &args).await,
        "wrq_hosts" => hosts(router, &args).await,
        "wrq_job" => job(router, &args).await,
        "wrq_log" => log(router, &args).await,
        "wrq_history" => history(router, &args).await,
        "wrq_cancel" => cancel(router, &args).await,
        "wrq_pause" => pause(router, &args).await,
        "wrq_resume" => resume(router, &args).await,
        _ => return Err((-32602, format!("unknown tool: {name}"))),
    };
    Ok(match outcome {
        Ok(value) => json!({
            "content": [{ "type": "text", "text": value.to_string() }],
            "structuredContent": value,
        }),
        Err(text) => json!({ "content": [{ "type": "text", "text": text }], "isError": true }),
    })
}

async fn api_get(router: &Router, path: &str, query: &[(&str, String)]) -> Result<Value, String> {
    let uri = if query.is_empty() {
        path.to_owned()
    } else {
        let mut ser = form_urlencoded::Serializer::new(String::new());
        for (key, value) in query {
            ser.append_pair(key, value);
        }
        format!("{path}?{}", ser.finish())
    };
    let request = Request::builder()
        .method(Method::GET)
        .uri(&uri)
        .body(Body::empty())
        .map_err(|error| error.to_string())?;
    dispatch_json(router, request, path).await
}

async fn api_post(router: &Router, path: &str, body: Option<Value>) -> Result<Value, String> {
    let payload = body.map_or_default(|value| serde_json::to_vec(&value).unwrap_or_default());
    let mut builder = Request::builder().method(Method::POST).uri(path);
    if !payload.is_empty() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let request = builder
        .body(Body::from(payload))
        .map_err(|error| error.to_string())?;
    dispatch_json(router, request, path).await
}

async fn dispatch_json(
    router: &Router,
    request: Request<Body>,
    path: &str,
) -> Result<Value, String> {
    let (parts, bytes) = crate::http_adapter::proxy_response(router.clone(), request, path)
        .await
        .map_err(|error| error.to_string())?;
    if !parts.status.is_success() {
        let msg = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| {
                value
                    .get("error")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| String::from_utf8_lossy(&bytes).into_owned());
        return Err(format!("HTTP {}: {}", parts.status.as_u16(), msg.trim()));
    }
    if bytes.is_empty() {
        return Ok(json!({ "ok": true }));
    }
    serde_json::from_slice(&bytes).map_err(|error| format!("invalid coordinator JSON: {error}"))
}

async fn status(router: &Router, args: &Args<'_>) -> Result<Value, String> {
    args.only(&["project", "worktree", "kind", "ended"])?;
    let filters = args.filters()?;
    let ended = args.number("ended", 0, 0..=MAX_ENDED)?;
    let state = api_get(router, "/api/v1/status", &[]).await?;
    let waits = waits(&api_get(router, "/api/v1/hosts", &[]).await?)?;
    let mut job_filters = filters.clone();
    job_filters.push(("all", "1".to_owned()));
    let mut jobs = Vec::new();
    for record in array(
        &api_get(router, "/api/v1/jobs", &job_filters).await?,
        "job list",
    )? {
        if record.get("live") != Some(&json!(true)) {
            continue;
        }
        let mut job = summary(record);
        let id = record.get("id").and_then(Value::as_str).unwrap_or_default();
        if record.get("state") == Some(&json!("running")) && !id.is_empty() {
            let detail = api_get(router, &format!("/api/v1/jobs/{id}"), &[])
                .await
                .unwrap_or_default();
            job.insert(
                "last_output_s_ago".into(),
                detail.get("last_output_s_ago").cloned().unwrap_or_default(),
            );
        }
        if let Some(waiting) = waits.get(id) {
            job.insert("waiting_for".into(), json!(waiting));
        }
        jobs.push(Value::Object(job));
    }
    let mut out = pick(&state, &["queue_hold", "recovering"]);
    out.insert("jobs".into(), json!(jobs));
    if ended > 0 {
        let mut query = filters;
        query.push(("limit", ended.to_string()));
        let history = api_get(router, "/api/v1/history", &query).await?;
        let list = history
            .get("jobs")
            .ok_or("the coordinator's history has no jobs")?;
        let list = array(list, "history")?;
        out.insert(
            "ended".into(),
            json!(list.iter().map(summary).collect::<Vec<_>>()),
        );
    }
    Ok(Value::Object(out))
}

async fn hosts(router: &Router, args: &Args<'_>) -> Result<Value, String> {
    args.only(&[])?;
    let list = api_get(router, "/api/v1/hosts", &[]).await?;
    let hosts: Vec<Value> = array(&list, "host list")?
        .iter()
        .map(|host| {
            let mut out = pick(
                host,
                &[
                    "host",
                    "state",
                    "available",
                    "platform",
                    "kinds",
                    "load",
                    "free_cpus",
                    "tests_pool",
                    "free_memory_mib",
                    "running",
                    "frozen",
                    "waiting",
                ],
            );
            let lent: Vec<_> = host
                .get("cpus")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|cpu| cpu.get("borrowed") == Some(&json!(true)))
                .map(|cpu| json!({ "cpu": cpu.get("id"), "job": cpu.get("job") }))
                .collect();
            out.insert("lent".into(), json!(lent));
            Value::Object(out)
        })
        .collect();
    Ok(json!({ "hosts": hosts }))
}

async fn job(router: &Router, args: &Args<'_>) -> Result<Value, String> {
    args.only(&["id"])?;
    let id = args.id()?;
    let record = api_get(router, &format!("/api/v1/jobs/{id}"), &[]).await?;
    let mut out = summary(&record);
    out.extend(pick(
        &record,
        &[
            "memory_note",
            "cap_s",
            "expected",
            "note",
            "spec",
            "cache_id",
            "platforms",
            "service",
            "sidecars",
            "attempt_number",
            "lines",
            "log_error",
            "last_output_s_ago",
            "peak_mem_gib",
            "submitted_ms",
            "ended_ms",
        ],
    ));
    if let Some(panel) = record.get("tla").filter(|panel| panel.is_object()) {
        let mut tla = pick(
            panel,
            &[
                "running_s",
                "cap_s",
                "progress",
                "estimate_note",
                "coarse",
                "probe",
                "resumes",
            ],
        );
        let levels = panel
            .get("levels")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        tla.insert("levels_total".into(), json!(levels.len()));
        tla.insert(
            "levels".into(),
            json!(levels
                .iter()
                .skip(levels.len().saturating_sub(MAX_LEVELS))
                .collect::<Vec<_>>()),
        );
        out.insert("tla".into(), Value::Object(tla));
    }
    Ok(Value::Object(out))
}

async fn log(router: &Router, args: &Args<'_>) -> Result<Value, String> {
    args.only(&["id", "from", "count", "stream", "service"])?;
    let id = args.id()?;
    let from = args.number("from", 0, 0..=u64::MAX)?;
    let count = args.number("count", 100, 1..=MAX_LINES)?;
    let mut query = vec![("from", from.to_string()), ("count", count.to_string())];
    for name in ["stream", "service"] {
        if let Some(text) = args.text(name)? {
            if name == "stream" && !matches!(text, "stdout" | "stderr") {
                return Err("stream must be stdout or stderr".into());
            }
            query.push((name, text.to_owned()));
        }
    }
    let window = api_get(router, &format!("/api/v1/jobs/{id}/log"), &query).await?;
    let lines: Vec<Value> = window
        .get("lines")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|line| {
            json!(line
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(MAX_LINE_CHARS)
                .collect::<String>())
        })
        .collect();
    let start = window.get("from").and_then(Value::as_u64).unwrap_or(from);
    let total = window.get("total").and_then(Value::as_u64).unwrap_or(0);
    let next = start + lines.len() as u64;
    let mut out = pick(&window, &["streams", "services", "ended", "reset"]);
    out.insert("id".into(), json!(id));
    out.insert("from".into(), json!(start));
    out.insert("total".into(), json!(total));
    out.insert("next".into(), json!((next < total).then_some(next)));
    out.insert("lines".into(), json!(lines));
    Ok(Value::Object(out))
}

async fn history(router: &Router, args: &Args<'_>) -> Result<Value, String> {
    args.only(&[
        "project",
        "job",
        "configuration",
        "outcome",
        "complete",
        "engine",
        "comparable",
        "limit",
    ])?;
    let limit = args.number("limit", 10, 1..=MAX_RUNS)?;
    let mut query = Vec::new();
    for name in ["project", "job", "configuration"] {
        let text = args.text(name)?.ok_or(format!("{name} is required"))?;
        query.push((name, text.to_owned()));
    }
    for name in ["outcome", "engine"] {
        if let Some(text) = args.text(name)? {
            query.push((name, text.to_owned()));
        }
    }
    for name in ["complete", "comparable"] {
        if let Some(flag) = args.flag(name)? {
            query.push((name, flag.to_string()));
        }
    }
    let list = api_get(router, "/api/v1/history/runs", &query).await?;
    let runs = list
        .get("runs")
        .ok_or("the coordinator's run history has no runs")?;
    let runs = array(runs, "run list")?;
    let listed: Vec<_> = runs
        .iter()
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .cloned()
        .collect();
    let mut out = pick(&list, &["key", "reference"]);
    out.insert("total".into(), json!(runs.len()));
    out.insert("runs".into(), json!(listed));
    Ok(Value::Object(out))
}

async fn cancel(router: &Router, args: &Args<'_>) -> Result<Value, String> {
    args.only(&["id"])?;
    let id = args.id()?;
    api_post(router, &format!("/api/v1/jobs/{id}/cancel"), None).await
}

async fn pause(router: &Router, args: &Args<'_>) -> Result<Value, String> {
    args.only(&["id"])?;
    let id = args.id()?;
    api_post(router, &format!("/api/v1/jobs/{id}/pause"), None).await
}

async fn resume(router: &Router, args: &Args<'_>) -> Result<Value, String> {
    args.only(&["id", "size", "timeout_secs"])?;
    let id = args.id()?;
    let mut body = Map::new();
    if let Some(size) = args.text("size")? {
        body.insert("size".into(), json!(size));
    }
    if let Some(timeout) = args.0.get("timeout_secs").filter(|v| !v.is_null()) {
        let secs = timeout
            .as_u64()
            .filter(|v| *v >= 1)
            .ok_or("timeout_secs must be a positive integer")?;
        body.insert("timeout_secs".into(), json!(secs));
    }
    api_post(
        router,
        &format!("/api/v1/jobs/{id}/resume"),
        (!body.is_empty()).then_some(Value::Object(body)),
    )
    .await
}

struct Args<'a>(&'a Map<String, Value>);

impl Args<'_> {
    fn only(&self, allowed: &[&str]) -> Result<(), String> {
        match self.0.keys().find(|key| !allowed.contains(&key.as_str())) {
            Some(key) => Err(format!(
                "unknown argument {key:?}; this tool takes: {}",
                allowed.join(", ")
            )),
            None => Ok(()),
        }
    }

    fn text(&self, name: &str) -> Result<Option<&str>, String> {
        match self.0.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(format!("{name} must be a string")),
        }
    }

    fn id(&self) -> Result<&str, String> {
        let id = self.text("id")?.ok_or("id is required")?;
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!("id {id:?} is not a job id"));
        }
        Ok(id)
    }

    fn flag(&self, name: &str) -> Result<Option<bool>, String> {
        match self.0.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Bool(flag)) => Ok(Some(*flag)),
            Some(_) => Err(format!("{name} must be true or false")),
        }
    }

    fn number(
        &self,
        name: &str,
        default: u64,
        range: std::ops::RangeInclusive<u64>,
    ) -> Result<u64, String> {
        let Some(value) = self.0.get(name).filter(|value| !value.is_null()) else {
            return Ok(default);
        };
        value
            .as_u64()
            .filter(|number| range.contains(number))
            .ok_or_else(|| {
                format!(
                    "{name} must be an integer from {} to {}",
                    range.start(),
                    range.end()
                )
            })
    }

    fn filters(&self) -> Result<Vec<(&'static str, String)>, String> {
        let mut query = Vec::new();
        for name in ["project", "worktree", "kind"] {
            if let Some(text) = self.text(name)? {
                query.push((name, text.to_owned()));
            }
        }
        Ok(query)
    }
}

fn pick(record: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|key| Some(((*key).to_owned(), record.get(*key)?.clone())))
        .collect()
}

fn summary(record: &Value) -> Map<String, Value> {
    let mut out = pick(record, &SUMMARY);
    out.insert(
        "project".into(),
        record
            .pointer("/source/project")
            .cloned()
            .unwrap_or_default(),
    );
    out.insert(
        "branch".into(),
        record
            .pointer("/source/branch")
            .cloned()
            .unwrap_or_default(),
    );
    let queued = matches!(
        record.get("state").and_then(Value::as_str),
        Some("queued" | "held")
    );
    let seconds = if queued { "queued_s_ago" } else { "elapsed_s" };
    out.insert(
        seconds.into(),
        record.get(seconds).cloned().unwrap_or_default(),
    );
    out
}

fn array<'a>(value: &'a Value, what: &str) -> Result<&'a Vec<Value>, String> {
    value
        .as_array()
        .ok_or_else(|| format!("the coordinator's {what} is not a list"))
}

fn waits(hosts: &Value) -> Result<BTreeMap<String, Vec<Value>>, String> {
    let mut waits: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for host in array(hosts, "host list")? {
        for entry in host
            .get("waiting")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(id) = entry.get("id").and_then(Value::as_str) {
                waits.entry(id.to_owned()).or_default().push(json!({
                    "host": host.get("host"),
                    "reason": entry.get("waiting_for"),
                }));
            }
        }
    }
    Ok(waits)
}

fn failure(id: &Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn jsonrpc_response(status: StatusCode, value: &Value) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

#[cfg(test)]
#[path = "tests/mcp_tests.rs"]
mod tests;

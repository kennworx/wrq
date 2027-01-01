//! Serves job details, log lookups, and queue and history operations.
//! Durable reads and changes use the manager when the snapshot cannot answer.
use super::{
    job_page::{add_resource_figures, add_usage_profile},
    response::{fault, HoldBody, HttpError, LegacyRequest, Priority, ResumeBody},
    ContextData,
};
use crate::{
    http_attempt_log::{answer, AttemptLogAnswer},
    Request, State,
};
use anyhow::{Context, Result};
use std::collections::BTreeMap;

/// The GET routes that read the queue snapshot.
pub(super) fn get_route(
    context: &ContextData,
    state: &State,
    path: &str,
    query: &BTreeMap<String, String>,
) -> Result<serde_json::Value> {
    match path {
        "/api/v1/config" => Ok(config_view(state, context)),
        "/api/v1/history" => crate::http_views::history(
            state,
            &context.host,
            query,
            number(query, "from", 0)?,
            number(query, "to", u64::MAX)?,
            (
                usize::try_from(number(query, "offset", 0)?).unwrap_or(usize::MAX),
                usize::try_from(number(query, "limit", u64::MAX)?).unwrap_or(usize::MAX),
            ),
        ),
        _ => Err(fault(404, "not found")),
    }
}

/// Every host of the pool as the page reads it, or this host alone without a pool.
pub(super) fn hosts_view(host: &str, input: &crate::model::HostViewInput<'_>) -> serde_json::Value {
    let names: Vec<_> = input.pool.map_or_else(
        || vec![host],
        |pool| pool.hosts.keys().map(String::as_str).collect(),
    );
    let pool_view = input.pool.map(|pool| pool.waiting_view(input.holders));
    serde_json::json!(names
        .into_iter()
        .map(|host| crate::http_views::host_with_view(input, host, pool_view.as_ref()))
        .collect::<Vec<_>>())
}

pub(super) fn job_read_fault(error: anyhow::Error) -> anyhow::Error {
    if error.is::<crate::http_replay::NoSuchJob>() {
        fault(404, "no such job")
    } else {
        error
    }
}

/// The GET routes under `/api/v1/jobs/<id>`: the job itself, its log window and its log search.
pub(super) fn job_route(
    context: &ContextData,
    id: &str,
    suffix: &str,
    query: &BTreeMap<String, String>,
) -> Result<serde_json::Value> {
    if suffix.is_empty() {
        return keyed_detail(context, id);
    }
    let job = context.job(id).map_err(job_read_fault)?;
    let job = job.as_ref();
    if let Some(rest) = suffix.strip_prefix("attempts/") {
        return attempt_log_route(context, job, rest, query);
    }
    let file = if suffix.starts_with("log") {
        log_file(context, job)?
    } else {
        None
    };
    match suffix {
        "build-log" => {
            let from = if query.contains_key("from") {
                Some(usize::try_from(number(query, "from", 0)?)?)
            } else {
                None
            };
            crate::build_log::window(&context.root, job, from)
        }
        "log" => crate::http_logs::window_stream(
            file.as_ref(),
            number(query, "from", 0)?,
            number(query, "count", 100)?.min(2000),
            None,
            &log_filter(query)?,
        ),
        "log/search" => crate::http_logs::search(
            file.as_ref(),
            query.get("q").map_or("", String::as_str),
            usize::try_from(number(query, "limit", 200)?.min(1000))?,
        ),
        "comparison" => comparison(context, id),
        _ => Err(fault(404, "not found")),
    }
}

fn keyed_detail(context: &ContextData, id: &str) -> Result<serde_json::Value> {
    let (job, state) = context.job_with_state(id).map_err(job_read_fault)?;
    let mut value = view(&state, &job, context, true)?;
    let now = crate::service::now();
    add_resource_figures(
        context,
        &mut value,
        &crate::http_figures::Input::new(&job),
        now,
    );
    let ledger = state
        .pool
        .as_ref()
        .and_then(|pool| job.host.as_ref().and_then(|host| pool.hosts.get(host)))
        .map_or(&state.ledger, |host| &host.ledger);
    add_usage_profile(
        context.figures_store.as_ref(),
        &mut value,
        &job,
        state.jobs.values(),
        &ledger.config().admit_by_history,
        now,
    );
    Ok(value)
}

fn attempt_log_route(
    context: &ContextData,
    job: &crate::Job,
    rest: &str,
    query: &BTreeMap<String, String>,
) -> Result<serde_json::Value> {
    let (n, operation) = rest
        .split_once('/')
        .ok_or_else(|| fault(404, "not found"))?;
    let attempt_number = n
        .parse::<u32>()
        .map_err(|_error| fault(404, "no such attempt"))?;
    if operation != "log" {
        let earlier = attempt_number.checked_sub(1).is_some_and(|n| {
            u64::from(n) < job.attempt_number && job.attempts.iter().any(|row| row.attempt == n)
        });
        if earlier && matches!(operation, "log/search" | "log/raw") {
            return Err(fault(405, "not available for an earlier attempt"));
        }
        return Err(fault(404, "not found"));
    }
    let policy = context
        .historical
        .retention(job.host.as_deref().unwrap_or(""));
    match answer(
        job,
        attempt_number,
        |_| context.historical.historical(job, attempt_number),
        policy.as_ref(),
    ) {
        AttemptLogAnswer::Window {
            attempts_root,
            attempt_id,
            stale_as_of,
            lease: _lease,
        } => {
            let version = wrq_runner::attempt_version_readonly(&attempts_root, &attempt_id)
                .ok_or_else(|| fault(404, "missing or legacy"))?;
            let mut page = crate::http_logs::window_stream(
                Some(&crate::http_logs::LogSource::Db {
                    attempts: attempts_root,
                    id: attempt_id,
                    version,
                }),
                number(query, "from", 0)?,
                number(query, "count", 100)?.min(2000),
                None,
                &log_filter(query)?,
            )?;
            if let Some(stale) = stale_as_of {
                page["stale_as_of"] = serde_json::json!(stale);
            }
            Ok(page)
        }
        AttemptLogAnswer::Expired { retention_age_s } => Err(HttpError {
            status: 410,
            message: "logs expired".into(),
            retention_age_s,
        }
        .into()),
        AttemptLogAnswer::Unavailable { reason } => Err(fault(404, reason)),
        AttemptLogAnswer::HostUnreachable => Err(fault(
            503,
            if context.historical.not_configured() {
                "historical log source not yet available"
            } else {
                "host unreachable"
            },
        )),
        AttemptLogAnswer::CacheBusy => Err(fault(503, "historical log cache busy; retry")),
        AttemptLogAnswer::CacheUnavailable => Err(fault(503, "historical log cache unavailable")),
        AttemptLogAnswer::UnknownAttempt => Err(fault(404, "no such attempt")),
    }
}

/// `GET /api/v1/jobs/<id>/comparison`: a running TLA job against the earlier runs of its configuration,
/// as `wrq status --json` carries it, with the line `wrq status` shows. Only the coordinator can read those runs from its store, so it
/// is asked; any other job has `null`.
fn comparison(context: &ContextData, id: &str) -> Result<serde_json::Value> {
    let mut command = Request::new("status");
    command.id = Some(id.into());
    let answer = context.ask(Some(command), false)?.response;
    let comparison = answer
        .jobs
        .first()
        .and_then(|job| job.progress.as_ref())
        .and_then(|progress| progress.comparison.as_ref());
    Ok(
        serde_json::json!({ "comparison": comparison, "text": comparison.map(wrq_runner::RunComparison::render) }),
    )
}

/// Keep internal storage mappings and runner-only settings out of the page contract.
pub(in crate::web) fn page_config(config: &wrq_core::HostConfig) -> serde_json::Value {
    let mut value = serde_json::json!(config);
    if let Some(host) = value.as_object_mut() {
        host.remove("build");
        host.remove("image_keep_base_versions");
        host.remove("image_sweep_interval");
        host.remove("image_inspect_batch");
        host.remove("image_job_min_age");
        host.remove("image_prepared_min_age");
        host.remove("image_teardown_grace");
        host.remove("logs"); // Deployment-only path; the host view exposes the charge.
        host.remove("retention");
        host.remove("update");
        // Keep the single-forge view until the named forge API change.
        host.remove("forges");
        host.insert("forgejo".into(), serde_json::json!(config.only_forgejo()));
        if let Some(update) = &config.update {
            host.insert("autoupdate".into(), serde_json::json!(update.autoupdate));
            host.insert(
                "autoupdate_max_failures".into(),
                serde_json::json!(update.autoupdate_max_failures),
            );
        }
    }
    if let Some(pool) = value
        .get_mut("tests_pool")
        .and_then(serde_json::Value::as_object_mut)
    {
        pool.insert("mode".into(), "limit".into());
    }
    if let Some(disk) = value
        .get_mut("disk")
        .and_then(serde_json::Value::as_object_mut)
    {
        disk.remove("storage_mounts");
    }
    value
}

/// The host config as the page reads it, with the disk the run history uses.
pub(super) fn config_view(state: &State, context: &ContextData) -> serde_json::Value {
    let fallback = crate::startup::fallback_notice(&context.root);
    if let Some(pool) = &state.pool {
        let hosts: Vec<_> = pool.hosts.values().map(|host| serde_json::json!({"host":host.name,"platform":host.platform,"kinds":host.kinds,"config":page_config(host.ledger.config())})).collect();
        serde_json::json!({"loaded_ms":context.loaded_ms,"volume_margin":pool.volume_margin,"history":state.history,"hosts":hosts,"startup_fallback":fallback})
    } else {
        serde_json::json!({"host":context.host, "loaded_ms":context.loaded_ms, "history":state.history, "config":page_config(state.ledger.config()), "startup_fallback":fallback})
    }
}

/// The run history routes: a key's runs, and one run's series. They ask the coordinator for the
/// verbs `wrq tla runs` and `wrq tla series` send, and read no snapshot of the queue.
pub(super) fn history_route(
    context: &ContextData,
    method: &str,
    path: &str,
    query: &BTreeMap<String, String>,
) -> Result<Option<serde_json::Value>> {
    let series = path
        .strip_prefix("/api/v1/history/runs/")
        .and_then(|rest| rest.strip_suffix("/series"));
    if path != "/api/v1/history/runs" && series.is_none() {
        return Ok(None);
    }
    if method != "GET" {
        return Err(fault(405, "method not allowed"));
    }
    let answer = if let Some(run) = series {
        let mut command = Request::new("series");
        command.id = Some(run.into());
        context.ask(Some(command), false)
    } else {
        let required = |name: &str| {
            query
                .get(name)
                .cloned()
                .ok_or_else(|| fault(400, format!("{name} is required")))
        };
        let flag = |name: &str| {
            query
                .get(name)
                .map(|value| {
                    value
                        .parse::<bool>()
                        .map_err(|_invalid| fault(400, format!("{name} must be true or false")))
                })
                .transpose()
        };
        let mut command = Request::new("runs");
        command.runs = Some(crate::RunQuery {
            key: crate::RunKey {
                project: required("project")?,
                job: required("job")?,
                configuration: required("configuration")?,
            },
            outcome: query.get("outcome").cloned(),
            complete: flag("complete")?,
            engine: query.get("engine").cloned(),
            spec_hash: query.get("spec").cloned(),
            config_hash: query.get("config").cloned(),
            comparable: flag("comparable")?,
        });
        context.ask(Some(command), false)
    }
    .map_err(|error| {
        if error.is::<crate::history_query::NoSuchRun>() {
            fault(404, error.to_string())
        } else {
            error
        }
    })?
    .response;
    Ok(Some(match (answer.runs, answer.series) {
        (Some(runs), _) => serde_json::to_value(runs),
        (None, series) => serde_json::to_value(series),
    }?))
}

/// `POST /api/v1/queue/hold` (with an optional reason) and `POST /api/v1/queue/release`: the CLI's
/// `queue-hold` and `queue-release` for the whole queue. The answer is the hold now in force.
pub(super) fn queue_route(
    request: &LegacyRequest,
    context: &ContextData,
    verb: &str,
) -> Result<serde_json::Value> {
    if !matches!(verb, "hold" | "release") {
        return Err(fault(404, "not found"));
    }
    if request.method != "POST" {
        return Err(fault(405, "method not allowed"));
    }
    let mut command = Request::new(&format!("queue-{verb}"));
    if verb == "hold" {
        if request.body_too_large || request.body.len() > 1024 {
            return Err(fault(413, "request body too large"));
        }
        let body = if request.body.trim().is_empty() {
            "{}"
        } else {
            &request.body
        };
        command.reason = serde_json::from_str::<HoldBody>(body)
            .map_err(|error| fault(400, error.to_string()))?
            .reason;
    }
    let answer = context.ask(Some(command), false)?.response;
    Ok(serde_json::json!({ "queue_hold": answer.queue_hold }))
}

pub(super) fn control(
    request: &LegacyRequest,
    context: &ContextData,
    state: &State,
    id: &str,
    suffix: &str,
) -> Result<serde_json::Value> {
    // The verb is the CLI's: the page and `wrq` ask the coordinator for the same operations.
    let mut command = Request::new(suffix);
    command.id = Some(id.into());
    if matches!(suffix, "priority" | "resume" | "hold") {
        if request.body_too_large || request.body.len() > 1024 {
            return Err(fault(413, "request body too large"));
        }
        // Resume and hold take an optional body.
        let body = if request.body.trim().is_empty() && suffix != "priority" {
            "{}"
        } else {
            request.body.as_str()
        };
        let invalid = |error: serde_json::Error| fault(400, error.to_string());
        match suffix {
            "priority" => {
                command.priority = Some(
                    serde_json::from_str::<Priority>(body)
                        .map_err(invalid)?
                        .priority,
                );
            }
            "resume" => {
                let body: ResumeBody = serde_json::from_str(body).map_err(invalid)?;
                command.resume = Some(crate::Resume {
                    size: body.size,
                    timeout_secs: body.timeout_secs,
                    memory_mib: body.memory_mib,
                });
            }
            _ => {
                command.reason = serde_json::from_str::<HoldBody>(body)
                    .map_err(invalid)?
                    .reason;
            }
        }
    }
    if suffix == "priority"
        && state
            .jobs
            .get(id)
            .is_some_and(|job| job.phase != wrq_runner::Phase::Queued)
    {
        return Err(fault(409, "only a queued job can change priority"));
    }
    let state = context.state(Some(command), false).map_err(|error| {
        if error.is::<crate::manager::PriorityConflict>()
            || error.is::<crate::controls::ControlRefused>()
            || error.is::<wrq_core::SubmitError>()
            || error.is::<wrq_core::PoolError>()
        {
            fault(409, error.to_string())
        } else {
            error
        }
    })?;
    view(
        &state,
        state.jobs.get(id).context("committed job missing")?,
        context,
        true,
    )
}

pub(super) fn log_filter(query: &BTreeMap<String, String>) -> Result<crate::http_logs::Filter> {
    let stream = query.get("stream").cloned();
    if stream
        .as_deref()
        .is_some_and(|value| !matches!(value, "stdout" | "stderr" | "none"))
    {
        return Err(fault(400, "stream must be stdout, stderr or none"));
    }
    Ok(crate::http_logs::Filter {
        stream,
        service: query.get("service").cloned(),
    })
}

pub(super) fn number(query: &BTreeMap<String, String>, key: &str, default: u64) -> Result<u64> {
    query.get(key).map_or(Ok(default), |value| {
        value
            .parse()
            .map_err(|_invalid| fault(400, format!("invalid {key}")))
    })
}

pub(super) fn log_file(
    context: &ContextData,
    job: &crate::Job,
) -> Result<Option<crate::http_logs::LogSource>> {
    open_log(context, &job.attempt_id(), job.attempt.is_some())
}

pub(super) fn open_log(
    context: &ContextData,
    id: &str,
    has_attempt: bool,
) -> Result<Option<crate::http_logs::LogSource>> {
    let file = crate::http_logs::open(&context.root, id).map_err(|error| {
        if error.is::<crate::http_logs::Expired>() {
            fault(410, "logs expired")
        } else {
            error
        }
    })?;
    anyhow::ensure!(file.is_some() || !has_attempt, "retained log is missing");
    Ok(file)
}

pub(super) fn view(
    state: &State,
    job: &crate::Job,
    context: &ContextData,
    detail: bool,
) -> Result<serde_json::Value> {
    let mut value = crate::http_views::job(state, job, &context.host, detail)?;
    if detail {
        add_build_log_presence(context, &job.id, &mut value);
    }
    // The list never opens an ended job's attempt file: it counted its lines when it ended.
    let counted = job.attempt.as_ref().and_then(|attempt| attempt.log_lines);
    if let Some(lines) = counted.filter(|_| !detail && job.phase == wrq_runner::Phase::Ended) {
        value["lines"] = serde_json::json!(lines);
        return Ok(value);
    }
    scan_view_log(&mut value, log_file(context, job));
    Ok(value)
}

pub(super) fn add_build_log_presence(
    context: &ContextData,
    id: &str,
    value: &mut serde_json::Value,
) {
    if crate::build_log::retained(&context.root, id) {
        value["has_build_log"] = serde_json::json!(true);
    }
}

pub(super) fn scan_view_log(
    value: &mut serde_json::Value,
    file: Result<Option<crate::http_logs::LogSource>>,
) {
    match file {
        Ok(Some(file)) => {
            let facts = crate::http_logs::scan_reusing(&file, |index, line| {
                let Some(steps) = value
                    .get_mut("steps")
                    .and_then(serde_json::Value::as_array_mut)
                    .filter(|steps| !steps.is_empty())
                else {
                    return Ok(());
                };
                let Some(marker) =
                    wrq_runner::parse_step(line).filter(|marker| marker.status == "started")
                else {
                    return Ok(());
                };
                let Some(timestamp) =
                    wrq_core::UnixMillis::from_millis(marker.timestamp_ms).to_utc_text()
                else {
                    return Ok(());
                };
                if let Some(step) = steps.iter_mut().find(|step| {
                    step["line"].is_null()
                        && step["timestamp"].as_str() == Some(timestamp.as_str())
                        && step["depth"] == marker.depth
                        && step["name"] == marker.name
                }) {
                    step["line"] = serde_json::json!(index);
                }
                Ok(())
            });
            match facts {
                Ok(facts) => value["lines"] = serde_json::json!(facts.total),
                Err(error) => value["log_error"] = serde_json::json!(error.to_string()),
            }
        }
        Ok(None) => {}
        Err(error) => value["log_error"] = serde_json::json!(error.to_string()),
    }
}

pub(crate) fn attach_snapshot_status_fields(
    status: &mut serde_json::Value,
    snapshot: Option<&crate::jobs::ListSnapshot>,
) {
    let Some(snapshot) = snapshot else {
        return;
    };
    if !snapshot.elastic_targets.is_empty() {
        status["elastic_targets"] = serde_json::json!(&snapshot.elastic_targets);
    }
    if !snapshot.peer_queues.is_empty() {
        status["peer_queues"] = serde_json::json!(&snapshot.peer_queues);
    }
    if !snapshot.steal_placeholders.is_empty() {
        status["steal_placeholders"] = serde_json::json!(&snapshot.steal_placeholders);
    }
}

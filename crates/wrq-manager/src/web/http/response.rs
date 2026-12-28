//! Builds and streams responses for the legacy HTTP interface.
//! Streaming avoids buffering raw logs and live tails.
use super::{
    job_routes::{job_read_fault, log_file, log_filter, number},
    route::page_or_route,
    ContextData, READ_PATH, REQUEST_ORIGIN,
};
use anyhow::Result;
use axum::{
    body::Body,
    http::{header, HeaderName, HeaderValue, StatusCode},
    response::Response,
};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

pub(crate) fn log_http_error(path: &str, status: u16, reason: &str) {
    eprintln!("wrq: HTTP {path} {status}: {reason}");
}

pub(super) fn json_response(code: u16, value: &serde_json::Value) -> (Response, usize) {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let len = bytes.len();
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let response = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::CONTENT_LENGTH, len)
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    (response, len)
}

pub(super) fn add_server_timing(response: &mut Response, elapsed: Duration) {
    if let Ok(value) = HeaderValue::from_str(&timing_value(elapsed)) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("server-timing"), value);
    }
}

fn insert_header(response: &mut Response, name: &'static str, value: &str) {
    if let Ok(val) = HeaderValue::from_str(value) {
        response
            .headers_mut()
            .insert(HeaderName::from_static(name), val);
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct HttpError {
    pub(crate) status: u16,
    pub(super) message: String,
    pub(super) retention_age_s: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Priority {
    pub(super) priority: i32,
}

/// The body of a resume: the same overrides `wrq tla resume` takes.
#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ResumeBody {
    pub(super) size: Option<wrq_core::Size>,
    pub(super) timeout_secs: Option<u64>,
    pub(super) memory_mib: Option<u64>,
}

/// The body of a hold: why the job waits.
#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct HoldBody {
    pub(super) reason: Option<String>,
}

pub(crate) fn request_not_accepted(operation: &str) -> anyhow::Error {
    fault(
        503,
        format!("the runner did not accept the request ({operation}); retry"),
    )
}

pub(super) fn dropped_request(operation: &str, retryable: bool) -> anyhow::Error {
    if retryable {
        fault(
            503,
            format!("the runner dropped the request before answering ({operation}); retry"),
        )
    } else {
        fault(500, format!("the runner lost the reply to the request ({operation}); its outcome is unknown; check the job before acting again"))
    }
}

pub(super) fn fault(status: u16, message: impl Into<String>) -> anyhow::Error {
    HttpError {
        status,
        message: message.into(),
        retention_age_s: None,
    }
    .into()
}

/// Where the page's files are: beside the running version in the volume (`versions/<v>/ui`, which
/// `just runner-deploy` places, so a rolled-back version serves its own page), else the volume's
/// `ui`, the image's copy, or the checkout's build.
fn ui_base(root: &Path) -> PathBuf {
    let beside = root
        .join("versions")
        .join(crate::switch::running_version())
        .join("ui");
    [
        beside,
        root.join("ui"),
        PathBuf::from("/usr/local/share/wrq/ui"),
    ]
    .into_iter()
    .find(|dir| dir.exists())
    .unwrap_or_else(|| PathBuf::from("ui/dist"))
}

pub(crate) const SLOW_READ_THRESHOLD: Duration = Duration::from_millis(100);

pub(crate) fn slow_read_line(path: &str, elapsed: Duration) -> Option<String> {
    (elapsed > SLOW_READ_THRESHOLD).then(|| {
        let path = path.split('?').next().unwrap_or_default();
        format!(
            "wrq: slow HTTP read elapsed_ms={} path={path:?}",
            elapsed.as_millis()
        )
    })
}

pub(crate) fn timing_value(elapsed: Duration) -> String {
    format!("total;dur={:.3}", elapsed.as_secs_f64() * 1000.0)
}

pub(super) struct LegacyRequest {
    pub(super) method: String,
    pub(super) url: String,
    pub(super) body: String,
    pub(super) body_too_large: bool,
    #[cfg(test)]
    measure_allocations: bool,
}

#[expect(
    clippy::too_many_lines,
    reason = "prepare and measure each response on the handler task"
)]
pub(super) async fn respond(
    request: axum::http::Request<Body>,
    context: &Arc<ContextData>,
    peer: Option<SocketAddr>,
    started: Instant,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Response {
    let url = request.uri().to_string();
    let path = request.uri().path().to_owned();
    let method = request.method().as_str().to_owned();
    #[cfg(test)]
    let measure_allocations = request.headers().contains_key("x-wrq-measure-allocations");

    if method == "OPTIONS" {
        let measure = crate::http_route_costs::Measurement::start(started);
        let mut response = Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
            .header(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                "GET, POST, PATCH, OPTIONS",
            )
            .header(header::ACCESS_CONTROL_ALLOW_HEADERS, "Content-Type")
            .body(Body::empty())
            .unwrap_or_else(|_| Response::new(Body::empty()));
        if url.starts_with("/api/") {
            add_server_timing(&mut response, started.elapsed());
        }
        measure.finish(&url, 204, 0);
        return response;
    }

    if method == "GET" {
        if let Some(reply) = crate::download::reply(&url, &context.root) {
            let measure = crate::http_route_costs::Measurement::start(started);
            let len = reply
                .headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            measure.finish(&url, reply.status().as_u16(), len);
            return reply;
        }
        if let Some(name) = page_path(&path).map(str::to_owned) {
            let measure = crate::http_route_costs::Measurement::start(started);
            let root = context.root.clone();
            let read_result = tokio::task::spawn_blocking(move || {
                std::fs::read(ui_base(&root).join(&name)).map(|data| (data, name))
            })
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("join error")));
            let (response, status, len) = match read_result {
                Ok((data, name)) => {
                    let extension = Path::new(&name).extension();
                    let content_type =
                        if extension.is_some_and(|ext| ext.eq_ignore_ascii_case("js")) {
                            "text/javascript"
                        } else if extension.is_some_and(|ext| ext.eq_ignore_ascii_case("css")) {
                            "text/css"
                        } else {
                            "text/html; charset=utf-8"
                        };
                    let len = data.len();
                    let response = Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, content_type)
                        .header(header::CONTENT_LENGTH, len)
                        .body(Body::from(data))
                        .unwrap_or_else(|_| Response::new(Body::empty()));
                    (response, 200, len)
                }
                Err(_) => {
                    let body = "not found";
                    let response = Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .header(header::CONTENT_TYPE, "text/plain")
                        .header(header::CONTENT_LENGTH, body.len())
                        .body(Body::from(body))
                        .unwrap_or_else(|_| Response::new(Body::empty()));
                    (response, 404, body.len())
                }
            };
            measure.finish(&url, status, len);
            return response;
        }
    }

    let (body, body_too_large) = if matches!(method.as_str(), "POST" | "PATCH") {
        match axum::body::to_bytes(request.into_body(), 1024).await {
            Ok(bytes) => (String::from_utf8_lossy(&bytes).into_owned(), false),
            Err(error)
                if std::error::Error::source(&error)
                    .is_some_and(|source| source.is::<http_body_util::LengthLimitError>()) =>
            {
                (String::new(), true)
            }
            Err(_) => (String::new(), false),
        }
    } else {
        (String::new(), false)
    };

    let req = LegacyRequest {
        method,
        url: url.clone(),
        body,
        body_too_large,
        #[cfg(test)]
        measure_allocations,
    };
    let ctx = Arc::clone(context);
    let client = peer
        .map(|addr| format!(" client={addr}"))
        .unwrap_or_default();

    enum BlockingOutcome {
        Raw {
            file: Option<crate::http_logs::LogSource>,
            stream: Option<String>,
            id: String,
        },
        Tail {
            id: String,
            attempt_id: String,
            from: u64,
            after: Option<u64>,
            filter: crate::http_logs::Filter,
        },
        Json(Response),
    }

    let outcome = tokio::task::spawn_blocking(move || {
        let measure = crate::http_route_costs::Measurement::start(started);
        #[cfg(test)]
        ctx.handler_ids
            .lock()
            .unwrap()
            .insert(std::thread::current().id());
        let path_only = req.url.split('?').next().unwrap_or_default();
        READ_PATH.with(|read| {
            *read.borrow_mut() = (req.method == "GET" && path_only.starts_with("/api/"))
                .then(|| path_only.to_owned());
        });
        REQUEST_ORIGIN
            .with(|origin| *origin.borrow_mut() = Some(format!("http path={path_only:?}{client}")));
        let outcome = match prepare_stream(&req, &ctx) {
            Ok(Some(StreamReply::Raw { file, stream, id })) => {
                BlockingOutcome::Raw { file, stream, id }
            }
            Ok(Some(StreamReply::Tail {
                id,
                attempt_id,
                from,
                after,
                filter,
            })) => BlockingOutcome::Tail {
                id,
                attempt_id,
                from,
                after,
                filter,
            },
            other => {
                #[cfg(test)]
                let allocation = req.measure_allocations.then(crate::allocation_tests::start);
                let result = other.and_then(|_| page_or_route(&req, &ctx));
                let (code, body, next, snapshot_age_ms, publication) = match result {
                    Ok(((value, next, snapshot_age_ms), publication)) => {
                        (200, value, next, snapshot_age_ms, publication)
                    }
                    Err(error) => {
                        let code = error
                            .downcast_ref::<HttpError>()
                            .map_or(500, |error| error.status);
                        if code >= 500 {
                            log_http_error(path_only, code, &error.to_string());
                        }
                        let mut body = serde_json::json!({"error":error.to_string()});
                        if let Some(age) = error
                            .downcast_ref::<HttpError>()
                            .and_then(|error| error.retention_age_s)
                        {
                            body["retention_age_s"] = serde_json::json!(age);
                        }
                        (code, body, None, None, None)
                    }
                };
                let (mut response, len) = json_response(code, &body);
                #[cfg(test)]
                let peak = allocation.map(crate::allocation_tests::Measurement::finish_peak);
                #[cfg(test)]
                if let Some(peak) = peak {
                    insert_header(&mut response, "x-wrq-peak-live-bytes", &peak.to_string());
                }
                if let Some(next) = next {
                    insert_header(&mut response, "x-wrq-next-before", &next);
                }
                if let Some(age) = snapshot_age_ms {
                    insert_header(&mut response, "x-wrq-snapshot-age-ms", &age.to_string());
                }
                if let Some(publication) = publication {
                    insert_header(&mut response, "x-wrq-snapshot", &publication);
                    insert_header(
                        &mut response,
                        "access-control-expose-headers",
                        "X-Wrq-Next-Before, X-Wrq-Snapshot-Age-Ms, X-Wrq-Snapshot",
                    );
                }
                if req.url.starts_with("/api/") {
                    let elapsed = started.elapsed();
                    READ_PATH.with(|read| {
                        if let Some(line) = read
                            .borrow()
                            .as_deref()
                            .and_then(|path| slow_read_line(path, elapsed))
                        {
                            eprintln!("{line}");
                        }
                    });
                    add_server_timing(&mut response, elapsed);
                }
                measure.finish(&req.url, code, len);
                BlockingOutcome::Json(response)
            }
        };
        REQUEST_ORIGIN.with(|origin| *origin.borrow_mut() = None);
        READ_PATH.with(|read| *read.borrow_mut() = None);
        outcome
    })
    .await;

    match outcome {
        Ok(BlockingOutcome::Json(response)) => response,
        Ok(BlockingOutcome::Raw { file, stream, id }) => raw(&url, file, stream, &id, started),
        Ok(BlockingOutcome::Tail {
            id,
            attempt_id,
            from,
            after,
            filter,
        }) => tail(
            &url,
            Arc::clone(context),
            id,
            attempt_id,
            from,
            after,
            filter,
            started,
            slot,
        ),
        Err(error) => {
            log_http_error(&path, 500, &error.to_string());
            json_response(500, &serde_json::json!({"error": error.to_string()})).0
        }
    }
}

pub(crate) fn page_path(path: &str) -> Option<&str> {
    if matches!(
        path,
        "/" | "/hosts"
            | "/config"
            | "/ended"
            | "/updates"
            | "/stats"
            | "/stats/tla"
            | "/stats/quint"
    ) || path
        .strip_prefix("/stats/tla/")
        .or_else(|| path.strip_prefix("/stats/quint/"))
        .is_some_and(|project| !project.is_empty() && !project.contains('/'))
        || path
            .strip_prefix("/stats/job/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(project, name)| {
                !project.is_empty() && !name.is_empty() && !name.contains('/')
            })
        || path.strip_prefix("/jobs/").is_some_and(|id| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Some("index.html");
    }
    let name = path.strip_prefix("/assets/")?;
    if !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && !name.contains("..")
    {
        path.strip_prefix('/')
    } else {
        None
    }
}

enum StreamReply {
    Raw {
        file: Option<crate::http_logs::LogSource>,
        stream: Option<String>,
        id: String,
    },
    Tail {
        id: String,
        attempt_id: String,
        from: u64,
        after: Option<u64>,
        filter: crate::http_logs::Filter,
    },
}

fn prepare_stream(request: &LegacyRequest, context: &ContextData) -> Result<Option<StreamReply>> {
    let url = request.url.as_str();
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let Some(rest) = path.strip_prefix("/api/v1/jobs/") else {
        return Ok(None);
    };
    let Some((id, suffix)) = rest.split_once('/') else {
        return Ok(None);
    };
    if !matches!(suffix, "log/raw" | "tail") {
        return Ok(None);
    }
    if request.method != "GET" {
        return Err(fault(405, "method not allowed"));
    }
    let job = context.job(id).map_err(job_read_fault)?;
    let mut file = log_file(context, &job)?;
    let query: BTreeMap<String, String> = form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    if suffix == "log/raw" {
        if let Some(file) = &mut file {
            crate::http_logs::scan(file.try_clone()?, |_, _| Ok(()))?;
            file.rewind()?;
        }
        let stream = query.get("stream").cloned();
        if stream
            .as_ref()
            .is_some_and(|stream| !matches!(stream.as_str(), "stdout" | "stderr"))
        {
            return Err(fault(400, "stream must be stdout or stderr"));
        }
        Ok(Some(StreamReply::Raw {
            file,
            stream,
            id: id.into(),
        }))
    } else {
        let filter = log_filter(&query)?;
        let snapshot = file
            .as_ref()
            .map(crate::http_logs::LogSource::try_clone)
            .transpose()?;
        let total = crate::http_logs::window_stream(snapshot, 0, 0, None, &filter)?["total"]
            .as_u64()
            .unwrap_or(0);
        if let Some(file) = &mut file {
            file.rewind()?;
        }
        let requested = number(&query, "from", total)?;
        let from = if query.contains_key("after") {
            requested
        } else {
            requested.min(total)
        };
        let after = if query.contains_key("after") {
            Some(number(&query, "after", 0)?)
        } else if from > 0 {
            crate::http_logs::window_stream(file, from - 1, 1, None, &filter)?["sequences"]
                .get(0)
                .and_then(serde_json::Value::as_u64)
        } else {
            None
        };
        Ok(Some(StreamReply::Tail {
            id: id.into(),
            attempt_id: job.attempt_id(),
            from,
            after,
            filter,
        }))
    }
}

fn raw(
    url: &str,
    file: Option<crate::http_logs::LogSource>,
    stream: Option<String>,
    id: &str,
    started: Instant,
) -> Response {
    let measure = crate::http_route_costs::Measurement::start(started);
    let count = measure.finish(url, 200, 0);
    let (send, receive) = tokio::sync::mpsc::channel::<std::io::Result<axum::body::Bytes>>(2);
    wrq_runner::io_runtime().spawn_blocking(move || {
        if let Some(file) = file {
            let mut chunk = Vec::new();
            let result = crate::http_logs::scan(file, |_, line| {
                if stream
                    .as_ref()
                    .is_none_or(|stream| stream == crate::http_logs::stream(line.stream))
                {
                    chunk.extend_from_slice(line.text.as_bytes());
                    if line.newline {
                        chunk.push(b'\n');
                    }
                    if chunk.len() >= 16_384 {
                        let bytes = axum::body::Bytes::from(std::mem::take(&mut chunk));
                        count.add(bytes.len() as u64);
                        send.blocking_send(Ok(bytes))
                            .map_err(|_| anyhow::anyhow!("client disconnected"))?;
                    }
                }
                Ok(())
            });
            if result.is_ok() && !chunk.is_empty() {
                let bytes = axum::body::Bytes::from(chunk);
                count.add(bytes.len() as u64);
                let _sent = send.blocking_send(Ok(bytes));
            }
            if let Err(error) = result {
                eprintln!("wrq: HTTP log download: {error}");
            }
        }
    });
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{id}.log\""),
        )
        .body(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(receive),
        ))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    add_server_timing(&mut response, started.elapsed());
    response
}

#[expect(
    clippy::too_many_arguments,
    reason = "stream parameters and response timing are independent"
)]
fn tail(
    url: &str,
    context: Arc<ContextData>,
    id: String,
    attempt_id: String,
    mut from: u64,
    mut after: Option<u64>,
    filter: crate::http_logs::Filter,
    started: Instant,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> Response {
    let measure = crate::http_route_costs::Measurement::start(started);
    let count = measure.finish(url, 200, 0);
    let (send, receive) = tokio::sync::mpsc::channel::<std::io::Result<axum::body::Bytes>>(4);
    let filter = Arc::new(filter);
    tokio::spawn(async move {
        let _slot = slot;
        let mut done = false;
        while !done && !context.stop.load(Ordering::Relaxed) {
            let ctx = Arc::clone(&context);
            let job_id = id.clone();
            let att_id = attempt_id.clone();
            let flt = Arc::clone(&filter);
            let step = tokio::task::spawn_blocking(
                move || -> Result<(Vec<u8>, u64, Option<u64>, bool, bool)> {
                    let file = crate::http_logs::open(&ctx.root, &att_id)?;
                    let missing = file.is_none();
                    let mut page = crate::http_logs::window_stream(file, from, 2000, after, &flt)?;
                    if missing {
                        let job = ctx.job(&job_id)?;
                        let replaced = job.attempt_id() != att_id;
                        anyhow::ensure!(
                            replaced || job.attempt.is_none(),
                            "retained log is missing"
                        );
                        page["ended"] =
                            serde_json::json!(replaced || job.phase == wrq_runner::Phase::Ended);
                    }
                    let mut step_done = page["ended"] == true;
                    let next_from =
                        page["from"].as_u64().unwrap_or(0) + page["count"].as_u64().unwrap_or(0);
                    let next_after = page["sequences"]
                        .as_array()
                        .and_then(|sequences| sequences.last())
                        .and_then(serde_json::Value::as_u64)
                        .or(after);
                    if page["count"] == 0 && page["reset"] != true {
                        if step_done {
                            return Ok((Vec::new(), next_from, next_after, true, false));
                        }
                        return Ok((
                            b": keepalive\n\n".to_vec(),
                            next_from,
                            next_after,
                            false,
                            true,
                        ));
                    }
                    step_done = step_done && next_from >= page["total"].as_u64().unwrap_or(0);
                    let bytes = format!("data: {}\n\n", serde_json::to_string(&page)?).into_bytes();
                    Ok((bytes, next_from, next_after, step_done, false))
                },
            )
            .await;

            match step {
                Ok(Ok((bytes, next_from, next_after, step_done, keepalive))) => {
                    from = next_from;
                    after = next_after;
                    done = step_done;
                    if keepalive {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    if !bytes.is_empty() {
                        count.add(bytes.len() as u64);
                        if send.send(Ok(axum::body::Bytes::from(bytes))).await.is_err() {
                            break;
                        }
                    }
                }
                Ok(Err(error)) => {
                    let bytes = format!(
                        "event: error\ndata: {}\n\n",
                        serde_json::json!({"error": error.to_string()})
                    )
                    .into_bytes();
                    count.add(bytes.len() as u64);
                    let _sent = send.send(Ok(axum::body::Bytes::from(bytes))).await;
                    break;
                }
                Err(_) => break,
            }
        }
    });
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(
            tokio_stream::wrappers::ReceiverStream::new(receive),
        ))
        .unwrap_or_else(|_| Response::new(Body::empty()));
    add_server_timing(&mut response, started.elapsed());
    response
}

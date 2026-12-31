//! Generated client reads, with exec selected only when the connection cannot be opened.
use crate::{
    http_transport::UreqTransport,
    transport::{HttpFault, RemoteFault},
};
use anyhow::Result;
use serde::Serialize;
use std::{fmt::Debug, time::Duration};
use wrq_api::client::{self, wrq};
use wrq_manager::{Request, Response};

#[cfg(test)]
#[path = "tests/http_reads_tests.rs"]
mod tests;

fn answer<T: Serialize, R: Debug>(
    result: Result<T, client::Error<R>>,
    allow_fallback: bool,
    path: &str,
) -> Result<Option<Response>> {
    let mut value = match result {
        Ok(value) => serde_json::to_value(value)?,
        Err(client::Error::Transport(error))
            if allow_fallback
                && error.0.downcast_ref::<ureq::Transport>().is_some_and(|e| {
                    matches!(
                        e.kind(),
                        ureq::ErrorKind::ConnectionFailed | ureq::ErrorKind::Dns
                    )
                }) =>
        {
            return Ok(None)
        }
        Err(client::Error::Transport(error)) => {
            return Err(HttpFault(format!("HTTP request failed: {error}")).into())
        }
        Err(client::Error::Decode {
            status, message, ..
        }) => {
            return Err(crate::transport::decode_fault(
                "HTTP response",
                status,
                &message,
            ))
        }
        Err(client::Error::Unlisted { status, body }) => {
            if status.is_server_error() {
                let body = String::from_utf8_lossy(&body);
                let message = format!(
                    "HTTP {path}: {status}{}",
                    if body.is_empty() {
                        String::new()
                    } else {
                        format!(": {body}")
                    }
                );
                if status.as_u16() == 503
                    && matches!(
                        path,
                        "/api/v1/client/submit"
                            | "/api/v1/client/cancel"
                            | "/api/v1/client/cancel-all"
                            | "/api/v1/client/priority"
                            | "/api/v1/client/pause"
                            | "/api/v1/client/freeze"
                            | "/api/v1/client/unfreeze"
                            | "/api/v1/client/hold"
                            | "/api/v1/client/release"
                            | "/api/v1/client/resume"
                            | "/api/v1/client/queue-hold"
                            | "/api/v1/client/queue-release"
                            | "/api/v1/client/reload"
                    )
                {
                    return Err(RemoteFault {
                        code: 70,
                        message: format!("{message}; operation outcome unknown"),
                    }
                    .into());
                }
                if matches!(status.as_u16(), 502..=504) {
                    return Err(HttpFault(message).into());
                }
                return Err(RemoteFault { code: 70, message }.into());
            }
            if let Ok(response) = serde_json::from_slice::<Response>(&body) {
                if let Some(message) = response.error {
                    return Err(RemoteFault {
                        code: response.code,
                        message,
                    }
                    .into());
                }
            }
            if status.as_u16() == 404
                && matches!(path, "/api/v1/client/ls" | "/api/v1/client/status")
            {
                return Err(HttpFault(format!("HTTP {path}: {status}")).into());
            }
            anyhow::bail!("HTTP read request failed: response {status}");
        }
        Err(error) => anyhow::bail!("HTTP read request failed: {error}"),
    };
    if path == "/api/v1/client/ls" {
        expand_listing(&mut value);
    }
    let response: Response = serde_json::from_value(value)?;
    anyhow::ensure!(
        wrq_core::accepts(response.version),
        "protocol mismatch: update the client to protocol {}",
        response.version
    );
    if let Some(message) = &response.error {
        return Err(RemoteFault {
            code: response.code,
            message: message.clone(),
        }
        .into());
    }
    Ok(Some(response))
}

// The CLI renders the existing Job view, but the HTTP list omits detail. Supply only the
// fields required to decode that view here, never when reading a persisted job.
pub(crate) fn expand_listing(value: &mut serde_json::Value) {
    let Some(jobs) = value
        .get_mut("jobs")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for job in jobs {
        let Some(job) = job.as_object_mut() else {
            continue;
        };
        for (key, default) in [
            ("job_file", serde_json::json!("")),
            ("args", serde_json::json!([])),
            ("tree", serde_json::json!("")),
            ("cpu_ids", serde_json::json!([])),
            ("fault", serde_json::Value::Null),
            ("lease_until", serde_json::json!("1970-01-01T00:00:00.000Z")),
        ] {
            job.entry(key).or_insert(default);
        }
        if let Some(attempt) = job
            .get_mut("attempt")
            .and_then(serde_json::Value::as_object_mut)
        {
            let written = attempt.remove("written_bytes");
            for (key, default) in [
                ("host", serde_json::json!("")),
                ("started_at", serde_json::json!("1970-01-01T00:00:00.000Z")),
                ("ended_at", serde_json::Value::Null),
                ("memory_limit", serde_json::json!(0)),
                (
                    "usage",
                    serde_json::json!({"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0,"container_count":null}),
                ),
                ("steps", serde_json::json!([])),
                ("diagnostics", serde_json::json!([])),
            ] {
                attempt.entry(key).or_insert(default);
            }
            if let Some((written, usage)) = written.zip(
                attempt
                    .get_mut("usage")
                    .and_then(serde_json::Value::as_object_mut),
            ) {
                usage.insert("written_bytes".into(), written);
            }
        }
    }
}

fn submit(
    base: &str,
    request: &Request,
    transport: &UreqTransport,
    allow_fallback: bool,
) -> Result<Option<Response>> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use wrq_api::client::Transport;
    let submission = request
        .submission
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing submission"))?;
    let kind = if submission.tla.is_some() {
        let file = wrq_core::JobFile::parse(&submission.job_file)?;
        Some(match file.kind(&submission.name)? {
            wrq_core::Kind::Tla => "tla",
            wrq_core::Kind::Quint => "quint",
            wrq_core::Kind::Container => {
                anyhow::bail!("container submission cannot carry model inputs")
            }
        })
    } else {
        None
    };
    anyhow::ensure!(
        submission.args.len() <= 32,
        "HTTP submit accepts at most 32 arguments"
    );
    for (name, value) in [
        ("id", Some(submission.id.as_str())),
        ("project", Some(submission.source.project.as_str())),
        ("worktree", Some(submission.source.worktree.as_str())),
        ("agent", submission.source.agent.as_deref()),
        ("branch", submission.source.branch.as_deref()),
        ("repository", submission.source.repository.as_deref()),
        ("owner", submission.source.owner.as_deref()),
        ("name", Some(submission.name.as_str())),
        (
            "configuration",
            submission
                .tla
                .as_ref()
                .map(|input| input.configuration.as_str()),
        ),
        (
            "identity",
            submission.tla.as_ref().map(|input| input.identity.as_str()),
        ),
    ] {
        anyhow::ensure!(
            value.is_none_or(|text| text.len() <= 1024),
            "HTTP submit {name} exceeds 1024 bytes"
        );
    }
    anyhow::ensure!(
        submission.args.iter().all(|arg| arg.len() <= 1024),
        "HTTP submit argument exceeds 1024 bytes"
    );
    let input = wrq::client_submit::Request {
        id: Some(submission.id.clone()),
        project: Some(submission.source.project.clone()),
        worktree: Some(submission.source.worktree.clone()),
        agent: submission.source.agent.clone(),
        branch: submission.source.branch.clone(),
        repository: submission.source.repository.clone(),
        owner: submission.source.owner.clone(),
        name: Some(submission.name.clone()),
        args: submission.args.clone(),
        kind: kind.map(str::to_owned),
        configuration: submission
            .tla
            .as_ref()
            .map(|input| input.configuration.clone()),
        size: submission.tla.as_ref().and_then(|input| {
            input.size.map(|size| match size {
                wrq_core::Size::Small => "small".into(),
                wrq_core::Size::Medium => "medium".into(),
                wrq_core::Size::Big => "big".into(),
            })
        }),
        identity: submission.tla.as_ref().map(|input| input.identity.clone()),
        x_wrq_lease: submission.lease.clone(),
        x_wrq_lease_window: submission
            .lease_window_ms
            .map(|ms| wrq_core::duration_text::format(std::time::Duration::from_millis(ms))),
        x_wrq_rerun_on_loss: submission.rerun_on_loss.then(|| "true".into()),
        x_wrq_critical: submission.critical.then(|| "true".into()),
        x_wrq_no_cache: submission.no_cache.then(|| "true".into()),
        x_wrq_expect_source_sha256: submission.expect_source_sha256.clone(),
        body: wrq::client_submit::Form {
            archive: wrq_api::types::UploadFile {
                filename: None,
                content_type: Some("application/gzip".into()),
                contents: STANDARD.decode(&submission.archive)?.into(),
            },
            job_file: submission.job_file.clone(),
        },
    };
    let wire = wrq::client_submit::request(base, &input)
        .map_err(|error| anyhow::anyhow!("HTTP submit request failed: {error}"))?;
    anyhow::ensure!(
        wire.uri().query().is_none_or(|query| query.len() <= 4096),
        "HTTP submit encoded query exceeds 4096 bytes"
    );
    anyhow::ensure!(
        wire.body().len() <= 68_157_440,
        "submission exceeds 65 MiB body limit"
    );
    let result = pollster::block_on(async {
        let response = transport
            .send(wire)
            .await
            .map_err(client::Error::Transport)?;
        wrq::client_submit::response(response).await
    });
    answer(result, allow_fallback, "/api/v1/client/submit")
}

pub(crate) fn read(
    base: &str,
    request: &Request,
    timeout: Duration,
    allow_fallback: bool,
) -> Result<Option<Response>> {
    let transport = UreqTransport::new(timeout);
    read_with_transport(base, request, &transport, allow_fallback)
}

#[expect(
    clippy::too_many_lines,
    reason = "generated operations share one dispatch"
)]
pub(crate) fn read_with_transport(
    base: &str,
    request: &Request,
    transport: &UreqTransport,
    allow_fallback: bool,
) -> Result<Option<Response>> {
    macro_rules! send {
        ($module:ident, $input:expr) => {
            answer(
                pollster::block_on(wrq::$module::send(transport, base, &$input)),
                allow_fallback,
                &format!("/api/v1/client/{}", request.verb),
            )
        };
    }
    if request.manager_credential.is_some() && !base.starts_with("https://") {
        return Ok(None);
    }
    match request.verb.as_str() {
        "submit" => submit(base, request, transport, allow_fallback),
        "submit-from" => send!(
            client_submit_from,
            wrq::client_submit_from::Request {
                id: request.id.clone(),
                worktree: request.worktree.clone(),
                size: request.replacement_size.map(|size| size.name().into()),
            }
        ),
        "version" => send!(client_version, wrq::client_version::Request {}),
        "versions" => send!(client_versions, wrq::client_versions::Request {}),
        "cancel" => send!(
            client_cancel,
            wrq::client_cancel::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "cancel-all" => send!(
            client_cancel_all,
            wrq::client_cancel_all::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "priority" => send!(
            client_priority,
            wrq::client_priority::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "pause" => send!(
            client_pause,
            wrq::client_pause::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "freeze" => send!(
            client_freeze,
            wrq::client_freeze::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "unfreeze" => send!(
            client_unfreeze,
            wrq::client_unfreeze::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "hold" => send!(
            client_hold,
            wrq::client_hold::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "release" => send!(
            client_release,
            wrq::client_release::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "resume" => send!(
            client_resume,
            wrq::client_resume::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "queue-hold" => send!(
            client_queue_hold,
            wrq::client_queue_hold::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "queue-release" => send!(
            client_queue_release,
            wrq::client_queue_release::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "reload" => send!(
            client_reload,
            wrq::client_reload::Request {
                body: serde_json::from_value(serde_json::to_value(request)?)?
            }
        ),
        "status" => send!(
            client_status,
            wrq::client_status::Request {
                worktree: request.worktree.clone(),
                id: request.id.clone()
            }
        ),
        "ls" => send!(
            client_ls,
            wrq::client_ls::Request {
                worktree: request.worktree.clone(),
                id: request.id.clone(),
                limit: request.limit.map(|limit| limit.to_string()),
                before: request.before.clone(),
            }
        ),
        "queue-status" => send!(client_queue_status, wrq::client_queue_status::Request {}),
        "capabilities" => send!(client_capabilities, wrq::client_capabilities::Request {}),
        "series" => send!(
            client_series,
            wrq::client_series::Request {
                id: request.id.clone()
            }
        ),
        "runs" => {
            let query = request
                .runs
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("runs requires a query"))?;
            send!(
                client_runs,
                wrq::client_runs::Request {
                    project: Some(query.key.project.clone()),
                    job: Some(query.key.job.clone()),
                    configuration: Some(query.key.configuration.clone()),
                    outcome: query.outcome.clone(),
                    complete: query.complete.map(|v| v.to_string()),
                    engine: query.engine.clone(),
                    spec_hash: query.spec_hash.clone(),
                    config_hash: query.config_hash.clone(),
                    comparable: query.comparable.map(|v| v.to_string()),
                }
            )
        }
        _ => Ok(None),
    }
}

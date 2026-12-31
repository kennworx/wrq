//! Generated TypeSpec Axum router adapter for `/api/v1/client/*` and mounted UI routes.
//!
//! Enforces per-route request body size caps (65 MiB for `submit`, 1 MiB for other calls),
//! dispatches into the generated `wrq-api` Axum `Router` on the shared `wrq-io` runtime,
//! attaches `Server-Timing` and CORS headers, and records per-route cost metrics.
use anyhow::{Context, Result};
use axum::{http::StatusCode, Router};
use std::sync::Arc;
use wrq_api::api::wrq::{
    client_cancel, client_cancel_all, client_capabilities, client_freeze, client_hold,
    client_lease, client_ls, client_pause, client_priority, client_queue_hold,
    client_queue_release, client_queue_status, client_release, client_reload, client_replay,
    client_resume, client_runs, client_series, client_status, client_submit, client_submit_from,
    client_unfreeze, client_version, client_versions, client_wait, ClientCancel, ClientCancelAll,
    ClientCapabilities, ClientFreeze, ClientHold, ClientLease, ClientLs, ClientPause,
    ClientPriority, ClientQueueHold, ClientQueueRelease, ClientQueueStatus, ClientRelease,
    ClientReload, ClientReplay, ClientResume, ClientRuns, ClientSeries, ClientStatus, ClientSubmit,
    ClientSubmitFrom, ClientUnfreeze, ClientVersion, ClientVersions, ClientWait,
};

#[cfg(test)]
#[path = "tests/http_adapter_tests.rs"]
mod tests;

pub(crate) fn refuse(error: anyhow::Error) -> wrq_api::api::Refused {
    use axum::response::IntoResponse;
    let not_found = error.is::<crate::history_query::NoSuchRun>()
        || error.is::<crate::http_replay::NoSuchJob>();
    let expired = error.is::<crate::http_logs::Expired>();
    let response = crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION);
    let status = if error.is::<crate::pool_image_fence::RetryIntake>()
        || error.is::<crate::manager::PriorityConflict>()
        || error.is::<crate::controls::ControlRefused>()
        || error.is::<wrq_core::PoolError>()
    {
        StatusCode::CONFLICT
    } else if error
        .downcast_ref::<crate::http::HttpError>()
        .is_some_and(|error| error.status == 503)
    {
        StatusCode::SERVICE_UNAVAILABLE
    } else if not_found {
        StatusCode::NOT_FOUND
    } else if expired {
        StatusCode::GONE
    } else if response.code == 64 {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    wrq_api::api::Refused((status, axum::Json(response)).into_response())
}

pub(crate) struct Api(pub(crate) Arc<crate::http::ContextData>);

impl ClientSubmit for Api {
    fn client_submit_handler(&self) -> Option<client_submit::Call> {
        Some(client_submit::call_with_state(
            Arc::clone(&self.0),
            |context, parts, input| async move {
                use base64::{engine::general_purpose::STANDARD, Engine};
                let bad = || wrq_api::api::Refused::from(StatusCode::BAD_REQUEST);
                // Never silently shorten the requested foreground lease.
                if parts.headers.contains_key("x-wrq-lease-window-ms") {
                    return Err(bad());
                }
                let values = [
                    &input.id,
                    &input.project,
                    &input.worktree,
                    &input.agent,
                    &input.branch,
                    &input.repository,
                    &input.owner,
                    &input.name,
                    &input.kind,
                    &input.configuration,
                    &input.size,
                    &input.identity,
                ];
                if values
                    .iter()
                    .filter_map(|value| value.as_ref())
                    .any(|value| value.len() > 1024)
                    || input.args.len() > 32
                    || input.args.iter().any(|arg| arg.len() > 1024)
                {
                    return Err(bad());
                }
                let name = input.name.ok_or_else(bad)?;
                let kind = wrq_core::JobFile::parse(&input.body.job_file)
                    .ok()
                    .and_then(|file| file.kind(&name).ok());
                let tla = match (input.kind.as_deref(), input.configuration, input.identity) {
                    (None, None, None)
                        if input.size.is_none()
                            && !matches!(
                                kind,
                                Some(wrq_core::Kind::Tla | wrq_core::Kind::Quint)
                            ) =>
                    {
                        None
                    }
                    (Some(model_kind), Some(configuration), Some(identity)) => {
                        let expected = match model_kind {
                            "tla" => wrq_core::Kind::Tla,
                            "quint" => wrq_core::Kind::Quint,
                            _ => return Err(bad()),
                        };
                        if kind != Some(expected) {
                            return Err(bad());
                        }
                        let size = match input.size.as_deref() {
                            None => None,
                            Some("small") => Some(wrq_core::Size::Small),
                            Some("medium") => Some(wrq_core::Size::Medium),
                            Some("big") => Some(wrq_core::Size::Big),
                            Some(_) => return Err(bad()),
                        };
                        Some(wrq_core::TlaInput {
                            configuration,
                            size,
                            identity,
                        })
                    }
                    _ => return Err(bad()),
                };
                let mut request = crate::Request::new("submit");
                request.submission = Some(crate::Submission {
                    id: input.id.ok_or_else(bad)?,
                    source: crate::Source {
                        project: input.project.ok_or_else(bad)?,
                        worktree: input.worktree.ok_or_else(bad)?,
                        agent: input.agent,
                        branch: input.branch,
                        repository: input.repository,
                        owner: input.owner,
                    },
                    name,
                    args: input.args,
                    job_file: input.body.job_file,
                    rerun_on_loss: input
                        .x_wrq_rerun_on_loss
                        .as_deref()
                        .map(str::parse)
                        .transpose()
                        .map_err(|_error| bad())?
                        .unwrap_or_default(),
                    critical: input
                        .x_wrq_critical
                        .as_deref()
                        .map(str::parse)
                        .transpose()
                        .map_err(|_error| bad())?
                        .unwrap_or_default(),
                    no_cache: input
                        .x_wrq_no_cache
                        .as_deref()
                        .map(str::parse)
                        .transpose()
                        .map_err(|_error| bad())?
                        .unwrap_or_default(),
                    archive: STANDARD.encode(&input.body.archive.contents),
                    lease: input.x_wrq_lease,
                    lease_window_ms: input
                        .x_wrq_lease_window
                        .as_deref()
                        .map(|text| wrq_core::duration_text::parse_millis(text).ok_or_else(bad))
                        .transpose()?,
                    tla,
                    expect_source_sha256: input
                        .x_wrq_expect_source_sha256
                        .as_deref()
                        .map(crate::normalize_sha256_digest)
                        .transpose()
                        .map_err(|_error| bad())?,
                });
                answer(context, request).await
            },
        ))
    }
}

impl ClientVersion for Api {
    fn client_version_handler(&self) -> Option<client_version::Call> {
        Some(client_version::call_with_state(
            Arc::clone(&self.0),
            |context, _, _| async move { version(context, false).await },
        ))
    }
}

impl ClientVersions for Api {
    fn client_versions_handler(&self) -> Option<client_versions::Call> {
        Some(client_versions::call_with_state(
            Arc::clone(&self.0),
            |context, _, _| async move { version(context, true).await },
        ))
    }
}

#[expect(
    clippy::result_large_err,
    reason = "the generated handler requires Refused"
)]
async fn version(
    context: Arc<crate::http::ContextData>,
    all: bool,
) -> Result<client_version::Answer, wrq_api::api::Refused> {
    tokio::task::spawn_blocking(move || {
        context
            .version(all)
            .and_then(|response| Ok(serde_json::from_value(serde_json::to_value(response)?)?))
    })
    .await
    .map_err(|error| refuse(anyhow::anyhow!("version task failed: {error}")))?
    .map_err(refuse)
}

async fn ask_async(
    context: Arc<crate::http::ContextData>,
    request: crate::Request,
) -> Result<crate::http::Answer> {
    tokio::task::spawn_blocking(move || context.ask(Some(request), false))
        .await
        .map_err(|error| anyhow::anyhow!("coordinator ask task failed: {error}"))?
}

#[expect(
    clippy::result_large_err,
    reason = "the generated handler requires Refused"
)]
async fn answer<T: serde::de::DeserializeOwned>(
    context: Arc<crate::http::ContextData>,
    request: crate::Request,
) -> Result<T, wrq_api::api::Refused> {
    ask_async(context, request)
        .await
        .and_then(generated_answer)
        .map_err(refuse)
}

fn generated_answer<T: serde::de::DeserializeOwned>(answer: crate::http::Answer) -> Result<T> {
    let value = serde_json::to_value(answer.response).map_err(std::io::Error::other)?;
    serde_json::from_value(value)
        .map_err(std::io::Error::other)
        .map_err(Into::into)
}

macro_rules! read_route {
    ($trait:ident, $method:ident, $module:ident, $verb:literal, |$input:ident, $request:ident| $body:block) => {
        impl $trait for Api {
            fn $method(&self) -> Option<$module::Call> {
                Some($module::call_with_state(Arc::clone(&self.0), |context, _, $input| async move {
                    let mut $request = crate::Request::new($verb);
                    $body
                    answer(context, $request).await
                }))
            }
        }
    };
}

/// Boundary for the future Manager authorization check; no check is enforced yet.
fn check_queue_control_ownership(_request: &crate::Request) {}

macro_rules! control_route {
    ($trait:ident, $method:ident, $module:ident $(, $check:ident)?) => {
        impl $trait for Api {
            fn $method(&self) -> Option<$module::Call> {
                Some($module::call_with_state(
                    Arc::clone(&self.0),
                    |context, _, input| async move {
                        let request: crate::Request = serde_json::from_value(
                            serde_json::to_value(input.body)
                                .map_err(|error| refuse(error.into()))?,
                        )
                        .map_err(|error| refuse(error.into()))?;
                        $($check(&request);)?
                        answer(context, request).await
                    },
                ))
            }
        }
    };
}

read_route!(
    ClientSubmitFrom,
    client_submit_from_handler,
    client_submit_from,
    "submit-from",
    |input, request| {
        request.id = input.id;
        request.worktree = input.worktree;
        request.replacement_size = wrq_core::Size::ALL
            .into_iter()
            .find(|size| Some(size.name()) == input.size.as_deref());
    }
);

impl ClientCancel for Api {
    fn client_cancel_handler(&self) -> Option<client_cancel::Call> {
        Some(client_cancel::call_with_state(
            Arc::clone(&self.0),
            |context, parts, input| async move {
                let request = serde_json::from_value(
                    serde_json::to_value(input.body).map_err(|error| refuse(error.into()))?,
                )
                .map_err(|error| refuse(error.into()))?;
                if let Some(direct) = parts
                    .extensions
                    .get::<crate::replay_listener::DirectCancel>()
                {
                    let reply = context
                        .cancel_at(request, direct.clone())
                        .await
                        .map_err(refuse)?;
                    generated_answer(reply).map_err(refuse)
                } else {
                    answer(context, request).await
                }
            },
        ))
    }
}
control_route!(
    ClientCancelAll,
    client_cancel_all_handler,
    client_cancel_all
);
control_route!(ClientPriority, client_priority_handler, client_priority);
control_route!(ClientPause, client_pause_handler, client_pause);
control_route!(ClientFreeze, client_freeze_handler, client_freeze);
control_route!(ClientUnfreeze, client_unfreeze_handler, client_unfreeze);
control_route!(ClientHold, client_hold_handler, client_hold);
control_route!(ClientRelease, client_release_handler, client_release);
control_route!(ClientResume, client_resume_handler, client_resume);
control_route!(
    ClientQueueHold,
    client_queue_hold_handler,
    client_queue_hold,
    check_queue_control_ownership
);
control_route!(
    ClientQueueRelease,
    client_queue_release_handler,
    client_queue_release,
    check_queue_control_ownership
);
control_route!(
    ClientReload,
    client_reload_handler,
    client_reload,
    check_queue_control_ownership
);

use wrq_api::api::wrq::{
    client_update, client_update_progress, client_update_status, ClientUpdate,
    ClientUpdateProgress, ClientUpdateStatus,
};

impl ClientUpdate for Api {
    fn client_update_handler(&self) -> Option<client_update::Call> {
        Some(client_update::call_with_state(
            Arc::clone(&self.0),
            |context, parts, input| async move {
                let reply = parts
                    .extensions
                    .get::<Arc<()>>()
                    .map(Arc::downgrade)
                    .unwrap_or_default();
                tokio::task::spawn_blocking(move || context.update_command(input.body, reply))
                    .await
                    .map_err(|err| refuse(anyhow::anyhow!("{err}")))?
                    .map_err(refuse)
            },
        ))
    }
}

impl ClientUpdateStatus for Api {
    fn client_update_status_handler(&self) -> Option<client_update_status::Call> {
        Some(client_update_status::call_with_state(
            Arc::clone(&self.0),
            |context, _, _| async move {
                tokio::task::spawn_blocking(move || context.update_status(None))
                    .await
                    .map_err(|err| refuse(anyhow::anyhow!("{err}")))?
                    .map_err(refuse)
            },
        ))
    }
}

impl ClientUpdateProgress for Api {
    fn client_update_progress_handler(&self) -> Option<client_update_progress::Call> {
        Some(client_update_progress::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                let version = input
                    .version
                    .context("version is required")
                    .map_err(refuse)?;
                tokio::task::spawn_blocking(move || context.update_status(Some(&version)))
                    .await
                    .map_err(|err| refuse(anyhow::anyhow!("{err}")))?
                    .map_err(refuse)
            },
        ))
    }
}

const STATUS_RESPONSE_BYTES: usize = 900_000;

fn bound_status_jobs(response: &mut crate::Response, scope: Option<&str>) -> Result<()> {
    response.jobs.sort_by_key(|job| {
        let phase = match job.phase {
            wrq_runner::Phase::Queued => 0,
            wrq_runner::Phase::Running => 1,
            wrq_runner::Phase::Stopping => 2,
            wrq_runner::Phase::Paused => 3,
            wrq_runner::Phase::Ended => 4,
        };
        let time = if phase == 4 {
            job.ended_ms.unwrap_or(job.submitted_ms)
        } else {
            job.submitted_in(scope)
        };
        (phase, std::cmp::Reverse(time), job.id.clone())
    });
    let total = response
        .job_counts
        .as_ref()
        .map_or(response.jobs.len(), |counts| {
            usize::try_from(counts.values().sum::<u64>()).unwrap_or(usize::MAX)
        });
    let mut bytes = serde_json::to_vec(response)?.len() + 128;
    while bytes > STATUS_RESPONSE_BYTES {
        let Some(job) = response.jobs.pop() else {
            break;
        };
        bytes = bytes.saturating_sub(serde_json::to_vec(&job)?.len() + 1);
    }
    if bytes > STATUS_RESPONSE_BYTES {
        *response = crate::Response {
            version: response.version,
            ..crate::Response::default()
        };
        response.truncated = true;
        response.omitted = Some(total);
        return Ok(());
    }
    let omitted = total.saturating_sub(response.jobs.len());
    if omitted > 0 {
        response.truncated = true;
        response.omitted = Some(omitted);
        response.next = response.jobs.last().map(|job| job.id.clone());
    }
    Ok(())
}

impl ClientStatus for Api {
    fn client_status_handler(&self) -> Option<client_status::Call> {
        Some(client_status::call_with_state(
            Arc::clone(&self.0),
            |context, parts, input| async move {
                let peer = parts.extensions.get::<std::net::SocketAddr>().copied();
                let mut request = crate::Request::new("status");
                request.worktree = input.worktree;
                let scope = request.worktree.clone();
                request.id = input.id;
                request.bounded_status = request.worktree.is_none() && request.id.is_none();
                request.http_status = true;
                let mut response = tokio::task::spawn_blocking(move || {
                    crate::http::with_request_origin("/api/v1/client/status", peer, || {
                        context.live_status(request)
                    })
                })
                .await
                .map_err(|error| refuse(error.into()))?
                .map_err(refuse)?;
                bound_status_jobs(&mut response, scope.as_deref()).map_err(refuse)?;
                serde_json::from_value(
                    serde_json::to_value(response).map_err(|e| refuse(e.into()))?,
                )
                .map_err(|e| refuse(e.into()))
            },
        ))
    }
}
impl ClientLs for Api {
    fn client_ls_handler(&self) -> Option<client_ls::Call> {
        Some(client_ls::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                let mut request = crate::Request::new("ls");
                request.worktree = input.worktree;
                request.id = input.id;
                let limit = input.limit;
                let before = input.before;
                tokio::task::spawn_blocking(move || {
                    context
                        .client_ls(&request, limit.as_deref(), before.as_deref())
                        .and_then(|response| {
                            Ok(serde_json::from_value(serde_json::to_value(response)?)?)
                        })
                })
                .await
                .map_err(|error| refuse(anyhow::anyhow!("client_ls task failed: {error}")))?
                .map_err(refuse)
            },
        ))
    }
}
impl ClientCapabilities for Api {
    fn client_capabilities_handler(&self) -> Option<client_capabilities::Call> {
        Some(client_capabilities::call_with_state(
            Arc::clone(&self.0),
            |context, _, _| async move {
                context
                    .capabilities()
                    .and_then(|response| {
                        Ok(serde_json::from_value(serde_json::to_value(response)?)?)
                    })
                    .map_err(refuse)
            },
        ))
    }
}
impl ClientQueueStatus for Api {
    fn client_queue_status_handler(&self) -> Option<client_queue_status::Call> {
        Some(client_queue_status::call_with_state(
            Arc::clone(&self.0),
            |context, _, _| async move {
                context
                    .queue()
                    .and_then(|response| {
                        Ok(serde_json::from_value(serde_json::to_value(response)?)?)
                    })
                    .map_err(refuse)
            },
        ))
    }
}
read_route!(
    ClientSeries,
    client_series_handler,
    client_series,
    "series",
    |input, request| {
        request.id = input.id;
    }
);
read_route!(
    ClientRuns,
    client_runs_handler,
    client_runs,
    "runs",
    |input, request| {
        let bad = || wrq_api::api::Refused::from(StatusCode::BAD_REQUEST);
        request.runs = Some(crate::RunQuery {
            key: crate::RunKey {
                project: input.project.ok_or_else(bad)?,
                job: input.job.ok_or_else(bad)?,
                configuration: input.configuration.ok_or_else(bad)?,
            },
            outcome: input.outcome,
            complete: input
                .complete
                .map(|v| v.parse())
                .transpose()
                .map_err(|_error| bad())?,
            engine: input.engine,
            spec_hash: input.spec_hash,
            config_hash: input.config_hash,
            comparable: input
                .comparable
                .map(|v| v.parse())
                .transpose()
                .map_err(|_error| bad())?,
        });
    }
);

impl ClientLease for Api {
    fn client_lease_handler(&self) -> Option<client_lease::Call> {
        Some(client_lease::call_with_state(
            Arc::clone(&self.0),
            |context, parts, input| async move {
                let bad = || wrq_api::api::Refused::from(StatusCode::BAD_REQUEST);
                let mut request = crate::Request::new("wait");
                request.id = Some(input.id.ok_or_else(bad)?);
                request.worktree = input.worktree;
                request.lease = Some(input.x_wrq_lease.ok_or_else(bad)?);
                if let Some(&crate::replay_listener::DirectLease(peer)) = parts.extensions.get() {
                    context
                        .renew_lease_at(request, peer)
                        .await
                        .map_err(refuse)?;
                } else {
                    ask_async(context, request).await.map_err(refuse)?;
                }
                Ok(wrq_api::types::ClientLeaseRenewal { renewed: true })
            },
        ))
    }
}

impl ClientWait for Api {
    fn client_wait_handler(&self) -> Option<client_wait::Call> {
        Some(client_wait::call_with_state(
            Arc::clone(&self.0),
            |context, parts, input| async move {
                let id = input
                    .id
                    .ok_or_else(|| wrq_api::api::Refused::from(StatusCode::BAD_REQUEST))?;
                if let Some(direct) = parts.extensions.get() {
                    context.wait_direct(&id, direct).await.map_err(refuse)
                } else {
                    tokio::task::spawn_blocking(move || crate::http_replay::wait(&context, &id))
                        .await
                        .map_err(|error| refuse(error.into()))?
                        .map_err(refuse)
                }
            },
        ))
    }
}

impl ClientReplay for Api {
    fn client_replay_handler(&self) -> Option<client_replay::Call> {
        Some(client_replay::call_with_state(
            Arc::clone(&self.0),
            |context, parts, input| async move {
                let build_feed = parts
                    .headers
                    .get("wrq-build-feed")
                    .is_some_and(|v| v == "1");
                let bad = || wrq_api::api::Refused::from(StatusCode::BAD_REQUEST);
                let id = input.id.ok_or_else(bad)?;
                let seq = input.seq.ok_or_else(bad)?.parse().map_err(|_error| bad())?;
                let offset = input
                    .offset
                    .ok_or_else(bad)?
                    .parse()
                    .map_err(|_error| bad())?;
                let attempt = input
                    .attempt
                    .map(|value| value.parse())
                    .transpose()
                    .map_err(|_error| bad())?;
                let verdict_only = parts
                    .headers
                    .get("wrq-verdict-only")
                    .is_some_and(|v| v == "1");
                let position = crate::http_replay::Position {
                    seq,
                    offset,
                    attempt,
                    build_feed,
                };
                crate::http_replay::replay(
                    context,
                    id,
                    position,
                    verdict_only,
                    parts.extensions.get(),
                    parts.extensions.get(),
                )
                .await
                .map_err(refuse)
            },
        ))
    }
}

pub(crate) fn replay_router(context: Arc<crate::http::ContextData>) -> Router {
    client_replay::mount(Router::new(), &Api(context))
}

pub(crate) fn wait_router(context: Arc<crate::http::ContextData>) -> Router {
    client_wait::mount(Router::new(), &Api(context))
}

pub(crate) fn lease_router(context: Arc<crate::http::ContextData>) -> Router {
    client_lease::mount(Router::new(), &Api(context))
}

pub(crate) fn cancel_router(context: Arc<crate::http::ContextData>) -> Router {
    client_cancel::mount(Router::new(), &Api(context))
}

pub(crate) fn ls_router(context: Arc<crate::http::ContextData>) -> Router {
    client_ls::mount(Router::new(), &Api(context))
}

pub(crate) fn status_router(context: Arc<crate::http::ContextData>) -> Router {
    client_status::mount(Router::new(), &Api(context))
}

pub(crate) fn runs_router(context: Arc<crate::http::ContextData>) -> Router {
    client_runs::mount(Router::new(), &Api(context))
}

pub(crate) fn series_router(context: Arc<crate::http::ContextData>) -> Router {
    client_series::mount(Router::new(), &Api(context))
}

pub(crate) fn read_router(context: Arc<crate::http::ContextData>) -> Router {
    let api = Api(context);
    let router = client_version::mount(Router::new(), &api);
    let router = client_versions::mount(router, &api);
    let router = client_capabilities::mount(router, &api);
    client_queue_status::mount(router, &api)
}

mod transport;
pub(crate) use transport::{
    limit_buffered_response, proxy_response, Adapter, CLIENT_BODY_LIMIT, EMPTY_SERVER_ERROR,
};
#[cfg(test)]
use transport::{oversized_response, read_generated_response, CLIENT_RESPONSE_LIMIT};

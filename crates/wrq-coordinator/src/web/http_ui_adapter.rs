//! Generated TypeSpec Axum handlers for the UI/ops `/api/v1/*` endpoints.
//!
//! Implements the traits emitted by `wrq-api` (`Status`, `Queue*`, `Job*`) on
//! `Api(Arc<ContextData>)` and mounts them onto the main Axum router, offloading
//! synchronous coordinator/ledger calls onto `tokio::task::spawn_blocking`.
use crate::web::http_adapter::{refuse, Api};
use axum::Router;
use std::sync::{atomic::Ordering, Arc};
use wrq_api::api::wrq::{
    job_cancel, job_freeze, job_hold, job_pause, job_priority, job_release, job_resume,
    job_unfreeze, queue, queue_hold, queue_release, status, JobCancel, JobFreeze, JobHold,
    JobPause, JobPriority, JobRelease, JobResume, JobUnfreeze, Queue, QueueHold, QueueRelease,
    Status,
};

pub(crate) fn mount_ui(router: Router, api: &Api) -> Router {
    let router = status::mount(router, api);
    let router = queue::mount(router, api);
    let router = queue_hold::mount(router, api);
    let router = queue_release::mount(router, api);
    let router = job_priority::mount(router, api);
    let router = job_cancel::mount(router, api);
    let router = job_pause::mount(router, api);
    let router = job_resume::mount(router, api);
    let router = job_freeze::mount(router, api);
    let router = job_unfreeze::mount(router, api);
    let router = job_hold::mount(router, api);
    job_release::mount(router, api)
}

pub(crate) fn handles_ui_path(path: &str) -> bool {
    if matches!(
        path,
        "/api/v1/status" | "/api/v1/queue" | "/api/v1/queue/hold" | "/api/v1/queue/release"
    ) {
        return true;
    }
    if let Some(rest) = path.strip_prefix("/api/v1/jobs/") {
        if let Some((id, suffix)) = rest.split_once('/') {
            return !id.is_empty()
                && matches!(
                    suffix,
                    "priority"
                        | "cancel"
                        | "pause"
                        | "resume"
                        | "freeze"
                        | "unfreeze"
                        | "hold"
                        | "release"
                );
        }
    }
    false
}

impl Status for Api {
    fn status_handler(&self) -> Option<status::Call> {
        Some(status::call_with_state(
            Arc::clone(&self.0),
            |context, _, _| async move {
                let recovering = context
                    .recovering
                    .load(Ordering::Relaxed)
                    .checked_sub(1)
                    .map(|n| n as u64);
                let snapshot = context.host_snapshot.load_full();
                let queue_hold = snapshot.as_ref().and_then(|snapshot| {
                    snapshot
                        .pool
                        .as_ref()
                        .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
                });
                let version = crate::switch::running_version();
                let mut value = serde_json::json!({
                    "recovering": recovering,
                    "queue_hold": queue_hold,
                    "version": version,
                    "usage": crate::own_usage().map(|usage| usage.line()),
                    "startup_fallback": crate::startup::fallback_notice(&context.root),
                });
                if let Some(targets) = snapshot
                    .as_ref()
                    .filter(|snapshot| !snapshot.elastic_targets.is_empty())
                    .map(|snapshot| &snapshot.elastic_targets)
                {
                    value["elastic_targets"] = serde_json::json!(targets);
                }
                if let Some(peers) = snapshot
                    .as_ref()
                    .filter(|snapshot| !snapshot.peer_queues.is_empty())
                    .map(|snapshot| &snapshot.peer_queues)
                {
                    value["peer_queues"] = serde_json::json!(peers);
                }
                serde_json::from_value(value).map_err(|error| refuse(error.into()))
            },
        ))
    }
}

impl Queue for Api {
    fn queue_handler(&self) -> Option<queue::Call> {
        Some(queue::call_with_state(
            Arc::clone(&self.0),
            |context, _, _| async move {
                let answer = tokio::task::spawn_blocking(move || context.queue())
                    .await
                    .map_err(|error| refuse(error.into()))?
                    .map_err(refuse)?;
                let value = serde_json::json!({
                    "queue_hold": answer.queue_hold,
                    "drain": answer.drain,
                });
                serde_json::from_value(value).map_err(|error| refuse(error.into()))
            },
        ))
    }
}

impl QueueHold for Api {
    fn queue_hold_handler(&self) -> Option<queue_hold::Call> {
        Some(queue_hold::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                let mut command = crate::Request::new("queue-hold");
                command.reason = input.body.and_then(|b| b.reason);
                let answer = tokio::task::spawn_blocking(move || context.ask(Some(command), false))
                    .await
                    .map_err(|error| refuse(error.into()))?
                    .map_err(refuse)?
                    .response;
                let value = serde_json::json!({ "queue_hold": answer.queue_hold });
                serde_json::from_value(value).map_err(|error| refuse(error.into()))
            },
        ))
    }
}

impl QueueRelease for Api {
    fn queue_release_handler(&self) -> Option<queue_release::Call> {
        Some(queue_release::call_with_state(
            Arc::clone(&self.0),
            |context, _, _| async move {
                let command = crate::Request::new("queue-release");
                let answer = tokio::task::spawn_blocking(move || context.ask(Some(command), false))
                    .await
                    .map_err(|error| refuse(error.into()))?
                    .map_err(refuse)?
                    .response;
                let value = serde_json::json!({ "queue_hold": answer.queue_hold });
                serde_json::from_value(value).map_err(|error| refuse(error.into()))
            },
        ))
    }
}

#[expect(
    clippy::result_large_err,
    reason = "generated handler requires Refused"
)]
async fn dispatch_job_control<T: serde::de::DeserializeOwned>(
    context: Arc<crate::http::ContextData>,
    id: String,
    verb: &'static str,
    configure: impl FnOnce(&mut crate::Request) + Send + 'static,
) -> Result<T, wrq_api::api::Refused> {
    let value = tokio::task::spawn_blocking(move || -> anyhow::Result<serde_json::Value> {
        let state = context.state(None, false)?;
        let Some(job) = state.jobs.get(&id) else {
            return Err(crate::http_replay::NoSuchJob.into());
        };
        if verb == "priority" && job.phase != wrq_runner::Phase::Queued {
            return Err(crate::controls::ControlRefused(
                "only a queued job can change priority".to_owned(),
            )
            .into());
        }
        let mut command = crate::Request::new(verb);
        command.id = Some(id.clone());
        configure(&mut command);
        let state = context.state(Some(command), false)?;
        let phase = state
            .jobs
            .get(&id)
            .map_or_else(|| "ok".to_owned(), |job| format!("{:?}", job.phase));
        Ok(serde_json::json!({ "id": id, "phase": phase }))
    })
    .await
    .map_err(|error| refuse(error.into()))?
    .map_err(refuse)?;
    serde_json::from_value(value).map_err(|error| refuse(error.into()))
}

impl JobPriority for Api {
    fn job_priority_handler(&self) -> Option<job_priority::Call> {
        Some(job_priority::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                let priority = input.body.priority;
                dispatch_job_control(context, input.id, "priority", move |cmd| {
                    cmd.priority = Some(priority);
                })
                .await
            },
        ))
    }
}

impl JobCancel for Api {
    fn job_cancel_handler(&self) -> Option<job_cancel::Call> {
        Some(job_cancel::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                dispatch_job_control(context, input.id, "cancel", |_| {}).await
            },
        ))
    }
}

impl JobPause for Api {
    fn job_pause_handler(&self) -> Option<job_pause::Call> {
        Some(job_pause::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                dispatch_job_control(context, input.id, "pause", |_| {}).await
            },
        ))
    }
}

impl JobResume for Api {
    fn job_resume_handler(&self) -> Option<job_resume::Call> {
        Some(job_resume::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                let body = input.body;
                let size = match body.as_ref().and_then(|b| b.size.as_deref()) {
                    None => None,
                    Some("small") => Some(wrq_core::Size::Small),
                    Some("medium") => Some(wrq_core::Size::Medium),
                    Some("big") => Some(wrq_core::Size::Big),
                    Some(_) => {
                        return Err(wrq_api::api::Refused::from(
                            axum::http::StatusCode::BAD_REQUEST,
                        ));
                    }
                };
                let timeout_secs = body.as_ref().and_then(|b| b.timeout_secs);
                let memory_mib = body.as_ref().and_then(|b| b.memory_mib);
                dispatch_job_control(context, input.id, "resume", move |cmd| {
                    cmd.resume = Some(crate::Resume {
                        size,
                        timeout_secs,
                        memory_mib,
                    });
                })
                .await
            },
        ))
    }
}

impl JobFreeze for Api {
    fn job_freeze_handler(&self) -> Option<job_freeze::Call> {
        Some(job_freeze::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                dispatch_job_control(context, input.id, "freeze", |_| {}).await
            },
        ))
    }
}

impl JobUnfreeze for Api {
    fn job_unfreeze_handler(&self) -> Option<job_unfreeze::Call> {
        Some(job_unfreeze::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                dispatch_job_control(context, input.id, "unfreeze", |_| {}).await
            },
        ))
    }
}

impl JobHold for Api {
    fn job_hold_handler(&self) -> Option<job_hold::Call> {
        Some(job_hold::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                let reason = input.body.and_then(|b| b.reason);
                dispatch_job_control(context, input.id, "hold", move |cmd| {
                    cmd.reason = reason;
                })
                .await
            },
        ))
    }
}

impl JobRelease for Api {
    fn job_release_handler(&self) -> Option<job_release::Call> {
        Some(job_release::call_with_state(
            Arc::clone(&self.0),
            |context, _, input| async move {
                dispatch_job_control(context, input.id, "release", |_| {}).await
            },
        ))
    }
}

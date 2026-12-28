//! Mounts the generated client and UI routers with bounded HTTP bodies.
//! Attaches server timing and cost measurements at the HTTP boundary.
use super::Api;
use anyhow::Result;
use axum::{
    body::Body,
    http::{header, HeaderName, HeaderValue, Method, StatusCode},
    response::Response,
    Router,
};
use std::{sync::Arc, time::Instant};
use tower::ServiceExt;
use wrq_api::api::wrq::{
    client_cancel, client_cancel_all, client_capabilities, client_freeze, client_hold,
    client_lease, client_ls, client_pause, client_priority, client_queue_hold,
    client_queue_release, client_queue_status, client_release, client_reload, client_replay,
    client_resume, client_runs, client_series, client_status, client_submit, client_submit_from,
    client_unfreeze, client_update, client_update_progress, client_update_status, client_version,
    client_versions, client_wait,
};

pub(crate) struct Adapter {
    pub(super) router: Router,
    #[cfg(test)]
    pub(super) root: std::path::PathBuf,
}

pub(crate) const CLIENT_BODY_LIMIT: usize = 1_048_576;
pub(crate) const CLIENT_RESPONSE_LIMIT: usize = 16 * 1024 * 1024;
const SUBMIT_BODY_LIMIT: usize = 65 * 1024 * 1024;
pub(crate) const EMPTY_SERVER_ERROR: &str = "handler returned an empty error";

pub(super) fn oversized_response(
    path: &str,
    size: Option<u64>,
) -> axum::http::Response<axum::body::Bytes> {
    let size = size.map_or_else(
        || format!("more than {CLIENT_RESPONSE_LIMIT}"),
        |size| size.to_string(),
    );
    let body = serde_json::json!({"error": format!("{path}: response is {size} bytes (limit {CLIENT_RESPONSE_LIMIT})")});
    axum::http::Response::builder()
        .status(StatusCode::PAYLOAD_TOO_LARGE)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(body.to_string().into())
        .expect("fixed response status and headers")
}

pub(crate) fn limit_buffered_response(
    response: axum::http::Response<Body>,
    path: &str,
) -> axum::http::Response<Body> {
    // The generated read replies already contain their serialized bytes.
    let size = axum::body::HttpBody::size_hint(response.body()).exact();
    if size.is_some_and(|size| size > CLIENT_RESPONSE_LIMIT as u64) {
        oversized_response(path, size).map(Body::from)
    } else {
        response
    }
}

pub(super) async fn read_generated_response(
    response: axum::http::Response<Body>,
    path: &str,
) -> Result<(axum::http::response::Parts, axum::body::Bytes)> {
    let (parts, body) = response.into_parts();
    let size = axum::body::HttpBody::size_hint(&body).exact();
    let body = match axum::body::to_bytes(body, CLIENT_RESPONSE_LIMIT).await {
        Ok(body) => body,
        Err(error)
            if std::error::Error::source(&error)
                .is_some_and(|source| source.is::<http_body_util::LengthLimitError>()) =>
        {
            return Ok(oversized_response(path, size).into_parts());
        }
        Err(error) => {
            return Err(anyhow::Error::new(error).context("generated response could not be read"))
        }
    };
    Ok((parts, body))
}

fn submit_too_large() -> Result<(axum::http::response::Parts, axum::body::Bytes)> {
    Ok((
        axum::http::Response::builder()
            .status(StatusCode::PAYLOAD_TOO_LARGE)
            .body(())?
            .into_parts()
            .0,
        axum::body::Bytes::from_static(b"submission exceeds 65 MiB body limit"),
    ))
}

impl Adapter {
    pub(crate) fn new(context: Arc<crate::http::ContextData>) -> Result<Self> {
        #[cfg(test)]
        let root = context.root.clone();
        let api = Api(context);
        let router = client_version::mount(Router::new(), &api);
        let router = client_cancel::mount(router, &api);
        let router = client_cancel_all::mount(router, &api);
        let router = client_priority::mount(router, &api);
        let router = client_pause::mount(router, &api);
        let router = client_freeze::mount(router, &api);
        let router = client_unfreeze::mount(router, &api);
        let router = client_hold::mount(router, &api);
        let router = client_release::mount(router, &api);
        let router = client_resume::mount(router, &api);
        let router = client_queue_hold::mount(router, &api);
        let router = client_queue_release::mount(router, &api);
        let router = client_reload::mount(router, &api);
        let router = client_versions::mount(router, &api);
        let router = client_status::mount(router, &api);
        let router = client_submit::mount(router, &api);
        let router = client_submit_from::mount(router, &api);
        let router = client_ls::mount(router, &api);
        let router = client_capabilities::mount(router, &api);
        let router = client_queue_status::mount(router, &api);
        let router = client_runs::mount(router, &api);
        let router = client_series::mount(router, &api);
        let router = client_lease::mount(router, &api);
        let router = client_wait::mount(router, &api);
        let router = client_replay::mount(router, &api);
        let router = client_update_status::mount(router, &api);
        let router = client_update::mount(router, &api);
        let router = client_update_progress::mount(router, &api);
        let router = crate::web::http_ui_adapter::mount_ui(router, &api);
        Ok(Self {
            router,
            #[cfg(test)]
            root,
        })
    }

    pub(crate) fn router(&self) -> Router {
        self.router.clone()
    }

    #[cfg(test)]
    pub(crate) fn get_in_process(&self, path: &str) -> Result<(StatusCode, axum::body::Bytes)> {
        let request = axum::http::Request::builder()
            .uri(path)
            .body(Body::empty())?;
        let (parts, body) =
            wrq_runner::block_on_io(proxy_response(self.router.clone(), request, path))?;
        Ok((parts.status, body))
    }

    /// Unknown paths stay with the existing listener; generated 404/405 replies are preserved.
    pub(crate) fn handles_path(path: &str) -> bool {
        matches!(
            path,
            "/api/v1/client/version"
                | "/api/v1/client/cancel"
                | "/api/v1/client/cancel-all"
                | "/api/v1/client/priority"
                | "/api/v1/client/pause"
                | "/api/v1/client/freeze"
                | "/api/v1/client/unfreeze"
                | "/api/v1/client/hold"
                | "/api/v1/client/release"
                | "/api/v1/client/resume"
                | "/api/v1/client/versions"
                | "/api/v1/client/status"
                | "/api/v1/client/submit"
                | "/api/v1/client/submit-from"
                | "/api/v1/client/ls"
                | "/api/v1/client/capabilities"
                | "/api/v1/client/queue-status"
                | "/api/v1/client/queue-hold"
                | "/api/v1/client/queue-release"
                | "/api/v1/client/reload"
                | "/api/v1/client/update"
                | "/api/v1/client/update/progress"
                | "/api/v1/client/runs"
                | "/api/v1/client/series"
                | "/api/v1/client/lease"
                | "/api/v1/client/wait"
                | "/api/v1/client/replay"
        )
    }

    pub(crate) async fn respond_axum(
        &self,
        mut request: axum::http::Request<Body>,
        peer: Option<std::net::SocketAddr>,
        started: Instant,
    ) -> Response {
        if let Some(peer) = peer {
            request.extensions_mut().insert(peer);
        }
        let measure = crate::http_route_costs::Measurement::start(started);
        let uri_str = request.uri().to_string();
        let path = request.uri().path().to_owned();
        let method = request.method().clone();
        let update_reply =
            (path == "/api/v1/client/update" && method == Method::POST).then(Arc::<()>::default);
        let result = self
            .dispatch_generated(request, &path, update_reply.as_ref())
            .await;
        let (mut response, body_len) = Self::generated_axum_response(result, &path);
        if let Ok(value) = HeaderValue::from_str(&crate::http::timing_value(started.elapsed())) {
            response
                .headers_mut()
                .insert(HeaderName::from_static("server-timing"), value);
        }
        #[cfg(test)]
        if path == "/api/v1/client/update" && method == Method::POST {
            let root = self.root.clone();
            let _ = tokio::task::spawn_blocking(move || {
                crate::update_apply::public_tests::hold_reply(&root);
            })
            .await;
        }
        measure.finish(&uri_str, response.status().as_u16(), body_len);
        if let Some(reply_token) = update_reply {
            let (parts, body) = response.into_parts();
            let stream = futures_guard_body(body, reply_token);
            Response::from_parts(parts, stream)
        } else {
            response
        }
    }

    async fn dispatch_generated(
        &self,
        request: axum::http::Request<Body>,
        path: &str,
        update_reply: Option<&Arc<()>>,
    ) -> Result<(axum::http::response::Parts, axum::body::Bytes)> {
        let (mut parts, body) = request.into_parts();
        let limit = if path == "/api/v1/client/submit" {
            SUBMIT_BODY_LIMIT
        } else {
            CLIENT_BODY_LIMIT
        };
        if path == "/api/v1/client/submit"
            && parts
                .headers
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<usize>().ok())
                .is_some_and(|length| length > limit)
        {
            return submit_too_large();
        }
        let bytes = match axum::body::to_bytes(body, limit).await {
            Ok(bytes) => bytes,
            Err(error)
                if std::error::Error::source(&error)
                    .is_some_and(|source| source.is::<http_body_util::LengthLimitError>()) =>
            {
                if path == "/api/v1/client/submit" {
                    return submit_too_large();
                }
                return Ok((
                    axum::http::Response::builder()
                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                        .header(header::CONTENT_TYPE, "text/plain; charset=UTF-8")
                        .body(())?
                        .into_parts()
                        .0,
                    axum::body::Bytes::from_static(
                        b"500 Internal Server Error: request body too large",
                    ),
                ));
            }
            Err(error) => return Err(anyhow::Error::new(error)),
        };
        if let Some(reply) = update_reply {
            parts.extensions.insert(Arc::<()>::clone(reply));
        }
        let input = axum::http::Request::from_parts(parts, Body::from(bytes));
        proxy_response(self.router.clone(), input, path).await
    }

    pub(crate) fn generated_axum_response(
        result: Result<(axum::http::response::Parts, axum::body::Bytes)>,
        path: &str,
    ) -> (Response, usize) {
        match result {
            Ok((parts, body)) => {
                let status = parts.status;
                let mut body = body.to_vec();
                if status.is_server_error() {
                    let reason = if body.is_empty() {
                        EMPTY_SERVER_ERROR.to_owned()
                    } else {
                        String::from_utf8_lossy(&body).chars().take(512).collect()
                    };
                    crate::http::log_http_error(path, status.as_u16(), &reason);
                    if body.is_empty() {
                        body = format!("{status}: {reason}").into_bytes();
                    }
                }
                if status == StatusCode::METHOD_NOT_ALLOWED
                    && body.is_empty()
                    && crate::web::http_ui_adapter::handles_ui_path(path)
                {
                    body = br#"{"error":"method not allowed"}"#.to_vec();
                }
                let len = body.len();
                let mut builder = Response::builder().status(status);
                if !path.starts_with("/api/v1/client/") {
                    builder = builder.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
                }
                let mut has_content_type = false;
                for (name, value) in &parts.headers {
                    if name == header::CONTENT_LENGTH {
                        continue;
                    }
                    if name == header::CONTENT_TYPE {
                        has_content_type = true;
                    }
                    builder = builder.header(name, value);
                }
                if !has_content_type
                    && status == StatusCode::METHOD_NOT_ALLOWED
                    && crate::web::http_ui_adapter::handles_ui_path(path)
                {
                    builder = builder.header(header::CONTENT_TYPE, "application/json");
                }
                builder = builder.header(header::CONTENT_LENGTH, len);
                let response = builder
                    .body(Body::from(body))
                    .unwrap_or_else(|_| Response::new(Body::empty()));
                (response, len)
            }
            Err(error) => {
                let reason = error.to_string();
                crate::http::log_http_error(path, 500, &reason);
                let body = format!("500 Internal Server Error: {reason}");
                let len = body.len();
                let response = Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
                    .header(header::CONTENT_LENGTH, len)
                    .body(Body::from(body))
                    .unwrap_or_else(|_| Response::new(Body::empty()));
                (response, len)
            }
        }
    }
}

fn futures_guard_body(body: Body, token: Arc<()>) -> Body {
    let (send, receive) =
        tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(2);
    tokio::spawn(async move {
        let _token = token;
        let mut stream = body.into_data_stream();
        use tokio_stream::StreamExt;
        while let Some(chunk) = stream.next().await {
            let item = chunk.map_err(|error| std::io::Error::other(error.to_string()));
            if send.send(item).await.is_err() {
                break;
            }
        }
    });
    Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(receive))
}

pub(crate) async fn proxy_response(
    router: Router,
    input: axum::http::Request<Body>,
    path: &str,
) -> Result<(axum::http::response::Parts, axum::body::Bytes)> {
    read_generated_response(router.oneshot(input).await?, path).await
}

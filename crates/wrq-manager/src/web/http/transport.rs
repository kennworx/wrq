//! Runs HTTP connections and dispatches between the mounted routers.
//! Keeps per-connection and per-request admission at the listener boundary.
use super::{
    response::{add_server_timing, json_response, log_http_error, respond},
    ContextData,
};
use axum::{
    body::Body,
    extract::{Extension, State as AxumState},
    response::{IntoResponse, Response},
    Router,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{oneshot, Semaphore},
    task::JoinSet,
};
use tower::ServiceExt;

pub(super) struct HttpApp {
    pub(super) context: Arc<ContextData>,
    pub(super) adapter: Arc<crate::http_adapter::Adapter>,
    pub(super) active_slots: Arc<Semaphore>,
}

pub(super) async fn serve_http(
    listener: tokio::net::TcpListener,
    router: Router,
    ready: oneshot::Receiver<()>,
    mut stopped: oneshot::Receiver<()>,
    _error_send: mpsc::Sender<String>,
) {
    if ready.await.is_err() {
        return;
    }
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            Some(_) = connections.join_next() => {},
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    let router = router.clone();
                    connections.spawn(async move {
                        let io = TokioIo::new(stream);
                        let service = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                            let router = router.clone();
                            async move {
                                req.extensions_mut().insert(peer);
                                let req = req.map(Body::new);
                                router.oneshot(req).await
                            }
                        });
                        let _served = hyper::server::conn::http1::Builder::new()
                            .timer(TokioTimer::new())
                            .serve_connection(io, service)
                            .await;
                    });
                }
                Err(error) => {
                    eprintln!("wrq: HTTP accept: {error}");
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            },
        }
    }
    connections.shutdown().await;
}

pub(super) async fn handle_http(
    AxumState(app): AxumState<Arc<HttpApp>>,
    peer: Option<Extension<SocketAddr>>,
    request: axum::http::Request<Body>,
) -> Response {
    let started = Instant::now();
    let peer_addr = peer.map(|Extension(addr)| addr);
    let uri_str = request.uri().to_string();
    let path = request.uri().path().to_owned();
    let query = request.uri().query().map(ToOwned::to_owned);
    let method = request.method().clone();

    // A forge authenticates its delivery independently of browser and client sessions.
    if let Some(name) = path.strip_prefix("/hooks/forges/") {
        return super::webhook::receive(&app, name, request)
            .await
            .into_response();
    }

    if path == "/.well-known/oauth-protected-resource" || path.starts_with("/auth/") {
        let Ok(_auth_slot) = Arc::clone(&app.active_slots).try_acquire_owned() else {
            return json_response(503, &serde_json::json!({"error":"too many HTTP requests"})).0;
        };
        let headers = request.headers().clone();
        let auth_state = app.context.auth.load_full();
        let auth_method = method.clone();
        let auth_path = path.clone();
        let auth_response = tokio::task::spawn_blocking(move || {
            crate::auth::handle_auth_route(
                &auth_method,
                &auth_path,
                query.as_deref(),
                &headers,
                auth_state.as_deref(),
            )
        })
        .await
        .ok()
        .flatten();
        if let Some(response) = auth_response {
            return response;
        }
    }

    if crate::auth::requires_auth(&path) {
        if let Some(auth_state) = app.context.auth.load_full() {
            let now_secs = crate::auth::unix_now_secs();
            if auth_state
                .authenticate_headers(request.headers(), now_secs)
                .is_none()
            {
                return crate::auth::unauthorized_response();
            }
        }
    }

    if crate::replay_http::is_replay(&method, &path) {
        if !crate::replay_http::bodyless(request.headers()) {
            let measure = crate::http_route_costs::Measurement::start(started);
            let response = crate::replay_http::reject_body(started);
            measure.finish(&uri_str, 400, crate::replay_http::UNEXPECTED_BODY.len());
            return response;
        }
        let Some(_slot) = app.context.replay_dispatch.try_slot() else {
            let measure = crate::http_route_costs::Measurement::start(started);
            app.context
                .replay_dispatch
                .report_refusal(peer_addr.map(|addr| addr.ip()));
            let response = crate::replay_http::refuse_response(started);
            measure.finish(&uri_str, 503, crate::replay_http::FULL.len());
            return response;
        };
        let parked = crate::replay_http::Parked::default();
        let (mut parts, body) = request.into_parts();
        parts.extensions.insert(parked.clone());
        let input = axum::http::Request::from_parts(parts, body);
        let result = crate::http_adapter::proxy_response(app.adapter.router(), input, &path).await;
        let measure = crate::http_route_costs::Measurement::start(started);
        let (mut response, len) =
            crate::http_adapter::Adapter::generated_axum_response(result, &path);
        app.context.replay_dispatch.report_direct(
            peer_addr.map(|addr| addr.ip()),
            started,
            &parked,
        );
        add_server_timing(&mut response, started.elapsed());
        measure.finish(&uri_str, response.status().as_u16(), len);
        return response;
    }

    let Ok(slot) = Arc::clone(&app.active_slots).try_acquire_owned() else {
        let measure = crate::http_route_costs::Measurement::start(started);
        log_http_error(&path, 503, "too many HTTP requests");
        let (mut response, len) =
            json_response(503, &serde_json::json!({"error":"too many HTTP requests"}));
        if uri_str.starts_with("/api/") {
            add_server_timing(&mut response, started.elapsed());
        }
        measure.finish(&uri_str, 503, len);
        return response;
    };
    app.context.active_http.fetch_add(1, Ordering::AcqRel);
    struct ActiveGuard(Arc<AtomicUsize>);
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::AcqRel);
        }
    }
    let _active = ActiveGuard(Arc::clone(&app.context.active_http));

    #[cfg(test)]
    {
        let barrier = app.context.handler_barrier.lock().unwrap().clone();
        if let Some(barrier) = barrier {
            let _ = tokio::task::spawn_blocking(move || barrier.wait()).await;
        }
    }

    if path == "/mcp" {
        let context = Arc::clone(&app.context);
        let sub_slots = Arc::new(tokio::sync::Semaphore::new(4));
        let router = app
            .adapter
            .router()
            .fallback(move |req: axum::http::Request<Body>| {
                let context = Arc::clone(&context);
                let sub_slots = Arc::clone(&sub_slots);
                async move {
                    let Ok(inner_slot) = sub_slots.try_acquire_owned() else {
                        return json_response(
                            503,
                            &serde_json::json!({"error":"too many HTTP requests"}),
                        )
                        .0;
                    };
                    respond(req, &context, None, Instant::now(), inner_slot).await
                }
            });
        return crate::mcp::handle_mcp(request, router).await;
    }

    if !(method == axum::http::Method::OPTIONS && !path.starts_with("/api/v1/client/"))
        && crate::http_adapter::Adapter::handles_path(&path)
    {
        return app.adapter.respond_axum(request, peer_addr, started).await;
    }
    respond(request, &app.context, peer_addr, started, slot).await
}

//! Private HTTP/1.1 listener for generated replay, client reads and controls.
use crate::{http::ContextData, http_adapter, http_route_costs, replay_http};
use anyhow::{Context, Result};
use axum::{
    body::{Body, HttpBody},
    extract::{Request, State},
    http::{header, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    Extension, Router,
};
use http_body_util::{BodyExt, Limited};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{
    future::{poll_fn, Future},
    net::{SocketAddr, TcpListener},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    sync::{oneshot, watch, Semaphore},
    task::JoinSet,
    time,
};

const CONNECTIONS: usize = 1024;
const REQUEST_BOUND: Duration = Duration::from_secs(2);
const LIST_BOUND: Duration = Duration::from_secs(7);
const REFUSAL_BOUND: Duration = Duration::from_millis(250);

pub(crate) const REPLAY_READS: usize = 16;
pub(crate) const WAIT_SLOTS: usize = 32;
const PUBLISHED_READS: usize = 4;
const LIST_READS: usize = 4;
const STATUS_READS: usize = 4;
const RUNS_READS: usize = 4;
const SERIES_READS: usize = 4;
const DIAGNOSTIC_WRITES: usize = 1;

pub(crate) fn configured() -> Result<Option<TcpListener>> {
    bind(std::env::var_os("WRQ_REPLAY_HTTP_ADDR"))
}

pub(crate) fn bind(address: Option<std::ffi::OsString>) -> Result<Option<TcpListener>> {
    address
        .filter(|addr| !addr.is_empty())
        .map(|addr| {
            let addr = addr.to_str().context("invalid WRQ_REPLAY_HTTP_ADDR")?;
            TcpListener::bind(addr).with_context(|| format!("bind WRQ_REPLAY_HTTP_ADDR={addr}"))
        })
        .transpose()
}

pub(crate) struct Listener {
    start: Option<oneshot::Sender<()>>,
    stop: Option<oneshot::Sender<()>>,
    done: Option<std::sync::mpsc::Receiver<()>>,
    #[cfg(test)]
    pub(crate) runtime: tokio::runtime::Handle,
}

impl Listener {
    pub(crate) fn new(listener: TcpListener, context: Arc<ContextData>) -> Result<Self> {
        let client_ls = http_adapter::ls_router(Arc::clone(&context));
        Self::with_ls_router(listener, context, client_ls)
    }

    pub(crate) fn with_ls_router(
        listener: TcpListener,
        context: Arc<ContextData>,
        client_ls: Router,
    ) -> Result<Self> {
        listener.set_nonblocking(true)?;
        let runtime = wrq_runner::io_runtime();
        let listener = {
            let _entered = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let replay = Arc::clone(&context.replay_dispatch);
        let router = http_adapter::replay_router(Arc::clone(&context))
            .route_layer(middleware::from_fn_with_state(replay, admit));
        let client_wait = http_adapter::wait_router(Arc::clone(&context))
            .layer(middleware::from_fn_with_state(
                Arc::clone(&context.wait_slots),
                dispatch_wait,
            ))
            .layer(middleware::from_fn(time_read))
            .reset_fallback();
        let client_lease = http_adapter::lease_router(Arc::clone(&context))
            .layer(middleware::from_fn(dispatch_lease))
            .layer(middleware::from_fn(time_read))
            .reset_fallback();
        let client_cancel = http_adapter::cancel_router(Arc::clone(&context))
            .layer(middleware::from_fn_with_state(
                Arc::clone(&context.cancel_slots),
                dispatch_cancel,
            ))
            .layer(middleware::from_fn(time_read))
            .reset_fallback();
        // Status can wait on the tick; don't let it occupy the published-read permits.
        let client_status = blocking_reads(
            http_adapter::status_router(Arc::clone(&context)),
            STATUS_READS,
            ReadDeadline::AfterWork,
        );
        let client_runs = blocking_reads(
            http_adapter::runs_router(Arc::clone(&context)),
            RUNS_READS,
            ReadDeadline::AfterWork,
        );
        let client_series = blocking_reads(
            http_adapter::series_router(Arc::clone(&context)),
            SERIES_READS,
            ReadDeadline::AfterWork,
        );
        let client_reads = blocking_reads(
            http_adapter::read_router(context),
            PUBLISHED_READS,
            ReadDeadline::Unchanged,
        );
        let client_ls = blocking_reads(client_ls, LIST_READS, ReadDeadline::Extended(LIST_BOUND));
        let router = router
            .merge(client_reads)
            .merge(client_wait)
            .merge(client_lease)
            .merge(client_cancel)
            .merge(client_ls)
            .merge(client_status)
            .merge(client_runs)
            .merge(client_series);
        let (start, ready) = oneshot::channel();
        let (stop, stopped) = oneshot::channel();
        let (done_send, done) = std::sync::mpsc::channel();
        #[cfg(test)]
        let handle = runtime.clone();
        runtime.spawn(async move {
            serve(listener, router, ready, stopped).await;
            let _sent = done_send.send(());
        });
        Ok(Self {
            start: Some(start),
            stop: Some(stop),
            done: Some(done),
            #[cfg(test)]
            runtime: handle,
        })
    }

    pub(crate) fn start(&mut self) {
        if let Some(start) = self.start.take() {
            let _sent = start.send(());
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.start.take();
        self.stop.take();
        if let Some(done) = self.done.take() {
            let _finished = done.recv();
        }
    }
}

async fn serve(
    listener: tokio::net::TcpListener,
    router: Router,
    ready: oneshot::Receiver<()>,
    mut stopped: oneshot::Receiver<()>,
) {
    if ready.await.is_err() {
        return;
    }
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            Some(_) = connections.join_next() => {},
            accepted = listener.accept(), if connections.len() < CONNECTIONS => match accepted {
                Ok((stream, peer)) => { connections.spawn(connection(stream, peer, router.clone())); }
                Err(error) => backoff_accept_error(error).await,
            },
        }
    }
    connections.shutdown().await;
}

pub(crate) async fn backoff_accept_error(error: std::io::Error) {
    diagnose(|flush| [flush.then(|| format!("wrq: replay accept: {error}")), None]);
    time::sleep(Duration::from_millis(25)).await;
}

static DIAGNOSTIC_SLOT: Semaphore = Semaphore::const_new(DIAGNOSTIC_WRITES);

#[cfg(test)]
pub(crate) fn hold_diagnostic_slot() -> tokio::sync::SemaphorePermit<'static> {
    DIAGNOSTIC_SLOT.try_acquire().unwrap()
}

fn diagnose(record: impl FnOnce(bool) -> [Option<String>; 2]) {
    // Always count the completion. Only the off-executor write needs the slot.
    let slot = DIAGNOSTIC_SLOT.try_acquire();
    let lines = record(slot.is_ok());
    if let (Ok(slot), true) = (slot, lines.iter().any(Option::is_some)) {
        drop(tokio::task::spawn_blocking(move || {
            let _slot = slot;
            for line in lines.into_iter().flatten() {
                eprintln!("{line}");
            }
        }));
    }
}

#[derive(Clone)]
struct Connection {
    peer: SocketAddr,
    deadline: watch::Sender<Option<time::Instant>>,
}

async fn connection(stream: TcpStream, peer: SocketAddr, router: Router) {
    let (deadline, mut bound) = watch::channel(Some(time::Instant::now() + REQUEST_BOUND));
    let service = tower::ServiceBuilder::new()
        .map_response(transport_response)
        .service(router.layer(Extension(Connection { peer, deadline })));
    let service = TowerToHyperService::new(service);
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(REQUEST_BOUND);
    let expires = async move {
        loop {
            let deadline = *bound.borrow_and_update();
            tokio::select! {
                biased;
                Ok(()) = bound.changed() => {},
                () = async {
                    match deadline {
                        Some(deadline) => time::sleep_until(deadline).await,
                        None => std::future::pending().await,
                    }
                } => break,
            }
        }
    };
    // Hyper calls the service in HTTP/1 order. If the head request can't finish,
    // dropping this future also closes the socket for all unread pipelined requests.
    tokio::select! {
        _ = builder.serve_connection(TokioIo::new(stream), service) => {},
        () = expires => {},
    }
}

#[derive(Clone)]
pub(crate) struct Direct {
    pub(crate) peer: SocketAddr,
    pub(crate) blocking_cpu: Arc<AtomicU64>,
}

impl Direct {
    pub(crate) async fn blocking<T: Send + 'static>(
        &self,
        reads: &Arc<Semaphore>,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T> {
        let slot = Arc::clone(reads).acquire_owned().await?;
        let cpu = Arc::clone(&self.blocking_cpu);
        Ok(tokio::task::spawn_blocking(move || {
            let _slot = slot;
            let start = http_route_costs::thread_cpu_ns();
            let result = work();
            cpu.fetch_add(
                http_route_costs::thread_cpu_ns().saturating_sub(start),
                Ordering::Relaxed,
            );
            result
        })
        .await?)
    }
}

async fn admit(
    State(replay): State<Arc<replay_http::Dispatch>>,
    Extension(connection): Extension<Connection>,
    mut request: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let mut cpu = http_route_costs::thread_cpu_ns();
    connection
        .deadline
        .send_replace(Some(time::Instant::now() + REQUEST_BOUND));
    let parked = replay_http::Parked::default();
    let mut elapsed_cpu = 0;
    let slot = replay.try_slot();
    let mut response = if slot.is_none() {
        connection
            .deadline
            .send_replace(Some(time::Instant::now() + REFUSAL_BOUND));
        refusal(StatusCode::SERVICE_UNAVAILABLE, replay_http::FULL)
    } else if !request.body().is_end_stream()
        || request.headers().contains_key(header::TRANSFER_ENCODING)
        || request
            .headers()
            .get(header::CONNECTION)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("upgrade"))
    {
        refusal(StatusCode::BAD_REQUEST, replay_http::UNEXPECTED_BODY)
    } else {
        let blocking_cpu = Arc::new(AtomicU64::new(0));
        request.extensions_mut().insert(Direct {
            peer: connection.peer,
            blocking_cpu: Arc::clone(&blocking_cpu),
        });
        request.extensions_mut().insert(parked.clone());
        let head = request.method() == Method::HEAD;
        let mut response = std::pin::pin!(next.run(request));
        elapsed_cpu = http_route_costs::thread_cpu_ns().saturating_sub(cpu);
        let mut response = poll_fn(|cx| {
            let cpu = http_route_costs::thread_cpu_ns();
            let result = response.as_mut().poll(cx);
            elapsed_cpu += http_route_costs::thread_cpu_ns().saturating_sub(cpu);
            result
        })
        .await;
        cpu = http_route_costs::thread_cpu_ns();
        elapsed_cpu += blocking_cpu.load(Ordering::Relaxed);
        if head {
            // The legacy bridge sends the length of the stripped body, not the GET length.
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        }
        response
    };
    diagnose(|flush| replay.record_direct(connection.peer.ip(), started, &parked, flush));
    let elapsed = started.elapsed();
    response.headers_mut().insert(
        "server-timing",
        HeaderValue::from_str(&crate::http::timing_value(elapsed)).expect("numeric timing"),
    );
    http_route_costs::record_replay(
        response.status().as_u16(),
        elapsed_cpu + http_route_costs::thread_cpu_ns().saturating_sub(cpu),
        elapsed,
        response.body().size_hint().exact().unwrap_or(0),
    );
    drop(slot);
    response
}

async fn time_read(
    Extension(connection): Extension<Connection>,
    request: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    connection
        .deadline
        .send_replace(Some(time::Instant::now() + REQUEST_BOUND));
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        "server-timing",
        HeaderValue::from_str(&crate::http::timing_value(started.elapsed()))
            .expect("numeric timing"),
    );
    response
}

#[derive(Clone)]
struct BeforeReadDispatch;

fn transport_response(mut response: Response) -> Response {
    if response
        .extensions_mut()
        .remove::<BeforeReadDispatch>()
        .is_some()
    {
        // Axum finalizes the method fallback after the mount's layers. This refusal
        // precedes dispatch, so it must not inherit that fallback's Allow header.
        response.headers_mut().remove(header::ALLOW);
    }
    response
}

async fn drain_read(request: Request) -> Result<Request, ReadBodyRefusal> {
    let (parts, body) = request.into_parts();
    let mut body = Limited::new(body, http_adapter::CLIENT_BODY_LIMIT);
    // These generated reads ignore the body. Count and discard it before dispatch, as
    // the legacy cap also applies to unsupported methods and precedes their 405.
    while let Some(frame) = body.frame().await {
        frame.map_err(|_body_error| ReadBodyRefusal)?;
    }
    Ok(Request::from_parts(parts, Body::empty()))
}

struct ReadBodyRefusal;

impl IntoResponse for ReadBodyRefusal {
    fn into_response(self) -> Response {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "text/plain; charset=UTF-8")],
            Extension(BeforeReadDispatch),
            "500 Internal Server Error: request body too large",
        )
            .into_response()
    }
}

fn reads_full() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")],
        axum::Json(serde_json::json!({"error": "too many HTTP requests"})),
    )
        .into_response()
}

#[derive(Clone, Copy)]
pub(crate) enum ReadDeadline {
    Unchanged,
    Extended(Duration),
    AfterWork,
}

#[derive(Clone)]
pub(crate) struct ReadDispatch {
    pub(crate) slots: Arc<Semaphore>,
    pub(crate) deadline: ReadDeadline,
}

fn blocking_reads(router: Router, slots: usize, deadline: ReadDeadline) -> Router {
    let dispatch = ReadDispatch {
        slots: Arc::new(Semaphore::new(slots)),
        deadline,
    };
    router
        .layer(middleware::from_fn_with_state(dispatch, dispatch_read))
        .layer(middleware::from_fn(time_read))
        // Keep method fallbacks on the mounts layered, but not the router's 404.
        .reset_fallback()
}

pub(crate) async fn dispatch_read(
    State(dispatch): State<ReadDispatch>,
    request: Request,
    next: Next,
) -> Response {
    let request = match drain_read(request).await {
        Ok(request) => request,
        Err(refusal) => return refusal.into_response(),
    };
    let Ok(permit) = dispatch.slots.try_acquire_owned() else {
        return reads_full();
    };
    let connection = request.extensions().get::<Connection>();
    let resume = match (dispatch.deadline, connection) {
        (ReadDeadline::Extended(bound), Some(connection)) => {
            // List's fresh deadline covers SQLite's busy wait and the reply.
            connection
                .deadline
                .send_replace(Some(time::Instant::now() + bound));
            None
        }
        (ReadDeadline::AfterWork, Some(connection)) => {
            // Tick-backed reads may legitimately wait past the body deadline.
            connection.deadline.send_replace(None);
            Some(connection.deadline.clone())
        }
        _ => None,
    };
    let runtime = tokio::runtime::Handle::current();
    let response = tokio::task::spawn_blocking(move || {
        // Include the generated response encoder in the permit's lifetime. The
        // request body is already drained, so no connection I/O runs here.
        let _permit = permit;
        runtime.block_on(buffered_read(request, next))
    })
    .await
    .unwrap_or_else(|_error| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    if let Some(deadline) = resume {
        deadline.send_replace(Some(time::Instant::now() + REQUEST_BOUND));
    }
    response
}

#[derive(Clone)]
pub(crate) struct DirectWait {
    pub(crate) peer: SocketAddr,
    pub(crate) slot: Arc<tokio::sync::OwnedSemaphorePermit>,
}

impl DirectWait {
    pub(crate) async fn project<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        // A disconnected waiter does not free admission before projection ends.
        let slot = Arc::clone(&self.slot);
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            work()
        })
        .await
    }
}

async fn dispatch_wait(
    State(slots): State<Arc<Semaphore>>,
    Extension(connection): Extension<Connection>,
    request: Request,
    next: Next,
) -> Response {
    let Ok(slot) = slots.try_acquire_owned() else {
        return (Extension(BeforeReadDispatch), reads_full()).into_response();
    };
    let mut request = match drain_read(request).await {
        Ok(request) => request,
        Err(refusal) => return refusal.into_response(),
    };
    request.extensions_mut().insert(DirectWait {
        peer: connection.peer,
        slot: Arc::new(slot),
    });
    buffered_read(request, next).await
}

#[derive(Clone)]
pub(crate) struct DirectLease(pub(crate) SocketAddr);

async fn dispatch_lease(
    Extension(connection): Extension<Connection>,
    request: Request,
    next: Next,
) -> Response {
    let mut request = match drain_read(request).await {
        Ok(request) => request,
        Err(refusal) => return refusal.into_response(),
    };
    request
        .extensions_mut()
        .insert(DirectLease(connection.peer));
    buffered_read(request, next).await
}

#[derive(Clone)]
pub(crate) struct DirectCancel {
    pub(crate) peer: SocketAddr,
    pub(crate) slot: Arc<tokio::sync::OwnedSemaphorePermit>,
}

async fn dispatch_cancel(
    State(slots): State<Arc<Semaphore>>,
    Extension(connection): Extension<Connection>,
    request: Request,
    next: Next,
) -> Response {
    let Ok(slot) = slots.try_acquire_owned() else {
        return (
            Extension(BeforeReadDispatch),
            http_adapter::refuse(crate::http::request_not_accepted("cancel")),
        )
            .into_response();
    };
    // Legacy buffers the body with this cap before the generated handler checks
    // the method, query and JSON. Keep that ordering, including on wrong methods.
    let (mut parts, body) = request.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, http_adapter::CLIENT_BODY_LIMIT).await else {
        return ReadBodyRefusal.into_response();
    };
    parts.extensions.insert(DirectCancel {
        peer: connection.peer,
        slot: Arc::new(slot),
    });
    buffered_read(Request::from_parts(parts, Body::from(bytes)), next).await
}

async fn buffered_read(request: Request, next: Next) -> Response {
    let head = request.method() == Method::HEAD;
    let path = request.uri().path().to_owned();
    let response = next.run(request).await;
    if head {
        read_head(response)
    } else {
        http_adapter::limit_buffered_response(response, &path)
    }
}

fn read_head(mut response: Response) -> Response {
    // Legacy caps the already stripped HEAD response, then adds the empty-error
    // diagnostic for 5xx before the HTTP layer computes its length and strips it again.
    let status = response.status();
    let length = if status.is_server_error() {
        format!("{status}: {}", http_adapter::EMPTY_SERVER_ERROR).len()
    } else {
        0
    };
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    response
}

fn refusal(status: StatusCode, body: &'static str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
            (header::CONNECTION, "close"),
        ],
        Body::from(body),
    )
        .into_response()
}

//! Direct HTTP/1.1 client over the Podman/Docker Unix socket on `wrq-io`.
//!
//! Speaks the Docker-compatible Engine REST API directly over `/var/run/docker.sock`
//! or `/run/podman/podman.sock` so steady-state operations (`wait`, `inspect`,
//! `ps`, `images`, `stop`, `pause`, `unpause`, `stats`, `rm`) spawn zero Go CLI
//! subprocesses and zero extra OS threads.

use std::{
    env,
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use http_body_util::{BodyExt, Full};
use hyper::{
    body::Bytes,
    header::{CONTENT_TYPE, HOST},
    Method, Request, StatusCode,
};
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use tokio::net::UnixStream;

/// Resolves the active container engine Unix socket path, if direct socket I/O should be used.
///
/// Order:
/// 1. `WRQ_CONTAINER_SOCKET` (explicit override, also used by unit tests).
/// 2. `DOCKER_HOST=unix://...` if set and present.
/// 3. Standard daemon paths: `/var/run/docker.sock`, `/run/podman/podman.sock`,
///    `$XDG_RUNTIME_DIR/podman/podman.sock`.
#[must_use]
pub(crate) fn resolve_socket_path() -> Option<PathBuf> {
    resolve_socket_path_with(|k| env::var(k).ok())
}

fn resolve_socket_path_with(get_env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if let Some(explicit) = get_env("WRQ_CONTAINER_SOCKET") {
        let path = PathBuf::from(explicit);
        return path.exists().then_some(path);
    }
    if let Some(host) = get_env("DOCKER_HOST") {
        return host
            .strip_prefix("unix://")
            .map(PathBuf::from)
            .filter(|path| path.exists());
    }
    let mut candidates = vec![
        PathBuf::from("/var/run/docker.sock"),
        PathBuf::from("/run/podman/podman.sock"),
    ];
    if let Some(runtime_dir) = get_env("XDG_RUNTIME_DIR") {
        candidates.push(PathBuf::from(runtime_dir).join("podman/podman.sock"));
    }
    candidates.into_iter().find(|path| path.exists())
}

const MAX_SOCKET_RESPONSE_BYTES: usize = 128 * 1024 * 1024;

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Sends one HTTP/1.1 request over the container engine Unix socket and collects the response body.
pub(crate) async fn request(
    socket: &Path,
    method: Method,
    path_and_query: &str,
    body: Option<&[u8]>,
) -> io::Result<(StatusCode, Vec<u8>)> {
    request_bounded(
        socket,
        method,
        path_and_query,
        body,
        MAX_SOCKET_RESPONSE_BYTES,
    )
    .await
}

/// Sends one HTTP/1.1 request over the container engine Unix socket, capping the response body size.
pub(crate) async fn request_bounded(
    socket: &Path,
    method: Method,
    path_and_query: &str,
    body: Option<&[u8]>,
    max_bytes: usize,
) -> io::Result<(StatusCode, Vec<u8>)> {
    let stream = UnixStream::connect(socket).await?;
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|error| io::Error::other(format!("container socket handshake: {error}")))?;
    let _driver = AbortOnDrop(tokio::spawn(async move {
        let _ = conn.await;
    }));

    let mut builder = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header(HOST, "localhost");
    let payload = if let Some(bytes) = body {
        builder = builder.header(CONTENT_TYPE, "application/json");
        Full::new(Bytes::copy_from_slice(bytes))
    } else {
        Full::new(Bytes::new())
    };
    let req = builder
        .body(payload)
        .map_err(|error| io::Error::other(format!("container request build: {error}")))?;

    let response = sender
        .send_request(req)
        .await
        .map_err(|error| io::Error::other(format!("container socket request: {error}")))?;
    let status = response.status();
    let mut body_stream = response.into_body();
    let mut out = Vec::new();
    while let Some(frame) = body_stream.frame().await {
        let frame =
            frame.map_err(|error| io::Error::other(format!("container socket body: {error}")))?;
        if let Some(chunk) = frame.data_ref() {
            if out.len().saturating_add(chunk.len()) > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::FileTooLarge,
                    format!("container socket response exceeded {max_bytes} bytes"),
                ));
            }
            out.extend_from_slice(chunk);
        }
    }
    Ok((status, out))
}

struct StreamReader {
    rx: tokio::sync::mpsc::Receiver<io::Result<Bytes>>,
    buf: Bytes,
    _task: AbortOnDrop,
}

impl Read for StreamReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.buf.is_empty() {
            match self.rx.blocking_recv() {
                Some(Ok(chunk)) => self.buf = chunk,
                Some(Err(error)) => return Err(error),
                None => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len());
        out[..n].copy_from_slice(&self.buf[..n]);
        self.buf = self.buf.slice(n..);
        Ok(n)
    }
}

async fn timed<T>(
    deadline: tokio::time::Instant,
    fut: impl std::future::Future<Output = T>,
    what: &str,
) -> io::Result<T> {
    tokio::time::timeout_at(deadline, fut).await.map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("container socket {what} timed out"),
        )
    })
}

/// Sends one HTTP/1.1 request over the container engine Unix socket and streams the response body
/// without buffering the entire payload in memory.
pub(crate) async fn request_stream(
    socket: &Path,
    method: Method,
    path_and_query: &str,
    bound: Duration,
) -> io::Result<(StatusCode, Box<dyn Read + Send>)> {
    let deadline = tokio::time::Instant::now() + bound;
    let stream = timed(deadline, UnixStream::connect(socket), "connect").await??;
    let (mut sender, conn) = timed(
        deadline,
        hyper::client::conn::http1::handshake(TokioIo::new(stream)),
        "handshake",
    )
    .await?
    .map_err(|e| io::Error::other(format!("container socket handshake: {e}")))?;
    let driver = AbortOnDrop(tokio::spawn(async move {
        let _ = conn.await;
    }));
    let req = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header(HOST, "localhost")
        .body(Full::new(Bytes::new()))
        .map_err(|e| io::Error::other(format!("container request build: {e}")))?;
    let response = timed(deadline, sender.send_request(req), "request")
        .await?
        .map_err(|e| io::Error::other(format!("container socket request: {e}")))?;
    let status = response.status();
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    let task = AbortOnDrop(tokio::spawn(pump_stream(
        response.into_body(),
        driver,
        deadline,
        tx,
    )));
    Ok((
        status,
        Box::new(StreamReader {
            rx,
            buf: Bytes::new(),
            _task: task,
        }),
    ))
}

async fn pump_stream(
    mut body_stream: hyper::body::Incoming,
    _driver: AbortOnDrop,
    deadline: tokio::time::Instant,
    tx: tokio::sync::mpsc::Sender<io::Result<Bytes>>,
) {
    loop {
        match timed(deadline, body_stream.frame(), "stream").await {
            Err(timeout) => {
                let _ = tx.send(Err(timeout)).await;
                break;
            }
            Ok(Some(Ok(frame))) => {
                if let Some(chunk) = frame.into_data().ok().filter(|c| !c.is_empty()) {
                    if tx.send(Ok(chunk)).await.is_err() {
                        break;
                    }
                }
            }
            Ok(Some(Err(e))) => {
                let _ = tx
                    .send(Err(io::Error::other(format!("container socket body: {e}"))))
                    .await;
                break;
            }
            Ok(None) => break,
        }
    }
}

struct ChannelBody {
    rx: tokio::sync::mpsc::Receiver<io::Result<Bytes>>,
}

impl hyper::body::Body for ChannelBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, io::Error>>> {
        self.rx
            .poll_recv(cx)
            .map(|opt| opt.map(|res| res.map(hyper::body::Frame::data)))
    }
}

/// Streams a `PUT` request body over the container engine Unix socket without buffering in RAM.
pub(crate) async fn put_stream(
    socket: &Path,
    path_and_query: &str,
    rx: tokio::sync::mpsc::Receiver<io::Result<Bytes>>,
    bound: Duration,
) -> io::Result<(StatusCode, Vec<u8>)> {
    let deadline = tokio::time::Instant::now() + bound;
    let stream = timed(deadline, UnixStream::connect(socket), "connect").await??;
    let (mut sender, conn) = timed(
        deadline,
        hyper::client::conn::http1::handshake(TokioIo::new(stream)),
        "handshake",
    )
    .await?
    .map_err(|e| io::Error::other(format!("container socket handshake: {e}")))?;
    let _driver = AbortOnDrop(tokio::spawn(async move {
        let _ = conn.await;
    }));
    let req = Request::builder()
        .method(Method::PUT)
        .uri(path_and_query)
        .header(HOST, "localhost")
        .header(CONTENT_TYPE, "application/x-tar")
        .body(ChannelBody { rx })
        .map_err(|e| io::Error::other(format!("container request build: {e}")))?;
    let response = timed(deadline, sender.send_request(req), "request")
        .await?
        .map_err(|e| io::Error::other(format!("container socket request: {e}")))?;
    let status = response.status();
    let mut body_stream = response.into_body();
    let mut out = Vec::new();
    while let Some(frame) = timed(deadline, body_stream.frame(), "response").await? {
        let frame = frame.map_err(|e| io::Error::other(format!("container socket body: {e}")))?;
        if let Some(chunk) = frame.data_ref() {
            if out.len().saturating_add(chunk.len()) <= 64 * 1024 {
                out.extend_from_slice(chunk);
            }
        }
    }
    Ok((status, out))
}

#[derive(Deserialize)]
struct WaitResponse {
    #[serde(rename = "StatusCode")]
    status_code: i64,
    #[serde(rename = "Error")]
    error: Option<WaitError>,
}

#[derive(Deserialize)]
struct WaitError {
    #[serde(rename = "Message")]
    message: Option<String>,
}

/// Awaits container exit via `POST /containers/{id}/wait` on the Podman/Docker socket.
///
/// Cancelling/aborting the future closes the socket immediately with zero subprocesses.
pub(crate) async fn wait_container(socket: &Path, id: &str) -> io::Result<i64> {
    let path = format!("/containers/{id}/wait");
    let (status, bytes) = request(socket, Method::POST, &path, None).await?;
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&bytes);
        return Err(io::Error::other(format!(
            "container wait {id} returned {status}: {}",
            detail.trim()
        )));
    }
    let parsed: WaitResponse = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::other(format!("container wait {id} JSON: {error}")))?;
    if let Some(message) = parsed
        .error
        .and_then(|err| err.message)
        .filter(|m| !m.is_empty())
    {
        return Err(io::Error::other(format!("container wait {id}: {message}")));
    }
    Ok(parsed.status_code)
}

async fn timed_request(
    socket: &Path,
    method: Method,
    path: &str,
    bound: Duration,
    what: &str,
) -> io::Result<(StatusCode, Vec<u8>)> {
    tokio::time::timeout(bound, request(socket, method, path, None))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, format!("{what} timed out")))?
}

/// Inspects a single container via `GET /containers/{id}/json` with a bounded timeout.
///
/// Returns `Ok(None)` when the daemon answers `404 Not Found`.
pub(crate) async fn inspect_container(
    socket: &Path,
    id: &str,
    bound: Duration,
) -> io::Result<Option<Vec<u8>>> {
    let path = format!("/containers/{id}/json");
    let (status, bytes) =
        timed_request(socket, Method::GET, &path, bound, &format!("inspect {id}")).await?;
    if status == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&bytes);
        return Err(io::Error::other(format!(
            "container inspect {id} returned {status}: {}",
            detail.trim()
        )));
    }
    Ok(Some(bytes))
}

/// Stops, pauses, or unpauses a container via `POST /containers/{id}/{action}`.
pub(crate) async fn container_action(
    socket: &Path,
    id: &str,
    action: &str,
    bound: Duration,
) -> io::Result<()> {
    let path = format!("/containers/{id}/{action}");
    let (status, bytes) = timed_request(
        socket,
        Method::POST,
        &path,
        bound,
        &format!("container {action} {id}"),
    )
    .await?;
    if status.is_success() || status == StatusCode::NOT_MODIFIED || status == StatusCode::NOT_FOUND
    {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&bytes);
    Err(io::Error::other(format!(
        "container {action} {id} returned {status}: {}",
        detail.trim()
    )))
}

#[derive(Deserialize)]
struct ImageSummary {
    #[serde(rename = "Id")]
    id: String,
}

/// Lists dangling image IDs via `GET /images/json?filters={"dangling":["true"]}`.
pub(crate) async fn dangling_image_ids(socket: &Path, bound: Duration) -> io::Result<Vec<String>> {
    let path = "/images/json?filters=%7B%22dangling%22%3A%5B%22true%22%5D%7D";
    let (status, bytes) =
        timed_request(socket, Method::GET, path, bound, "list dangling images").await?;
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&bytes);
        return Err(io::Error::other(format!(
            "list dangling images returned {status}: {}",
            detail.trim()
        )));
    }
    let items: Vec<ImageSummary> = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::other(format!("list dangling images JSON: {error}")))?;
    Ok(items.into_iter().map(|item| item.id).collect())
}

/// Removes an image by ID via `DELETE /images/{id}`, pruning newly orphaned untagged parent layers.
pub(crate) async fn delete_image(
    socket: &Path,
    id: &str,
    bound: Duration,
) -> io::Result<StatusCode> {
    let path = format!("/images/{id}");
    let (status, bytes) = timed_request(
        socket,
        Method::DELETE,
        &path,
        bound,
        &format!("delete image {id}"),
    )
    .await?;
    if status.is_success() || status == StatusCode::NOT_FOUND {
        return Ok(status);
    }
    let detail = String::from_utf8_lossy(&bytes);
    Err(io::Error::other(format!(
        "delete image {id} returned {status}: {}",
        detail.trim()
    )))
}

#[derive(Deserialize)]
struct PodInspect {
    #[serde(rename = "CgroupPath", default)]
    cgroup_path: String,
    #[serde(rename = "CgroupParent", default)]
    cgroup_parent: String,
}

/// Creates a Podman pod (`no_infra`, `share_parent`) with optional CPU/memory limits and returns
/// its cgroup parent path, or `Ok(None)` when the engine does not expose the libpod pods API.
pub(crate) async fn create_pod(
    socket: &Path,
    name: &str,
    cpus: Option<u32>,
    memory_bytes: Option<u64>,
    bound: Duration,
) -> io::Result<Option<String>> {
    let mut payload = serde_json::json!({
        "name": name,
        "no_infra": true,
        "share_parent": true,
    });
    if cpus.is_some() || memory_bytes.is_some() {
        let mut limits = serde_json::Map::new();
        if let Some(cpus) = cpus {
            limits.insert(
                "cpu".into(),
                serde_json::json!({
                    "quota": u64::from(cpus).saturating_mul(100_000),
                    "period": 100_000_u64,
                }),
            );
        }
        if let Some(limit) = memory_bytes {
            limits.insert("memory".into(), serde_json::json!({ "limit": limit }));
        }
        payload["resource_limits"] = serde_json::Value::Object(limits);
    }
    let body = serde_json::to_vec(&payload)
        .map_err(|error| io::Error::other(format!("pod create JSON: {error}")))?;
    let (status, bytes) = tokio::time::timeout(
        bound,
        request(
            socket,
            Method::POST,
            "/v5.0.0/libpod/pods/create",
            Some(&body),
        ),
    )
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("create pod {name} timed out"),
        )
    })??;
    if matches!(status, StatusCode::NOT_FOUND | StatusCode::NOT_IMPLEMENTED) {
        return Ok(None);
    }
    if !status.is_success() && status != StatusCode::CONFLICT {
        let detail = String::from_utf8_lossy(&bytes);
        return Err(io::Error::other(format!(
            "create pod {name} returned {status}: {}",
            detail.trim()
        )));
    }
    inspect_pod_cgroup(socket, name, bound).await.map(Some)
}

/// Reads the cgroup path of a Podman pod via `GET /v5.0.0/libpod/pods/{name}/json`.
pub(crate) async fn inspect_pod_cgroup(
    socket: &Path,
    name: &str,
    bound: Duration,
) -> io::Result<String> {
    let path = format!("/v5.0.0/libpod/pods/{name}/json");
    let (status, bytes) = timed_request(
        socket,
        Method::GET,
        &path,
        bound,
        &format!("inspect pod {name}"),
    )
    .await?;
    if !status.is_success() {
        let detail = String::from_utf8_lossy(&bytes);
        return Err(io::Error::other(format!(
            "inspect pod {name} returned {status}: {}",
            detail.trim()
        )));
    }
    let info: PodInspect = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::other(format!("inspect pod {name} JSON: {error}")))?;
    let cgroup = if !info.cgroup_path.is_empty() {
        info.cgroup_path
    } else {
        info.cgroup_parent
    };
    if cgroup.is_empty() {
        return Err(io::Error::other(format!(
            "pod {name} inspect returned no cgroup path"
        )));
    }
    Ok(cgroup)
}

/// Kills all processes in a Podman pod via `POST /v5.0.0/libpod/pods/{name}/kill`.
pub(crate) async fn kill_pod(socket: &Path, name: &str, bound: Duration) -> io::Result<()> {
    let path = format!("/v5.0.0/libpod/pods/{name}/kill");
    let (status, bytes) = timed_request(
        socket,
        Method::POST,
        &path,
        bound,
        &format!("kill pod {name}"),
    )
    .await?;
    if status.is_success() || matches!(status, StatusCode::NOT_MODIFIED | StatusCode::NOT_FOUND) {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&bytes);
    Err(io::Error::other(format!(
        "kill pod {name} returned {status}: {}",
        detail.trim()
    )))
}

/// Force-removes a Podman pod and its cgroup via `DELETE /v5.0.0/libpod/pods/{name}?force=true`.
pub(crate) async fn remove_pod(socket: &Path, name: &str, bound: Duration) -> io::Result<()> {
    let path = format!("/v5.0.0/libpod/pods/{name}?force=true");
    let (status, bytes) = timed_request(
        socket,
        Method::DELETE,
        &path,
        bound,
        &format!("remove pod {name}"),
    )
    .await?;
    if status.is_success() || status == StatusCode::NOT_FOUND {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&bytes);
    Err(io::Error::other(format!(
        "remove pod {name} returned {status}: {}",
        detail.trim()
    )))
}

#[cfg(test)]
#[path = "tests/socket_client_tests.rs"]
mod tests;

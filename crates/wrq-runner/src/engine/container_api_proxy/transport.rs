//! Streaming Unix-socket container API transport.
//! Serializes create requests against placement changes and forwards upgrades to the engine.

use super::{
    enforce_github_policy, fs, has_tools_volume, io, mpsc, oneshot, rewrite_create, Arc, Body,
    BodyExt, Bytes, Full, Incoming, Limited, Method, Path, PathBuf, Placement, Request, Response,
    StatusCode, TokioIo, UnixListener, UnixStream, Upgrades, CONTENT_LENGTH, CREATE_LIMIT,
    MUTATION_MARKER, TRANSFER_ENCODING,
};

// A state volume path can exceed sockaddr_un's limit; the directory fd keeps the bind short.
#[cfg(target_os = "linux")]
pub(super) fn bind_listener(dir: &Path, _: &Path) -> io::Result<UnixListener> {
    use std::os::fd::AsRawFd;
    let dir = fs::File::open(dir)?;
    UnixListener::bind(format!("/proc/self/fd/{}/docker.sock", dir.as_raw_fd()))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn bind_listener(dir: &Path, path: &Path) -> io::Result<UnixListener> {
    if let Ok(address) = std::os::unix::net::SocketAddr::from_pathname(path) {
        return UnixListener::bind_addr(&address);
    }
    // Only bind needs the short name. The socket remains in the mounted directory.
    let alias = tempfile::tempdir()?;
    let short = alias.path().join("s");
    std::os::unix::fs::symlink(dir, &short)?;
    UnixListener::bind(short.join("docker.sock"))
}

pub(super) async fn serve(
    listener: tokio::net::UnixListener,
    placement: Arc<Placement>,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            Some(_) = connections.join_next() => {},
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { break };
                connections.spawn(connection(stream, Arc::clone(&placement)));
            }
        }
    }
    // An upgraded exec stream cannot outlive this attempt's filtering socket.
    connections.shutdown().await;
}

pub(super) async fn connection(stream: UnixStream, placement: Arc<Placement>) {
    let (send, mut upgrades) = mpsc::unbounded_channel();
    let service = hyper::service::service_fn(move |request| {
        forward(request, Arc::clone(&placement), send.clone())
    });
    let _closed = hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await;
    if let Some((client, daemon)) = upgrades.recv().await {
        if let (Ok(client), Ok(daemon)) = (client.await, daemon.await) {
            let _closed =
                tokio::io::copy_bidirectional(&mut TokioIo::new(client), &mut TokioIo::new(daemon))
                    .await;
        }
    }
}

pub(super) async fn forward(
    mut request: Request<Incoming>,
    placement: Arc<Placement>,
    upgrades: mpsc::UnboundedSender<Upgrades>,
) -> Result<Response<Body>, std::convert::Infallible> {
    let client = hyper::upgrade::on(&mut request);
    let (parts, body) = request.into_parts();
    if parts.method == Method::POST && create_path(parts.uri.path()) {
        let body = match Limited::new(body, CREATE_LIMIT).collect().await {
            Ok(body) => body.to_bytes(),
            Err(error) => return Ok(reply(StatusCode::BAD_REQUEST, &error.to_string())),
        };
        // Once dispatched, the create retains the lock even if the caller disconnects.
        let result = tokio::spawn(create_request(parts, body, placement)).await;
        return Ok(
            result.unwrap_or_else(|error| reply(StatusCode::BAD_GATEWAY, &error.to_string()))
        );
    }
    let request = Request::from_parts(parts, body.boxed_unsync());
    match exchange(request, &placement.upstream, None).await {
        Ok(mut response) => {
            if response.status() == StatusCode::SWITCHING_PROTOCOLS {
                let _sent = upgrades.send((client, hyper::upgrade::on(&mut response)));
            }
            Ok(response.map(BodyExt::boxed_unsync))
        }
        Err(error) => Ok(reply(StatusCode::BAD_GATEWAY, &error)),
    }
}

pub(super) fn create_path(path: &str) -> bool {
    path == "/containers/create"
        || path
            .strip_prefix("/v")
            .and_then(|path| path.split_once('/'))
            .is_some_and(|(version, rest)| {
                rest == "containers/create"
                    && version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            })
}

pub(super) async fn create_request(
    mut parts: hyper::http::request::Parts,
    body: Bytes,
    placement: Arc<Placement>,
) -> Response<Body> {
    let _guard = placement.gate.lock().await;
    let cpuset = placement.dir.join("ci-cpuset");
    let slice = match crate::job_cpu_quota::parent(&placement.quota_dir) {
        Ok(slice) => slice,
        Err(error) => return reply(StatusCode::BAD_GATEWAY, &error.to_string()),
    };
    let mut body =
        match rewrite_create(&body, &cpuset, placement.owner.as_deref(), slice.as_deref()) {
            Ok(body) => body,
            Err(error) => return reply(StatusCode::BAD_REQUEST, &error),
        };
    if let Some(host) = body.get_mut("HostConfig") {
        let (limits, policy) = match super::policy_db::load(&placement.dir) {
            Ok(policy) => policy,
            Err(error) => {
                return reply(
                    StatusCode::BAD_GATEWAY,
                    &format!("cannot read CI policy: {error}"),
                )
            }
        };
        if let Some(policy) = policy {
            if let Err(error) = enforce_github_policy(&policy, host) {
                return reply(StatusCode::BAD_REQUEST, &error);
            }
        }
        if let Some(limits) = limits {
            if let Err(error) = super::apply_gitea_limits(host, &limits) {
                return reply(StatusCode::BAD_GATEWAY, &error.to_string());
            }
        }
        if has_tools_volume(host) {
            if let Err(error) = placement.mount_tools(host).await {
                return reply(
                    StatusCode::BAD_GATEWAY,
                    &format!("cannot mount wrq tools scripts: {error}"),
                );
            }
        }
    }
    parts.headers.remove(CONTENT_LENGTH);
    parts.headers.remove(TRANSFER_ENCODING);
    let request = Request::from_parts(parts, full(body.to_string()));
    match exchange(request, &placement.upstream, Some(&placement.dir)).await {
        Ok(response) => response.map(BodyExt::boxed_unsync),
        Err(error) => reply(StatusCode::BAD_GATEWAY, &error),
    }
}

pub(super) async fn exchange(
    request: Request<Body>,
    upstream: &Path,
    mutation_dir: Option<&Path>,
) -> Result<Response<Incoming>, String> {
    let stream = UnixStream::connect(upstream)
        .await
        .map_err(|error| error.to_string())?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| error.to_string())?;
    tokio::spawn(connection.with_upgrades());
    let marker = mutation_dir.map(begin_mutation).transpose()?.flatten();
    let response = sender
        .send_request(request)
        .await
        .map_err(|error| error.to_string())?;
    if let Some(marker) = marker {
        fs::remove_file(marker).map_err(|error| error.to_string())?;
        if let Some(dir) = mutation_dir {
            fs::File::open(dir)
                .and_then(|dir| dir.sync_all())
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(response)
}

pub(super) fn begin_mutation(dir: &Path) -> Result<Option<PathBuf>, String> {
    let marker = dir.join(MUTATION_MARKER);
    // A lost create or update can still land in Docker. A later reply cannot clear its fence.
    match fs::File::create_new(&marker) {
        Ok(file) => {
            file.sync_all().map_err(|error| error.to_string())?;
            fs::File::open(dir)
                .and_then(|dir| dir.sync_all())
                .map_err(|error| error.to_string())?;
            Ok(Some(marker))
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub(super) fn full(body: impl Into<Bytes>) -> Body {
    Full::new(body.into())
        .map_err(|never| match never {})
        .boxed_unsync()
}

pub(super) fn reply(status: StatusCode, message: &str) -> Response<Body> {
    let mut response = Response::new(full(serde_json::json!({"message": message}).to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    response
}

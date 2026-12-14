//! Engine-agnostic Podman/Docker container runtime trait, Unix-socket implementation,
//! and in-process mock engine for tests.
//!
//! Production runners talk directly to the daemon Unix socket through [`SocketEngine`]
//! on `wrq_runner::io_runtime()`; unit tests inject `MockEngine` in-process without
//! spawning any fake `docker` binary or mutating `PATH`.

use std::{
    collections::BTreeMap,
    future::Future,
    io::{self, Read as _},
    path::PathBuf,
    pin::Pin,
    process::{Command, Output},
    sync::Arc,
    time::Duration,
};

use hyper::{Method, StatusCode};

#[cfg(any(test, feature = "test-http"))]
pub use crate::engine::mock_engine::{MockEngine, MockEngineGuard};
use crate::engine::socket_client;

#[cfg(any(test, feature = "test-http"))]
static TEST_ENGINE: std::sync::Mutex<Option<Arc<dyn ContainerEngine>>> =
    std::sync::Mutex::new(None);

#[cfg(any(test, feature = "test-http"))]
pub(crate) fn swap_test_engine(
    next: Option<Arc<dyn ContainerEngine>>,
) -> Option<Arc<dyn ContainerEngine>> {
    std::mem::replace(
        &mut *TEST_ENGINE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        next,
    )
}

/// Returns the active [`ContainerEngine`]: the test override when installed via
/// `MockEngine::install`, otherwise the discovered local [`SocketEngine`], if a daemon Unix socket
/// is present.
#[must_use]
pub fn active_engine() -> Option<Arc<dyn ContainerEngine>> {
    #[cfg(any(test, feature = "test-http"))]
    if let Some(engine) = TEST_ENGINE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    {
        return Some(engine);
    }
    SocketEngine::discover().map(|engine| Arc::new(engine) as Arc<dyn ContainerEngine>)
}

/// Runs `work` with `engine` installed as the process's active [`ContainerEngine`]
/// (visible to background threads spawned during the test).
#[cfg(any(test, feature = "test-http"))]
pub fn with_engine<E: ContainerEngine + 'static, T>(engine: Arc<E>, work: impl FnOnce() -> T) -> T {
    let previous = TEST_ENGINE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .replace(engine);
    struct Reset(Option<Arc<dyn ContainerEngine>>);
    impl Drop for Reset {
        fn drop(&mut self) {
            *TEST_ENGINE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = self.0.take();
        }
    }
    let _reset = Reset(previous);
    work()
}

/// Returns the installed in-process test [`ContainerEngine`], ignoring [`SocketEngine`].
#[must_use]
pub(crate) fn test_engine() -> Option<Arc<dyn ContainerEngine>> {
    #[cfg(any(test, feature = "test-http"))]
    {
        TEST_ENGINE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
    #[cfg(not(any(test, feature = "test-http")))]
    {
        None
    }
}

/// Boxed async future returned by non-blocking [`ContainerEngine`] methods.
pub type EngineFuture<T> = Pin<Box<dyn Future<Output = io::Result<T>> + Send + 'static>>;

/// Minimal container engine boundary implemented by [`SocketEngine`] in production
/// and `MockEngine` in tests.
pub trait ContainerEngine: Send + Sync {
    /// Awaits container exit and returns its exit status code.
    fn wait_container(&self, id: &str) -> EngineFuture<i64>;

    /// Returns raw container JSON (`GET /containers/{id}/json`), or `Ok(None)` on 404.
    fn inspect_container(&self, id: &str, bound: Duration) -> io::Result<Option<Vec<u8>>>;

    /// Lists containers (`GET /containers/json`).
    fn list_containers(&self, all: bool, bound: Duration) -> io::Result<Vec<serde_json::Value>>;

    /// Removes a container (`DELETE /containers/{id}`); returns `Ok(false)` on 404.
    fn remove_container(
        &self,
        id: &str,
        force: bool,
        volumes: bool,
        bound: Duration,
    ) -> io::Result<bool>;

    /// Updates a container's `CpusetCpus` and optional `NanoCpus` (`POST /containers/{id}/update`).
    fn update_cpuset(&self, id: &str, cpuset: &str, bound: Duration) -> io::Result<()>;

    /// Updates a container's `CpusetCpus` and `NanoCpus` (`POST /containers/{id}/update`).
    fn update_resources(
        &self,
        id: &str,
        cpuset: &str,
        nano_cpus: u64,
        bound: Duration,
    ) -> io::Result<()>;

    /// Pauses all processes in a container.
    fn pause_container(&self, id: &str, bound: Duration) -> io::Result<()>;

    /// Resumes all processes in a paused container.
    fn unpause_container(&self, id: &str, bound: Duration) -> io::Result<()>;

    /// Stops a container with an optional grace timeout in seconds.
    fn stop_container(
        &self,
        id: &str,
        timeout_secs: Option<u64>,
        bound: Duration,
    ) -> io::Result<()>;

    /// Lists dangling image IDs.
    fn dangling_image_ids(&self, bound: Duration) -> io::Result<Vec<String>>;

    /// Lists all images (`GET /images/json`).
    fn list_images(&self, bound: Duration) -> io::Result<Vec<serde_json::Value>>;

    /// Inspects an image (`GET /images/{ref}/json`), returning `Ok(None)` on 404.
    fn inspect_image(
        &self,
        reference: &str,
        bound: Duration,
    ) -> io::Result<Option<serde_json::Value>>;

    /// Deletes an image by ID; returns `Ok(true)` if removed or `Ok(false)` if not found.
    fn delete_image(&self, id: &str, bound: Duration) -> io::Result<bool>;

    /// Tags an image (`POST /images/{source}/tag?repo=...&tag=...`).
    fn tag_image(&self, source: &str, target: &str, bound: Duration) -> io::Result<()>;

    /// Prunes dangling images older than `until` (`POST /images/prune`).
    fn prune_dangling_images(&self, until: &str, bound: Duration) -> io::Result<()>;

    /// Creates a named volume with labels (`POST /volumes/create`), idempotent if it exists.
    fn create_volume(
        &self,
        name: &str,
        labels: &BTreeMap<String, String>,
        bound: Duration,
    ) -> io::Result<serde_json::Value>;

    /// Inspects a named volume (`GET /volumes/{name}`), returning `Ok(None)` on 404.
    fn inspect_volume(&self, name: &str, bound: Duration) -> io::Result<Option<serde_json::Value>>;

    /// Lists volumes (`GET /volumes`).
    fn list_volumes(&self, bound: Duration) -> io::Result<Vec<serde_json::Value>>;

    /// Removes a volume (`DELETE /volumes/{name}`); returns `Ok(false)` on 404.
    fn remove_volume(&self, name: &str, force: bool, bound: Duration) -> io::Result<bool>;

    /// Lists networks (`GET /networks`).
    fn list_networks(&self, bound: Duration) -> io::Result<Vec<serde_json::Value>>;

    /// Removes a network (`DELETE /networks/{id}`); returns `Ok(false)` on 404.
    fn remove_network(&self, id: &str, bound: Duration) -> io::Result<bool>;

    /// Reads daemon info (`GET /info`).
    fn daemon_info(&self, bound: Duration) -> io::Result<serde_json::Value>;

    /// Reads framed container logs (`GET /containers/{id}/logs?{stream_param}=1&timestamps=1[&since=...]`).
    ///
    /// Returns `(http_status_code, framed_body_bytes)`.
    fn container_logs(
        &self,
        id: &str,
        stream_param: &str,
        since_secs: Option<u64>,
        bound: Duration,
    ) -> io::Result<(u16, Vec<u8>)>;

    /// Streams framed container logs without buffering the entire response in RAM.
    fn container_logs_stream(
        &self,
        id: &str,
        stream_param: &str,
        since_secs: Option<u64>,
        bound: Duration,
    ) -> io::Result<(u16, Box<dyn io::Read + Send>)> {
        let (status, bytes) = self.container_logs(id, stream_param, since_secs, bound)?;
        Ok((status, Box::new(io::Cursor::new(bytes))))
    }

    /// Copies a file or directory from a container as a raw tar archive (`GET /containers/{id}/archive`).
    fn copy_from_container(
        &self,
        container: &str,
        path: &str,
        bound: Duration,
    ) -> io::Result<Vec<u8>>;

    /// Streams a file or directory from a container as a raw tar archive without buffering in memory.
    fn copy_from_container_stream(
        &self,
        container: &str,
        path: &str,
        bound: Duration,
    ) -> io::Result<Box<dyn io::Read + Send>> {
        Ok(Box::new(io::Cursor::new(
            self.copy_from_container(container, path, bound)?,
        )))
    }

    /// Extracts a raw tar archive into a directory inside a container (`PUT /containers/{id}/archive`).
    fn copy_to_container(
        &self,
        container: &str,
        path: &str,
        tar: &[u8],
        bound: Duration,
    ) -> io::Result<()>;

    /// Copies a local host path directly into `container` without buffering a tar archive in memory.
    fn copy_host_path_to_container(
        &self,
        container: &str,
        src: &str,
        dest_path: &str,
        bound: Duration,
    ) -> io::Result<()>;

    /// Runs a `docker compose` subcommand (`config`, `create`, `up`, `start`, `down`, `ps`, `rm`).
    fn compose(
        &self,
        args: &[String],
        envs: &[(String, String)],
        bound: Duration,
    ) -> io::Result<Output>;

    /// Builds an image from a Dockerfile and context (`docker build ...`).
    fn build_image(
        &self,
        args: &[String],
        envs: &[(String, String)],
        bound: Duration,
    ) -> io::Result<Output>;

    /// Builds an image and streams live output lines to `on_line` while in progress.
    fn build_image_streaming(
        &self,
        args: &[String],
        envs: &[(String, String)],
        bound: Duration,
        on_line: &mut dyn FnMut(&str),
    ) -> io::Result<Output> {
        let _ = on_line;
        self.build_image(args, envs, bound)
    }

    /// Lists filesystem changes inside a container (`docker diff <id>`).
    fn container_diff(&self, id: &str, bound: Duration) -> io::Result<Vec<u8>>;

    /// Creates a container without starting it (`docker create ...`).
    fn create_container(&self, args: &[String], bound: Duration) -> io::Result<Output>;

    /// Starts a container and attaches to its stdout/stderr (`docker start --attach <id>`).
    fn start_attach(&self, id: &str, bound: Duration) -> io::Result<Output>;
}

/// Production [`ContainerEngine`] speaking HTTP/1.1 directly over a Podman or Docker Unix socket.
#[derive(Clone, Debug)]
pub struct SocketEngine {
    socket: PathBuf,
}

impl SocketEngine {
    /// Creates a [`SocketEngine`] targeting an explicit Unix socket path.
    #[must_use]
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    /// Discovers the local Podman or Docker Unix socket, if present.
    #[must_use]
    pub fn discover() -> Option<Self> {
        socket_client::resolve_socket_path().map(Self::new)
    }

    fn json_request(
        &self,
        method: Method,
        path: &str,
        body: Option<&[u8]>,
        bound: Duration,
    ) -> io::Result<(StatusCode, Vec<u8>)> {
        let socket = self.socket.clone();
        let path = path.to_owned();
        let body = body.map(<[u8]>::to_vec);
        crate::block_on_io(async move {
            tokio::time::timeout(
                bound,
                socket_client::request(&socket, method, &path, body.as_deref()),
            )
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, format!("{path} timed out")))?
        })
    }
}

fn check_status(status: StatusCode, bytes: &[u8], what: &str) -> io::Result<()> {
    if !status.is_success() {
        return Err(io::Error::other(format!(
            "{what} returned {status}: {}",
            String::from_utf8_lossy(bytes).trim()
        )));
    }
    Ok(())
}

fn percent_encode(input: &str, keep_slash: bool) -> String {
    input
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b'/' if keep_slash => "/".to_owned(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn parse_json_array(
    status: StatusCode,
    bytes: &[u8],
    what: &str,
) -> io::Result<Vec<serde_json::Value>> {
    check_status(status, bytes, what)?;
    serde_json::from_slice(bytes).map_err(|error| io::Error::other(format!("{what} JSON: {error}")))
}

impl ContainerEngine for SocketEngine {
    fn wait_container(&self, id: &str) -> EngineFuture<i64> {
        let socket = self.socket.clone();
        let id = id.to_owned();
        Box::pin(async move { socket_client::wait_container(&socket, &id).await })
    }

    fn inspect_container(&self, id: &str, bound: Duration) -> io::Result<Option<Vec<u8>>> {
        crate::block_on_io(socket_client::inspect_container(&self.socket, id, bound))
    }

    fn list_containers(&self, all: bool, bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        let path = if all {
            "/containers/json?all=true"
        } else {
            "/containers/json"
        };
        let (status, bytes) = self.json_request(Method::GET, path, None, bound)?;
        parse_json_array(status, &bytes, "list containers")
    }

    fn remove_container(
        &self,
        id: &str,
        force: bool,
        volumes: bool,
        bound: Duration,
    ) -> io::Result<bool> {
        let path = format!("/containers/{id}?force={force}&v={volumes}");
        let (status, bytes) = self.json_request(Method::DELETE, &path, None, bound)?;
        if status == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        check_status(status, &bytes, &format!("remove container {id}"))?;
        Ok(true)
    }

    fn update_cpuset(&self, id: &str, cpuset: &str, bound: Duration) -> io::Result<()> {
        let path = format!("/containers/{id}/update");
        let payload = serde_json::json!({ "CpusetCpus": cpuset }).to_string();
        let (status, bytes) =
            self.json_request(Method::POST, &path, Some(payload.as_bytes()), bound)?;
        check_status(status, &bytes, &format!("update cpuset {id}"))
    }

    fn update_resources(
        &self,
        id: &str,
        cpuset: &str,
        nano_cpus: u64,
        bound: Duration,
    ) -> io::Result<()> {
        let path = format!("/containers/{id}/update");
        let payload = serde_json::json!({
            "CpusetCpus": cpuset,
            "NanoCpus": nano_cpus,
        })
        .to_string();
        let (status, bytes) =
            self.json_request(Method::POST, &path, Some(payload.as_bytes()), bound)?;
        check_status(status, &bytes, &format!("update resources {id}"))
    }

    fn pause_container(&self, id: &str, bound: Duration) -> io::Result<()> {
        crate::block_on_io(socket_client::container_action(
            &self.socket,
            id,
            "pause",
            bound,
        ))
    }

    fn unpause_container(&self, id: &str, bound: Duration) -> io::Result<()> {
        crate::block_on_io(socket_client::container_action(
            &self.socket,
            id,
            "unpause",
            bound,
        ))
    }

    fn stop_container(
        &self,
        id: &str,
        timeout_secs: Option<u64>,
        bound: Duration,
    ) -> io::Result<()> {
        let action = match timeout_secs {
            Some(secs) => format!("stop?t={secs}"),
            None => "stop".to_owned(),
        };
        crate::block_on_io(socket_client::container_action(
            &self.socket,
            id,
            &action,
            bound,
        ))
    }

    fn dangling_image_ids(&self, bound: Duration) -> io::Result<Vec<String>> {
        crate::block_on_io(socket_client::dangling_image_ids(&self.socket, bound))
    }

    fn list_images(&self, bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        let (status, bytes) = self.json_request(Method::GET, "/images/json", None, bound)?;
        parse_json_array(status, &bytes, "list images")
    }

    fn inspect_image(
        &self,
        reference: &str,
        bound: Duration,
    ) -> io::Result<Option<serde_json::Value>> {
        let path = format!("/images/{reference}/json");
        let (status, bytes) = self.json_request(Method::GET, &path, None, bound)?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        check_status(status, &bytes, &format!("inspect image {reference}"))?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| io::Error::other(format!("inspect image {reference} JSON: {error}")))
    }

    fn delete_image(&self, id: &str, bound: Duration) -> io::Result<bool> {
        let status = crate::block_on_io(socket_client::delete_image(&self.socket, id, bound))?;
        Ok(status != StatusCode::NOT_FOUND)
    }

    fn tag_image(&self, source: &str, target: &str, bound: Duration) -> io::Result<()> {
        let (repo, tag) = match target.rsplit_once(':') {
            Some((r, t)) if !t.contains('/') => (r, t),
            _ => (target, "latest"),
        };
        let path = format!("/images/{source}/tag?repo={repo}&tag={tag}");
        let (status, bytes) = self.json_request(Method::POST, &path, None, bound)?;
        check_status(status, &bytes, &format!("tag image {source} -> {target}"))
    }

    fn prune_dangling_images(&self, until: &str, bound: Duration) -> io::Result<()> {
        let filters = serde_json::json!({ "dangling": ["true"], "until": [until] }).to_string();
        let encoded = percent_encode(&filters, false);
        let path = format!("/images/prune?filters={encoded}");
        let (status, bytes) = self.json_request(Method::POST, &path, None, bound)?;
        check_status(status, &bytes, "prune images")
    }

    fn create_volume(
        &self,
        name: &str,
        labels: &BTreeMap<String, String>,
        bound: Duration,
    ) -> io::Result<serde_json::Value> {
        let payload = serde_json::json!({ "Name": name, "Labels": labels }).to_string();
        let (status, bytes) = self.json_request(
            Method::POST,
            "/volumes/create",
            Some(payload.as_bytes()),
            bound,
        )?;
        check_status(status, &bytes, &format!("create volume {name}"))?;
        serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::other(format!("create volume {name} JSON: {error}")))
    }

    fn inspect_volume(&self, name: &str, bound: Duration) -> io::Result<Option<serde_json::Value>> {
        let path = format!("/volumes/{name}");
        let (status, bytes) = self.json_request(Method::GET, &path, None, bound)?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        check_status(status, &bytes, &format!("inspect volume {name}"))?;
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| io::Error::other(format!("inspect volume {name} JSON: {error}")))
    }

    fn list_volumes(&self, bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        let (status, bytes) = self.json_request(Method::GET, "/volumes", None, bound)?;
        check_status(status, &bytes, "list volumes")?;
        let body: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::other(format!("list volumes JSON: {error}")))?;
        Ok(body
            .get("Volumes")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    fn remove_volume(&self, name: &str, force: bool, bound: Duration) -> io::Result<bool> {
        let path = format!("/volumes/{name}?force={force}");
        let (status, bytes) = self.json_request(Method::DELETE, &path, None, bound)?;
        if status == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        check_status(status, &bytes, &format!("remove volume {name}"))?;
        Ok(true)
    }

    fn list_networks(&self, bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        let (status, bytes) = self.json_request(Method::GET, "/networks", None, bound)?;
        parse_json_array(status, &bytes, "list networks")
    }

    fn remove_network(&self, id: &str, bound: Duration) -> io::Result<bool> {
        let path = format!("/networks/{id}");
        let (status, bytes) = self.json_request(Method::DELETE, &path, None, bound)?;
        if status == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        check_status(status, &bytes, &format!("remove network {id}"))?;
        Ok(true)
    }

    fn daemon_info(&self, bound: Duration) -> io::Result<serde_json::Value> {
        let (status, bytes) = self.json_request(Method::GET, "/info", None, bound)?;
        check_status(status, &bytes, "daemon info")?;
        serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::other(format!("daemon info JSON: {error}")))
    }

    fn container_logs(
        &self,
        id: &str,
        stream_param: &str,
        since_secs: Option<u64>,
        bound: Duration,
    ) -> io::Result<(u16, Vec<u8>)> {
        let since = since_secs.map_or_else(String::new, |secs| format!("&since={secs}"));
        let path = format!("/containers/{id}/logs?{stream_param}=1&timestamps=1{since}");
        let (status, bytes) = self.json_request(Method::GET, &path, None, bound)?;
        Ok((status.as_u16(), bytes))
    }

    fn container_logs_stream(
        &self,
        id: &str,
        stream_param: &str,
        since_secs: Option<u64>,
        bound: Duration,
    ) -> io::Result<(u16, Box<dyn io::Read + Send>)> {
        let since = since_secs.map_or_else(String::new, |secs| format!("&since={secs}"));
        let path = format!("/containers/{id}/logs?{stream_param}=1&timestamps=1{since}");
        let (status, reader) = crate::block_on_io(socket_client::request_stream(
            &self.socket,
            Method::GET,
            &path,
            bound,
        ))?;
        Ok((status.as_u16(), reader))
    }

    fn copy_from_container(
        &self,
        container: &str,
        path: &str,
        bound: Duration,
    ) -> io::Result<Vec<u8>> {
        let encoded = percent_encode(path, true);
        let uri = format!("/containers/{container}/archive?path={encoded}");
        let (status, bytes) = self.json_request(Method::GET, &uri, None, bound)?;
        if status == StatusCode::NOT_FOUND {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("Could not find {path} in container {container}"),
            ));
        }
        check_status(status, &bytes, &format!("copy from {container}:{path}"))?;
        Ok(bytes)
    }

    fn copy_from_container_stream(
        &self,
        container: &str,
        path: &str,
        bound: Duration,
    ) -> io::Result<Box<dyn io::Read + Send>> {
        let encoded = percent_encode(path, true);
        let uri = format!("/containers/{container}/archive?path={encoded}");
        let (status, mut reader) = crate::block_on_io(socket_client::request_stream(
            &self.socket,
            Method::GET,
            &uri,
            bound,
        ))?;
        if status == StatusCode::NOT_FOUND {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("Could not find {path} in container {container}"),
            ));
        }
        if !status.is_success() {
            let mut err_bytes = Vec::new();
            let _ = io::Read::take(&mut reader, 4096).read_to_end(&mut err_bytes);
            check_status(status, &err_bytes, &format!("copy from {container}:{path}"))?;
        }
        Ok(reader)
    }

    fn copy_to_container(
        &self,
        container: &str,
        path: &str,
        tar: &[u8],
        bound: Duration,
    ) -> io::Result<()> {
        let encoded = percent_encode(path, true);
        let uri = format!("/containers/{container}/archive?path={encoded}");
        let (status, bytes) = self.json_request(Method::PUT, &uri, Some(tar), bound)?;
        check_status(status, &bytes, &format!("copy to {container}:{path}"))
    }

    fn copy_host_path_to_container(
        &self,
        container: &str,
        host_path: &str,
        dest_path: &str,
        bound: Duration,
    ) -> io::Result<()> {
        let target_dir = crate::engine::docker::cp_target_dir(host_path, dest_path);
        let encoded = percent_encode(&target_dir, true);
        let uri = format!("/containers/{container}/archive?path={encoded}");
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let src_owned = host_path.to_owned();
        let dest_owned = dest_path.to_owned();
        let producer = std::thread::spawn(move || -> io::Result<()> {
            let mut writer = ChannelWriter::new(tx);
            let res = crate::engine::docker::write_tar_for_cp_to_container(
                &mut writer,
                &src_owned,
                &dest_owned,
            )
            .and_then(|()| io::Write::flush(&mut writer));
            if let Err(err) = res {
                let kind = err.kind();
                let msg = err.to_string();
                writer.send_err(io::Error::new(kind, msg.clone()));
                return Err(io::Error::new(kind, msg));
            }
            Ok(())
        });
        let put_res = crate::block_on_io(socket_client::put_stream(&self.socket, &uri, rx, bound));
        let producer_res = producer
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("container upload producer panicked")));
        let http_res = put_res.and_then(|(status, bytes)| {
            check_status(status, &bytes, &format!("copy to {container}:{target_dir}"))
        });
        match http_res {
            Ok(()) => producer_res,
            Err(err) => Err(err),
        }
    }

    fn compose(
        &self,
        args: &[String],
        envs: &[(String, String)],
        bound: Duration,
    ) -> io::Result<Output> {
        let secs = bound.as_secs().max(1).to_string();
        let mut command = Command::new("timeout");
        command
            .args(["-k", "10", &secs, "docker"])
            .args(args)
            .envs(envs.iter().map(|(k, v)| (k, v)));
        command.output()
    }

    fn build_image(
        &self,
        args: &[String],
        envs: &[(String, String)],
        bound: Duration,
    ) -> io::Result<Output> {
        let mut command = Command::new("docker");
        command.args(args).envs(envs.iter().map(|(k, v)| (k, v)));
        crate::bounded::output(&mut command, bound)
    }

    fn container_diff(&self, id: &str, bound: Duration) -> io::Result<Vec<u8>> {
        let path = format!("/containers/{id}/changes");
        let (status, bytes) = self.json_request(Method::GET, &path, None, bound)?;
        check_status(status, &bytes, &format!("container diff {id}"))?;
        let entries: Option<Vec<serde_json::Value>> = serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::other(format!("container diff {id} JSON: {error}")))?;
        let mut out = String::new();
        for entry in entries.unwrap_or_default() {
            let kind = match entry.get("Kind").and_then(serde_json::Value::as_u64) {
                Some(1) => 'A',
                Some(2) => 'D',
                _ => 'C',
            };
            if let Some(p) = entry.get("Path").and_then(serde_json::Value::as_str) {
                out.push(kind);
                out.push(' ');
                out.push_str(p);
                out.push('\n');
            }
        }
        Ok(out.into_bytes())
    }

    fn create_container(&self, args: &[String], bound: Duration) -> io::Result<Output> {
        let mut command = Command::new("docker");
        command.args(args);
        crate::bounded::output(&mut command, bound)
    }

    fn start_attach(&self, id: &str, bound: Duration) -> io::Result<Output> {
        let mut command = Command::new("docker");
        command.args(["start", "--attach", id]);
        crate::bounded::output(&mut command, bound)
    }
}

struct ChannelWriter {
    tx: tokio::sync::mpsc::Sender<io::Result<hyper::body::Bytes>>,
    buf: Vec<u8>,
}

impl ChannelWriter {
    const CHUNK_SIZE: usize = 64 * 1024;

    fn new(tx: tokio::sync::mpsc::Sender<io::Result<hyper::body::Bytes>>) -> Self {
        Self {
            tx,
            buf: Vec::with_capacity(Self::CHUNK_SIZE),
        }
    }

    fn flush_buf(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = hyper::body::Bytes::from(std::mem::replace(
            &mut self.buf,
            Vec::with_capacity(Self::CHUNK_SIZE),
        ));
        self.tx.blocking_send(Ok(chunk)).map_err(|_| {
            io::Error::new(io::ErrorKind::BrokenPipe, "container upload stream closed")
        })
    }

    fn send_err(&self, err: io::Error) {
        let _ = self.tx.blocking_send(Err(err));
    }
}

impl io::Write for ChannelWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() >= Self::CHUNK_SIZE {
            self.flush_buf()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_buf()
    }
}

#[cfg(test)]
#[path = "tests/container_engine_tests.rs"]
mod tests;

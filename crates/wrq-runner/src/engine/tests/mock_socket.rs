//! Unix-socket HTTP server exposing [`MockEngine`] to child `wrq` processes in CLI tests.
//! Serves Docker/Podman HTTP/1.1 endpoints for `SocketEngine` plus `/_mock/cli` for the test
//! `docker` shim (`compose`, `build`, `cp`, `diff`, `create`, `start`, `exec`).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use super::container_engine::ContainerEngine;
use super::mock_engine::MockEngine;

/// Running Unix-socket server backed by a [`MockEngine`], plus a `bin/docker` shim for child CLI
/// processes. Stops the server and reaps mock container children on [`Drop`].
pub struct MockSocketServer {
    engine: Arc<MockEngine>,
    socket_path: PathBuf,
    bin_dir: PathBuf,
    stop: Arc<AtomicBool>,
    _dir: tempfile::TempDir,
}

impl std::ops::Deref for MockSocketServer {
    type Target = MockEngine;

    fn deref(&self) -> &Self::Target {
        &self.engine
    }
}

impl Drop for MockSocketServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::os::unix::net::UnixStream::connect(&self.socket_path);
        self.engine.reap_children();
    }
}

impl MockSocketServer {
    /// Starts a [`MockSocketServer`] backed by a fresh [`MockEngine`].
    #[must_use]
    pub fn start() -> Self {
        let engine = Arc::new(MockEngine::new());
        let dir = tempfile::tempdir().expect("create mock socket tempdir");
        let socket_path = dir.path().join("engine.sock");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("create mock bin dir");
        write_docker_shim(&bin_dir, &socket_path);

        let stop = Arc::new(AtomicBool::new(false));
        let listener = {
            let _guard = crate::io_runtime().enter();
            UnixListener::bind(&socket_path).expect("bind mock engine unix socket")
        };
        let server_engine = Arc::clone(&engine);
        let server_stop = Arc::clone(&stop);
        crate::io_runtime().spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        if server_stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let eng = Arc::clone(&server_engine);
                        tokio::spawn(async move {
                            let _ = handle_connection(stream, eng).await;
                        });
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            engine,
            socket_path,
            bin_dir,
            stop,
            _dir: dir,
        }
    }

    /// Path to the Unix socket (`WRQ_CONTAINER_SOCKET`).
    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket_path
    }

    /// Directory containing the `docker` CLI shim forwarding to this server.
    #[must_use]
    pub fn bin(&self) -> &Path {
        &self.bin_dir
    }
}

fn write_docker_shim(bin_dir: &Path, socket_path: &Path) {
    let script = format!(
        r#"#!/usr/bin/env python3
import base64, json, os, socket, sys

sock_path = {sock:?}
payload = json.dumps({{
    "args": sys.argv[1:],
    "env": [[k, v] for k, v in os.environ.items()],
    "cwd": os.getcwd(),
}}).encode("utf-8")

req = (
    b"POST /_mock/cli HTTP/1.1\r\n"
    b"Host: localhost\r\n"
    b"Content-Type: application/json\r\n"
    + f"Content-Length: {{len(payload)}}\r\n".encode("ascii")
    + b"Connection: close\r\n\r\n"
    + payload
)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sock_path)
s.sendall(req)
chunks = []
while True:
    data = s.recv(65536)
    if not data:
        break
    chunks.append(data)
s.close()
raw = b"".join(chunks)
_, _, body = raw.partition(b"\r\n\r\n")
resp = json.loads(body.decode("utf-8"))
sys.stdout.buffer.write(base64.b64decode(resp["stdout"]))
sys.stderr.buffer.write(base64.b64decode(resp["stderr"]))
sys.exit(resp["code"])
"#,
        sock = socket_path.to_string_lossy()
    );
    let path = bin_dir.join("docker");
    fs::write(&path, script).expect("write mock docker shim");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod mock docker shim");
}

async fn handle_connection(mut stream: UnixStream, engine: Arc<MockEngine>) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 1024 * 1024 {
            return Ok(());
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_owned();
    let raw_target = parts.next().unwrap_or("/").to_owned();
    let mut content_length: usize = 0;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
    }
    let body = if chunked {
        read_chunked(&mut stream, &buf[header_end..]).await?
    } else {
        let already = buf.len() - header_end;
        let mut body = Vec::with_capacity(content_length);
        if already >= content_length {
            body.extend_from_slice(&buf[header_end..header_end + content_length]);
        } else {
            body.extend_from_slice(&buf[header_end..]);
            body.resize(content_length, 0);
            let _ = stream.read_exact(&mut body[already..]).await;
        }
        body
    };

    let (status, resp_body) =
        tokio::task::spawn_blocking(move || dispatch(&engine, &method, &raw_target, &body))
            .await
            .unwrap_or_else(|e| (500, format!("{e}").into_bytes()));

    let reason = match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        404 => "Not Found",
        409 => "Conflict",
        _ => "Internal Server Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp_body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(&resp_body).await?;
    stream.shutdown().await?;
    Ok(())
}

async fn read_chunked(stream: &mut UnixStream, initial: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut raw = initial.to_vec();
    let mut out = Vec::new();
    let mut pos = 0_usize;
    let mut tmp = [0u8; 8192];
    loop {
        let line_end = loop {
            if let Some(rel) = raw[pos..].windows(2).position(|w| w == b"\r\n") {
                break pos + rel;
            }
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                return Ok(out);
            }
            raw.extend_from_slice(&tmp[..n]);
        };
        let size_str = std::str::from_utf8(&raw[pos..line_end])
            .unwrap_or("0")
            .split(';')
            .next()
            .unwrap_or("0")
            .trim();
        let size = usize::from_str_radix(size_str, 16).unwrap_or(0);
        pos = line_end + 2;
        if size == 0 {
            return Ok(out);
        }
        while raw.len() < pos + size + 2 {
            let n = stream.read(&mut tmp).await?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&tmp[..n]);
        }
        let end = (pos + size).min(raw.len());
        out.extend_from_slice(&raw[pos..end]);
        pos = (pos + size + 2).min(raw.len());
    }
}

fn json_result<T: serde::Serialize>(res: io::Result<T>) -> (u16, Vec<u8>) {
    match res {
        Ok(val) => (200, serde_json::to_vec(&val).unwrap_or_default()),
        Err(e) => (500, e.to_string().into_bytes()),
    }
}

fn empty_result(res: io::Result<()>) -> (u16, Vec<u8>) {
    match res {
        Ok(()) => (204, Vec::new()),
        Err(e) => (500, e.to_string().into_bytes()),
    }
}

fn delete_result(res: io::Result<bool>, kind: &str, id: &str) -> (u16, Vec<u8>) {
    match res {
        Ok(true) => (204, Vec::new()),
        Ok(false) => (404, format!("No such {kind}: {id}").into_bytes()),
        Err(e) => (500, e.to_string().into_bytes()),
    }
}

fn query_flag(query: &str, key: &str) -> bool {
    query.contains(&format!("{key}=true")) || query.contains(&format!("{key}=1"))
}

fn dispatch(engine: &MockEngine, method: &str, raw_target: &str, body: &[u8]) -> (u16, Vec<u8>) {
    let (path, query) = raw_target.split_once('?').unwrap_or((raw_target, ""));
    let bound = Duration::from_secs(30);

    if method == "POST" && path == "/_mock/cli" {
        return handle_cli(engine, body, bound);
    }
    if method == "GET" && path == "/info" {
        return json_result(engine.daemon_info(bound));
    }
    if let Some(resp) = dispatch_containers(engine, method, path, query, body, bound) {
        return resp;
    }
    if let Some(resp) = dispatch_images(engine, method, path, query, bound) {
        return resp;
    }
    if let Some(resp) = dispatch_volumes(engine, method, path, query, body, bound) {
        return resp;
    }
    if let Some(resp) = dispatch_networks(engine, method, path, bound) {
        return resp;
    }
    (404, format!("unhandled {method} {raw_target}").into_bytes())
}

fn dispatch_containers(
    engine: &MockEngine,
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
    bound: Duration,
) -> Option<(u16, Vec<u8>)> {
    if method == "GET" && path == "/containers/json" {
        return Some(json_result(
            engine.list_containers(query_flag(query, "all"), bound),
        ));
    }
    let rest = path.strip_prefix("/containers/")?;
    if let Some(id) = rest.strip_suffix("/json") {
        return Some(match engine.inspect_container(id, bound) {
            Ok(Some(bytes)) => (200, bytes),
            Ok(None) => (404, format!("No such container: {id}").into_bytes()),
            Err(e) => (500, e.to_string().into_bytes()),
        });
    }
    if let Some(resp) = dispatch_container_lifecycle(engine, rest, query, bound) {
        return Some(resp);
    }
    if let Some(id) = rest.strip_suffix("/update") {
        return Some(dispatch_container_update(engine, id, body, bound));
    }
    if let Some(id) = rest.strip_suffix("/logs") {
        let stream_param = if query.contains("stderr=1") {
            "stderr"
        } else {
            "stdout"
        };
        let since = query_param(query, "since").and_then(|v| v.parse::<u64>().ok());
        return Some(
            match engine.container_logs(id, stream_param, since, bound) {
                Ok((code, bytes)) => (code, bytes),
                Err(e) => (500, e.to_string().into_bytes()),
            },
        );
    }
    if let Some(id) = rest.strip_suffix("/changes") {
        return Some(match engine.container_diff(id, bound) {
            Ok(bytes) => {
                let items: Vec<_> = String::from_utf8_lossy(&bytes)
                    .lines()
                    .filter_map(|line| {
                        let (k, p) = line.split_once(' ')?;
                        let kind = match k {
                            "A" => 1_u64,
                            "D" => 2_u64,
                            _ => 0_u64,
                        };
                        Some(serde_json::json!({ "Path": p, "Kind": kind }))
                    })
                    .collect();
                (200, serde_json::to_vec(&items).unwrap_or_default())
            }
            Err(e) => (404, e.to_string().into_bytes()),
        });
    }
    if let Some(id) = rest.strip_suffix("/archive") {
        return Some(dispatch_container_archive(
            engine, method, id, query, body, bound,
        ));
    }
    if method == "DELETE" {
        let force = query_flag(query, "force");
        let volumes = query_flag(query, "v");
        return Some(delete_result(
            engine.remove_container(rest, force, volumes, bound),
            "container",
            rest,
        ));
    }
    None
}

fn dispatch_container_lifecycle(
    engine: &MockEngine,
    rest: &str,
    query: &str,
    bound: Duration,
) -> Option<(u16, Vec<u8>)> {
    if let Some(id) = rest.strip_suffix("/pause") {
        return Some(empty_result(engine.pause_container(id, bound)));
    }
    if let Some(id) = rest.strip_suffix("/unpause") {
        return Some(empty_result(engine.unpause_container(id, bound)));
    }
    if let Some(id) = rest.strip_suffix("/stop") {
        let t = query_param(query, "t").and_then(|v| v.parse::<u64>().ok());
        return Some(empty_result(engine.stop_container(id, t, bound)));
    }
    if let Some(id) = rest.strip_suffix("/wait") {
        let fut = engine.wait_container(id);
        return Some(match crate::block_on_io(fut) {
            Ok(code) => (200, format!("{{\"StatusCode\":{code}}}").into_bytes()),
            Err(e) => (500, e.to_string().into_bytes()),
        });
    }
    None
}

fn dispatch_container_update(
    engine: &MockEngine,
    id: &str,
    body: &[u8],
    bound: Duration,
) -> (u16, Vec<u8>) {
    let val: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let cpuset = val
        .get("CpusetCpus")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let nano = val
        .get("NanoCpus")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let res = if nano > 0 {
        engine.update_resources(id, cpuset, nano, bound)
    } else {
        engine.update_cpuset(id, cpuset, bound)
    };
    match res {
        Ok(()) => (200, b"{}".to_vec()),
        Err(e) => (500, e.to_string().into_bytes()),
    }
}

fn dispatch_container_archive(
    engine: &MockEngine,
    method: &str,
    id: &str,
    query: &str,
    body: &[u8],
    bound: Duration,
) -> (u16, Vec<u8>) {
    let target = query_param(query, "path")
        .map(|v| percent_decode(&v))
        .unwrap_or_default();
    if method == "PUT" {
        return match engine.copy_to_container(id, &target, body, bound) {
            Ok(()) => (200, Vec::new()),
            Err(e) => (404, e.to_string().into_bytes()),
        };
    }
    match engine.copy_from_container(id, &target, bound) {
        Ok(bytes) => (200, bytes),
        Err(e) => (404, e.to_string().into_bytes()),
    }
}

fn dispatch_images(
    engine: &MockEngine,
    method: &str,
    path: &str,
    query: &str,
    bound: Duration,
) -> Option<(u16, Vec<u8>)> {
    if method == "GET" && path == "/images/json" {
        if query.contains("dangling") {
            let list = engine.dangling_image_ids(bound).map(|ids| {
                ids.into_iter()
                    .map(|id| serde_json::json!({ "Id": id }))
                    .collect::<Vec<_>>()
            });
            return Some(json_result(list));
        }
        return Some(json_result(engine.list_images(bound)));
    }
    if method == "POST" && path == "/images/prune" {
        return Some(match engine.prune_dangling_images("", bound) {
            Ok(()) => (200, b"{}".to_vec()),
            Err(e) => (500, e.to_string().into_bytes()),
        });
    }
    let rest = path.strip_prefix("/images/")?;
    if let Some(reference) = rest.strip_suffix("/json") {
        let decoded = percent_decode(reference);
        return Some(match engine.inspect_image(&decoded, bound) {
            Ok(Some(val)) => (200, serde_json::to_vec(&val).unwrap_or_default()),
            Ok(None) => (404, format!("No such image: {decoded}").into_bytes()),
            Err(e) => (500, e.to_string().into_bytes()),
        });
    }
    if let Some(source) = rest.strip_suffix("/tag") {
        return Some(dispatch_image_tag(engine, source, query, bound));
    }
    if method == "DELETE" {
        let decoded = percent_decode(rest);
        return Some(match engine.delete_image(&decoded, bound) {
            Ok(true) => (200, b"[]".to_vec()),
            Ok(false) => (404, format!("No such image: {decoded}").into_bytes()),
            Err(e) => (409, e.to_string().into_bytes()),
        });
    }
    None
}

fn dispatch_image_tag(
    engine: &MockEngine,
    source: &str,
    query: &str,
    bound: Duration,
) -> (u16, Vec<u8>) {
    let repo = query_param(query, "repo")
        .map(|v| percent_decode(&v))
        .unwrap_or_default();
    let tag = query_param(query, "tag")
        .map(|v| percent_decode(&v))
        .unwrap_or_default();
    let target = if tag.is_empty() {
        repo
    } else {
        format!("{repo}:{tag}")
    };
    match engine.tag_image(&percent_decode(source), &target, bound) {
        Ok(()) => (201, Vec::new()),
        Err(e) => (500, e.to_string().into_bytes()),
    }
}

fn dispatch_volumes(
    engine: &MockEngine,
    method: &str,
    path: &str,
    query: &str,
    body: &[u8],
    bound: Duration,
) -> Option<(u16, Vec<u8>)> {
    if method == "GET" && path == "/volumes" {
        return Some(json_result(
            engine
                .list_volumes(bound)
                .map(|list| serde_json::json!({ "Volumes": list })),
        ));
    }
    if method == "POST" && path == "/volumes/create" {
        return Some(dispatch_volume_create(engine, body, bound));
    }
    let name = path.strip_prefix("/volumes/")?;
    let decoded = percent_decode(name);
    if method == "GET" {
        return Some(match engine.inspect_volume(&decoded, bound) {
            Ok(Some(v)) => (200, serde_json::to_vec(&v).unwrap_or_default()),
            Ok(None) => (404, format!("No such volume: {decoded}").into_bytes()),
            Err(e) => (500, e.to_string().into_bytes()),
        });
    }
    if method == "DELETE" {
        let force = query_flag(query, "force");
        return Some(delete_result(
            engine.remove_volume(&decoded, force, bound),
            "volume",
            &decoded,
        ));
    }
    None
}

fn dispatch_volume_create(engine: &MockEngine, body: &[u8], bound: Duration) -> (u16, Vec<u8>) {
    let val: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let name = val
        .get("Name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let labels: BTreeMap<String, String> = val
        .get("Labels")
        .and_then(serde_json::Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect()
        })
        .unwrap_or_default();
    match engine.create_volume(name, &labels, bound) {
        Ok(v) => (201, serde_json::to_vec(&v).unwrap_or_default()),
        Err(e) => (500, e.to_string().into_bytes()),
    }
}

fn dispatch_networks(
    engine: &MockEngine,
    method: &str,
    path: &str,
    bound: Duration,
) -> Option<(u16, Vec<u8>)> {
    if method == "GET" && path == "/networks" {
        return Some(json_result(engine.list_networks(bound)));
    }
    if method == "DELETE" {
        if let Some(id) = path.strip_prefix("/networks/") {
            return Some(delete_result(
                engine.remove_network(id, bound),
                "network",
                id,
            ));
        }
    }
    None
}

fn output_to_cli(res: io::Result<std::process::Output>) -> (i32, Vec<u8>, Vec<u8>) {
    match res {
        Ok(out) => (out.status.code().unwrap_or(1), out.stdout, out.stderr),
        Err(e) => (1, Vec::new(), e.to_string().into_bytes()),
    }
}

fn bytes_to_cli(res: io::Result<Vec<u8>>) -> (i32, Vec<u8>, Vec<u8>) {
    match res {
        Ok(bytes) => (0, bytes, Vec::new()),
        Err(e) => (1, Vec::new(), e.to_string().into_bytes()),
    }
}

fn cli_compose(
    engine: &MockEngine,
    args: &[String],
    env: &[(String, String)],
    cwd: &str,
    bound: Duration,
) -> (i32, Vec<u8>, Vec<u8>) {
    let mut compose_args = args.to_vec();
    if !cwd.is_empty() && !compose_args.iter().any(|a| a == "--project-directory") {
        compose_args.splice(0..0, ["--project-directory".to_owned(), cwd.to_owned()]);
    }
    output_to_cli(engine.compose(&compose_args, env, bound))
}

fn cli_cp_from(engine: &MockEngine, src: &str, bound: Duration) -> (i32, Vec<u8>, Vec<u8>) {
    if let Some((c, p)) = src.split_once(':') {
        bytes_to_cli(engine.copy_from_container(c, p, bound))
    } else {
        (1, Vec::new(), b"invalid cp source\n".to_vec())
    }
}

fn handle_cli(engine: &MockEngine, body: &[u8], bound: Duration) -> (u16, Vec<u8>) {
    #[derive(serde::Deserialize)]
    struct CliReq {
        args: Vec<String>,
        #[serde(default)]
        env: Vec<(String, String)>,
        #[serde(default)]
        cwd: String,
    }
    let req: CliReq = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return (400, e.to_string().into_bytes()),
    };
    let arg = |idx: usize| req.args.get(idx).map_or("", String::as_str);
    let (code, stdout, stderr) = match req.args.first().map(String::as_str) {
        Some("compose") => cli_compose(engine, &req.args[1..], &req.env, &req.cwd, bound),
        Some("build") => output_to_cli(engine.build_image(&req.args, &req.env, bound)),
        Some("create") => output_to_cli(engine.create_container(&req.args, bound)),
        Some("start") if arg(1) == "--attach" => output_to_cli(engine.start_attach(arg(2), bound)),
        Some("diff") => bytes_to_cli(engine.container_diff(arg(1), bound)),
        Some("cp") if arg(2) == "-" => cli_cp_from(engine, arg(1), bound),
        _ => {
            let refs: Vec<&str> = req.args.iter().map(String::as_str).collect();
            let reply = engine.docker(&refs);
            (reply.code, reply.stdout, reply.stderr.into_bytes())
        }
    };
    let resp = serde_json::json!({
        "code": code,
        "stdout": base64_encode(&stdout),
        "stderr": base64_encode(&stderr),
    });
    (200, serde_json::to_vec(&resp).unwrap_or_default())
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.to_owned());
            }
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(s) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(s, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

//! Docker HTTP boundary for the Forgejo one-job process, not a daemon authorization boundary.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::time::Duration;

use http_body_util::{combinators::UnsyncBoxBody, BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONTENT_LENGTH, TRANSFER_ENCODING};
use hyper::upgrade::OnUpgrade;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Map, Value};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};

use crate::docker::{self, Docker};
use crate::identity_locks::{lock, IdentityLocks};
use crate::runner::Result as RunnerResult;
use crate::{Attempt, Error, Phase, Runner};

const CREATE_LIMIT: usize = 4 * 1024 * 1024;
pub(crate) const PLACEMENTS: &str = "ci-sockets";
const DIRECTORY: &str = "socket";
const OWNER: &str = "ci-task-owner";
pub(crate) const TASK_OWNER_LABEL: &str = "wrq.ci.task-owner";
const MUTATION_MARKER: &str = "placement-pending";
const GITEA_LIMITS: &str = "gitea-limits.json";
const GITHUB_POLICY: &str = "github-policy.json";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct GiteaLimits {
    nano_cpus: u64,
    memory: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct GithubProxyPolicy {
    valid_volumes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gitlab_project_id: Option<u64>,
}
#[cfg(not(test))]
const UPDATE_BOUND: Duration = Duration::from_secs(30);
#[cfg(test)]
const UPDATE_BOUND: Duration = Duration::from_millis(500);

type Body = UnsyncBoxBody<Bytes, hyper::Error>;
type Upgrades = (OnUpgrade, OnUpgrade);

#[derive(Default)]
pub(crate) struct ContainerApiProxies {
    sockets: Mutex<BTreeMap<String, Socket>>,
    paths: IdentityLocks,
}

struct Socket {
    path: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    done: Option<std_mpsc::Receiver<()>>,
    placement: Arc<Placement>,
}

pub(crate) struct Placement {
    upstream: PathBuf,
    dir: PathBuf,
    owner: Option<String>,
    quota_dir: PathBuf,
    tools_source: tokio::sync::OnceCell<PathBuf>,
    gate: tokio::sync::Mutex<()>,
    runtime: tokio::runtime::Handle,
}

impl Drop for Socket {
    fn drop(&mut self) {
        drop(self.stop.take());
        let _finished = self.done.take().map(|done| done.recv());
        let _removed = fs::remove_file(&self.path);
    }
}

impl Runner {
    /// Write an inline CA certificate into the job's placement directory with mode `0644`
    /// and return the daemon-visible path so both the CI container and its child containers
    /// can bind-mount it.
    pub fn write_ci_ca_cert(&self, id: &str, pem: &[u8]) -> RunnerResult<PathBuf> {
        use std::os::unix::fs::PermissionsExt as _;
        crate::runner::valid_id(id)?;
        let dir = self.root.join(PLACEMENTS).join(id);
        fs::create_dir_all(&dir)?;
        let path = dir.join("ca.crt");
        fs::write(&path, pem)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        let mounts = runner_mounts()?;
        Ok(translate(&mounts, &path, "Destination", "Source"))
    }

    /// Publish this job's ledger placement and bind its filtering socket. Returns the
    /// daemon-visible directory to mount, not the runner's state directory.
    pub fn start_container_api_proxy(
        &self,
        id: &str,
        upstream: &Path,
        cpu_ids: &[u32],
    ) -> RunnerResult<PathBuf> {
        crate::runner::valid_id(id)?;
        let identity = self.attempt_locks.get(id)?;
        let _attempt = lock(&identity)?;
        let dir = self.root.join(PLACEMENTS).join(id);
        let socket_dir = dir.join(DIRECTORY);
        let mounts = runner_mounts()?;
        let upstream = translate(&mounts, upstream, "Source", "Destination");
        let source = translate(&mounts, &socket_dir, "Destination", "Source");
        self.container_api_proxies
            .open(id, &dir, &upstream, self.directory(id), || {
                fs::create_dir_all(&socket_dir)?;
                fs::write(dir.join(OWNER), format!("{}/{id}", self.instance))?;
                fs::write(
                    dir.join("ci-upstream"),
                    upstream.as_os_str().as_encoded_bytes(),
                )?;
                fs::write(
                    dir.join("ci-cpuset"),
                    cpu_ids
                        .iter()
                        .map(u32::to_string)
                        .collect::<Vec<_>>()
                        .join(","),
                )
            })?;
        Ok(source)
    }

    // Serialize publication and engine updates with create, without holding the socket map.
    pub(crate) fn move_ci_placement(
        &self,
        id: &str,
        cpuset: &str,
        update: impl FnOnce(&str, &Placement) -> RunnerResult<()>,
    ) -> RunnerResult<()> {
        let placement = self
            .container_api_proxies
            .lock()
            .get(id)
            .map(|socket| Arc::clone(&socket.placement));
        let (placement, owner) = placement
            .as_ref()
            .and_then(|placement| Some((placement, placement.owner.as_deref()?)))
            .ok_or_else(|| {
                Error::Invalid("legacy CI admission or missing filtering socket".into())
            })?;
        let _guard = placement.gate.try_lock().map_err(|_| {
            Error::Invalid("CI container create in progress or another move active".into())
        })?;
        placement.check_fence()?;
        let staged = placement.dir.join("cpuset.new");
        fs::write(&staged, cpuset)?;
        fs::File::open(&staged)?.sync_all()?;
        fs::rename(staged, placement.dir.join("ci-cpuset"))?;
        fs::File::open(&placement.dir)?.sync_all()?;
        let result = update(owner, placement);
        placement.check_fence().and(result)
    }

    /// Apply a verified Gitea grant to the runner's task containers and future creates.
    pub fn set_gitea_ci_limits(
        &self,
        id: &str,
        cpu_ids: &[u32],
        cpus: u32,
        memory_mib: u64,
    ) -> RunnerResult<()> {
        let cpuset = cpu_ids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let memory = memory_mib
            .checked_mul(1024 * 1024)
            .filter(|&bytes| bytes != 0)
            .ok_or_else(|| Error::Invalid("invalid Gitea memory limit".into()))?;
        if cpuset.is_empty() || cpus == 0 {
            return Err(Error::Invalid("invalid Gitea CPU limit".into()));
        }
        let limits = GiteaLimits {
            nano_cpus: u64::from(cpus) * 1_000_000_000,
            memory,
        };
        self.move_ci_placement(id, &cpuset, |owner, placement| {
            let staged = placement.dir.join("gitea-limits.new");
            fs::write(&staged, serde_json::to_vec(&limits)?)?;
            fs::File::open(&staged)?.sync_all()?;
            fs::rename(staged, placement.dir.join(GITEA_LIMITS))?;
            fs::File::open(&placement.dir)?.sync_all()?;
            let mut containers = crate::cpuset::ci_task_ids(owner)?;
            // The daemon container is part of the grant too. A socket may be staged before
            // Compose starts, but only the claim path calls this for a live production attempt.
            containers.extend(self.resources(id)?);
            containers.sort_unstable();
            containers.dedup();
            for container in containers {
                // Exited containers can be started again; require confirmation for those too.
                placement.update_limits(&container, &cpuset, Some(&limits))?;
            }
            Ok(())
        })
    }

    /// Configure admitted CPU/memory limits and volume/capability enforcement for a GitHub CI proxy.
    pub fn set_github_ci_policy(
        &self,
        id: &str,
        cpus: u32,
        memory_mib: u64,
        valid_volumes: &[String],
    ) -> RunnerResult<()> {
        self.write_ci_policy(id, cpus, memory_mib, valid_volumes, None)
    }

    /// Configure admitted CPU/memory limits and volume/capability enforcement for a GitLab CI proxy.
    pub fn set_gitlab_ci_policy(
        &self,
        id: &str,
        cpus: u32,
        memory_mib: u64,
        valid_volumes: &[String],
        project_id: u64,
    ) -> RunnerResult<()> {
        self.write_ci_policy(id, cpus, memory_mib, valid_volumes, Some(project_id))
    }

    fn write_ci_policy(
        &self,
        id: &str,
        cpus: u32,
        memory_mib: u64,
        valid_volumes: &[String],
        gitlab_project_id: Option<u64>,
    ) -> RunnerResult<()> {
        crate::runner::valid_id(id)?;
        let memory = memory_mib
            .checked_mul(1024 * 1024)
            .filter(|&bytes| bytes != 0)
            .ok_or_else(|| Error::Invalid("invalid CI memory limit".into()))?;
        if cpus == 0 {
            return Err(Error::Invalid("invalid CI CPU limit".into()));
        }
        let dir = self.root.join(PLACEMENTS).join(id);
        let limits = GiteaLimits {
            nano_cpus: u64::from(cpus).saturating_mul(1_000_000_000),
            memory,
        };
        let policy = GithubProxyPolicy {
            valid_volumes: valid_volumes.to_vec(),
            gitlab_project_id,
        };
        fs::write(dir.join(GITEA_LIMITS), serde_json::to_vec(&limits)?)?;
        fs::write(dir.join(GITHUB_POLICY), serde_json::to_vec(&policy)?)?;
        Ok(())
    }

    /// Close the filtering socket and abort its pending daemon calls.
    pub fn stop_container_api_proxy(&self, id: &str) {
        if crate::runner::valid_id(id).is_ok() {
            let _removed = (|| -> io::Result<()> {
                let identity = self.container_api_proxies.paths.get(id)?;
                let _socket = lock(&identity)?;
                let socket = self.container_api_proxies.lock().remove(id);
                drop(socket);
                fs::remove_dir_all(self.root.join(PLACEMENTS).join(id))
            })();
        }
    }

    pub(crate) fn prune_container_api_proxies(&self, attempts: &[Attempt]) -> RunnerResult<()> {
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if crate::retention::quarantine_origin(&entry.file_name().to_string_lossy())
                == Some(PLACEMENTS)
                && entry.file_type()?.is_dir()
                && self.legacy_container_api_proxies_unused(&entry.path(), attempts)?
            {
                fs::remove_dir_all(entry.path())?;
            }
        }
        let root = self.root.join(PLACEMENTS);
        if !root.try_exists()? {
            return Ok(());
        }
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let id = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type()?.is_dir() || crate::runner::valid_id(&id).is_err() {
                continue;
            }
            self.prune_container_api_proxy(&id, &entry.path())?;
        }
        Ok(())
    }

    fn prune_container_api_proxy(&self, id: &str, path: &Path) -> RunnerResult<()> {
        let attempt = self.attempt_locks.get(id)?;
        let _attempt = lock(&attempt)?;
        let socket = self.container_api_proxies.paths.get(id)?;
        let _socket = lock(&socket)?;
        let open = self.container_api_proxies.lock().contains_key(id);
        if !open
            && path.try_exists()?
            && !self.directory(id).try_exists()?
            && self.resources(id)?.is_empty()
        {
            fs::remove_dir_all(path)?;
        }
        Ok(())
    }

    fn legacy_container_api_proxies_unused(
        &self,
        path: &Path,
        attempts: &[Attempt],
    ) -> RunnerResult<bool> {
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_file() && entry.file_name() == "unreadable-error.json" {
                continue;
            }
            let name = entry.file_name();
            let id = name.to_string_lossy();
            let open = self.container_api_proxies.lock().contains_key(id.as_ref());
            // A bind mount can outlive the rename; a missing source path isn't proof of disuse.
            if !kind.is_dir()
                || crate::runner::valid_id(&id).is_err()
                || open
                || attempts
                    .iter()
                    .any(|a| a.id == id && (a.phase != Phase::Ended || !a.cleaned))
                || !self.resources(&id)?.is_empty()
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn recover_container_api_proxy(&self, attempt: &Attempt) -> RunnerResult<()> {
        if attempt.phase == Phase::Ended || attempt.forgejo_cleanup.is_none() {
            return Ok(());
        }
        let dir = self.root.join(PLACEMENTS).join(&attempt.id);
        let path = dir.join("ci-upstream");
        // An older surviving one-job already has its original mount; don't replace it.
        if path.try_exists()? {
            let upstream = fs::read_to_string(&path)?;
            self.container_api_proxies.open(
                &attempt.id,
                &dir,
                Path::new(&upstream),
                self.directory(&attempt.id),
                || Ok(()),
            )?;
        }
        Ok(())
    }
}

impl ContainerApiProxies {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Socket>> {
        self.sockets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn open(
        &self,
        id: &str,
        dir: &Path,
        upstream: &Path,
        quota_dir: PathBuf,
        prepare: impl FnOnce() -> io::Result<()>,
    ) -> RunnerResult<()> {
        // Serialize with stop for this path without holding the map during connect.
        let identity = self.paths.get(id)?;
        let _socket = lock(&identity)?;
        let open = self.lock().contains_key(id);
        if !open {
            let socket = prepare()
                .and_then(|()| Socket::bind(dir, upstream.to_owned(), quota_dir))
                .map_err(|error| {
                    Error::Invalid(format!(
                        "cannot start Forgejo filtering socket for {id}: {error}"
                    ))
                })?;
            self.lock().insert(id.to_owned(), socket);
        }
        Ok(())
    }
}

fn runner_mounts() -> RunnerResult<Vec<Value>> {
    let Some(container) = std::env::var_os("WRQ_RUNNER_CONTAINER") else {
        return Ok(Vec::new());
    };
    let output = docker::command_within(
        docker::READ_BOUND,
        &["inspect".into(), container.to_string_lossy().into_owned()],
    )?;
    let containers: Vec<Value> = serde_json::from_slice(&output.stdout)?;
    Ok(containers
        .into_iter()
        .next()
        .and_then(|container| container.get("Mounts")?.as_array().cloned())
        .unwrap_or_default())
}

pub(crate) fn engine_bind_source(path: &Path) -> RunnerResult<PathBuf> {
    if std::env::var_os("WRQ_RUNNER_CONTAINER").is_none() {
        return Ok(path.to_owned());
    }
    translated(&runner_mounts()?, path, "Destination", "Source").ok_or_else(|| {
        crate::Error::Invalid("runner scripts are not on an engine-visible mount".into())
    })
}

fn translate(mounts: &[Value], path: &Path, from: &str, to: &str) -> PathBuf {
    translated(mounts, path, from, to).unwrap_or_else(|| path.to_owned())
}

fn translated(mounts: &[Value], path: &Path, from: &str, to: &str) -> Option<PathBuf> {
    mounts
        .iter()
        .filter_map(|mount| {
            let prefix = Path::new(mount.get(from)?.as_str()?);
            let target = Path::new(mount.get(to)?.as_str()?);
            let suffix = path.strip_prefix(prefix).ok()?;
            Some((
                prefix.components().count(),
                if suffix.as_os_str().is_empty() {
                    target.to_owned()
                } else {
                    target.join(suffix)
                },
            ))
        })
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, path)| path)
}

impl Socket {
    fn bind(dir: &Path, upstream: PathBuf, quota_dir: PathBuf) -> io::Result<Self> {
        let runtime = crate::io_runtime();
        // A full upstream accept queue must not stall recovery or socket registration.
        runtime.block_on(async {
            tokio::time::timeout(
                std::time::Duration::from_secs(1),
                UnixStream::connect(&upstream),
            )
            .await??;
            Ok::<(), io::Error>(())
        })?;
        let socket_dir = dir.join(DIRECTORY);
        let path = socket_dir.join("docker.sock");
        if path.try_exists()? {
            fs::remove_file(&path)?;
        }
        let listener = bind_listener(&socket_dir, &path)?;
        listener.set_nonblocking(true)?;
        let listener = {
            let _entered = runtime.enter();
            tokio::net::UnixListener::from_std(listener)?
        };
        let owner = match fs::read_to_string(dir.join(OWNER)) {
            Ok(owner) => Some(owner),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let placement = Arc::new(Placement {
            upstream,
            dir: dir.to_owned(),
            owner,
            quota_dir,
            tools_source: tokio::sync::OnceCell::new(),
            gate: tokio::sync::Mutex::new(()),
            runtime: runtime.clone(),
        });
        let (stop, stopped) = oneshot::channel();
        let (done_send, done) = std_mpsc::channel();
        let serve_placement = Arc::clone(&placement);
        runtime.spawn(async move {
            serve(listener, serve_placement, stopped).await;
            let _sent = done_send.send(());
        });
        Ok(Self {
            path,
            stop: Some(stop),
            done: Some(done),
            placement,
        })
    }
}

// A state volume path can exceed sockaddr_un's limit; the directory fd keeps the bind short.
#[cfg(target_os = "linux")]
fn bind_listener(dir: &Path, _: &Path) -> io::Result<UnixListener> {
    use std::os::fd::AsRawFd;
    let dir = fs::File::open(dir)?;
    UnixListener::bind(format!("/proc/self/fd/{}/docker.sock", dir.as_raw_fd()))
}

#[cfg(not(target_os = "linux"))]
fn bind_listener(_: &Path, path: &Path) -> io::Result<UnixListener> {
    UnixListener::bind(path)
}

async fn serve(
    listener: tokio::net::UnixListener,
    placement: Arc<Placement>,
    mut stopped: oneshot::Receiver<()>,
) {
    loop {
        tokio::select! {
            _ = &mut stopped => return,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { return };
                tokio::spawn(connection(stream, Arc::clone(&placement)));
            }
        }
    }
}

async fn connection(stream: UnixStream, placement: Arc<Placement>) {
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

async fn forward(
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

fn create_path(path: &str) -> bool {
    path == "/containers/create"
        || path
            .strip_prefix("/v")
            .and_then(|path| path.split_once('/'))
            .is_some_and(|(version, rest)| {
                rest == "containers/create"
                    && version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
            })
}

async fn create_request(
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
        if let Err(error) = enforce_github_policy(&placement.dir, host) {
            return reply(StatusCode::BAD_REQUEST, &error);
        }
        if let Err(error) = placement.apply_gitea_limits(host) {
            return reply(StatusCode::BAD_GATEWAY, &error.to_string());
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

fn has_tools_volume(host: &Value) -> bool {
    use wrq_core::tools_volume::{NAME, PATH};
    host["Binds"].as_array().into_iter().flatten().any(|bind| {
        bind.as_str()
            .and_then(|bind| bind.split_once(':'))
            .is_some_and(|(name, dest)| name == NAME && dest.split(':').next() == Some(PATH))
    }) || host["Mounts"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|mount| {
            mount["Type"] == "volume" && mount["Source"] == NAME && mount["Target"] == PATH
        })
}

fn prepare_tools_source(dir: &Path) -> RunnerResult<PathBuf> {
    let parent = dir.join("tools-bin");
    fs::create_dir_all(&parent)?;
    // A recovered socket gets its own copy without changing scripts bound by surviving containers.
    let scripts = tempfile::tempdir_in(parent)?;
    let source = engine_bind_source(scripts.path())?;
    crate::foreign_tools::write_tools_scripts(scripts.path())?;
    let _kept = scripts.keep();
    Ok(source)
}

impl Placement {
    async fn mount_tools(&self, host: &mut Value) -> RunnerResult<()> {
        let source = self
            .tools_source
            .get_or_try_init(|| async {
                let dir = self.dir.clone();
                tokio::task::spawn_blocking(move || prepare_tools_source(&dir))
                    .await
                    .map_err(|error| Error::Invalid(error.to_string()))?
            })
            .await?;
        let mounts = &mut host["Mounts"];
        if mounts.is_null() {
            *mounts = Value::Array(Vec::new());
        }
        mounts
            .as_array_mut()
            .ok_or_else(|| Error::Invalid("Mounts must be an array".into()))?
            .push(serde_json::json!({
                "Type": "bind",
                "Source": source.to_string_lossy(),
                "Target": crate::foreign_tools::SCRIPTS_TARGET,
                "ReadOnly": true,
            }));
        Ok(())
    }

    fn check_fence(&self) -> RunnerResult<()> {
        if self.dir.join(MUTATION_MARKER).try_exists()? {
            return Err(Error::Invalid(
                "CI container create or update outcome is unknown".into(),
            ));
        }
        Ok(())
    }

    fn apply_gitea_limits(&self, host: &mut Value) -> RunnerResult<()> {
        let bytes = match fs::read(self.dir.join(GITEA_LIMITS)) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let limits: GiteaLimits = serde_json::from_slice(&bytes)?;
        let host = host
            .as_object_mut()
            .ok_or_else(|| Error::Invalid("HostConfig must be an object".into()))?;
        canonicalize_fields(host, &["NanoCpus", "Memory", "CpuPeriod", "CpuQuota"])
            .map_err(Error::Invalid)?;
        host.remove("CpuPeriod");
        host.remove("CpuQuota");
        host.insert("NanoCpus".into(), limits.nano_cpus.into());
        host.insert("Memory".into(), limits.memory.into());
        Ok(())
    }

    pub(crate) fn update(&self, id: &str, cpuset: &str) -> RunnerResult<()> {
        self.update_limits(id, cpuset, None)
    }

    fn update_limits(
        &self,
        id: &str,
        cpuset: &str,
        limits: Option<&GiteaLimits>,
    ) -> RunnerResult<()> {
        // Podman applies RestartPolicy even when the update omits it.
        let inspected = docker::Local.inspect("container", id)?;
        let policy = inspected
            .pointer("/0/HostConfig/RestartPolicy")
            .filter(|policy| policy.is_object())
            .ok_or_else(|| Error::Docker(format!("restart policy not reported for {id}")))?;
        let mut body = Map::from_iter([
            ("CpusetCpus".to_owned(), cpuset.into()),
            ("RestartPolicy".to_owned(), policy.clone()),
        ]);
        if let Some(limits) = limits {
            body.insert("NanoCpus".into(), limits.nano_cpus.into());
            body.insert("Memory".into(), limits.memory.into());
        }
        let request = Request::post(format!("/containers/{id}/update"))
            .header("Host", "engine")
            .header("Content-Type", "application/json")
            .body(full(Value::Object(body).to_string()))
            .map_err(|error| Error::Docker(error.to_string()))?;
        let response = self
            .runtime
            .block_on(async {
                tokio::time::timeout(
                    UPDATE_BOUND,
                    exchange(request, &self.upstream, Some(&self.dir)),
                )
                .await
            })
            .map_err(|_| Error::Docker("CI container update timed out".into()))?
            .map_err(Error::Docker)?;
        if !response.status().is_success() {
            return Err(Error::Docker(format!(
                "CI container update: {}",
                response.status()
            )));
        }
        if let Some(limits) = limits {
            let current = docker::Local.inspect("container", id)?;
            if !current
                .pointer("/0/HostConfig")
                .is_some_and(|host| cpu_limit_confirmed(host, limits.nano_cpus))
            {
                return Err(Error::Docker(format!(
                    "CI container CPU limit not confirmed for {id}"
                )));
            }
        }
        Ok(())
    }
}

// Podman can accept the update but ignore NanoCpus. Check the engine's reported quota, not the
// response status. Podman exposes period and quota; Docker also reports NanoCpus directly.
fn cpu_limit_confirmed(host: &Value, maximum: u64) -> bool {
    let positive = |field| {
        host.get(field)
            .and_then(Value::as_u64)
            .filter(|&value| value != 0)
    };
    let nanos = positive("NanoCpus");
    if let Some(quota) = positive("CpuQuota") {
        return nanos.is_none_or(|nanos| nanos <= maximum)
            && positive("CpuPeriod").is_some_and(|period| {
                u128::from(quota) * 1_000_000_000 <= u128::from(maximum) * u128::from(period)
            });
    }
    host.get("CpuQuota")
        .is_none_or(|quota| quota.as_i64() == Some(0))
        && nanos.is_some_and(|nanos| nanos <= maximum)
}

fn canonicalize_fields(object: &mut Map<String, Value>, fields: &[&str]) -> Result<(), String> {
    for &field in fields {
        let mut keys = object.keys().filter(|key| {
            // Go's JSON field matching also folds the long s to ASCII S.
            key.eq_ignore_ascii_case(field)
                || (key.contains('ſ') && key.replace('ſ', "s").eq_ignore_ascii_case(field))
        });
        let Some(key) = keys.next() else { continue };
        if keys.next().is_some() {
            return Err(format!("ambiguous {field}"));
        }
        if key.as_str() != field {
            let key = key.clone();
            if let Some(value) = object.remove(&key) {
                object.insert(field.into(), value);
            }
        }
    }
    Ok(())
}

fn rewrite_create(
    body: &[u8],
    cpuset: &Path,
    owner: Option<&str>,
    slice: Option<&str>,
) -> Result<Value, String> {
    let mut request: Map<String, Value> =
        serde_json::from_slice(body).map_err(|e| e.to_string())?;
    canonicalize_fields(&mut request, &["HostConfig"])?;
    let mut host = request.remove("HostConfig").unwrap_or_default();
    if host.is_null() {
        host = Value::Object(Map::new());
    }
    let host = host.as_object_mut().ok_or("HostConfig must be an object")?;
    canonicalize_fields(host, &["Binds", "Mounts"])?;
    if let Some(Value::Array(mounts)) = host.get_mut("Mounts") {
        for mount in mounts.iter_mut().filter_map(Value::as_object_mut) {
            canonicalize_fields(mount, &["Type", "Source", "Target"])?;
        }
    }
    for (key, value) in host.iter() {
        if conflicts(key, value, slice.is_some()) {
            return Err(format!("Forgejo container create cannot select {key}"));
        }
    }
    host.retain(|key, _| go_fold(key) != "cpusetcpus");
    let ids = fs::read_to_string(cpuset)
        .map_err(|error| format!("CI placement is unavailable: {error}"))?;
    if ids.is_empty() {
        return Err("CI placement has no CPUs".into());
    }
    host.insert("CpusetCpus".into(), ids.into());
    if let Some(slice) = slice {
        host.retain(|key, _| !key.eq_ignore_ascii_case("CgroupParent"));
        host.insert("CgroupParent".into(), slice.into());
    }
    request.insert("HostConfig".into(), Value::Object(std::mem::take(host)));
    if let Some(owner) = owner {
        label_task(&mut request, owner)?;
    }
    Ok(Value::Object(request))
}

fn label_task(request: &mut Map<String, Value>, owner: &str) -> Result<(), String> {
    let keys: Vec<_> = request
        .keys()
        .filter(|key| key.eq_ignore_ascii_case("Labels"))
        .cloned()
        .collect();
    let mut labels = match keys.as_slice() {
        [] => Map::new(),
        [key] => match request.remove(key).unwrap_or_default() {
            Value::Object(labels) => labels,
            Value::Null => Map::new(),
            _ => return Err("Labels must be an object".into()),
        },
        _ => return Err("ambiguous Labels".into()),
    };
    labels.insert(TASK_OWNER_LABEL.into(), owner.into());
    request.insert("Labels".into(), Value::Object(labels));
    Ok(())
}

fn go_fold(key: &str) -> String {
    key.chars()
        .map(|ch| match ch {
            '\u{017f}' => 's',
            '\u{212a}' => 'k',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

fn enforce_github_policy(dir: &Path, host: &Value) -> Result<(), String> {
    let bytes = match fs::read(dir.join(GITHUB_POLICY)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("cannot read GitHub CI policy: {error}")),
    };
    let policy: GithubProxyPolicy = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid GitHub CI policy: {error}"))?;
    let Some(map) = host.as_object() else {
        return Ok(());
    };
    for (key, value) in map {
        let folded = go_fold(key);
        if matches!(
            folded.as_str(),
            "capadd" | "securityopt" | "devices" | "volumesfrom"
        ) && value.as_array().is_some_and(|items| !items.is_empty())
        {
            return Err(format!("GitHub CI container create cannot set {key}"));
        }
        if matches!(folded.as_str(), "networkmode" | "pidmode" | "ipcmode")
            && value
                .as_str()
                .is_some_and(|mode| mode.starts_with("container:"))
        {
            return Err(format!(
                "GitHub CI container create cannot join another container via {key}"
            ));
        }
    }
    validate_github_binds(map, &policy)?;
    validate_github_mounts(map, &policy)?;
    Ok(())
}

fn volume_allowed(source: &str, policy: &GithubProxyPolicy) -> bool {
    if policy.valid_volumes.iter().any(|v| v == source) {
        return true;
    }
    policy.gitlab_project_id.is_some_and(|project_id| {
        source.starts_with("runner-") && source.contains(&format!("-project-{project_id}-"))
    })
}

fn validate_github_binds(
    host: &Map<String, Value>,
    policy: &GithubProxyPolicy,
) -> Result<(), String> {
    for (key, value) in host {
        if go_fold(key) != "binds" || value.is_null() {
            continue;
        }
        let binds = value
            .as_array()
            .ok_or_else(|| format!("GitHub CI {key} must be an array"))?;
        for bind in binds {
            let spec = bind
                .as_str()
                .ok_or_else(|| "GitHub CI Binds entry must be a string".to_owned())?;
            let source = spec.split(':').next().unwrap_or("");
            if source.is_empty()
                || source.starts_with('/')
                || source.starts_with('.')
                || source.contains('/')
                || !volume_allowed(source, policy)
            {
                return Err(format!(
                    "GitHub CI container bind/volume {source:?} is not allowed"
                ));
            }
        }
    }
    Ok(())
}

fn folded_string_field<'a>(
    obj: &'a Map<String, Value>,
    target: &str,
) -> Result<Option<&'a str>, String> {
    let mut seen = false;
    let mut found = None;
    for (key, value) in obj {
        if go_fold(key) != target {
            continue;
        }
        if seen {
            return Err(format!("GitHub CI Mounts entry has duplicate {target} key"));
        }
        seen = true;
        if !value.is_null() {
            found = Some(
                value
                    .as_str()
                    .ok_or_else(|| format!("GitHub CI Mounts {key} must be a string"))?,
            );
        }
    }
    Ok(found)
}

fn validate_github_mounts(
    host: &Map<String, Value>,
    policy: &GithubProxyPolicy,
) -> Result<(), String> {
    for (key, value) in host {
        if go_fold(key) != "mounts" || value.is_null() {
            continue;
        }
        let mounts = value
            .as_array()
            .ok_or_else(|| format!("GitHub CI {key} must be an array"))?;
        for mount in mounts {
            let Some(obj) = mount.as_object() else {
                return Err("GitHub CI Mounts entry must be an object".into());
            };
            let kind = folded_string_field(obj, "type")?.unwrap_or("");
            if kind.eq_ignore_ascii_case("volume") {
                let source = folded_string_field(obj, "source")?.unwrap_or("");
                if !source.is_empty() && !volume_allowed(source, policy) {
                    return Err(format!(
                        "GitHub CI container volume {source:?} is not allowed"
                    ));
                }
            } else if !kind.eq_ignore_ascii_case("tmpfs") {
                return Err(format!(
                    "GitHub CI container mount type {kind:?} is not allowed"
                ));
            }
        }
    }
    Ok(())
}

fn conflicts(key: &str, value: &Value, capped: bool) -> bool {
    match go_fold(key).as_str() {
        "cgroupparent" if !capped => false,
        "cpusetcpus" | "cgroupparent" => !value.is_null() && value.as_str() != Some(""),
        "privileged" => !value.is_null() && value.as_bool() != Some(false),
        "networkmode" | "pidmode" | "ipcmode" | "utsmode" | "usermodens" | "usernsmode"
        | "cgroupnsmode" => value.as_str() == Some("host"),
        _ => false,
    }
}

async fn exchange(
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

fn begin_mutation(dir: &Path) -> Result<Option<PathBuf>, String> {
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

fn full(body: impl Into<Bytes>) -> Body {
    Full::new(body.into())
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn reply(status: StatusCode, message: &str) -> Response<Body> {
    let mut response = Response::new(full(serde_json::json!({"message": message}).to_string()));
    *response.status_mut() = status;
    response.headers_mut().insert(
        hyper::header::CONTENT_TYPE,
        hyper::header::HeaderValue::from_static("application/json"),
    );
    response
}

#[cfg(test)]
#[path = "tests/container_api_proxy_tests.rs"]
mod tests;

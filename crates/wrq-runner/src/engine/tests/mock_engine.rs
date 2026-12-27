//! In-process mock [`ContainerEngine`] for unit and integration tests.
//!
//! Replaces external fake `docker` binaries by implementing container, image,
//! volume, network, compose, build, and archive operations directly in memory
//! (and a private `TempDir` for container filesystems and cgroups) with zero
//! `PATH` mutation.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Output, Stdio},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use sha2::{Digest as _, Sha256};

use crate::engine::container_engine::{swap_test_engine, ContainerEngine, EngineFuture};

/// In-process mock [`ContainerEngine`] for tests (zero `PATH` mutation).
pub struct MockEngine {
    root: tempfile::TempDir,
    state: Arc<Mutex<MockEngineState>>,
}

impl Default for MockEngine {
    fn default() -> Self {
        Self::new()
    }
}

/// Output returned by [`MockEngine::docker`] for test setup and inspection.
#[derive(Clone, Debug)]
pub struct MockReply {
    /// Exit code (`0` on success, `1` on failure).
    pub code: i32,
    /// Standard output bytes.
    pub stdout: Vec<u8>,
    /// Standard error text.
    pub stderr: String,
}

impl MockReply {
    /// Returns standard output decoded as UTF-8.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    fn ok(stdout: impl Into<Vec<u8>>) -> Self {
        Self {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn err(stderr: impl Into<String>) -> Self {
        Self {
            code: 1,
            stdout: Vec::new(),
            stderr: stderr.into(),
        }
    }
}

/// Optional fault-injection override for [`MockEngine::inspect_container`].
#[derive(Clone, Debug)]
pub enum InspectOverride {
    /// Return an I/O error on inspect.
    Error(String),
    /// Return raw bytes (e.g. malformed JSON) on inspect.
    Raw(Vec<u8>),
    /// Remove the container before returning `Ok(None)`.
    RemoveAndMiss,
}

type CallHook = Arc<dyn Fn(&MockEngine, &str) -> Option<io::Result<()>> + Send + Sync>;
type BuildHook = Arc<dyn Fn(&MockEngine, &[String]) -> Option<io::Result<Output>> + Send + Sync>;
type BuildStreamHook = Arc<
    dyn Fn(&MockEngine, &[String], &mut dyn FnMut(&str)) -> Option<io::Result<Output>>
        + Send
        + Sync,
>;
type ComposeHook = Arc<dyn Fn(&MockEngine, &[String]) -> Option<io::Result<Output>> + Send + Sync>;
type CopyHook = Arc<dyn Fn(&MockEngine, &str, &str) -> Option<io::Result<Vec<u8>>> + Send + Sync>;

#[derive(Default)]
struct MockEngineState {
    containers: BTreeMap<String, Vec<u8>>,
    container_dirs: BTreeMap<String, PathBuf>,
    container_pids: BTreeMap<String, u32>,
    exit_codes: BTreeMap<String, i64>,
    wait_overrides: BTreeMap<String, (Duration, Option<i64>)>,
    dangling_images: BTreeSet<String>,
    images: BTreeMap<String, serde_json::Value>,
    image_dirs: BTreeMap<String, PathBuf>,
    image_source_dirs: BTreeMap<String, PathBuf>,
    volumes: BTreeMap<String, serde_json::Value>,
    networks: BTreeMap<String, serde_json::Value>,
    info: Option<serde_json::Value>,
    logs: BTreeMap<(String, String), Vec<u8>>,
    log_failures: BTreeMap<(String, u8), (u16, u32)>,
    fail_pause: BTreeSet<String>,
    fail_after_pause: BTreeSet<String>,
    exit_on_pause: BTreeSet<String>,
    fail_unpause: BTreeSet<String>,
    fail_tag: bool,
    inspect_override: Option<InspectOverride>,
    corrupt_inspect: BTreeSet<String>,
    stop_finished_offset_ms: Option<i64>,
    timeout_ops: BTreeMap<String, usize>,
    call_hook: Option<CallHook>,
    build_hook: Option<BuildHook>,
    build_stream_hook: Option<BuildStreamHook>,
    compose_hook: Option<ComposeHook>,
    copy_hook: Option<CopyHook>,
    calls: Vec<String>,
    next_seq: u64,
}

static CURRENT_MOCK: Mutex<Option<Arc<MockEngine>>> = Mutex::new(None);

/// RAII guard that installs a [`MockEngine`] as the active [`ContainerEngine`] until dropped.
pub struct MockEngineGuard {
    engine: Arc<MockEngine>,
    previous: Option<Arc<dyn ContainerEngine>>,
    previous_mock: Option<Arc<MockEngine>>,
    previous_cgroup: Option<std::ffi::OsString>,
}

impl std::ops::Deref for MockEngineGuard {
    type Target = MockEngine;

    fn deref(&self) -> &Self::Target {
        &self.engine
    }
}

impl Drop for MockEngineGuard {
    fn drop(&mut self) {
        self.engine.reap_children();
        let _ = swap_test_engine(self.previous.take());
        if let Ok(mut guard) = CURRENT_MOCK.lock() {
            *guard = self.previous_mock.take();
        }
        match self.previous_cgroup.take() {
            Some(old) => std::env::set_var("WRQ_CGROUP_ROOT", old),
            None => std::env::remove_var("WRQ_CGROUP_ROOT"),
        }
    }
}

impl MockEngine {
    /// Creates an empty in-process mock engine backed by a private temporary directory.
    #[must_use]
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("create mock engine tempdir");
        let _ = fs::create_dir_all(root.path().join("cgroup/system.slice"));
        let _ = fs::create_dir_all(root.path().join("containers"));
        let _ = fs::create_dir_all(root.path().join("images"));
        Self {
            root,
            state: Arc::new(Mutex::new(MockEngineState::default())),
        }
    }

    /// Creates a [`MockEngine`] and installs it as the active [`ContainerEngine`] until dropped.
    #[must_use]
    pub fn install() -> MockEngineGuard {
        let engine = Arc::new(Self::new());
        let previous = swap_test_engine(Some(Arc::clone(&engine) as Arc<dyn ContainerEngine>));
        let previous_mock = CURRENT_MOCK
            .lock()
            .ok()
            .and_then(|mut g| g.replace(Arc::clone(&engine)));
        let previous_cgroup = std::env::var_os("WRQ_CGROUP_ROOT");
        std::env::set_var("WRQ_CGROUP_ROOT", engine.cgroup_root());
        MockEngineGuard {
            engine,
            previous,
            previous_mock,
            previous_cgroup,
        }
    }

    /// Returns the currently installed [`MockEngine`], if any.
    #[must_use]
    pub fn current() -> Option<Arc<Self>> {
        CURRENT_MOCK.lock().ok().and_then(|g| g.clone())
    }

    /// Returns the mock cgroup root directory for memory/CPU accounting tests.
    #[must_use]
    pub fn cgroup_root(&self) -> PathBuf {
        self.root.path().join("cgroup")
    }

    /// Returns the host-backed working directory for a container created by `MockEngine`.
    #[must_use]
    pub fn container_dir(&self, reference: &str) -> Option<PathBuf> {
        let state = self.lock();
        let id = resolve_container_id(&state, reference)?;
        state.container_dirs.get(&id).cloned()
    }

    fn lock(&self) -> MutexGuard<'_, MockEngineState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn reap_children(&self) {
        let pids: Vec<u32> = self.lock().container_pids.values().copied().collect();
        for pid in pids {
            let _ = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    /// Registers a container's inspect JSON payload and exit code.
    pub fn insert_container(
        &self,
        id: impl Into<String>,
        inspect_json: impl Into<Vec<u8>>,
        exit_code: i64,
    ) {
        let id = id.into();
        let mut state = self.lock();
        state.containers.insert(id.clone(), inspect_json.into());
        state.exit_codes.insert(id, exit_code);
    }

    /// Registers a dangling image ID.
    pub fn insert_dangling_image(&self, id: impl Into<String>) {
        self.lock().dangling_images.insert(id.into());
    }

    /// Registers an image inspect JSON entry.
    pub fn insert_image(&self, reference: impl Into<String>, inspect: serde_json::Value) {
        self.lock().images.insert(reference.into(), inspect);
    }

    /// Registers a local image populated from a host directory, with optional labels.
    pub fn image_with_labels(
        &self,
        reference: &str,
        contents: &Path,
        labels: BTreeMap<String, String>,
    ) -> String {
        let mut state = self.lock();
        // Move `reference` tag off any prior image (Docker keeps the old image untagged by ID).
        for img in state.images.values_mut() {
            if let Some(tags) = img
                .get_mut("RepoTags")
                .and_then(serde_json::Value::as_array_mut)
            {
                tags.retain(|t| t.as_str() != Some(reference));
            }
        }
        state.next_seq += 1;
        let id = synthetic_digest(&format!("{reference}:{}", state.next_seq));
        let dir = self.root.path().join("images").join(&id[7..19]);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        copy_dir_all(contents, &dir);
        let label_map: serde_json::Map<String, serde_json::Value> = labels
            .into_iter()
            .map(|(k, v)| (k, serde_json::Value::String(v)))
            .collect();
        let inspect = serde_json::json!({
            "Id": id,
            "RepoTags": [reference],
            "RepoDigests": [],
            "Size": 1024,
            "Created": "2026-01-01T00:00:00Z",
            "Config": { "Labels": label_map }
        });
        state.images.insert(id.clone(), inspect);
        state.image_dirs.insert(reference.to_owned(), dir.clone());
        state.image_dirs.insert(id.clone(), dir);
        state
            .image_source_dirs
            .insert(reference.to_owned(), contents.to_path_buf());
        state
            .image_source_dirs
            .insert(id.clone(), contents.to_path_buf());
        id
    }

    /// Registers a local image populated from a host directory without labels.
    pub fn image(&self, reference: &str, contents: &Path) -> String {
        self.image_with_labels(reference, contents, BTreeMap::new())
    }

    /// Seeds multiple pulled images in one call, with their inspected labels.
    pub fn images(
        &self,
        entries: impl IntoIterator<Item = (String, BTreeMap<String, String>)>,
        contents: &Path,
    ) {
        for (reference, labels) in entries {
            self.image_with_labels(&reference, contents, labels);
        }
    }

    /// Updates an existing image's reported size in bytes.
    pub fn set_image_size(&self, reference: &str, bytes: u64) {
        let mut state = self.lock();
        if let Some(img) = state.images.get_mut(reference) {
            img["Size"] = serde_json::json!(bytes);
            return;
        }
        for img in state.images.values_mut() {
            let by_id = img.get("Id").and_then(serde_json::Value::as_str) == Some(reference);
            let by_tag = img
                .get("RepoTags")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(reference)));
            if by_id || by_tag {
                img["Size"] = serde_json::json!(bytes);
                return;
            }
        }
    }

    /// Removes an existing image's tags and sets its repository digests, returning its full ID.
    pub fn untagged_image(&self, reference: &str, digests: &[&str]) -> String {
        let mut state = self.lock();
        let matching_key = state.images.iter().find_map(|(k, img)| {
            let by_key = k == reference;
            let by_id = img.get("Id").and_then(serde_json::Value::as_str) == Some(reference);
            let by_tag = img
                .get("RepoTags")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(reference)));
            (by_key || by_id || by_tag).then(|| k.clone())
        });
        if let Some(key) = matching_key {
            if let Some(mut img) = state.images.remove(&key) {
                let id = img
                    .get("Id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(reference)
                    .to_owned();
                img["RepoTags"] = serde_json::json!([]);
                img["RepoDigests"] = serde_json::json!(digests);
                state.images.insert(id.clone(), img);
                return id;
            }
        }
        let id = synthetic_digest(reference);
        let inspect = serde_json::json!({
            "Id": id,
            "RepoTags": [],
            "RepoDigests": digests,
            "Size": 1024,
            "Created": "2026-01-01T00:00:00Z",
            "Config": { "Labels": {} }
        });
        state.images.insert(id.clone(), inspect);
        id
    }

    /// Registers a volume JSON entry.
    pub fn insert_volume(&self, name: impl Into<String>, entry: serde_json::Value) {
        self.lock().volumes.insert(name.into(), entry);
    }

    /// Registers a network JSON entry.
    pub fn insert_network(&self, id: impl Into<String>, entry: serde_json::Value) {
        self.lock().networks.insert(id.into(), entry);
    }

    /// Overrides the `/info` JSON payload returned by [`ContainerEngine::daemon_info`].
    pub fn set_daemon_info(&self, info: serde_json::Value) {
        self.lock().info = Some(info);
    }

    /// Registers framed Docker log bytes for `(container_id, "stdout" | "stderr")`.
    pub fn insert_logs(
        &self,
        id: impl Into<String>,
        stream_param: impl Into<String>,
        framed: impl Into<Vec<u8>>,
    ) {
        self.lock()
            .logs
            .insert((id.into(), stream_param.into()), framed.into());
    }

    /// Replaces stdout and stderr logs for a container with Docker-framed lines.
    pub fn replace_logs(&self, reference: &str, stdout: &str, stderr: &str) {
        let mut state = self.lock();
        let id = resolve_container_id(&state, reference).unwrap_or_else(|| reference.to_owned());
        let now_ms = i64::try_from(crate::clock::now_ms())
            .unwrap_or(i64::MAX)
            .saturating_add(1000);
        let ts = chrono::DateTime::from_timestamp_millis(now_ms)
            .map_or_else(|| "2026-01-01T00:00:01Z".to_owned(), |dt| dt.to_rfc3339());
        let stamp_lines = |stream: u8, text: &str| -> Vec<u8> {
            let mut framed = Vec::new();
            for line in text.split_inclusive('\n') {
                let stamped = format!("{ts} {line}");
                framed.extend_from_slice(&frame_log(stream, stamped.as_bytes()));
            }
            framed
        };
        state
            .logs
            .insert((id.clone(), "stdout".to_owned()), stamp_lines(1, stdout));
        state
            .logs
            .insert((id.clone(), "stderr".to_owned()), stamp_lines(2, stderr));
        let k8s_path = state
            .containers
            .get(&id)
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
            .filter(|v| {
                v.pointer("/HostConfig/LogConfig/Type")
                    .and_then(serde_json::Value::as_str)
                    == Some("k8s-file")
            })
            .and_then(|v| {
                v.pointer("/HostConfig/LogConfig/Config/path")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            });
        drop(state);
        if let Some(path_str) = k8s_path {
            let host_log = if let Some(rel) = path_str.strip_prefix("/dev/shm/wrq/") {
                std::env::var_os("WRQ_JOB_LOG_MOUNT").map(|mount| PathBuf::from(mount).join(rel))
            } else if let Some(host_dir) = std::env::var_os("WRQ_JOB_LOG_HOST_DIR") {
                let host_dir = PathBuf::from(host_dir);
                if let Some(rel) = path_str
                    .strip_prefix(&*host_dir.to_string_lossy())
                    .map(|s| s.trim_start_matches('/'))
                {
                    std::env::var_os("WRQ_JOB_LOG_MOUNT")
                        .map(|mount| PathBuf::from(mount).join(rel))
                        .or_else(|| Some(PathBuf::from(path_str)))
                } else {
                    Some(PathBuf::from(path_str))
                }
            } else {
                Some(PathBuf::from(path_str))
            };
            if let Some(host_log) = host_log {
                let mut content = String::new();
                let ts = "2026-01-01T00:00:01Z";
                for line in stdout.lines() {
                    content.push_str(&format!("{ts} stdout F {line}\n"));
                }
                for line in stderr.lines() {
                    content.push_str(&format!("{ts} stderr F {line}\n"));
                }
                let _ = fs::write(host_log, content);
            }
        }
    }

    /// Configures the next `count` log requests for `(reference, stream)` to fail with `status`.
    pub fn fail_logs(&self, reference: &str, status: u16, count: u32, stream: u8) {
        let mut state = self.lock();
        let id = resolve_container_id(&state, reference).unwrap_or_else(|| reference.to_owned());
        state.log_failures.insert((id, stream), (status, count));
    }

    /// Configures a delayed or overridden wait response for a container.
    pub fn wait_response(&self, reference: &str, delay: Duration, code: Option<i64>) {
        let mut state = self.lock();
        let id = resolve_container_id(&state, reference).unwrap_or_else(|| reference.to_owned());
        state.wait_overrides.insert(id, (delay, code));
    }

    /// Clears a container's cached exit code so `wait_container` waits until it exits or is removed.
    pub fn clear_exit_code(&self, reference: &str) {
        let mut state = self.lock();
        let id = resolve_container_id(&state, reference).unwrap_or_else(|| reference.to_owned());
        state.exit_codes.remove(&id);
    }

    /// Marks a container as exited in its inspect JSON.
    pub fn mark_exited(&self, reference: &str) {
        let mut state = self.lock();
        let Some(id) = resolve_container_id(&state, reference) else {
            return;
        };
        if let Some(bytes) = state.containers.get_mut(&id) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Status"] = serde_json::json!("exited");
                val["State"]["Running"] = serde_json::json!(false);
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
    }

    /// Marks a container as OOM-killed (exit code 137) and writes `oom_kill 1` to its cgroup.
    pub fn kill_for_memory(&self, reference: &str) {
        let mut state = self.lock();
        let Some(id) = resolve_container_id(&state, reference) else {
            return;
        };
        state.exit_codes.insert(id.clone(), 137);
        if let Some(bytes) = state.containers.get_mut(&id) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Status"] = serde_json::json!("exited");
                val["State"]["Running"] = serde_json::json!(false);
                val["State"]["OOMKilled"] = serde_json::json!(true);
                val["State"]["ExitCode"] = serde_json::json!(137);
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        let cg = self.cgroup_scope(&id);
        let _ = fs::create_dir_all(&cg);
        let _ = fs::write(cg.join("memory.events"), "oom_kill 1\n");
    }

    fn cgroup_scope(&self, id: &str) -> PathBuf {
        self.cgroup_root()
            .join("system.slice")
            .join(format!("docker-{id}.scope"))
    }

    /// Writes `memory.current`, `memory.peak`, and `memory.stat` into the container's mock cgroup.
    pub fn set_memory_use(&self, reference: &str, bytes: u64) {
        let state = self.lock();
        let id = resolve_container_id(&state, reference).unwrap_or_else(|| reference.to_owned());
        drop(state);
        let cg = self.cgroup_scope(&id);
        let _ = fs::create_dir_all(&cg);
        let _ = fs::write(cg.join("memory.current"), format!("{bytes}\n"));
        let _ = fs::write(cg.join("memory.peak"), format!("{bytes}\n"));
        let _ = fs::write(cg.join("memory.stat"), "anon 0\ninactive_file 0\n");
    }

    /// Writes `cpu.stat` (`usage_usec`) into the container's mock cgroup directory.
    pub fn set_cpu_usec(&self, reference: &str, microseconds: u64) {
        let state = self.lock();
        let id = resolve_container_id(&state, reference).unwrap_or_else(|| reference.to_owned());
        drop(state);
        let cg = self.cgroup_scope(&id);
        let _ = fs::create_dir_all(&cg);
        let _ = fs::write(
            cg.join("cpu.stat"),
            format!("usage_usec {microseconds}\nuser_usec 0\n"),
        );
    }

    /// Configures `pause_container` to fail (without pausing) for `id`.
    pub fn set_fail_pause(&self, id: Option<&str>) {
        let mut state = self.lock();
        state.fail_pause.clear();
        if let Some(id) = id {
            state.fail_pause.insert(id.to_owned());
        }
    }

    /// Configures `pause_container` to pause `id` first and then return an error.
    pub fn set_fail_after_pause(&self, id: Option<&str>) {
        let mut state = self.lock();
        state.fail_after_pause.clear();
        if let Some(id) = id {
            state.fail_after_pause.insert(id.to_owned());
        }
    }

    /// Configures `pause_container` to transition `id` to `exited` and return an error.
    pub fn set_exit_on_pause(&self, id: Option<&str>) {
        let mut state = self.lock();
        state.exit_on_pause.clear();
        if let Some(id) = id {
            state.exit_on_pause.insert(id.to_owned());
        }
    }

    /// Configures `unpause_container` to fail for `id`.
    pub fn set_fail_unpause(&self, id: Option<&str>) {
        let mut state = self.lock();
        state.fail_unpause.clear();
        if let Some(id) = id {
            state.fail_unpause.insert(id.to_owned());
        }
    }

    /// Configures `inspect_container` to return malformed JSON bytes for `reference`.
    pub fn corrupt_container_json(&self, reference: &str) {
        let mut state = self.lock();
        if let Some(id) = resolve_container_id(&state, reference) {
            state.corrupt_inspect.insert(id);
        }
    }

    /// Configures `tag_image` to fail with `"tag refused"`.
    pub fn set_fail_tag(&self, fail: bool) {
        self.lock().fail_tag = fail;
    }

    /// Overrides the behavior of `inspect_container` until cleared with `None`.
    pub fn set_inspect_override(&self, override_mode: Option<InspectOverride>) {
        self.lock().inspect_override = override_mode;
    }

    /// Sets an offset in milliseconds applied to `FinishedAt` when `stop_container` runs.
    pub fn set_stop_finished_offset_ms(&self, offset_ms: Option<i64>) {
        self.lock().stop_finished_offset_ms = offset_ms;
    }

    /// Causes the next `count` calls whose recorded call string matches `op` to return `TimedOut`.
    pub fn fail_op_with_timeout(&self, op: impl Into<String>, count: usize) {
        self.lock().timeout_ops.insert(op.into(), count);
    }

    /// Installs an in-process hook invoked before engine operations with the call description.
    ///
    /// Returning `Some(Err(e))` aborts the operation with `e`; `None` or `Some(Ok(()))` continues.
    /// The internal state lock is NOT held when `hook` runs, so `hook` may safely call back into
    /// `MockEngine` methods (such as `tag_image`, `docker`, or synchronization primitives).
    pub fn on_call(
        &self,
        hook: impl Fn(&Self, &str) -> Option<io::Result<()>> + Send + Sync + 'static,
    ) {
        self.lock().call_hook = Some(Arc::new(hook));
    }

    /// Clears any installed [`MockEngine::on_call`] hook.
    pub fn clear_hook(&self) {
        let mut state = self.lock();
        state.call_hook = None;
        state.corrupt_inspect.clear();
    }

    /// Installs an in-process hook invoked when [`ContainerEngine::build_image`] runs.
    ///
    /// Returning `Some(res)` bypasses the default build implementation and returns `res`.
    pub fn on_build(
        &self,
        hook: impl Fn(&Self, &[String]) -> Option<io::Result<Output>> + Send + Sync + 'static,
    ) {
        self.lock().build_hook = Some(Arc::new(hook));
    }

    /// Clears any installed [`MockEngine::on_build`] hook.
    pub fn clear_build_hook(&self) {
        self.lock().build_hook = None;
    }

    /// Installs a hook invoked before `build_image` that can stream live lines via `emit`.
    pub fn on_build_stream(
        &self,
        hook: impl Fn(&Self, &[String], &mut dyn FnMut(&str)) -> Option<io::Result<Output>>
            + Send
            + Sync
            + 'static,
    ) {
        self.lock().build_stream_hook = Some(Arc::new(hook));
    }

    /// Installs an in-process hook invoked when [`ContainerEngine::compose`] runs.
    ///
    /// Returning `Some(res)` bypasses the default compose implementation and returns `res`.
    pub fn on_compose(
        &self,
        hook: impl Fn(&Self, &[String]) -> Option<io::Result<Output>> + Send + Sync + 'static,
    ) {
        self.lock().compose_hook = Some(Arc::new(hook));
    }

    /// Clears any installed [`MockEngine::on_compose`] hook.
    pub fn clear_compose_hook(&self) {
        self.lock().compose_hook = None;
    }

    /// Installs an in-process hook invoked when [`ContainerEngine::copy_from_container`] runs.
    ///
    /// Returning `Some(res)` bypasses the default copy implementation and returns `res`.
    pub fn on_copy(
        &self,
        hook: impl Fn(&Self, &str, &str) -> Option<io::Result<Vec<u8>>> + Send + Sync + 'static,
    ) {
        self.lock().copy_hook = Some(Arc::new(hook));
    }

    /// Clears any installed [`MockEngine::on_copy`] hook.
    pub fn clear_copy_hook(&self) {
        self.lock().copy_hook = None;
    }

    fn run_hook(&self, op: &str) -> io::Result<()> {
        let hook = self.lock().call_hook.clone();
        if let Some(hook) = hook {
            if let Some(res) = hook(self, op) {
                return res;
            }
        }
        Ok(())
    }

    /// Seeds wrq's unified model-check image (`ghcr.io/martynovs/wrq-model-check:<tag>`) and returns its `/opt/wrq` path.
    pub fn tla_image(&self, supervisor: Option<&Path>) -> PathBuf {
        let tag = include_str!("../../../../../docker.compose/model-check-image-tag").trim();
        self.seed_engine_image(
            &format!("ghcr.io/martynovs/wrq-model-check:{tag}"),
            supervisor,
            true,
        )
    }

    /// Seeds wrq's unified model-check image (`ghcr.io/martynovs/wrq-model-check:<tag>`) with Quint and returns its `/opt/wrq` path.
    pub fn quint_image(&self, supervisor: Option<&Path>) -> PathBuf {
        let tag = include_str!("../../../../../docker.compose/model-check-image-tag").trim();
        self.seed_engine_image(
            &format!("ghcr.io/martynovs/wrq-model-check:{tag}"),
            supervisor,
            true,
        )
    }

    fn seed_engine_image(
        &self,
        reference: &str,
        supervisor: Option<&Path>,
        quint: bool,
    ) -> PathBuf {
        let contents = self
            .root
            .path()
            .join("engine-images")
            .join(reference.replace(['/', ':'], "-"));
        install_mock_engines(&contents, supervisor, quint).expect("install mock engine image");
        self.image(reference, &contents);
        contents.join("opt/wrq")
    }

    /// Updates a container's `HostConfig.RestartPolicy` in its inspect JSON.
    pub fn set_restart_policy(&self, reference: &str, policy: serde_json::Value) {
        let mut state = self.lock();
        let Some(id) = resolve_container_id(&state, reference) else {
            return;
        };
        if let Some(bytes) = state.containers.get_mut(&id) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["HostConfig"]["RestartPolicy"] = policy;
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
    }

    /// Attaches a container to a mock network with the given DNS aliases.
    pub fn join_network(&self, reference: &str, network: &str, aliases: &[&str]) {
        let mut state = self.lock();
        let Some(id) = resolve_container_id(&state, reference) else {
            return;
        };
        if let Some(bytes) = state.containers.get_mut(&id) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["NetworkSettings"]["Networks"][network] = serde_json::json!({
                    "Aliases": aliases,
                });
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
    }

    /// Returns all recorded engine calls in order.
    #[must_use]
    pub fn calls(&self) -> Vec<String> {
        self.lock().calls.clone()
    }

    /// Executes a Docker-CLI-shaped command directly against this in-process [`MockEngine`]
    /// for concise test setup and assertions without spawning any subprocesses.
    pub fn docker(&self, args: &[&str]) -> MockReply {
        let bound = Duration::from_secs(5);
        if let Some(reply) = self.docker_container_cmd(args, bound) {
            return reply;
        }
        if let Some(reply) = self.docker_image_cmd(args, bound) {
            return reply;
        }
        if let Some(reply) = self.docker_volume_cmd(args, bound) {
            return reply;
        }
        if let Some(reply) = self.docker_network_cmd(args, bound) {
            return reply;
        }
        if let Some(reply) = self.docker_misc_cmd(args, bound) {
            return reply;
        }
        MockReply::err(format!(
            "unsupported mock docker command: {}\n",
            args.join(" ")
        ))
    }

    fn docker_container_cmd(&self, args: &[&str], bound: Duration) -> Option<MockReply> {
        Some(match args {
            ["create", rest @ ..] => self.docker_create(rest),
            ["rm", rest @ ..] | ["container", "rm", rest @ ..] => {
                for id in rest.iter().copied().filter(|a| !a.starts_with('-')) {
                    let _ = self.remove_container(id, true, false, bound);
                }
                MockReply::ok(Vec::new())
            }
            ["container", "ls", rest @ ..] => self.docker_container_ls(rest),
            ["inspect", "--format", fmt, id] | ["container", "inspect", "--format", fmt, id] => {
                self.docker_inspect_formatted(fmt, id, bound)
            }
            ["inspect", rest @ ..] | ["container", "inspect", rest @ ..] => {
                self.docker_inspect_containers(rest, bound)
            }
            ["cp", src, dst] => self.docker_cp(src, dst),
            ["kill", rest @ ..] => self.docker_kill(rest),
            ["exec", container, rest @ ..] => self.docker_exec(container, rest),
            ["start", id] => self.docker_start(id),
            ["wait", containers @ ..] => self.docker_wait(containers),
            ["stop", rest @ ..] => self.docker_stop(rest, bound),
            ["ps", rest @ ..] => self.docker_ps(rest),
            ["pause", id] => unit_reply(self.pause_container(id, bound)),
            ["unpause", id] => unit_reply(self.unpause_container(id, bound)),
            ["commit", container] => self.docker_commit(container),
            _ => return None,
        })
    }

    fn docker_image_cmd(&self, args: &[&str], bound: Duration) -> Option<MockReply> {
        Some(match args {
            ["image", "inspect", "--format", "{{.Id}}", rest @ ..] => {
                self.docker_image_inspect_ids(rest, bound)
            }
            ["image", "inspect", rest @ ..] => self.docker_image_inspect_json(rest, bound),
            ["image", "rm", rest @ ..] => {
                for id in rest.iter().copied().filter(|a| !a.starts_with('-')) {
                    let _ = self.delete_image(id, bound);
                }
                MockReply::ok(Vec::new())
            }
            ["image", "ls", rest @ ..] => self.docker_image_ls(rest, bound),
            ["tag", source, target] => unit_reply(self.tag_image(source, target, bound)),
            _ => return None,
        })
    }

    fn docker_volume_cmd(&self, args: &[&str], bound: Duration) -> Option<MockReply> {
        Some(match args {
            ["volume", "create", rest @ ..] => self.docker_volume_create(rest, bound),
            ["volume", "inspect", name] => match self.inspect_volume(name, bound) {
                Ok(Some(val)) => MockReply::ok(serde_json::to_vec(&vec![val]).unwrap_or_default()),
                _ => MockReply::err(format!("no such volume: {name}\n")),
            },
            ["volume", "rm", rest @ ..] => {
                for name in rest.iter().copied().filter(|a| !a.starts_with('-')) {
                    let _ = self.remove_volume(name, true, bound);
                }
                MockReply::ok(Vec::new())
            }
            ["volume", "ls", rest @ ..] => self.docker_volume_ls(rest, bound),
            _ => return None,
        })
    }

    fn docker_network_cmd(&self, args: &[&str], bound: Duration) -> Option<MockReply> {
        Some(match args {
            ["network", "create", rest @ ..] => self.docker_network_create(rest),
            ["network", "inspect", rest @ ..] => self.docker_network_inspect(rest),
            ["network", "rm", rest @ ..] => {
                for id in rest.iter().copied().filter(|a| !a.starts_with('-')) {
                    let _ = self.remove_network(id, bound);
                }
                MockReply::ok(Vec::new())
            }
            ["network", "ls", rest @ ..] => self.docker_network_ls(rest, bound),
            _ => return None,
        })
    }

    fn docker_misc_cmd(&self, args: &[&str], bound: Duration) -> Option<MockReply> {
        Some(match args {
            ["info", "--format", "{{json .}}"] => match self.daemon_info(bound) {
                Ok(val) => MockReply::ok(format!("{val}\n")),
                Err(err) => MockReply::err(format!("{err}\n")),
            },
            ["info", "--format", "{{.DockerRootDir}}"] => match self.daemon_info(bound) {
                Ok(val) => MockReply::ok(
                    format!(
                        "{}\n",
                        val.get("DockerRootDir")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                    )
                    .into_bytes(),
                ),
                Err(err) => MockReply::err(format!("{err}\n")),
            },
            ["update", "--cpuset-cpus", cpuset, id] => {
                unit_reply(self.update_cpuset(id, cpuset, bound))
            }
            ["update", "--cpuset-cpus", cpuset, "--cpus", cpus, id] => {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "test CPU values are small positive numbers"
                )]
                let nano = (cpus.parse::<f64>().unwrap_or(0.0) * 1_000_000_000.0) as u64;
                unit_reply(self.update_resources(id, cpuset, nano, bound))
            }
            ["build", ..] => {
                let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
                output_reply(self.build_image(&owned, &[], bound))
            }
            ["compose", ..] => {
                let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
                output_reply(self.compose(&owned, &[], bound))
            }
            _ => return None,
        })
    }

    fn docker_create(&self, rest: &[&str]) -> MockReply {
        let parsed = parse_create_args(rest);
        let image_ref = parsed.image_ref.as_str();
        let mut state = self.lock();
        state.next_seq += 1;
        let seq = state.next_seq;
        let cname = parsed.name.unwrap_or_else(|| format!("mock-ctr-{seq}"));
        let id = synthetic_digest(&format!("{cname}-{seq}"))
            .trim_start_matches("sha256:")
            .to_owned();
        let image_id = resolve_image_key(&state, image_ref)
            .and_then(|k| {
                state
                    .images
                    .get(&k)
                    .and_then(|img| img.get("Id"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| image_ref.to_owned());
        let dir = self.root.path().join("containers").join(&id);
        let _ = fs::create_dir_all(dir.join("job/state"));
        let created_ts = now_rfc3339();
        let inspect = serde_json::json!({
            "Id": id,
            "Name": format!("/{cname}"),
            "Created": created_ts,
            "Image": image_id,
            "Mounts": parsed.mounts,
            "Config": {
                "Image": image_ref,
                "Labels": parsed.labels,
                "WorkingDir": "",
            },
            "HostConfig": {
                "CpusetCpus": "",
                "NanoCpus": 0,
                "RestartPolicy": { "Name": "no", "MaximumRetryCount": 0 },
            },
            "State": {
                "Status": "running",
                "Running": true,
                "Paused": false,
                "OOMKilled": false,
                "ExitCode": 0,
                "Error": "",
                "StartedAt": "2026-01-01T00:00:00Z",
                "FinishedAt": "",
            },
            "NetworkSettings": { "Networks": parsed.networks },
        });
        ensure_mount_volumes(&mut state, &parsed.mounts, &created_ts);
        state
            .containers
            .insert(id.clone(), serde_json::to_vec(&inspect).unwrap());
        state.container_dirs.insert(id.clone(), dir);
        state.exit_codes.insert(id.clone(), 0);
        MockReply::ok(format!("{id}\n"))
    }

    fn docker_container_ls(&self, rest: &[&str]) -> MockReply {
        let all = rest.contains(&"-a") || rest.contains(&"--all");
        let (label_filters, id_filters, format) = parse_container_ls_args(rest);
        let state = self.lock();
        let mut rows = Vec::new();
        for (cid, bytes) in &state.containers {
            let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
                continue;
            };
            let running = val
                .pointer("/State/Running")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if !all && !running {
                continue;
            }
            if !id_filters.is_empty()
                && !id_filters
                    .iter()
                    .any(|f| cid == f || cid.starts_with(f.as_str()))
            {
                continue;
            }
            let labels = val
                .pointer("/Config/Labels")
                .and_then(serde_json::Value::as_object);
            if !matches_label_filters(labels, &label_filters) {
                continue;
            }
            if format == Some("{{.Names}}") {
                let name = val
                    .get("Name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(cid.as_str())
                    .trim_start_matches('/');
                rows.push(name.to_owned());
            } else {
                rows.push(cid.clone());
            }
        }
        lines_reply(&rows)
    }

    fn docker_inspect_formatted(&self, fmt: &str, id: &str, bound: Duration) -> MockReply {
        match self.inspect_container(id, bound) {
            Ok(Some(bytes)) => {
                let val: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
                let out = format_container_inspect(fmt, &val, &bytes);
                MockReply::ok(format!("{out}\n").into_bytes())
            }
            Ok(None) => MockReply::err(format!("No such container: {id}\n")),
            Err(err) => MockReply::err(format!("{err}\n")),
        }
    }

    fn docker_inspect_containers(&self, rest: &[&str], bound: Duration) -> MockReply {
        let mut out = Vec::new();
        for id in rest.iter().copied().filter(|a| !a.starts_with('-')) {
            match self.inspect_container(id, bound) {
                Ok(Some(bytes)) => {
                    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        out.push(val);
                    }
                }
                _ => return MockReply::err(format!("No such container: {id}\n")),
            }
        }
        MockReply::ok(serde_json::to_vec(&out).unwrap_or_default())
    }

    fn docker_image_inspect_ids(&self, rest: &[&str], bound: Duration) -> MockReply {
        let mut lines = Vec::new();
        for reference in rest {
            match self.inspect_image(reference, bound) {
                Ok(Some(val)) => {
                    if let Some(id) = val.get("Id").and_then(serde_json::Value::as_str) {
                        lines.push(id.to_owned());
                    }
                }
                _ => return MockReply::err(format!("No such image: {reference}\n")),
            }
        }
        MockReply::ok(format!("{}\n", lines.join("\n")))
    }

    fn docker_image_inspect_json(&self, rest: &[&str], bound: Duration) -> MockReply {
        let mut out = Vec::new();
        for reference in rest.iter().copied().filter(|a| !a.starts_with('-')) {
            match self.inspect_image(reference, bound) {
                Ok(Some(val)) => out.push(val),
                _ => return MockReply::err(format!("No such image: {reference}\n")),
            }
        }
        MockReply::ok(serde_json::to_vec(&out).unwrap_or_default())
    }

    fn docker_image_ls(&self, rest: &[&str], bound: Duration) -> MockReply {
        let mut filter_ref: Option<&str> = None;
        let mut i = 0;
        while i < rest.len() {
            if rest[i] == "--filter" || rest[i] == "--format" {
                i += 2;
            } else if rest[i].starts_with('-') {
                i += 1;
            } else {
                filter_ref = Some(rest[i]);
                i += 1;
            }
        }
        let ids: Vec<String> = self
            .list_images(bound)
            .unwrap_or_default()
            .into_iter()
            .filter(|v| image_matches_ref(v, filter_ref))
            .filter_map(|v| {
                v.get("Id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        lines_reply(&ids)
    }

    fn container_root_dir(&self, container: &str) -> Result<PathBuf, MockReply> {
        let state = self.lock();
        let Some(cid) = resolve_container_id(&state, container) else {
            return Err(MockReply::err(format!("No such container: {container}\n")));
        };
        state
            .container_dirs
            .get(&cid)
            .cloned()
            .ok_or_else(|| MockReply::err(format!("No root for container: {container}\n")))
    }

    fn docker_cp(&self, src: &str, dst: &str) -> MockReply {
        if let Some((container, rel)) = src.split_once(':') {
            return self.docker_cp_from(container, rel, dst);
        }
        let Some((container, rel)) = dst.split_once(':') else {
            return MockReply::err(format!("unsupported mock cp: {src} -> {dst}\n"));
        };
        self.docker_cp_to(src, container, rel)
    }

    fn docker_cp_from(&self, container: &str, rel: &str, dst: &str) -> MockReply {
        let root = match self.container_root_dir(container) {
            Ok(r) => r,
            Err(reply) => return reply,
        };
        let source = root.join(rel.trim_start_matches('/'));
        if !source.exists() {
            return MockReply::err(format!(
                "Could not find the file {rel} in container {container}\n"
            ));
        }
        copy_file_to_path(&source, dst)
    }

    fn docker_cp_to(&self, src: &str, container: &str, rel: &str) -> MockReply {
        let root = match self.container_root_dir(container) {
            Ok(r) => r,
            Err(reply) => return reply,
        };
        let target = root.join(rel.trim_start_matches('/'));
        let src_path = Path::new(src);
        if src_path.is_dir() {
            return unit_reply(copy_dir_rec(src_path, &target));
        }
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        match fs::copy(src_path, &target) {
            Ok(_) => MockReply::ok(Vec::new()),
            Err(err) => MockReply::err(format!("{err}\n")),
        }
    }

    fn docker_kill(&self, rest: &[&str]) -> MockReply {
        let Some(container) = rest.last() else {
            return MockReply::err("missing container id\n");
        };
        let mut state = self.lock();
        let Some(cid) = resolve_container_id(&state, container) else {
            return MockReply::err(format!("No such container: {container}\n"));
        };
        if let Some(pid) = state.container_pids.remove(&cid) {
            let _ = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if let Some(bytes) = state.containers.get_mut(&cid) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Status"] = serde_json::json!("exited");
                val["State"]["Running"] = serde_json::json!(false);
                val["State"]["ExitCode"] = serde_json::json!(137);
                val["State"]["FinishedAt"] = serde_json::json!(now_rfc3339());
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        state.exit_codes.insert(cid, 137);
        MockReply::ok(Vec::new())
    }

    fn docker_exec(&self, container: &str, rest: &[&str]) -> MockReply {
        let (mounts, cdir, ctr_envs) = match self.exec_container_context(container) {
            Ok(ctx) => ctx,
            Err(reply) => return reply,
        };
        if let ["sh", "-c", script] = rest {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]).envs(ctr_envs);
            if let Some(dir) = &cdir {
                cmd.current_dir(dir);
            }
            return output_reply(cmd.output());
        }
        if let Some(target) = rest.last() {
            if rest.first() == Some(&"cat") {
                return exec_cat(cdir.as_deref(), target);
            }
            if rest.first() == Some(&"touch") {
                return exec_touch(&mounts, cdir.as_deref(), target);
            }
        }
        if rest.first() == Some(&"echo") {
            return MockReply::ok(format!("{}\n", rest[1..].join(" ")).into_bytes());
        }
        MockReply::ok(Vec::new())
    }

    fn exec_container_context(
        &self,
        container: &str,
    ) -> Result<
        (
            Vec<serde_json::Value>,
            Option<PathBuf>,
            Vec<(String, String)>,
        ),
        MockReply,
    > {
        let state = self.lock();
        let Some(cid) = resolve_container_id(&state, container) else {
            return Err(MockReply::err(format!("No such container: {container}\n")));
        };
        let val = state
            .containers
            .get(&cid)
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok());
        let mounts = val
            .as_ref()
            .and_then(|v| {
                v.get("Mounts")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
            })
            .unwrap_or_default();
        let ctr_envs = val
            .as_ref()
            .and_then(|v| {
                v.pointer("/Config/Env")
                    .and_then(serde_json::Value::as_array)
            })
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter_map(|s| s.split_once('='))
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        let cdir = state.container_dirs.get(&cid).cloned();
        Ok((mounts, cdir, ctr_envs))
    }

    fn docker_start(&self, id: &str) -> MockReply {
        let mut state = self.lock();
        let Some(resolved) = resolve_container_id(&state, id) else {
            return MockReply::err(format!("No such container: {id}\n"));
        };
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Running"] = serde_json::json!(true);
                val["State"]["Status"] = serde_json::json!("running");
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        MockReply::ok(format!("{resolved}\n"))
    }

    fn docker_wait(&self, containers: &[&str]) -> MockReply {
        let mut out = String::new();
        for container in containers {
            let fut = self.wait_container(container);
            match crate::block_on_io(fut) {
                Ok(code) => {
                    out.push_str(&code.to_string());
                    out.push('\n');
                }
                Err(err) => return MockReply::err(format!("{err}\n")),
            }
        }
        MockReply::ok(out.into_bytes())
    }

    fn docker_stop(&self, rest: &[&str], bound: Duration) -> MockReply {
        let mut timeout = None;
        let mut ids = Vec::new();
        let mut i = 0;
        while i < rest.len() {
            if (rest[i] == "-t" || rest[i] == "--time") && i + 1 < rest.len() {
                timeout = rest[i + 1].parse::<u64>().ok();
                i += 2;
            } else {
                ids.push(rest[i]);
                i += 1;
            }
        }
        for id in ids {
            if let Err(err) = self.stop_container(id, timeout, bound) {
                return MockReply::err(format!("{err}\n"));
            }
        }
        MockReply::ok(Vec::new())
    }

    fn docker_ps(&self, rest: &[&str]) -> MockReply {
        let all = rest.contains(&"-a") || rest.contains(&"--all");
        let label_filters = parse_label_filters_from_args(rest);
        let state = self.lock();
        let mut ids = Vec::new();
        for (cid, bytes) in &state.containers {
            let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
                continue;
            };
            let running = val
                .pointer("/State/Running")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if !all && !running {
                continue;
            }
            let labels = val
                .pointer("/Config/Labels")
                .and_then(serde_json::Value::as_object);
            if matches_label_filters(labels, &label_filters) {
                ids.push(cid.clone());
            }
        }
        lines_reply(&ids)
    }

    fn docker_commit(&self, container: &str) -> MockReply {
        let mut state = self.lock();
        let (parent, labels) = resolve_container_id(&state, container)
            .and_then(|cid| state.containers.get(&cid))
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
            .map(|val| {
                let parent = val
                    .get("Image")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let labels = val
                    .pointer("/Config/Labels")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                (parent, labels)
            })
            .unwrap_or_else(|| (String::new(), serde_json::json!({})));
        state.next_seq += 1;
        let id = synthetic_digest(&format!("commit:{container}:{}", state.next_seq));
        let inspect = serde_json::json!({
            "Id": id,
            "Parent": parent,
            "RepoTags": [],
            "RepoDigests": [],
            "Size": 1024,
            "Created": "2026-01-01T00:00:00Z",
            "Config": { "Labels": labels },
            "Labels": labels,
        });
        state.images.insert(id.clone(), inspect);
        MockReply::ok(format!("{id}\n"))
    }

    fn docker_volume_create(&self, rest: &[&str], bound: Duration) -> MockReply {
        let (name, labels) = parse_name_and_labels(rest);
        match self.create_volume(&name, &labels, bound) {
            Ok(_) => MockReply::ok(format!("{name}\n")),
            Err(err) => MockReply::err(format!("{err}\n")),
        }
    }

    fn docker_volume_ls(&self, rest: &[&str], bound: Duration) -> MockReply {
        let label_filters = parse_label_filters_from_args(rest);
        let names: Vec<String> = self
            .list_volumes(bound)
            .unwrap_or_default()
            .into_iter()
            .filter(|v| {
                let labels = v.get("Labels").and_then(serde_json::Value::as_object);
                matches_label_filters(labels, &label_filters)
            })
            .filter_map(|v| {
                v.get("Name")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        lines_reply(&names)
    }

    fn docker_network_create(&self, rest: &[&str]) -> MockReply {
        let (name, label_map) = parse_name_and_labels(rest);
        let labels: serde_json::Map<String, serde_json::Value> = label_map
            .into_iter()
            .map(|(k, v)| (k, serde_json::Value::String(v)))
            .collect();
        let id = synthetic_digest(&format!("net:{name}"))
            .trim_start_matches("sha256:")
            .to_owned();
        self.insert_network(
            id.clone(),
            serde_json::json!({ "Id": id, "Name": name, "Labels": labels }),
        );
        MockReply::ok(format!("{id}\n"))
    }

    fn docker_network_inspect(&self, rest: &[&str]) -> MockReply {
        let state = self.lock();
        let mut found = Vec::new();
        for target in rest.iter().copied().filter(|a| !a.starts_with('-')) {
            if let Some(val) = state.networks.values().find(|n| {
                n.get("Id").and_then(serde_json::Value::as_str) == Some(target)
                    || n.get("Name").and_then(serde_json::Value::as_str) == Some(target)
            }) {
                found.push(val.clone());
            } else {
                return MockReply::err(format!("No such network: {target}\n"));
            }
        }
        MockReply::ok(serde_json::to_vec(&found).unwrap_or_default())
    }

    fn docker_network_ls(&self, rest: &[&str], bound: Duration) -> MockReply {
        let label_filters = parse_label_filters_from_args(rest);
        let format_name = rest
            .windows(2)
            .any(|w| w[0] == "--format" && w[1].contains(".Name"));
        let key = if format_name { "Name" } else { "Id" };
        let ids: Vec<String> = self
            .list_networks(bound)
            .unwrap_or_default()
            .into_iter()
            .filter(|v| {
                let labels = v.get("Labels").and_then(serde_json::Value::as_object);
                matches_label_filters(labels, &label_filters)
            })
            .filter_map(|v| {
                v.get(key)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        lines_reply(&ids)
    }
}

struct ParsedCreateArgs {
    name: Option<String>,
    labels: serde_json::Map<String, serde_json::Value>,
    mounts: Vec<serde_json::Value>,
    networks: serde_json::Map<String, serde_json::Value>,
    image_ref: String,
}

fn parse_create_args(rest: &[&str]) -> ParsedCreateArgs {
    let mut name = None;
    let mut labels = serde_json::Map::new();
    let mut mounts = Vec::new();
    let mut networks = serde_json::Map::new();
    let mut positional = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            "--name" if i + 1 < rest.len() => {
                name = Some(rest[i + 1].to_owned());
                i += 2;
            }
            "--network" if i + 1 < rest.len() => {
                networks.insert(rest[i + 1].to_owned(), serde_json::json!({}));
                i += 2;
            }
            "--label" | "-l" if i + 1 < rest.len() => {
                if let Some((k, v)) = rest[i + 1].split_once('=') {
                    labels.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                }
                i += 2;
            }
            "-v" | "--volume" if i + 1 < rest.len() => {
                if let Some(m) = parse_volume_flag(rest[i + 1]) {
                    mounts.push(m);
                }
                i += 2;
            }
            arg if arg.starts_with('-') => i += 1,
            arg => {
                positional.push(arg);
                i += 1;
            }
        }
    }
    let image_ref = positional
        .first()
        .copied()
        .unwrap_or("alpine:latest")
        .to_owned();
    ParsedCreateArgs {
        name,
        labels,
        mounts,
        networks,
        image_ref,
    }
}

fn parse_volume_flag(spec: &str) -> Option<serde_json::Value> {
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.len() < 2 {
        return None;
    }
    if !parts[0].starts_with('/') && !parts[0].starts_with('.') {
        Some(serde_json::json!({
            "Type": "volume",
            "Name": parts[0],
            "Destination": parts[1],
        }))
    } else {
        Some(serde_json::json!({
            "Type": "bind",
            "Source": parts[0],
            "Destination": parts[1],
        }))
    }
}

fn ensure_mount_volumes(
    state: &mut MockEngineState,
    mounts: &[serde_json::Value],
    created_ts: &str,
) {
    for mount in mounts {
        if mount.get("Type").and_then(serde_json::Value::as_str) != Some("volume") {
            continue;
        }
        if let Some(vname) = mount.get("Name").and_then(serde_json::Value::as_str) {
            state.volumes.entry(vname.to_owned()).or_insert_with(|| {
                serde_json::json!({
                    "Name": vname,
                    "Labels": {},
                    "CreatedAt": created_ts,
                })
            });
        }
    }
}

fn now_rfc3339() -> String {
    let now_ms = i64::try_from(crate::clock::now_ms()).unwrap_or(i64::MAX);
    chrono::DateTime::from_timestamp_millis(now_ms)
        .map_or_else(|| "2026-01-01T00:00:00Z".to_owned(), |dt| dt.to_rfc3339())
}

fn parse_label_filter(expr: &str) -> (String, Option<String>) {
    if let Some((k, v)) = expr.split_once('=') {
        (k.to_owned(), Some(v.to_owned()))
    } else {
        (expr.to_owned(), None)
    }
}

fn parse_label_filters_from_args(rest: &[&str]) -> Vec<(String, Option<String>)> {
    let mut filters = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--filter" && i + 1 < rest.len() {
            if let Some(expr) = rest[i + 1].strip_prefix("label=") {
                filters.push(parse_label_filter(expr));
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    filters
}

fn parse_container_ls_args<'a>(
    rest: &[&'a str],
) -> (Vec<(String, Option<String>)>, Vec<String>, Option<&'a str>) {
    let mut label_filters = Vec::new();
    let mut id_filters = Vec::new();
    let mut format = None;
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--filter" && i + 1 < rest.len() {
            if let Some(expr) = rest[i + 1].strip_prefix("label=") {
                label_filters.push(parse_label_filter(expr));
            } else if let Some(id) = rest[i + 1].strip_prefix("id=") {
                id_filters.push(id.to_owned());
            }
            i += 2;
        } else if rest[i] == "--format" && i + 1 < rest.len() {
            format = Some(rest[i + 1]);
            i += 2;
        } else {
            i += 1;
        }
    }
    (label_filters, id_filters, format)
}

fn matches_label_filters(
    labels: Option<&serde_json::Map<String, serde_json::Value>>,
    filters: &[(String, Option<String>)],
) -> bool {
    filters.iter().all(|(k, v)| match (labels, v) {
        (Some(map), Some(expected)) => {
            map.get(k).and_then(serde_json::Value::as_str) == Some(expected.as_str())
        }
        (Some(map), None) => map.contains_key(k),
        _ => false,
    })
}

fn parse_name_and_labels(rest: &[&str]) -> (String, BTreeMap<String, String>) {
    let mut labels = BTreeMap::new();
    let mut name = String::new();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--label" && i + 1 < rest.len() {
            if let Some((k, v)) = rest[i + 1].split_once('=') {
                labels.insert(k.to_owned(), v.to_owned());
            }
            i += 2;
        } else if !rest[i].starts_with('-') {
            name = rest[i].to_owned();
            i += 1;
        } else {
            i += 1;
        }
    }
    (name, labels)
}

fn format_container_inspect(fmt: &str, val: &serde_json::Value, raw: &[u8]) -> String {
    match fmt {
        "{{.Image}}" => val
            .get("Image")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "{{.HostConfig.CpusetCpus}}" => val
            .pointer("/HostConfig/CpusetCpus")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "{{.State.Status}}" => val
            .pointer("/State/Status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "{{.State.Running}}" => val
            .pointer("/State/Running")
            .and_then(serde_json::Value::as_bool)
            .map_or("false", |b| if b { "true" } else { "false" })
            .to_owned(),
        other => {
            if let Some(key) = other
                .strip_prefix("{{index .Config.Labels \"")
                .and_then(|s| s.strip_suffix("\"}}"))
            {
                val.pointer("/Config/Labels")
                    .and_then(|l| l.get(key))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            } else {
                String::from_utf8_lossy(raw).into_owned()
            }
        }
    }
}

fn image_matches_ref(v: &serde_json::Value, filter_ref: Option<&str>) -> bool {
    let Some(target) = filter_ref else {
        return true;
    };
    let with_latest = if target.contains(':') {
        target.to_owned()
    } else {
        format!("{target}:latest")
    };
    v.get("Id").and_then(serde_json::Value::as_str) == Some(target)
        || v.get("RepoTags")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|tags| {
                tags.iter()
                    .any(|t| t.as_str() == Some(target) || t.as_str() == Some(with_latest.as_str()))
            })
}

fn copy_file_to_path(source: &Path, dst: &str) -> MockReply {
    let target = Path::new(dst);
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match fs::copy(source, target) {
        Ok(_) => MockReply::ok(Vec::new()),
        Err(err) => MockReply::err(format!("{err}\n")),
    }
}

fn copy_dir_rec(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir_rec(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

fn exec_cat(cdir: Option<&Path>, target: &str) -> MockReply {
    if let Some(dir) = cdir {
        let host_path = dir.join(target.trim_start_matches('/'));
        if let Ok(bytes) = fs::read(&host_path) {
            return MockReply::ok(bytes);
        }
    }
    MockReply::err(format!("cat: {target}: No such file or directory\n"))
}

fn exec_touch(mounts: &[serde_json::Value], cdir: Option<&Path>, target: &str) -> MockReply {
    for m in mounts {
        let dst = m
            .get("Destination")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let rw = m
            .get("RW")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        if !rw && !dst.is_empty() && target.starts_with(dst) {
            return MockReply::err("Read-only file system\n");
        }
    }
    if let Some(dir) = cdir {
        let file = dir.join(target.trim_start_matches('/'));
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(file, b"");
    }
    MockReply::ok(Vec::new())
}

fn lines_reply(lines: &[String]) -> MockReply {
    MockReply::ok(if lines.is_empty() {
        Vec::new()
    } else {
        format!("{}\n", lines.join("\n")).into_bytes()
    })
}

fn unit_reply(res: io::Result<()>) -> MockReply {
    match res {
        Ok(()) => MockReply::ok(Vec::new()),
        Err(err) => MockReply::err(format!("{err}\n")),
    }
}

fn output_reply(res: io::Result<std::process::Output>) -> MockReply {
    match res {
        Ok(out) => MockReply {
            code: out.status.code().unwrap_or(1),
            stdout: out.stdout,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        Err(err) => MockReply::err(format!("{err}\n")),
    }
}

fn resolve_image_key(state: &MockEngineState, reference: &str) -> Option<String> {
    if state.images.contains_key(reference) {
        return Some(reference.to_owned());
    }
    state
        .images
        .iter()
        .find(|(_, img)| {
            img.get("Id").and_then(serde_json::Value::as_str) == Some(reference)
                || img
                    .get("RepoTags")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(reference)))
        })
        .map(|(k, _)| k.clone())
}

fn synthetic_digest(seed: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(7 + 64);
    hex.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn resolve_container_id(state: &MockEngineState, reference: &str) -> Option<String> {
    if state.containers.contains_key(reference) {
        return Some(reference.to_owned());
    }
    state.containers.iter().find_map(|(id, bytes)| {
        let val = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
        let name = val.get("Name").and_then(serde_json::Value::as_str)?;
        let trimmed = name.strip_prefix('/').unwrap_or(name);
        (trimmed == reference || name == reference).then(|| id.clone())
    })
}

fn frame_log(stream: u8, bytes: &[u8]) -> Vec<u8> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(8 + bytes.len());
    out.push(stream);
    out.extend_from_slice(&[0, 0, 0]);
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    out
}

fn copy_dir_all(src: &Path, dst: &Path) {
    let Ok(entries) = fs::read_dir(src) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            let _ = fs::create_dir_all(&target);
            copy_dir_all(&path, &target);
        } else {
            let _ = fs::copy(&path, &target);
        }
    }
}

fn interpolate_env(input: &str, envs: &BTreeMap<String, String>) -> io::Result<String> {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'$' {
            out.push('$');
            i += 2;
        } else if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(end) = input[i + 2..].find('}') {
                let expr = &input[i + 2..i + 2 + end];
                let val = if let Some((var, default)) = expr.split_once(":-") {
                    envs.get(var)
                        .filter(|v| !v.is_empty())
                        .map_or(default, String::as_str)
                } else if let Some((var, msg)) = expr.split_once(":?") {
                    if let Some(v) = envs.get(var).filter(|v| !v.is_empty()) {
                        v.as_str()
                    } else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("required variable {var} is missing a value: {msg}"),
                        ));
                    }
                } else if let Some((var, msg)) = expr.split_once('?') {
                    if let Some(v) = envs.get(var) {
                        v.as_str()
                    } else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("required variable {var} is missing a value: {msg}"),
                        ));
                    }
                } else if let Some((var, default)) = expr.split_once('-') {
                    envs.get(var).map_or(default, String::as_str)
                } else {
                    envs.get(expr).map_or("", String::as_str)
                };
                out.push_str(val);
                i += 2 + end + 1;
                continue;
            }
            out.push('$');
            i += 1;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Ok(out)
}

fn interpolate_yaml(
    value: &mut serde_json::Value,
    envs: &BTreeMap<String, String>,
) -> io::Result<()> {
    match value {
        serde_json::Value::String(s) => *s = interpolate_env(s, envs)?,
        serde_json::Value::Array(items) => {
            for item in items {
                interpolate_yaml(item, envs)?;
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values_mut() {
                interpolate_yaml(val, envs)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn merge_json(base: &mut serde_json::Value, overlay: serde_json::Value) {
    match (base, overlay) {
        (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
            for (k, v) in b {
                if v.as_str() == Some("__wrq_compose_reset__") {
                    a.remove(&k);
                    continue;
                }
                if let Some(inner) = v
                    .as_object()
                    .and_then(|m| m.get("__wrq_compose_override__"))
                    .cloned()
                {
                    a.insert(k, strip_compose_tags(inner));
                    continue;
                }
                if matches!(k.as_str(), "logging" | "driver_opts") {
                    a.insert(k, strip_compose_tags(v));
                    continue;
                }
                if k == "volumes" {
                    if let (Some(serde_json::Value::Array(dst)), serde_json::Value::Array(src)) =
                        (a.get_mut(&k), &v)
                    {
                        dst.extend(src.iter().cloned().map(strip_compose_tags));
                        continue;
                    }
                }
                match a.get_mut(&k) {
                    Some(existing) => merge_json(existing, v),
                    None => {
                        a.insert(k, strip_compose_tags(v));
                    }
                }
            }
        }
        (slot, val) => *slot = strip_compose_tags(val),
    }
}

fn strip_compose_tags(val: serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::Object(mut map) => {
            if let Some(inner) = map.remove("__wrq_compose_override__") {
                return strip_compose_tags(inner);
            }
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if v.as_str() == Some("__wrq_compose_reset__") {
                    continue;
                }
                out.insert(k, strip_compose_tags(v));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.into_iter().map(strip_compose_tags).collect())
        }
        other => other,
    }
}

fn ok_output(stdout: Vec<u8>) -> Output {
    Output {
        status: ExitStatus::default(),
        stdout,
        stderr: Vec::new(),
    }
}

fn err_output(stderr: impl Into<Vec<u8>>) -> Output {
    #[cfg(unix)]
    let status = std::os::unix::process::ExitStatusExt::from_raw(1 << 8);
    #[cfg(not(unix))]
    let status = ExitStatus::default();
    Output {
        status,
        stdout: Vec::new(),
        stderr: stderr.into(),
    }
}

fn yaml_to_json(val: serde_norway::Value) -> serde_json::Value {
    match val {
        serde_norway::Value::Null => serde_json::Value::Null,
        serde_norway::Value::Bool(b) => serde_json::Value::Bool(b),
        serde_norway::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                serde_json::json!(i)
            } else if let Some(u) = n.as_u64() {
                serde_json::json!(u)
            } else if let Some(f) = n.as_f64() {
                serde_json::json!(f)
            } else {
                serde_json::Value::Null
            }
        }
        serde_norway::Value::String(s) => serde_json::Value::String(s),
        serde_norway::Value::Sequence(seq) => {
            serde_json::Value::Array(seq.into_iter().map(yaml_to_json).collect())
        }
        serde_norway::Value::Mapping(map) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in map {
                let key = match k {
                    serde_norway::Value::String(s) => s,
                    other => serde_norway::to_string(&other)
                        .unwrap_or_default()
                        .trim()
                        .to_owned(),
                };
                obj.insert(key, yaml_to_json(v));
            }
            serde_json::Value::Object(obj)
        }
        serde_norway::Value::Tagged(tagged) => {
            if tagged.tag == "!reset" {
                serde_json::Value::String("__wrq_compose_reset__".to_owned())
            } else if tagged.tag == "!override" {
                serde_json::json!({ "__wrq_compose_override__": yaml_to_json(tagged.value) })
            } else {
                yaml_to_json(tagged.value)
            }
        }
    }
}

fn parse_compose_files(
    files: &[PathBuf],
    envs: &BTreeMap<String, String>,
) -> io::Result<serde_json::Value> {
    let mut merged = serde_json::json!({ "services": {} });
    for file in files {
        let text = fs::read_to_string(file)?;
        let raw: serde_norway::Value = serde_norway::from_str(&text)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        let mut doc = yaml_to_json(raw);
        if let Some(parent) = file.parent() {
            if let Some(services) = doc
                .get_mut("services")
                .and_then(serde_json::Value::as_object_mut)
            {
                let mut resolved_extends = Vec::new();
                for (name, svc) in services.iter() {
                    if let Some(ext) = svc.get("extends").and_then(serde_json::Value::as_object) {
                        if let (Some(ext_file), Some(ext_svc)) = (
                            ext.get("file").and_then(serde_json::Value::as_str),
                            ext.get("service").and_then(serde_json::Value::as_str),
                        ) {
                            let ext_path = parent.join(ext_file);
                            if let Ok(ext_text) = fs::read_to_string(&ext_path) {
                                if let Ok(ext_raw) =
                                    serde_norway::from_str::<serde_norway::Value>(&ext_text)
                                {
                                    let ext_json = yaml_to_json(ext_raw);
                                    if let Some(base_svc) = ext_json
                                        .get("services")
                                        .and_then(|s| s.get(ext_svc))
                                        .cloned()
                                    {
                                        let mut combined = base_svc;
                                        merge_json(&mut combined, svc.clone());
                                        if let Some(obj) = combined.as_object_mut() {
                                            obj.remove("extends");
                                        }
                                        resolved_extends.push((name.clone(), combined));
                                    }
                                }
                            }
                        }
                    }
                }
                for (name, combined) in resolved_extends {
                    services.insert(name, combined);
                }
            }
        }
        interpolate_yaml(&mut doc, envs)?;
        merge_json(&mut merged, doc);
    }
    Ok(merged)
}

fn extract_compose_flags(args: &[String]) -> (String, Vec<PathBuf>, Vec<String>) {
    let mut project = String::new();
    let mut project_dir: Option<PathBuf> = None;
    let mut files = Vec::new();
    let mut rest = Vec::new();
    let mut i = 0;
    while args.get(i).map(String::as_str) == Some("compose") {
        i += 1;
    }
    while i < args.len() {
        match args[i].as_str() {
            "--project-name" | "-p" if i + 1 < args.len() => {
                project.clone_from(&args[i + 1]);
                i += 2;
            }
            "--project-directory" if i + 1 < args.len() => {
                project_dir = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--env-file" | "--profile" if i + 1 < args.len() => {
                i += 2;
            }
            "--file" | "-f" if i + 1 < args.len() => {
                let p = PathBuf::from(&args[i + 1]);
                if p.is_relative() {
                    if let Some(dir) = &project_dir {
                        files.push(dir.join(p));
                    } else {
                        files.push(p);
                    }
                } else {
                    files.push(p);
                }
                i += 2;
            }
            _ => {
                rest.extend(args[i..].iter().cloned());
                break;
            }
        }
    }
    (project, files, rest)
}

fn parse_labels_from_service(
    service: &serde_json::Value,
    project: &str,
    service_name: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let mut labels = serde_json::Map::new();
    labels.insert(
        "com.docker.compose.project".to_owned(),
        serde_json::Value::String(project.to_owned()),
    );
    labels.insert(
        "com.docker.compose.service".to_owned(),
        serde_json::Value::String(service_name.to_owned()),
    );
    match service.get("labels") {
        Some(serde_json::Value::Object(map)) => {
            for (k, v) in map {
                let text = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
                labels.insert(k.clone(), serde_json::Value::String(text));
            }
        }
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                if let Some(pair) = item.as_str() {
                    if let Some((k, v)) = pair.split_once('=') {
                        labels.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                    }
                }
            }
        }
        _ => {}
    }
    labels
}

fn parse_compose_bytes(val: &serde_json::Value) -> u64 {
    if let Some(n) = val.as_u64() {
        return n;
    }
    let Some(s) = val.as_str() else {
        return 0;
    };
    let s = s.trim();
    if let Ok(n) = s.parse::<u64>() {
        return n;
    }
    let lower = s.to_ascii_lowercase();
    for (suffix, mult) in [
        ("gib", 1_u64 << 30),
        ("gb", 1_u64 << 30),
        ("g", 1_u64 << 30),
        ("mib", 1_u64 << 20),
        ("mb", 1_u64 << 20),
        ("m", 1_u64 << 20),
        ("kib", 1_u64 << 10),
        ("kb", 1_u64 << 10),
        ("k", 1_u64 << 10),
        ("b", 1),
    ] {
        if let Some(num) = lower.strip_suffix(suffix) {
            if let Ok(n) = num.trim().parse::<u64>() {
                return n.saturating_mul(mult);
            }
        }
    }
    0
}

fn parse_compose_nano_cpus(val: &serde_json::Value) -> u64 {
    if let Some(f) = val.as_f64() {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return (f * 1_000_000_000.0) as u64;
    }
    if let Some(s) = val.as_str() {
        if let Ok(f) = s.trim().parse::<f64>() {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            return (f * 1_000_000_000.0) as u64;
        }
    }
    0
}

fn extract_service_command(service: &serde_json::Value) -> Vec<String> {
    let mut out = match service.get("entrypoint") {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Some(serde_json::Value::String(s)) if !s.is_empty() => {
            vec!["sh".to_owned(), "-c".to_owned(), s.clone()]
        }
        _ => Vec::new(),
    };
    let cmd: Vec<String> = match service.get("command") {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Some(serde_json::Value::String(s)) => {
            if out.is_empty() {
                vec!["sh".to_owned(), "-c".to_owned(), s.clone()]
            } else {
                vec![s.clone()]
            }
        }
        _ => Vec::new(),
    };
    out.extend(cmd);
    if out.is_empty() {
        vec!["true".to_owned()]
    } else {
        out
    }
}

impl ContainerEngine for MockEngine {
    fn wait_container(&self, id: &str) -> EngineFuture<i64> {
        let mut state = self.lock();
        state.calls.push(format!("wait {id}"));
        let resolved = resolve_container_id(&state, id).unwrap_or_else(|| id.to_owned());
        let override_resp = state.wait_overrides.get(&resolved).cloned();
        let exit_code = state.exit_codes.get(&resolved).copied();
        let state_arc = Arc::clone(&self.state);
        drop(state);

        Box::pin(async move {
            if let Some((delay, code)) = override_resp {
                tokio::time::sleep(delay).await;
                if let Some(c) = code {
                    return Ok(c);
                }
                return Err(io::Error::other(format!("wait failed for {resolved}")));
            }
            if let Some(code) = exit_code {
                return Ok(code);
            }
            // Poll while container is running in background.
            for _ in 0..2000 {
                {
                    let guard = state_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(code) = guard.exit_codes.get(&resolved).copied() {
                        return Ok(code);
                    }
                    if !guard.containers.contains_key(&resolved) {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("no such container: {resolved}"),
                        ));
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for {resolved}"),
            ))
        })
    }

    fn inspect_container(&self, id: &str, _bound: Duration) -> io::Result<Option<Vec<u8>>> {
        self.run_hook(&format!("inspect {id}"))?;
        let mut state = self.lock();
        state.calls.push(format!("inspect {id}"));
        if let Some(mode) = state.inspect_override.clone() {
            match mode {
                InspectOverride::Error(msg) => return Err(io::Error::other(msg)),
                InspectOverride::Raw(bytes) => return Ok(Some(bytes)),
                InspectOverride::RemoveAndMiss => {
                    if let Some(resolved) = resolve_container_id(&state, id) {
                        state.containers.remove(&resolved);
                        state.exit_codes.remove(&resolved);
                        state.container_dirs.remove(&resolved);
                    }
                    return Ok(None);
                }
            }
        }
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Ok(None);
        };
        if state.corrupt_inspect.contains(&resolved) {
            return Ok(Some(b"{not-json".to_vec()));
        }
        Ok(state.containers.get(&resolved).cloned())
    }

    fn list_containers(&self, all: bool, _bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        self.run_hook(&format!("list_containers all={all}"))?;
        let mut state = self.lock();
        state.calls.push(format!("list_containers all={all}"));
        let mut out = Vec::new();
        for bytes in state.containers.values() {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                let running = val
                    .pointer("/State/Running")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                if all || running {
                    out.push(val);
                }
            }
        }
        Ok(out)
    }

    fn remove_container(
        &self,
        id: &str,
        force: bool,
        volumes: bool,
        _bound: Duration,
    ) -> io::Result<bool> {
        self.run_hook(&format!("remove_container {id}"))?;
        let mut state = self.lock();
        state
            .calls
            .push(format!("remove_container {id} force={force} v={volumes}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Ok(false);
        };
        if let Some(pid) = state.container_pids.remove(&resolved) {
            let _ = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        state.exit_codes.remove(&resolved);
        state.container_dirs.remove(&resolved);
        Ok(state.containers.remove(&resolved).is_some())
    }

    fn update_cpuset(&self, id: &str, cpuset: &str, _bound: Duration) -> io::Result<()> {
        self.run_hook(&format!("update_cpuset {id} {cpuset}"))?;
        let mut state = self.lock();
        state
            .calls
            .push(format!("update --cpuset-cpus {cpuset} {id}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {id}"),
            ));
        };
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                let exited = val
                    .pointer("/State/Status")
                    .and_then(serde_json::Value::as_str)
                    == Some("exited");
                if exited {
                    return Err(io::Error::other(format!(
                        "Cannot update container {id}: container is not running"
                    )));
                }
                val["HostConfig"]["CpusetCpus"] = serde_json::json!(cpuset);
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        Ok(())
    }

    fn update_resources(
        &self,
        id: &str,
        cpuset: &str,
        nano_cpus: u64,
        _bound: Duration,
    ) -> io::Result<()> {
        self.run_hook(&format!("update_resources {id} {cpuset}"))?;
        let mut state = self.lock();
        state.calls.push(format!(
            "update --cpuset-cpus {cpuset} --cpus {} {id}",
            nano_cpus / 1_000_000_000
        ));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {id}"),
            ));
        };
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["HostConfig"]["CpusetCpus"] = serde_json::json!(cpuset);
                val["HostConfig"]["NanoCpus"] = serde_json::json!(nano_cpus);
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        Ok(())
    }

    fn pause_container(&self, id: &str, _bound: Duration) -> io::Result<()> {
        let mut state = self.lock();
        state.calls.push(format!("pause {id}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {id}"),
            ));
        };
        if state.exit_on_pause.contains(&resolved) {
            if let Some(bytes) = state.containers.get_mut(&resolved) {
                if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                    val["State"]["Running"] = serde_json::json!(false);
                    val["State"]["Paused"] = serde_json::json!(false);
                    val["State"]["Status"] = serde_json::json!("exited");
                    if let Ok(updated) = serde_json::to_vec(&val) {
                        *bytes = updated;
                    }
                }
            }
            return Err(io::Error::other(format!(
                "container {resolved} is not running"
            )));
        }
        if state.fail_pause.contains(&resolved)
            || std::env::var("FAKE_DOCKER_FAIL_PAUSE")
                .is_ok_and(|target| !target.is_empty() && (target == resolved || target == id))
        {
            return Err(io::Error::other(format!(
                "simulated pause failure for {resolved}"
            )));
        }
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Paused"] = serde_json::json!(true);
                val["State"]["Status"] = serde_json::json!("paused");
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        if state.fail_after_pause.contains(&resolved) {
            return Err(io::Error::other(format!(
                "simulated failure after pause for {resolved}"
            )));
        }
        Ok(())
    }

    fn unpause_container(&self, id: &str, _bound: Duration) -> io::Result<()> {
        self.run_hook(&format!("unpause {id}"))?;
        let mut state = self.lock();
        state.calls.push(format!("unpause {id}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {id}"),
            ));
        };
        if state.fail_unpause.contains(&resolved) {
            return Err(io::Error::other(format!(
                "simulated unpause failure for {resolved}"
            )));
        }
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Paused"] = serde_json::json!(false);
                val["State"]["Status"] = serde_json::json!("running");
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        Ok(())
    }

    fn stop_container(
        &self,
        id: &str,
        timeout_secs: Option<u64>,
        _bound: Duration,
    ) -> io::Result<()> {
        self.run_hook(&format!("stop {id}"))?;
        let mut state = self.lock();
        match timeout_secs {
            Some(secs) => state.calls.push(format!("stop -t {secs} {id}")),
            None => state.calls.push(format!("stop {id}")),
        }
        if let Some(resolved) = resolve_container_id(&state, id) {
            let ignore_stop = std::env::var_os("FAKE_DOCKER_IGNORE_STOP").is_some();
            if let Some(pid) = state.container_pids.remove(&resolved) {
                let sig = if ignore_stop { "-9" } else { "-TERM" };
                let _ = Command::new("kill")
                    .args([sig, &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let stop_code = if ignore_stop { 137 } else { 143 };
            let finished_offset = state.stop_finished_offset_ms;
            if let Some(bytes) = state.containers.get_mut(&resolved) {
                if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                    val["State"]["Running"] = serde_json::json!(false);
                    val["State"]["Status"] = serde_json::json!("exited");
                    val["State"]["ExitCode"] = serde_json::json!(stop_code);
                    if let Some(offset_ms) = finished_offset {
                        let base_ms = i64::try_from(crate::clock::now_ms()).unwrap_or(i64::MAX);
                        let now_ms = base_ms.saturating_add(offset_ms);
                        if let Some(dt) = chrono::DateTime::from_timestamp_millis(now_ms) {
                            val["State"]["FinishedAt"] = serde_json::json!(dt.to_rfc3339());
                        }
                    }
                    if let Ok(updated) = serde_json::to_vec(&val) {
                        *bytes = updated;
                    }
                }
            }
            state.exit_codes.insert(resolved, stop_code);
        }
        Ok(())
    }

    fn dangling_image_ids(&self, _bound: Duration) -> io::Result<Vec<String>> {
        let mut state = self.lock();
        state.calls.push("images dangling".to_owned());
        let parents: BTreeSet<&str> = state
            .images
            .values()
            .filter_map(|img| img.get("Parent").and_then(serde_json::Value::as_str))
            .filter(|p| !p.is_empty())
            .collect();
        let mut out: BTreeSet<String> = state.dangling_images.clone();
        for img in state.images.values() {
            let no_tags = img
                .get("RepoTags")
                .and_then(serde_json::Value::as_array)
                .is_none_or(Vec::is_empty);
            let no_digests = img
                .get("RepoDigests")
                .and_then(serde_json::Value::as_array)
                .is_none_or(Vec::is_empty);
            if no_tags && no_digests {
                if let Some(id) = img.get("Id").and_then(serde_json::Value::as_str) {
                    if !parents.contains(id) {
                        out.insert(id.to_owned());
                    }
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    fn list_images(&self, _bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        self.run_hook("list_images")?;
        let mut state = self.lock();
        state.calls.push("list_images".to_owned());
        Ok(state.images.values().cloned().collect())
    }

    fn inspect_image(
        &self,
        reference: &str,
        _bound: Duration,
    ) -> io::Result<Option<serde_json::Value>> {
        self.run_hook(&format!("inspect_image {reference}"))?;
        let mut state = self.lock();
        let call = format!("inspect_image {reference}");
        state.calls.push(call.clone());
        if let Some(remaining) = state.timeout_ops.get_mut(&call) {
            if *remaining > 0 {
                *remaining -= 1;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "still running after 300ms",
                ));
            }
        }
        let lookup = reference
            .strip_prefix("docker.io/library/")
            .unwrap_or(reference);
        if let Some(found) = state
            .images
            .get(reference)
            .or_else(|| state.images.get(lookup))
        {
            return Ok(Some(found.clone()));
        }
        Ok(state
            .images
            .values()
            .find(|img| {
                img.get("Id").and_then(serde_json::Value::as_str) == Some(reference)
                    || img
                        .get("RepoTags")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|tags| {
                            tags.iter().any(|t| {
                                t.as_str() == Some(reference) || t.as_str() == Some(lookup)
                            })
                        })
            })
            .cloned())
    }

    fn delete_image(&self, id: &str, _bound: Duration) -> io::Result<bool> {
        self.run_hook(&format!("delete_image {id}"))?;
        let mut state = self.lock();
        state.calls.push(format!("delete_image {id}"));
        let removed_dangling = state.dangling_images.remove(id);
        let mut removed_image = false;
        // If `id` is a tag on an image that also has other tags, untag it without deleting the image.
        for img in state.images.values_mut() {
            if let Some(tags) = img
                .get_mut("RepoTags")
                .and_then(serde_json::Value::as_array_mut)
            {
                if tags.len() > 1 && tags.iter().any(|t| t.as_str() == Some(id)) {
                    tags.retain(|t| t.as_str() != Some(id));
                    return Ok(true);
                }
            }
        }
        // Deleting by image ID when referenced in multiple distinct repositories fails (matches Docker/Podman).
        let multi_tag_by_id = state.images.values().any(|img| {
            img.get("Id").and_then(serde_json::Value::as_str) == Some(id)
                && img
                    .get("RepoTags")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|tags| {
                        let repos: BTreeSet<&str> = tags
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(|t| t.split(':').next().unwrap_or(t))
                            .collect();
                        repos.len() > 1
                    })
        });
        if multi_tag_by_id {
            return Err(io::Error::other(format!(
                "unable to delete {id}: image is referenced in multiple repositories"
            )));
        }
        // Deleting an image that has dependent child images fails (matches Docker/Podman).
        let has_children = state.images.values().any(|img| {
            img.get("Parent").and_then(serde_json::Value::as_str) == Some(id)
                && img.get("Id").and_then(serde_json::Value::as_str) != Some(id)
        });
        if has_children {
            return Err(io::Error::other(format!(
                "unable to delete {id}: image has dependent child images"
            )));
        }
        if state.images.remove(id).is_some() {
            removed_image = true;
        }
        if !removed_image {
            let matching_key = state.images.iter().find_map(|(k, img)| {
                let by_id = img.get("Id").and_then(serde_json::Value::as_str) == Some(id);
                let by_tag = img
                    .get("RepoTags")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(id)));
                (by_id || by_tag).then(|| k.clone())
            });
            if let Some(key) = matching_key {
                state.images.remove(&key);
                removed_image = true;
            }
        }
        Ok(removed_dangling || removed_image)
    }

    fn tag_image(&self, source: &str, target: &str, _bound: Duration) -> io::Result<()> {
        let mut state = self.lock();
        state.calls.push(format!("tag {source} {target}"));
        if state.fail_tag {
            return Err(io::Error::other("tag refused"));
        }
        // Remove `target` from any other image first (Docker moves tags).
        for img in state.images.values_mut() {
            if let Some(tags) = img
                .get_mut("RepoTags")
                .and_then(serde_json::Value::as_array_mut)
            {
                tags.retain(|t| t.as_str() != Some(target));
            }
        }
        let matching_key = state.images.iter().find_map(|(k, img)| {
            let by_key = k == source;
            let by_id = img.get("Id").and_then(serde_json::Value::as_str) == Some(source);
            let by_tag = img
                .get("RepoTags")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(source)));
            (by_key || by_id || by_tag).then(|| k.clone())
        });
        let Some(key) = matching_key else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such image: {source}"),
            ));
        };
        if let Some(img) = state.images.get_mut(&key) {
            let tags = img["RepoTags"].as_array_mut().unwrap();
            if !tags.iter().any(|t| t.as_str() == Some(target)) {
                tags.push(serde_json::Value::String(target.to_owned()));
            }
        }
        Ok(())
    }

    fn prune_dangling_images(&self, until: &str, _bound: Duration) -> io::Result<()> {
        let mut state = self.lock();
        state
            .calls
            .push(format!("image prune --force --filter until={until}"));
        state.dangling_images.clear();
        Ok(())
    }

    fn create_volume(
        &self,
        name: &str,
        labels: &BTreeMap<String, String>,
        _bound: Duration,
    ) -> io::Result<serde_json::Value> {
        let call = format!("volume create {name}");
        self.run_hook(&call)?;
        if name.is_empty() || name.contains('/') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("volume create {name}: invalid volume name"),
            ));
        }
        let mut state = self.lock();
        state.calls.push(call.clone());
        if let Some(remaining) = state.timeout_ops.get_mut(&call) {
            if *remaining > 0 {
                *remaining -= 1;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "still running after 300ms",
                ));
            }
        }
        // Docker volume create is idempotent: an existing volume keeps its original labels.
        if let Some(existing) = state.volumes.get(name) {
            return Ok(existing.clone());
        }
        let mountpoint = self.root.path().join("volumes").join(name);
        let _ = fs::create_dir_all(&mountpoint);
        let entry = serde_json::json!({
            "Name": name,
            "Labels": labels,
            "Mountpoint": mountpoint.to_string_lossy(),
            "CreatedAt": "2026-01-01T00:00:00Z",
        });
        state.volumes.insert(name.to_owned(), entry.clone());
        Ok(entry)
    }

    fn inspect_volume(
        &self,
        name: &str,
        _bound: Duration,
    ) -> io::Result<Option<serde_json::Value>> {
        let mut state = self.lock();
        let call = format!("volume inspect {name}");
        state.calls.push(call.clone());
        if let Some(remaining) = state.timeout_ops.get_mut(&call) {
            if *remaining > 0 {
                *remaining -= 1;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "still running after 300ms",
                ));
            }
        }
        Ok(state.volumes.get(name).cloned())
    }

    fn list_volumes(&self, _bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        self.run_hook("list_volumes")?;
        let mut state = self.lock();
        state.calls.push("list_volumes".to_owned());
        Ok(state.volumes.values().cloned().collect())
    }

    fn remove_volume(&self, name: &str, force: bool, _bound: Duration) -> io::Result<bool> {
        self.run_hook(&format!("remove_volume {name}"))?;
        let mut state = self.lock();
        state
            .calls
            .push(format!("remove_volume {name} force={force}"));
        Ok(state.volumes.remove(name).is_some())
    }

    fn list_networks(&self, _bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        self.run_hook("list_networks")?;
        let mut state = self.lock();
        state.calls.push("list_networks".to_owned());
        Ok(state.networks.values().cloned().collect())
    }

    fn remove_network(&self, id: &str, _bound: Duration) -> io::Result<bool> {
        let mut state = self.lock();
        state.calls.push(format!("network rm {id}"));
        Ok(state.networks.remove(id).is_some())
    }

    fn daemon_info(&self, _bound: Duration) -> io::Result<serde_json::Value> {
        let mut state = self.lock();
        state.calls.push("daemon_info".to_owned());
        Ok(state.info.clone().unwrap_or_else(|| {
            serde_json::json!({
                "OSType": "linux",
                "Architecture": "x86_64",
                "NCPU": 8,
                "DockerRootDir": self.root.path().to_string_lossy(),
            })
        }))
    }

    fn container_logs(
        &self,
        id: &str,
        stream_param: &str,
        _since_secs: Option<u64>,
        _bound: Duration,
    ) -> io::Result<(u16, Vec<u8>)> {
        self.run_hook(&format!("logs {id} {stream_param}"))?;
        let mut state = self.lock();
        state.calls.push(format!("logs {id} {stream_param}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Ok((404, b"no such container".to_vec()));
        };
        let stream_num =
            u8::from(stream_param == "stdout") + if stream_param == "stderr" { 2 } else { 0 };
        if let Some((status, remaining)) =
            state.log_failures.get_mut(&(resolved.clone(), stream_num))
        {
            if *remaining > 0 {
                let code = *status;
                *remaining -= 1;
                return Ok((code, format!("simulated log failure {code}").into_bytes()));
            }
        }
        let body = state
            .logs
            .get(&(resolved, stream_param.to_owned()))
            .cloned()
            .unwrap_or_default();
        Ok((200, body))
    }

    fn copy_from_container(
        &self,
        container: &str,
        path: &str,
        bound: Duration,
    ) -> io::Result<Vec<u8>> {
        let started = std::time::Instant::now();
        self.run_hook(&format!("cp {container}:{path}"))?;
        if started.elapsed() > bound {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("docker cp {container}:{path} timed out"),
            ));
        }
        let copy_hook = self.lock().copy_hook.clone();
        if let Some(hook) = copy_hook {
            if let Some(res) = hook(self, container, path) {
                return res;
            }
        }
        let mut state = self.lock();
        state.calls.push(format!("cp {container}:{path}"));
        let resolved = resolve_container_id(&state, container).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {container}"),
            )
        })?;
        let root_dir = state
            .container_dirs
            .get(&resolved)
            .cloned()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no filesystem for container {resolved}"),
                )
            })?;
        let mount_path = state
            .containers
            .get(&resolved)
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
            .and_then(|v| {
                let mounts = v.get("Mounts")?.as_array()?;
                let norm = format!("/{}", path.trim_start_matches('/'));
                for m in mounts {
                    let dst = m.get("Destination")?.as_str()?;
                    let src = m.get("Source")?.as_str()?;
                    if norm == dst {
                        return Some(PathBuf::from(src));
                    }
                    let prefix = format!("{}/", dst.trim_end_matches('/'));
                    if let Some(rest) = norm.strip_prefix(&prefix) {
                        return Some(PathBuf::from(src).join(rest));
                    }
                }
                None
            });
        let image_root = state
            .containers
            .get(&resolved)
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
            .and_then(|v| {
                let img = v
                    .pointer("/Config/Image")
                    .or_else(|| v.get("Image"))
                    .and_then(serde_json::Value::as_str)?;
                resolve_image_key(&state, img)
                    .and_then(|k| state.image_dirs.get(&k).cloned())
                    .or_else(|| state.image_dirs.get(img).cloned())
            });
        drop(state);

        let rel = path.trim_start_matches('/');
        let mut host_path = root_dir.join(rel);
        if !host_path.exists() {
            if let Some(mp) = mount_path {
                if mp.exists() {
                    host_path = mp;
                }
            }
        }
        if !host_path.exists() {
            if let Some(ir) = image_root {
                let candidate = ir.join(rel);
                if candidate.exists() {
                    host_path = candidate;
                }
            }
        }
        if !host_path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("docker cp: Could not find the file {path} in container {container}"),
            ));
        }
        let mut archive = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut archive);
            builder.follow_symlinks(false);
            if host_path.is_dir() {
                let name = host_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(".");
                builder.append_dir_all(name, &host_path)?;
            } else {
                let name = host_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file");
                let mut file = fs::File::open(&host_path)?;
                builder.append_file(name, &mut file)?;
            }
            builder.finish()?;
        }
        Ok(archive)
    }

    fn copy_to_container(
        &self,
        container: &str,
        path: &str,
        tar: &[u8],
        _bound: Duration,
    ) -> io::Result<()> {
        self.run_hook(&format!("cp -> {container}:{path}"))?;
        let mut state = self.lock();
        state.calls.push(format!("cp -> {container}:{path}"));
        let resolved = resolve_container_id(&state, container).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {container}"),
            )
        })?;
        let root_dir = state
            .container_dirs
            .get(&resolved)
            .cloned()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("No such container: {container}"),
                )
            })?;
        drop(state);
        let dest = root_dir.join(path.trim_start_matches('/'));
        fs::create_dir_all(&dest)?;
        let mut archive = tar::Archive::new(io::Cursor::new(tar));
        archive.unpack(&dest)?;
        Ok(())
    }

    fn copy_host_path_to_container(
        &self,
        container: &str,
        src: &str,
        dest_path: &str,
        _bound: Duration,
    ) -> io::Result<()> {
        self.copy_host_path_inner(container, src, dest_path)
    }

    fn compose(
        &self,
        args: &[String],
        envs: &[(String, String)],
        _bound: Duration,
    ) -> io::Result<Output> {
        let call = if args.first().map(String::as_str) == Some("compose") {
            args.join(" ")
        } else {
            format!("compose {}", args.join(" "))
        };
        self.run_hook(&call)?;
        let compose_hook = self.lock().compose_hook.clone();
        if let Some(hook) = compose_hook {
            if let Some(res) = hook(self, args) {
                return res;
            }
        }
        self.lock().calls.push(call);
        let (project, files, rest) = extract_compose_flags(args);
        let env_map = compose_env_map(&files, envs, &project);
        let subcommand = rest.first().map(String::as_str).unwrap_or_default();

        match subcommand {
            "config" => compose_config(&project, &files, &env_map),
            "pull" => compose_pull(&files, &env_map),
            "create" | "up" | "start" => {
                self.compose_run(subcommand, &project, &files, args, envs, &env_map)
            }
            "down" | "rm" => Ok(self.compose_down(subcommand, &project, args)),
            "ps" => Ok(self.compose_ps(&project)),
            other => Ok(err_output(format!(
                "unsupported mock compose subcommand: {other}"
            ))),
        }
    }

    fn build_image_streaming(
        &self,
        args: &[String],
        envs: &[(String, String)],
        bound: Duration,
        on_line: &mut dyn FnMut(&str),
    ) -> io::Result<Output> {
        let hook = self.lock().build_stream_hook.clone();
        if let Some(hook) = hook {
            if let Some(res) = hook(self, args, on_line) {
                return res;
            }
        }
        self.build_image(args, envs, bound)
    }

    fn build_image(
        &self,
        args: &[String],
        _envs: &[(String, String)],
        _bound: Duration,
    ) -> io::Result<Output> {
        self.run_hook(&format!("build {}", args.join(" ")))?;
        let build_hook = self.lock().build_hook.clone();
        if let Some(hook) = build_hook {
            if let Some(res) = hook(self, args) {
                return res;
            }
        }
        let mut state = self.lock();
        state.calls.push(format!("build {}", args.join(" ")));
        let mut tag = String::new();
        let mut iidfile: Option<String> = None;
        let mut dockerfile: Option<String> = None;
        let mut labels = serde_json::Map::new();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--tag" | "-t" if i + 1 < args.len() => {
                    tag.clone_from(&args[i + 1]);
                    i += 2;
                }
                "--iidfile" if i + 1 < args.len() => {
                    iidfile = Some(args[i + 1].clone());
                    i += 2;
                }
                "--file" | "-f" if i + 1 < args.len() => {
                    dockerfile = Some(args[i + 1].clone());
                    i += 2;
                }
                "--label" if i + 1 < args.len() => {
                    if let Some((k, v)) = args[i + 1].split_once('=') {
                        labels.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                    }
                    i += 2;
                }
                _ => i += 1,
            }
        }
        if let Some(df) = &dockerfile {
            if let Ok(content) = fs::read_to_string(df) {
                if content.lines().any(|line| line.trim() == "RUN false") {
                    return Ok(err_output(
                        b"Error response from daemon: RUN false failed\n".to_vec(),
                    ));
                }
            }
        }
        let id = synthetic_digest(&format!("build:{tag}:{}", state.next_seq));
        state.next_seq += 1;
        if !tag.is_empty() {
            for img in state.images.values_mut() {
                if let Some(tags) = img
                    .get_mut("RepoTags")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    tags.retain(|t| t.as_str() != Some(tag.as_str()));
                }
            }
        }
        let repo_tags = if tag.is_empty() {
            serde_json::json!([])
        } else {
            serde_json::json!([tag])
        };
        let inspect = serde_json::json!({
            "Id": id,
            "RepoTags": repo_tags,
            "RepoDigests": [],
            "Size": 4096,
            "Created": "2026-01-01T00:00:00Z",
            "Config": { "Labels": labels }
        });
        state.images.insert(id.clone(), inspect);
        if let Some(path) = iidfile {
            let _ = fs::write(path, format!("{id}\n"));
        }
        Ok(ok_output(
            format!("Successfully built {}\n", &id[7..19]).into_bytes(),
        ))
    }

    fn container_diff(&self, id: &str, _bound: Duration) -> io::Result<Vec<u8>> {
        self.run_hook(&format!("diff {id}"))?;
        let mut state = self.lock();
        state.calls.push(format!("diff {id}"));
        let resolved = resolve_container_id(&state, id).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("No such container: {id}"))
        })?;
        let Some(root) = state.container_dirs.get(&resolved).cloned() else {
            return Ok(Vec::new());
        };
        drop(state);
        let mut lines = Vec::new();
        fn walk_diff(base: &Path, dir: &Path, out: &mut Vec<String>) {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Ok(rel) = path.strip_prefix(base) {
                        out.push(format!("A /{}", rel.display()));
                    }
                    if path.is_dir() {
                        walk_diff(base, &path, out);
                    }
                }
            }
        }
        walk_diff(&root, &root, &mut lines);
        lines.sort();
        let mut out = lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        Ok(out.into_bytes())
    }

    fn create_container(&self, args: &[String], _bound: Duration) -> io::Result<Output> {
        self.run_hook(&format!("create {}", args.join(" ")))?;
        let mut state = self.lock();
        state.calls.push(args.join(" "));
        let mut name = String::new();
        let mut cpuset = String::new();
        let mut labels = serde_json::Map::new();
        let mut image = String::new();
        let mut cmd_args: Vec<String> = Vec::new();
        let mut entrypoint: Option<String> = None;
        let mut i = 1; // skip "create"
        while i < args.len() {
            if !image.is_empty() {
                cmd_args.push(args[i].clone());
                i += 1;
                continue;
            }
            match args[i].as_str() {
                "--name" if i + 1 < args.len() => {
                    name.clone_from(&args[i + 1]);
                    i += 2;
                }
                "--cpuset-cpus" if i + 1 < args.len() => {
                    cpuset.clone_from(&args[i + 1]);
                    i += 2;
                }
                "--label" | "-l" if i + 1 < args.len() => {
                    if let Some((k, v)) = args[i + 1].split_once('=') {
                        labels.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                    }
                    i += 2;
                }
                "--entrypoint" if i + 1 < args.len() => {
                    entrypoint = Some(args[i + 1].clone());
                    i += 2;
                }
                "--network" | "--memory" | "--cpus" | "--user" | "-w" | "--workdir"
                | "--cgroup-parent" | "-e" | "--env" | "-v" | "--volume"
                    if i + 1 < args.len() =>
                {
                    i += 2;
                }
                flag if flag.starts_with('-') => {
                    i += 1;
                }
                _ => {
                    if image.is_empty() {
                        image.clone_from(&args[i]);
                    } else {
                        cmd_args.push(args[i].clone());
                    }
                    i += 1;
                }
            }
        }
        let seq = state.next_seq;
        state.next_seq += 1;
        let id = synthetic_digest(&format!("create-{name}-{seq}"))
            .trim_start_matches("sha256:")
            .to_owned();
        let cname = if name.is_empty() {
            format!("c-{seq}")
        } else {
            name
        };
        let resolved_image = if image.starts_with("sha256:") {
            resolve_image_key(&state, &image).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("No such image: {image}"))
            })?
        } else {
            resolve_image_key(&state, &image).unwrap_or_else(|| image.clone())
        };
        let cdir = self.root.path().join("roots").join(&id);
        let _ = fs::create_dir_all(&cdir);
        state.container_dirs.insert(id.clone(), cdir);
        let inspect = serde_json::json!({
            "Id": id,
            "Name": format!("/{cname}"),
            "Image": resolved_image,
            "Config": {
                "Image": image,
                "Labels": labels,
                "Entrypoint": entrypoint.map(|e| vec![e]).unwrap_or_default(),
                "Cmd": cmd_args
            },
            "HostConfig": {
                "CpusetCpus": cpuset,
                "RestartPolicy": { "Name": "no" }
            },
            "State": {
                "Status": "created",
                "Running": false,
                "Paused": false,
                "OOMKilled": false,
                "ExitCode": 0,
                "StartedAt": "0001-01-01T00:00:00Z",
                "FinishedAt": "0001-01-01T00:00:00Z"
            },
            "Mounts": [],
            "NetworkSettings": { "Networks": {} }
        });
        state
            .containers
            .insert(id.clone(), serde_json::to_vec(&inspect).unwrap());
        Ok(ok_output(format!("{id}\n").into_bytes()))
    }

    fn start_attach(&self, id: &str, _bound: Duration) -> io::Result<Output> {
        self.run_hook(&format!("start --attach {id}"))?;
        let mut state = self.lock();
        state.calls.push(format!("start --attach {id}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {id}"),
            ));
        };
        let (image_ref, cmd) = state
            .containers
            .get(&resolved)
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
            .map(|v| {
                let img = v
                    .pointer("/Config/Image")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let cmd: Vec<String> = v
                    .pointer("/Config/Cmd")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                (img, cmd)
            })
            .unwrap_or_default();
        let image_root = resolve_image_key(&state, &image_ref)
            .and_then(|k| {
                state
                    .image_source_dirs
                    .get(&k)
                    .filter(|p| p.exists())
                    .or_else(|| state.image_dirs.get(&k))
                    .cloned()
            })
            .or_else(|| {
                state
                    .image_source_dirs
                    .get(&image_ref)
                    .filter(|p| p.exists())
                    .or_else(|| state.image_dirs.get(&image_ref))
                    .cloned()
            });
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Status"] = serde_json::json!("exited");
                val["State"]["Running"] = serde_json::json!(false);
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        drop(state);
        // If this is a foreign-tools probe (cmd = ["-c", PROBE]), execute it against image_root.
        if cmd.len() >= 2
            && cmd[0] == "-c"
            && cmd[1].contains("bundled")
            && cmd[1].contains("wrq-tools-exec")
        {
            if let Some(root) = image_root {
                let sh = root.join("bin/sh");
                if !sh.exists() {
                    return Ok(err_output(b"/bin/sh: not found\n".to_vec()));
                }
                let path = format!(
                    "{}:{}:{}",
                    root.join("usr/local/bin").display(),
                    root.join("usr/bin").display(),
                    root.join("bin").display()
                );
                let output = Command::new(&sh)
                    .args(["-c", &cmd[1], "_", &root.display().to_string()])
                    .env("PATH", path)
                    .output()?;
                return Ok(output);
            }
            return Ok(ok_output(b"bundled\n".to_vec()));
        }
        Ok(ok_output(Vec::new()))
    }
}

const MOCK_ENGINE_SCRIPT: &str = r#"#!/bin/sh
cfg=
endless=${TLX_CHECKPOINT_SECS:-}
while [ $# -gt 0 ]; do
  case $1 in
    -config) cfg=$2 ;;
    */slow.tla|*/slow_Quint.tla) endless=1 ;;
  esac
  shift
done
level() { echo "Progress($1) at now: $(($1 * 2)) states generated, $1 distinct states found, 1 states left on queue."; }
if [ -n "$endless" ] || ! grep -q INVARIANT "$cfg"; then
  d=0
  metadir=state/scratch
  if [ -f state/recover/checkpoint/MANIFEST ]; then
    d=$(cat state/recover/checkpoint/MANIFEST)
    case $d in ''|*[!0-9]*) echo 'Error: cannot recover from the checkpoint'; exit 1;; esac
    metadir=state/recover
    echo 'Recovery completed.'
  fi
  mkdir -p $metadir/checkpoint
  while :; do
    d=$((d + 1))
    level $d
    echo $d > $metadir/manifest.new
    mv $metadir/manifest.new $metadir/checkpoint/MANIFEST
    sleep 1
  done
fi
level 1
if grep -qx 'INVARIANT Bad' "$cfg"; then echo 'Error: Invariant Bad is violated.'; exit 12; fi
if grep -qx 'INVARIANT q_inv_NeverAtTheEnd' "$cfg"; then echo 'Error: Invariant q_inv_NeverAtTheEnd is violated.'; exit 12; fi
echo 'Model checking completed. No error has been found.'
"#;

const MOCK_QUINT_SCRIPT: &str = r#"#!/bin/sh
emit=
main=
invariants=
while [ $# -gt 0 ]; do
  case $1 in
    --emit-dir) emit=$2; shift ;;
    --main) main=$2; shift ;;
    --invariants)
      while [ $# -gt 1 ] && [ "${2#--}" = "$2" ]; do invariants="$invariants $2"; shift; done ;;
  esac
  shift
done
mkdir -p "$emit"
printf '%s\n' "---- MODULE ${main}_Quint ----" '====' > "$emit/${main}_Quint.tla"
{
  echo 'INIT q_init'
  echo 'NEXT q_step'
  for name in $invariants; do echo "INVARIANT q_inv_$name"; done
} > "$emit/${main}_Quint.cfg"
"#;

const ENGINE_PINS: [&str; 3] = [
    include_str!("../../../../../just/deps/tlx.rev"),
    include_str!("../../../../../just/deps/quint.rev"),
    include_str!("../../../../../just/deps/apalache.version"),
];

fn install_mock_engines(contents: &Path, supervisor: Option<&Path>, quint: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let engines = contents.join("opt/wrq");
    fs::create_dir_all(engines.join("jars"))?;
    fs::create_dir_all(contents.join("usr/bin"))?;
    let write_exe = |path: PathBuf, script: &str| -> io::Result<()> {
        fs::write(&path, script)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
    };
    write_exe(engines.join("tlx"), MOCK_ENGINE_SCRIPT)?;
    write_exe(contents.join("usr/bin/java"), MOCK_ENGINE_SCRIPT)?;
    let mut files = vec![("tlx.rev".to_owned(), ENGINE_PINS[0])];
    for jar in ["tla2tools.jar", "CommunityModules-deps.jar"] {
        files.push((format!("jars/{jar}"), jar));
    }
    if quint {
        write_exe(engines.join("quint"), MOCK_QUINT_SCRIPT)?;
        files.extend([
            ("quint.rev".into(), ENGINE_PINS[1]),
            ("apalache.version".into(), ENGINE_PINS[2]),
        ]);
    }
    for (name, text) in files {
        fs::write(engines.join(name), text)?;
    }
    if let Some(supervisor) = supervisor {
        fs::create_dir_all(contents.join("usr/local/bin"))?;
        let target = contents.join("usr/local/bin/wrq");
        let _ = fs::remove_file(&target);
        std::os::unix::fs::symlink(supervisor, target)?;
    }
    Ok(())
}

impl MockEngine {
    fn copy_host_path_inner(&self, container: &str, src: &str, dest_path: &str) -> io::Result<()> {
        self.run_hook(&format!("cp -> {container}:{dest_path}"))?;
        let root_dir = {
            let mut state = self.lock();
            state.calls.push(format!("cp -> {container}:{dest_path}"));
            let resolved = resolve_container_id(&state, container).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("No such container: {container}"),
                )
            })?;
            state
                .container_dirs
                .get(&resolved)
                .cloned()
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("No such container: {container}"),
                    )
                })?
        };
        let dest = root_dir.join(dest_path.trim_start_matches('/'));
        if let Some(dir_str) = src.strip_suffix("/.") {
            return copy_dir_rec(Path::new(dir_str), &dest);
        }
        let src_path = Path::new(src);
        if src_path.is_dir() {
            let target = if dest_path.ends_with('/') {
                dest.join(src_path.file_name().unwrap_or_default())
            } else {
                dest
            };
            return copy_dir_rec(src_path, &target);
        }
        let target = if dest_path.ends_with('/') {
            dest.join(src_path.file_name().unwrap_or_default())
        } else {
            dest
        };
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let _ = fs::remove_file(&target);
        fs::hard_link(src_path, &target).or_else(|_| fs::copy(src_path, &target).map(|_| ()))
    }

    fn compose_run(
        &self,
        subcommand: &str,
        project: &str,
        files: &[PathBuf],
        args: &[String],
        envs: &[(String, String)],
        env_map: &BTreeMap<String, String>,
    ) -> io::Result<Output> {
        let doc = match parse_compose_files(files, env_map) {
            Ok(doc) => doc,
            Err(err) => return Ok(err_output(format!("{err}\n"))),
        };
        let services = doc
            .get("services")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        self.compose_ensure_top_volumes(project, &doc);
        let should_start = matches!(subcommand, "up" | "start");
        for (service_name, service_def) in &services {
            let container_name = format!("{project}-{service_name}-1");
            let id = match self.compose_get_or_create_service(
                subcommand,
                project,
                service_name,
                &container_name,
                service_def,
                &doc,
                files,
                args,
            ) {
                Ok(id) => id,
                Err(msg) => return Ok(err_output(msg)),
            };
            if should_start {
                if let Err(msg) = self.compose_start_service(
                    &id,
                    &container_name,
                    project,
                    service_def,
                    &doc,
                    envs,
                ) {
                    return Ok(err_output(msg));
                }
            }
        }
        Ok(ok_output(Vec::new()))
    }

    fn compose_ensure_top_volumes(&self, project: &str, doc: &serde_json::Value) {
        let Some(top_vols) = doc.get("volumes").and_then(serde_json::Value::as_object) else {
            return;
        };
        let mut state = self.lock();
        for (vkey, vdef) in top_vols {
            let is_external = vdef
                .get("external")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if is_external {
                continue;
            }
            let vname = vdef
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{project}_{vkey}"));
            if state.volumes.contains_key(&vname) {
                continue;
            }
            let mut vlabels = serde_json::Map::new();
            vlabels.insert(
                "com.docker.compose.project".to_owned(),
                serde_json::Value::String(project.to_owned()),
            );
            merge_yaml_labels(vdef.get("labels"), &mut vlabels);
            let mountpoint = self.root.path().join("volumes").join(&vname);
            let _ = fs::create_dir_all(&mountpoint);
            state.volumes.insert(
                vname.clone(),
                serde_json::json!({
                    "Name": vname,
                    "Labels": vlabels,
                    "Mountpoint": mountpoint.to_string_lossy(),
                    "CreatedAt": "2026-01-01T00:00:00Z",
                }),
            );
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper factoring compose service creation out of MockEngine::compose"
    )]
    fn compose_get_or_create_service(
        &self,
        subcommand: &str,
        project: &str,
        service_name: &str,
        container_name: &str,
        service_def: &serde_json::Value,
        doc: &serde_json::Value,
        files: &[PathBuf],
        args: &[String],
    ) -> Result<String, String> {
        let mut state = self.lock();
        if let Some(existing) = resolve_container_id(&state, container_name) {
            return Ok(existing);
        }
        if subcommand == "start" {
            return Err(format!(
                "service \"{service_name}\" has no container to start\n"
            ));
        }
        state.next_seq += 1;
        let id = synthetic_digest(&format!("{container_name}-{}", state.next_seq))
            .trim_start_matches("sha256:")
            .to_owned();
        let dir = self.root.path().join("containers").join(&id);
        let _ = fs::create_dir_all(dir.join("job"));
        let _ = fs::create_dir_all(dir.join("work"));
        let labels = parse_labels_from_service(service_def, project, service_name);
        let has_build = service_def.get("build").is_some();
        let image = service_def
            .get("image")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if has_build {
                    format!("{project}-{service_name}:latest")
                } else {
                    "alpine:latest".to_owned()
                }
            });
        let no_build = args.iter().any(|a| a == "--no-build");
        if has_build && !no_build && resolve_image_key(&state, &image).is_none() {
            compose_build_service_image(&mut state, service_def, &labels, &image, files);
        }
        compose_validate_service(&state, service_def, doc, &image)?;
        let image_id = resolve_image_key(&state, &image).unwrap_or_else(|| image.clone());
        let mounts = compose_parse_mounts(project, service_def, doc);
        seed_job_bind_mount(&mounts, &dir);
        let log_config = compose_prepare_log_config(service_name, service_def)?;
        let net_name = doc
            .pointer("/networks/default/name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{project}_default"));
        let config_env = compose_config_env(service_def);
        let inspect = build_compose_container_inspect(
            &id,
            container_name,
            &image,
            &image_id,
            &labels,
            &mounts,
            &log_config,
            &net_name,
            &config_env,
            service_def,
        );
        register_compose_resources(&mut state, &net_name, &labels, &mounts);
        state
            .containers
            .insert(id.clone(), serde_json::to_vec(&inspect).unwrap());
        state.container_dirs.insert(id.clone(), dir);
        Ok(id)
    }

    fn compose_start_service(
        &self,
        id: &str,
        container_name: &str,
        project: &str,
        service_def: &serde_json::Value,
        doc: &serde_json::Value,
        envs: &[(String, String)],
    ) -> Result<(), String> {
        let cmd_args = extract_service_command(service_def);
        let (program, prog_args) = cmd_args
            .split_first()
            .map_or(("true", &[][..]), |(p, a)| (p.as_str(), a));
        let (workdir, image_dir) = self.resolve_start_dirs(id, service_def);
        self.mark_container_running(id);
        let mounted_targets = self.compose_setup_start_mounts(&workdir, project, service_def, doc);
        let resolved_program =
            resolve_compose_program(program, &workdir, image_dir.as_deref(), envs);
        let rewritten_args = rewrite_compose_args(
            prog_args,
            &workdir,
            &workdir.join("job"),
            image_dir.as_deref(),
            &mounted_targets,
        );
        let exec_cwd = resolve_service_cwd(&workdir, service_def);
        let service_envs = collect_service_envs(envs, service_def);
        let mut child_cmd = Command::new(&resolved_program);
        child_cmd
            .args(&rewritten_args)
            .current_dir(&exec_cwd)
            .envs(service_envs.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_image_path(&mut child_cmd, image_dir.as_deref(), envs);
        let child = child_cmd
            .spawn()
            .map_err(|error| format!("mock container {container_name} failed to start: {error}"))?;
        let pid = child.id();
        self.lock().container_pids.insert(id.to_owned(), pid);
        spawn_mock_container_monitor(Arc::clone(&self.state), id.to_owned(), child);
        Ok(())
    }

    fn resolve_start_dirs(
        &self,
        id: &str,
        service_def: &serde_json::Value,
    ) -> (PathBuf, Option<PathBuf>) {
        let state = self.lock();
        let wd = state
            .container_dirs
            .get(id)
            .cloned()
            .unwrap_or_else(|| self.root.path().to_path_buf());
        let img_ref = service_def
            .get("image")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let lookup = |key: &str| {
            state
                .image_source_dirs
                .get(key)
                .filter(|p| p.exists())
                .or_else(|| state.image_dirs.get(key))
                .cloned()
        };
        let idir = resolve_image_key(&state, img_ref)
            .and_then(|k| lookup(&k))
            .or_else(|| lookup(img_ref));
        (wd, idir)
    }

    fn mark_container_running(&self, id: &str) {
        let mut state = self.lock();
        if let Some(bytes) = state.containers.get_mut(id) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Status"] = serde_json::json!("running");
                val["State"]["Running"] = serde_json::json!(true);
                val["State"]["StartedAt"] = serde_json::json!(now_rfc3339());
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
    }

    fn compose_setup_start_mounts(
        &self,
        workdir: &Path,
        project: &str,
        service_def: &serde_json::Value,
        doc: &serde_json::Value,
    ) -> Vec<String> {
        let top_volumes = doc.get("volumes").and_then(serde_json::Value::as_object);
        let mut mounted_targets = Vec::new();
        let Some(vols) = service_def
            .get("volumes")
            .and_then(serde_json::Value::as_array)
        else {
            return mounted_targets;
        };
        for entry in vols {
            let Some((src, dst)) =
                resolve_start_mount_entry(self.root.path(), project, top_volumes, entry)
            else {
                continue;
            };
            if dst != "/job" && dst != "/work" && dst != "/run" {
                mounted_targets.push(dst.to_owned());
            }
            link_start_mount(workdir, &src, dst);
        }
        mounted_targets
    }

    fn compose_down(&self, subcommand: &str, project: &str, args: &[String]) -> Output {
        let mut state = self.lock();
        let to_remove: Vec<String> = state
            .containers
            .iter()
            .filter_map(|(id, bytes)| {
                let val = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
                let proj = val
                    .pointer("/Config/Labels/com.docker.compose.project")
                    .and_then(serde_json::Value::as_str)?;
                (proj == project).then(|| id.clone())
            })
            .collect();
        for id in to_remove {
            if let Some(pid) = state.container_pids.remove(&id) {
                let _ = Command::new("kill")
                    .args(["-9", &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            state.containers.remove(&id);
            state.exit_codes.remove(&id);
            state.container_dirs.remove(&id);
        }
        if subcommand == "down" {
            remove_labeled_entries(&mut state.networks, project);
            if args.iter().any(|a| a == "--volumes" || a == "-v") {
                remove_labeled_entries(&mut state.volumes, project);
            }
        }
        ok_output(Vec::new())
    }

    fn compose_ps(&self, project: &str) -> Output {
        let state = self.lock();
        let mut lines = Vec::new();
        for (id, bytes) in &state.containers {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                let proj = val
                    .pointer("/Config/Labels/com.docker.compose.project")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if proj == project {
                    lines.push(id.clone());
                }
            }
        }
        ok_output(lines.join("\n").into_bytes())
    }
}

fn remove_labeled_entries(map: &mut BTreeMap<String, serde_json::Value>, project: &str) {
    let keys: Vec<String> = map
        .iter()
        .filter_map(|(k, val)| {
            let proj = val
                .pointer("/Labels/com.docker.compose.project")
                .and_then(serde_json::Value::as_str)?;
            (proj == project).then(|| k.clone())
        })
        .collect();
    for k in keys {
        map.remove(&k);
    }
}

fn compose_env_map(
    files: &[PathBuf],
    envs: &[(String, String)],
    project: &str,
) -> BTreeMap<String, String> {
    let mut env_map = BTreeMap::new();
    if let Some(env_file) = files
        .first()
        .and_then(|f| f.parent())
        .map(|p| p.join(".env"))
        .filter(|p| p.is_file())
    {
        if let Ok(text) = fs::read_to_string(env_file) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    env_map.insert(k.trim().to_owned(), v.trim().to_owned());
                }
            }
        }
    }
    for (k, v) in envs {
        env_map.insert(k.clone(), v.clone());
    }
    if !project.is_empty() {
        env_map
            .entry("COMPOSE_PROJECT_NAME".to_owned())
            .or_insert_with(|| project.to_owned());
    }
    env_map
}

fn compose_config(
    project: &str,
    files: &[PathBuf],
    env_map: &BTreeMap<String, String>,
) -> io::Result<Output> {
    let mut doc = match parse_compose_files(files, env_map) {
        Ok(doc) => doc,
        Err(err) => return Ok(err_output(format!("{err}\n"))),
    };
    doc["name"] = serde_json::json!(project);
    if let Some(services) = doc
        .get_mut("services")
        .and_then(serde_json::Value::as_object_mut)
    {
        let base_dir = files
            .first()
            .and_then(|f| f.parent())
            .unwrap_or_else(|| Path::new("."));
        for service in services.values_mut() {
            normalize_compose_service_build(service, base_dir);
            normalize_compose_service_volumes(service, base_dir);
        }
    }
    let json = serde_json::to_vec(&doc).map_err(io::Error::other)?;
    Ok(ok_output(json))
}

fn normalize_compose_service_build(service: &mut serde_json::Value, base_dir: &Path) {
    let Some(build) = service.get_mut("build") else {
        return;
    };
    if let Some(ctx) = build.as_str() {
        let resolved = base_dir.join(ctx);
        *build = serde_json::json!({
            "context": resolved.to_string_lossy(),
            "dockerfile": "Dockerfile",
        });
    } else if let Some(obj) = build.as_object_mut() {
        if let Some(ctx) = obj
            .get("context")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
        {
            obj.insert(
                "context".to_owned(),
                serde_json::json!(base_dir.join(ctx).to_string_lossy()),
            );
        }
        obj.entry("dockerfile")
            .or_insert_with(|| serde_json::json!("Dockerfile"));
    }
}

fn normalize_compose_service_volumes(service: &mut serde_json::Value, base_dir: &Path) {
    let Some(volumes) = service
        .get_mut("volumes")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for entry in volumes.iter_mut() {
        let Some(spec) = entry.as_str() else {
            continue;
        };
        let parts: Vec<&str> = spec.split(':').collect();
        let (source, target) = match parts.as_slice() {
            [src, dst, ..] => (*src, *dst),
            [dst] => ("", *dst),
            _ => ("", ""),
        };
        let kind = if source.starts_with('/') || source.starts_with('.') {
            "bind"
        } else {
            "volume"
        };
        let resolved_source = if source.starts_with('.') {
            let joined = base_dir.join(source);
            fs::canonicalize(&joined)
                .unwrap_or(joined)
                .to_string_lossy()
                .into_owned()
        } else {
            source.to_owned()
        };
        *entry = serde_json::json!({
            "type": kind,
            "source": resolved_source,
            "target": target,
        });
    }
}

fn compose_pull(files: &[PathBuf], env_map: &BTreeMap<String, String>) -> io::Result<Output> {
    let doc = parse_compose_files(files, env_map)?;
    if let Some(services) = doc.get("services").and_then(serde_json::Value::as_object) {
        for service_def in services.values() {
            let image = service_def
                .get("image")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if image.starts_with("invalid.invalid/") || image.starts_with("missing.invalid/") {
                return Ok(err_output(format!(
                    "pull access denied for {image}: repository does not exist\n"
                )));
            }
        }
    }
    Ok(ok_output(Vec::new()))
}

fn merge_yaml_labels(
    val: Option<&serde_json::Value>,
    out: &mut serde_json::Map<String, serde_json::Value>,
) {
    match val {
        Some(serde_json::Value::Object(map)) => {
            for (k, v) in map {
                out.insert(k.clone(), v.clone());
            }
        }
        Some(serde_json::Value::Array(arr)) => {
            for item in arr {
                if let Some((k, v)) = item.as_str().and_then(|s| s.split_once('=')) {
                    out.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                }
            }
        }
        _ => {}
    }
}

fn compose_build_service_image(
    state: &mut MockEngineState,
    service_def: &serde_json::Value,
    labels: &serde_json::Map<String, serde_json::Value>,
    image: &str,
    files: &[PathBuf],
) {
    state.next_seq += 1;
    let built_id = synthetic_digest(&format!("compose-build-{image}-{}", state.next_seq));
    let mut img_labels = serde_json::Map::new();
    for (k, v) in labels {
        if k.starts_with("wrq.") {
            img_labels.insert(k.clone(), v.clone());
        }
    }
    img_labels.insert(
        "wrq.managed".to_owned(),
        serde_json::Value::String("true".to_owned()),
    );
    merge_yaml_labels(service_def.pointer("/build/labels"), &mut img_labels);
    let repo_tag = if image.contains(':') {
        image.to_owned()
    } else {
        format!("{image}:latest")
    };
    let parent_id = compose_from_parent_image(state, service_def, files);
    let img_val = serde_json::json!({
        "Id": built_id,
        "Parent": parent_id,
        "RepoTags": [repo_tag],
        "RepoDigests": [],
        "Created": "2026-01-01T00:00:00Z",
        "Size": 1024_u64,
        "Config": { "Labels": img_labels },
        "Labels": img_labels,
    });
    state.images.insert(built_id, img_val);
}

fn compose_from_parent_image(
    state: &mut MockEngineState,
    service_def: &serde_json::Value,
    files: &[PathBuf],
) -> String {
    let Some(text) = service_def.get("build").and_then(|b| {
        let ctx = b
            .as_str()
            .or_else(|| b.get("context").and_then(serde_json::Value::as_str))
            .unwrap_or(".");
        let df_name = b
            .get("dockerfile")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Dockerfile");
        let base = files
            .first()
            .and_then(|f| f.parent())
            .unwrap_or_else(|| Path::new("."));
        fs::read_to_string(base.join(ctx).join(df_name)).ok()
    }) else {
        return String::new();
    };
    text.lines()
        .find_map(|line| {
            let trimmed = line.trim();
            let rest = trimmed
                .strip_prefix("FROM ")
                .or_else(|| trimmed.strip_prefix("from "))?;
            let base_ref = rest.split_whitespace().next()?;
            if let Some(existing) = resolve_image_key(state, base_ref) {
                return Some(existing);
            }
            let base_id = synthetic_digest(&format!("base:{base_ref}"));
            let base_tag = if base_ref.contains(':') {
                base_ref.to_owned()
            } else {
                format!("{base_ref}:latest")
            };
            state.images.insert(
                base_id.clone(),
                serde_json::json!({
                    "Id": base_id,
                    "Parent": "",
                    "RepoTags": [base_tag],
                    "RepoDigests": [],
                    "Created": "2026-01-01T00:00:00Z",
                    "Size": 1024_u64,
                    "Config": { "Labels": {} },
                    "Labels": {},
                }),
            );
            Some(base_id)
        })
        .unwrap_or_default()
}

fn compose_validate_service(
    state: &MockEngineState,
    service_def: &serde_json::Value,
    doc: &serde_json::Value,
    image: &str,
) -> Result<(), String> {
    if image.contains(".invalid/") {
        let pull_policy = service_def
            .get("pull_policy")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let local_exists = resolve_image_key(state, image).is_some();
        if pull_policy == "never" && !local_exists {
            return Err(format!(
                "image {image} not found locally and pull_policy is never\n"
            ));
        }
        if pull_policy == "always" || !local_exists {
            return Err(format!(
                "pull access denied for {image}: repository does not exist\n"
            ));
        }
    }
    validate_compose_image_mounts(service_def)?;
    validate_compose_external_volumes(state, doc)?;
    validate_compose_external_networks(state, doc)
}

fn validate_compose_image_mounts(service_def: &serde_json::Value) -> Result<(), String> {
    let Some(vols) = service_def
        .get("volumes")
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(());
    };
    for entry in vols {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj.get("type").and_then(serde_json::Value::as_str) == Some("image") {
            let src = obj
                .get("source")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if src.starts_with("missing.invalid/") || src.starts_with("invalid.invalid/") {
                return Err(format!("image mount {src} not found\n"));
            }
        }
    }
    Ok(())
}

fn validate_compose_external_volumes(
    state: &MockEngineState,
    doc: &serde_json::Value,
) -> Result<(), String> {
    let Some(top_vols) = doc.get("volumes").and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    for (vkey, vdef) in top_vols {
        let is_ext = vdef
            .get("external")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if is_ext {
            let vname = vdef
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(vkey);
            if !state.volumes.contains_key(vname) {
                return Err(format!("external volume {vname} not found\n"));
            }
        }
    }
    Ok(())
}

fn validate_compose_external_networks(
    state: &MockEngineState,
    doc: &serde_json::Value,
) -> Result<(), String> {
    let Some(top_nets) = doc.get("networks").and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    for (nkey, ndef) in top_nets {
        let is_ext = ndef
            .get("external")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if is_ext {
            let nname = ndef
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(nkey);
            let exists = state
                .networks
                .values()
                .any(|n| n.get("Name").and_then(serde_json::Value::as_str) == Some(nname));
            if !exists {
                return Err(format!("external network {nname} not found\n"));
            }
        }
    }
    Ok(())
}

fn resolve_top_volume_name(
    project: &str,
    top_volumes: Option<&serde_json::Map<String, serde_json::Value>>,
    key: &str,
) -> String {
    top_volumes
        .and_then(|tv| tv.get(key))
        .and_then(|v| v.get("name"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{project}_{key}"))
}

fn compose_parse_mounts(
    project: &str,
    service_def: &serde_json::Value,
    doc: &serde_json::Value,
) -> Vec<serde_json::Value> {
    let mut mounts = Vec::new();
    let Some(vols) = service_def
        .get("volumes")
        .and_then(serde_json::Value::as_array)
    else {
        return mounts;
    };
    let top_volumes = doc.get("volumes").and_then(serde_json::Value::as_object);
    for entry in vols {
        if let Some(m) = parse_compose_mount_entry(project, top_volumes, entry) {
            mounts.push(m);
        }
    }
    mounts
}

fn parse_compose_mount_entry(
    project: &str,
    top_volumes: Option<&serde_json::Map<String, serde_json::Value>>,
    entry: &serde_json::Value,
) -> Option<serde_json::Value> {
    if let Some(spec) = entry.as_str() {
        let parts: Vec<&str> = spec.split(':').collect();
        let [src, dst, ..] = parts.as_slice() else {
            return None;
        };
        if !src.starts_with('/') && !src.starts_with('.') {
            return Some(serde_json::json!({
                "Type": "volume",
                "Name": resolve_top_volume_name(project, top_volumes, src),
                "Destination": dst,
            }));
        }
        let rw = parts.get(2).is_none_or(|m| *m != "ro");
        return Some(serde_json::json!({
            "Type": "bind",
            "Source": src,
            "Destination": dst,
            "RW": rw,
        }));
    }
    let obj = entry.as_object()?;
    let mtype = obj
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if mtype == "volume" {
        let src = obj.get("source").and_then(serde_json::Value::as_str)?;
        let dst = obj
            .get("target")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        return Some(serde_json::json!({
            "Type": "volume",
            "Name": resolve_top_volume_name(project, top_volumes, src),
            "Destination": dst,
        }));
    }
    if mtype == "bind" {
        let src = obj.get("source").and_then(serde_json::Value::as_str)?;
        let dst = obj.get("target").and_then(serde_json::Value::as_str)?;
        let rw = !obj
            .get("read_only")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        return Some(serde_json::json!({
            "Type": "bind",
            "Source": src,
            "Destination": dst,
            "RW": rw,
        }));
    }
    None
}

fn seed_job_bind_mount(mounts: &[serde_json::Value], dir: &Path) {
    for m in mounts {
        if m.get("Type").and_then(serde_json::Value::as_str) == Some("bind")
            && m.get("Destination").and_then(serde_json::Value::as_str) == Some("/job")
        {
            if let Some(src) = m.get("Source").and_then(serde_json::Value::as_str) {
                let src_p = Path::new(src);
                if src_p.is_dir() {
                    copy_dir_all(src_p, &dir.join("job"));
                }
            }
        }
    }
}

fn compose_prepare_log_config(
    service_name: &str,
    service_def: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let log_config = service_def.get("logging").map_or_else(
        || serde_json::json!({"Type": "json-file", "Config": {}}),
        |lg| {
            serde_json::json!({
                "Type": lg.get("driver").and_then(serde_json::Value::as_str).unwrap_or("json-file"),
                "Config": lg.get("options").cloned().unwrap_or_else(|| serde_json::json!({})),
            })
        },
    );
    if log_config.get("Type").and_then(serde_json::Value::as_str) != Some("k8s-file") {
        return Ok(log_config);
    }
    let Some(path_str) = log_config
        .pointer("/Config/path")
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(log_config);
    };
    if let Ok(refuse) = std::env::var("FAKE_DOCKER_REFUSE_LOG_PATH") {
        if !refuse.is_empty() && (service_name == refuse || path_str.contains(&refuse)) {
            return Err(format!(
                "Error response from daemon: invalid log driver: refused log path {path_str}\n"
            ));
        }
    }
    if let Some(host_log) = resolve_host_log_path(path_str) {
        if let Some(parent) = host_log.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&host_log);
    }
    Ok(log_config)
}

fn resolve_host_log_path(path_str: &str) -> Option<PathBuf> {
    if let Some(rel) = path_str.strip_prefix("/dev/shm/wrq/") {
        return std::env::var_os("WRQ_JOB_LOG_MOUNT").map(|mount| PathBuf::from(mount).join(rel));
    }
    let host_dir = PathBuf::from(std::env::var_os("WRQ_JOB_LOG_HOST_DIR")?);
    if let Some(rel) = path_str
        .strip_prefix(&*host_dir.to_string_lossy())
        .map(|s| s.trim_start_matches('/'))
    {
        std::env::var_os("WRQ_JOB_LOG_MOUNT")
            .map(|mount| PathBuf::from(mount).join(rel))
            .or_else(|| Some(PathBuf::from(path_str)))
    } else {
        Some(PathBuf::from(path_str))
    }
}

fn compose_config_env(service_def: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    match service_def.get("environment") {
        Some(serde_json::Value::Object(map)) => {
            for (k, v) in map {
                if let Some(val) = env_value_to_string(k, v) {
                    out.push(format!("{k}={val}"));
                }
            }
        }
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    out.push(s.to_owned());
                }
            }
        }
        _ => {}
    }
    out
}

fn env_value_to_string(key: &str, v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Null => Some(std::env::var(key).unwrap_or_default()),
        _ => None,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "assembles inspect JSON for a newly created compose container"
)]
fn build_compose_container_inspect(
    id: &str,
    container_name: &str,
    image: &str,
    image_id: &str,
    labels: &serde_json::Map<String, serde_json::Value>,
    mounts: &[serde_json::Value],
    log_config: &serde_json::Value,
    net_name: &str,
    config_env: &[String],
    service_def: &serde_json::Value,
) -> serde_json::Value {
    let workdir = service_def
        .get("working_dir")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("/");
    let nano_cpus = service_def.get("cpus").map_or(0, parse_compose_nano_cpus);
    let memory = service_def.get("mem_limit").map_or(0, parse_compose_bytes);
    let cgroup_parent = service_def
        .get("cgroup_parent")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let mut ctr_networks = serde_json::Map::new();
    ctr_networks.insert(net_name.to_owned(), serde_json::json!({}));
    serde_json::json!({
        "Id": id,
        "Name": format!("/{container_name}"),
        "Image": image_id,
        "Mounts": mounts,
        "Config": {
            "Image": image,
            "Labels": labels,
            "WorkingDir": workdir,
            "User": service_def.get("user").and_then(serde_json::Value::as_str).unwrap_or(""),
            "Cmd": service_def.get("command").cloned().unwrap_or(serde_json::Value::Null),
            "Env": config_env,
        },
        "HostConfig": {
            "CpusetCpus": service_def.get("cpuset").and_then(serde_json::Value::as_str).unwrap_or(""),
            "NanoCpus": nano_cpus,
            "Memory": memory,
            "CgroupParent": cgroup_parent,
            "LogConfig": log_config,
            "RestartPolicy": { "Name": "no", "MaximumRetryCount": 0 },
        },
        "State": {
            "Status": "created",
            "Running": false,
            "Paused": false,
            "OOMKilled": false,
            "ExitCode": 0,
            "Error": "",
            "StartedAt": "0001-01-01T00:00:00Z",
            "FinishedAt": "",
        },
        "NetworkSettings": { "Networks": ctr_networks },
    })
}

fn register_compose_resources(
    state: &mut MockEngineState,
    net_name: &str,
    labels: &serde_json::Map<String, serde_json::Value>,
    mounts: &[serde_json::Value],
) {
    let net_id = synthetic_digest(&format!("net:{net_name}"))
        .trim_start_matches("sha256:")
        .to_owned();
    state.networks.entry(net_id.clone()).or_insert_with(|| {
        serde_json::json!({
            "Id": net_id,
            "Name": net_name,
            "Labels": labels,
        })
    });
    for mount in mounts {
        if mount.get("Type").and_then(serde_json::Value::as_str) == Some("volume") {
            if let Some(vname) = mount.get("Name").and_then(serde_json::Value::as_str) {
                state.volumes.entry(vname.to_owned()).or_insert_with(|| {
                    serde_json::json!({
                        "Name": vname,
                        "Labels": labels,
                        "CreatedAt": "2026-01-01T00:00:00Z",
                    })
                });
            }
        }
    }
}

fn resolve_named_volume_dir(
    root: &Path,
    project: &str,
    top_volumes: Option<&serde_json::Map<String, serde_json::Value>>,
    key: &str,
) -> PathBuf {
    let vdir = top_volumes
        .and_then(|tv| tv.get(key))
        .and_then(|v| v.pointer("/driver_opts/device"))
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let vol_name = resolve_top_volume_name(project, top_volumes, key);
            root.join("volumes").join(vol_name)
        });
    let _ = fs::create_dir_all(&vdir);
    vdir
}

fn resolve_start_mount_entry<'a>(
    root: &Path,
    project: &str,
    top_volumes: Option<&serde_json::Map<String, serde_json::Value>>,
    entry: &'a serde_json::Value,
) -> Option<(PathBuf, &'a str)> {
    if let Some(spec) = entry.as_str() {
        let parts: Vec<&str> = spec.split(':').collect();
        if parts.len() >= 2 && parts[0].starts_with('/') {
            return Some((PathBuf::from(parts[0]), parts[1]));
        }
        if parts.len() >= 2 && !parts[0].starts_with('.') && parts[1].starts_with('/') {
            let vdir = resolve_named_volume_dir(root, project, top_volumes, parts[0]);
            return Some((vdir, parts[1]));
        }
        return None;
    }
    let obj = entry.as_object()?;
    let mtype = obj
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let s = obj.get("source").and_then(serde_json::Value::as_str)?;
    let t = obj.get("target").and_then(serde_json::Value::as_str)?;
    match mtype {
        "bind" => Some((PathBuf::from(s), t)),
        "volume" => Some((resolve_named_volume_dir(root, project, top_volumes, s), t)),
        _ => None,
    }
}

fn link_start_mount(workdir: &Path, src: &Path, dst: &str) {
    if dst == "/job" {
        if !workdir.join("job").exists() && src.is_dir() {
            copy_dir_all(src, &workdir.join("job"));
        }
        return;
    }
    if !src.is_absolute() || !src.exists() {
        return;
    }
    let rel = dst.trim_start_matches('/');
    if rel.is_empty() {
        return;
    }
    let link = workdir.join(rel);
    let has_copied = link.is_dir()
        && !link.is_symlink()
        && fs::read_dir(&link)
            .ok()
            .and_then(|mut it| it.next())
            .is_some();
    if has_copied {
        return;
    }
    if let Some(parent) = link.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if link.is_symlink() {
        let _ = fs::remove_file(&link);
    } else if link.is_dir() {
        let _ = fs::remove_dir_all(&link);
    }
    let _ = std::os::unix::fs::symlink(src, &link);
}

fn resolve_compose_program(
    program: &str,
    workdir: &Path,
    image_dir: Option<&Path>,
    envs: &[(String, String)],
) -> String {
    if program == "wrq" {
        for candidate in [
            workdir.join("opt/wrq/bin/wrq"),
            workdir.join("usr/local/bin/wrq"),
        ] {
            if candidate.exists() {
                return candidate.to_string_lossy().into_owned();
            }
        }
        return image_dir
            .map(|d| d.join("usr/local/bin/wrq"))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| {
                envs.iter()
                    .find(|(k, _)| k == "WRQ_TEST_BIN")
                    .map(|(_, v)| v.clone())
            })
            .unwrap_or_else(|| program.to_owned());
    }
    if program.starts_with('/') {
        let rel = program.trim_start_matches('/');
        let in_container = workdir.join(rel);
        if in_container.exists() {
            return in_container.to_string_lossy().into_owned();
        }
        if let Some(in_image) = image_dir.map(|d| d.join(rel)).filter(|p| p.exists()) {
            return in_image.to_string_lossy().into_owned();
        }
    }
    program.to_owned()
}

fn rewrite_work_paths(input: &str, wd_str: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("/work/") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + "/work/".len()..];
        let is_host_repo = after.starts_with("tmp/")
            || after.starts_with("target/")
            || after.starts_with("crates/")
            || after.starts_with("just/")
            || after.starts_with("ui/")
            || after.starts_with("contracts/");
        if is_host_repo {
            out.push_str("/work/");
        } else {
            out.push_str(wd_str);
            out.push_str("/work/");
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

fn is_system_mount_target(t: &str) -> bool {
    matches!(
        t,
        "" | "/"
            | "/data"
            | "/tmp"
            | "/usr"
            | "/bin"
            | "/etc"
            | "/var"
            | "/opt"
            | "/proc"
            | "/sys"
            | "/dev"
            | "/job"
            | "/work"
            | "/run"
    ) || t.starts_with("/job/")
        || t.starts_with("/opt/")
        || t.starts_with("/usr/")
        || t.starts_with("/var/")
        || t.starts_with("/etc/")
        || t.starts_with("/tmp/")
        || t.starts_with("/run/")
}

fn rewrite_mounted_targets(mut s: String, wd_str: &str, mounted_targets: &[String]) -> String {
    for target in mounted_targets {
        let t = target.trim_end_matches('/');
        if is_system_mount_target(t) {
            continue;
        }
        let prefix = format!("{t}/");
        if s.starts_with(&prefix) {
            s = format!("{wd_str}{s}");
        } else {
            for delim in [' ', '>', '<', '=', '"', '\''] {
                let pat = format!("{delim}{prefix}");
                if s.contains(&pat) {
                    s = s.replace(&pat, &format!("{delim}{wd_str}{prefix}"));
                }
            }
        }
    }
    s
}

fn rewrite_compose_args(
    prog_args: &[String],
    workdir: &Path,
    job_dir: &Path,
    image_dir: Option<&Path>,
    mounted_targets: &[String],
) -> Vec<String> {
    let wd_str = workdir.to_string_lossy();
    let job_str = job_dir.to_string_lossy();
    let opt_wrq_str = image_dir.map(|d| d.join("opt/wrq").to_string_lossy().into_owned());
    prog_args
        .iter()
        .map(|a| match a.as_str() {
            "/job" => job_str.to_string(),
            "/opt/wrq" => opt_wrq_str.clone().unwrap_or_else(|| a.clone()),
            "/work" => format!("{wd_str}/work"),
            _ => {
                let s = a
                    .replace("/release", &format!("{wd_str}/release"))
                    .replace("/tmp/go", &format!("{wd_str}/tmp/go"))
                    .replace("/job/", &format!("{job_str}/"))
                    .replace("/run/", &format!("{wd_str}/run/"))
                    .replace("/data/", &format!("{wd_str}/data/"));
                let s = rewrite_mounted_targets(s, &wd_str, mounted_targets);
                rewrite_work_paths(&s, &wd_str)
            }
        })
        .collect()
}

fn resolve_service_cwd(workdir: &Path, service_def: &serde_json::Value) -> PathBuf {
    let svc_workdir = service_def
        .get("working_dir")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("/");
    let rel = svc_workdir.trim_start_matches('/');
    if rel.is_empty() {
        workdir.to_path_buf()
    } else {
        let d = workdir.join(rel);
        let _ = fs::create_dir_all(&d);
        d
    }
}

fn collect_service_envs(
    envs: &[(String, String)],
    service_def: &serde_json::Value,
) -> Vec<(String, String)> {
    let mut service_envs = envs.to_vec();
    match service_def.get("environment") {
        Some(serde_json::Value::Object(map)) => {
            for (k, v) in map {
                if let Some(val) = env_value_to_string(k, v) {
                    service_envs.push((k.clone(), val));
                }
            }
        }
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    if let Some((k, v)) = s.split_once('=') {
                        service_envs.push((k.to_owned(), v.to_owned()));
                    } else if let Ok(v) = std::env::var(s) {
                        service_envs.push((s.to_owned(), v));
                    }
                }
            }
        }
        _ => {}
    }
    service_envs
}

fn apply_image_path(cmd: &mut Command, image_dir: Option<&Path>, envs: &[(String, String)]) {
    let Some(idir) = image_dir else {
        return;
    };
    let existing_path = envs
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    cmd.env(
        "PATH",
        format!(
            "{}:{}:{}:{}:{}",
            idir.join("usr/local/bin").display(),
            idir.join("usr/bin").display(),
            idir.join("bin").display(),
            idir.join("opt/wrq").display(),
            existing_path
        ),
    );
}

fn pump_mock_stream<R: io::Read>(
    reader: R,
    state_arc: &Arc<Mutex<MockEngineState>>,
    id: &str,
    stream_num: u8,
    stream_name: &str,
) {
    use std::io::BufRead as _;
    let mut br = io::BufReader::new(reader);
    let mut line = String::new();
    while br.read_line(&mut line).unwrap_or(0) > 0 {
        let stamped = format!("{} {line}", now_rfc3339());
        let framed = frame_log(stream_num, stamped.as_bytes());
        let mut guard = state_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .logs
            .entry((id.to_owned(), stream_name.to_owned()))
            .or_default()
            .extend_from_slice(&framed);
        line.clear();
    }
}

fn exit_status_code(status: std::process::ExitStatus) -> i64 {
    if let Some(c) = status.code() {
        return i64::from(c);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        status.signal().map_or(1, |sig| 128 + i64::from(sig))
    }
    #[cfg(not(unix))]
    {
        1
    }
}

fn spawn_mock_container_monitor(
    state_arc: Arc<Mutex<MockEngineState>>,
    id_owned: String,
    mut child: std::process::Child,
) {
    let _ = std::thread::Builder::new()
        .name(format!("mock-ctr-{}", &id_owned[..8.min(id_owned.len())]))
        .spawn(move || {
            let stderr_handle = child.stderr.take().map(|err_pipe| {
                let st = Arc::clone(&state_arc);
                let cid = id_owned.clone();
                std::thread::spawn(move || {
                    pump_mock_stream(err_pipe, &st, &cid, 2, "stderr");
                })
            });
            if let Some(out_pipe) = child.stdout.take() {
                pump_mock_stream(out_pipe, &state_arc, &id_owned, 1, "stdout");
            }
            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            let code = child.wait().ok().map_or(1, exit_status_code);
            record_mock_container_exit(&state_arc, &id_owned, code);
        });
}

fn record_mock_container_exit(state_arc: &Arc<Mutex<MockEngineState>>, id_owned: &str, code: i64) {
    let mut guard = state_arc
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.container_pids.remove(id_owned);
    if let Some(bytes) = guard.containers.get_mut(id_owned) {
        if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
            if val
                .pointer("/State/Status")
                .and_then(serde_json::Value::as_str)
                == Some("exited")
            {
                return;
            }
            val["State"]["Status"] = serde_json::json!("exited");
            val["State"]["Running"] = serde_json::json!(false);
            val["State"]["ExitCode"] = serde_json::json!(code);
            val["State"]["FinishedAt"] = serde_json::json!(now_rfc3339());
            if let Ok(updated) = serde_json::to_vec(&val) {
                *bytes = updated;
            }
        }
    }
    guard.exit_codes.insert(id_owned.to_owned(), code);
}

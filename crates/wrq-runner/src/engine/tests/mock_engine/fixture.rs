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
        let tag = include_str!("../../../../../../docker.compose/model-check-image-tag").trim();
        self.seed_engine_image(
            &format!("ghcr.io/martynovs/wrq-model-check:{tag}"),
            supervisor,
            true,
        )
    }

    /// Seeds wrq's unified model-check image (`ghcr.io/martynovs/wrq-model-check:<tag>`) with Quint and returns its `/opt/wrq` path.
    pub fn quint_image(&self, supervisor: Option<&Path>) -> PathBuf {
        let tag = include_str!("../../../../../../docker.compose/model-check-image-tag").trim();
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
}

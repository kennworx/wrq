struct Fixture {
    dir: tempfile::TempDir,
    server: Child,
    bin_path: String,
    reconnect_secs: &'static str,
    scenario_deadline: Option<Instant>,
    /// The fake Docker the service and the test use, first on the test's `PATH`; `None` for one
    /// of the few tests that still need a real Docker. Dropped after the fixture's own cleanup.
    docker: Option<wrq_runner::MockSocketServer>,
}

impl Fixture {
    const DEFAULT_HOST: &str =
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";

    fn new() -> Self {
        Self::with_host(Self::DEFAULT_HOST)
    }
    /// A service on the host's real Docker, for a test the fake cannot serve yet.
    fn on_real_docker(config: &str) -> Self {
        Self::start(config, "8", &[], None, None)
    }
    fn with_host(config: &str) -> Self {
        Self::with_host_and_reconnect(config, "8")
    }
    fn with_host_and_reconnect(config: &str, reconnect_secs: &'static str) -> Self {
        Self::with_env(config, reconnect_secs, &[])
    }
    /// A service started with the extra environment `extra`.
    fn with_env(config: &str, reconnect_secs: &'static str, extra: &[(&str, &str)]) -> Self {
        Self::start(
            config,
            reconnect_secs,
            extra,
            Some(wrq_runner::MockSocketServer::start()),
            None,
        )
    }
    /// A service started with the extra environment `extra`, on the fake `docker` or a real one.
    fn start(
        config: &str,
        reconnect_secs: &'static str,
        extra: &[(&str, &str)],
        docker: Option<wrq_runner::MockSocketServer>,
        scenario_deadline: Option<Instant>,
    ) -> Self {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        fs::create_dir(root.join("bin")).unwrap();
        fs::create_dir(root.join("state")).unwrap();
        let program = if let Some(fake) = &docker {
            fake.bin().join("docker").display().to_string()
        } else {
            let real = Command::new("which").arg("docker").output().unwrap();
            String::from_utf8(real.stdout).unwrap().trim().to_owned()
        };
        let shim = format!("#!/bin/sh\nif [ \"$1\" = --context ]; then if [ -f \"$WRQ_ROOT/disconnect\" ]; then echo attempt >> \"$WRQ_ROOT/reconnect-attempts\"; echo disconnected >&2; exit 1; fi; if [ -f \"$WRQ_ROOT/slow-client\" ]; then echo slow >> \"$WRQ_ROOT/slow-client-calls\"; sleep 0.2; echo disconnected >&2; exit 1; fi; shift 6; if [ \"${{WRQ_TEST_SHORT_LEASE:-}}\" = 1 ] && [ \"$2\" = submit ]; then jq -c 'del(.submission.lease_window_ms)' | \"$WRQ_TEST_BIN\" \"$@\"; exit $?; fi; exec \"$WRQ_TEST_BIN\" \"$@\"; fi\nif [ -n \"${{WRQ_ROLLBACK_TO:-}}\" ] && [ -f \"$WRQ_ROOT/block-switch-recovery\" ]; then while [ ! -f \"$WRQ_ROOT/versions/999.0.0/failed\" ] && kill -0 \"$PPID\" 2>/dev/null; do sleep 0.01; done; fi\nif [ -f \"$WRQ_ROOT/slow-docker\" ]; then sleep 0.5; fi\nif [ -n \"${{WRQ_TEST_SLOW_INVENTORY:-}}\" ] && [ \"$1\" = image ]; then exec sh \"$WRQ_TEST_SLOW_INVENTORY\" {program} \"$@\"; fi\nexec {program} \"$@\"\n");
        fs::write(root.join("bin/docker"), shim).unwrap();
        fs::set_permissions(root.join("bin/docker"), fs::Permissions::from_mode(0o755)).unwrap();
        let bin_path = format!(
            "{}:{}",
            root.join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        fs::write(root.join("host.toml"), config).unwrap();
        assert!(Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
        fs::write(root.join(".gitignore"), "state/\nbin/\n*.log\n").unwrap();
        fs::write(
            root.join("compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n    working_dir: /work\n",
        )
        .unwrap();
        let log = fs::File::create(root.join("server.log")).unwrap();
        let mut server = Command::new(env!("CARGO_BIN_EXE_wrq"));
        if scenario_deadline.is_some() {
            server.stdin(Stdio::piped());
        }
        let slow_inventory = extra.iter().any(|(k, _)| *k == "WRQ_TEST_SLOW_INVENTORY");
        if let Some(fake) = &docker {
            if slow_inventory {
                server.env("WRQ_CONTAINER_SOCKET", "");
            } else {
                server.env("WRQ_CONTAINER_SOCKET", fake.socket());
            }
            server.env("WRQ_CGROUP_ROOT", fake.cgroup_root());
            let sup = root.join("bin/wrq-supervisor");
            let _ = fs::create_dir_all(root.join("bin"));
            fs::write(
                &sup,
                format!("#!/bin/sh\nexec '{}' \"$@\"\n", env!("CARGO_BIN_EXE_wrq")),
            )
            .unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&sup, fs::Permissions::from_mode(0o755)).unwrap();
            }
            server.env("WRQ_SUPERVISOR_BIN", &sup);
        }
        // Fixture restart and reload assertions address the service PID, not the image launcher.
        let server = server
            .env("WRQ_LAUNCHER_CHILD", "1")
            .args(["serve", "--config"])
            .arg(root.join("host.toml"))
            .args([
                "--host",
                &format!("client-{}", root.file_name().unwrap().to_string_lossy()),
            ])
            .env("WRQ_ROOT", root.join("state"))
            .env("WRQ_TEST_BIN", env!("CARGO_BIN_EXE_wrq"))
            .env("PATH", &bin_path)
            // As the runner image sets them (docs/pve-operator.md): Podman has no BuildKit, and a job
            // may build FROM an image that only the daemon has (wrq's CI image).
            .env("DOCKER_BUILDKIT", "0")
            .env("COMPOSE_BAKE", "false")
            .env("WRQ_RECONNECT_SECS", reconnect_secs)
            .env("WRQ_HTTP_ADDR", "127.0.0.1:0")
            .envs(extra.iter().copied())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let fixture = Self {
            dir,
            server,
            bin_path,
            reconnect_secs,
            scenario_deadline,
            docker,
        };
        fixture.wait_ready();
        fixture
    }
    fn wait_ready(&self) {
        let start = Instant::now();
        loop {
            let output = self.cmd(&["ls", "--all", "--json"]).output().unwrap();
            // Ready is reconciled: a service that still says recovering has not settled its jobs.
            if output.status.success()
                && !String::from_utf8_lossy(&output.stderr).contains("recovering")
                && serde_json::from_slice::<serde_json::Value>(&output.stdout).is_ok()
            {
                break;
            }
            assert!(
                Instant::now()
                    < self
                        .scenario_deadline
                        .unwrap_or(start + Duration::from_secs(120)),
                "service did not start: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
    }
    fn root(&self) -> PathBuf {
        fs::canonicalize(self.dir.path()).unwrap()
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
        command
            .args(args)
            .current_dir(self.root())
            .env("WRQ_ROOT", self.root().join("state"))
            .env_remove("WRQ_URL")
            .env_remove("WRQ_CONTEXT")
            .env("XDG_CONFIG_HOME", self.root().join("config-isolated"))
            .env("WRQ_TEST_BIN", env!("CARGO_BIN_EXE_wrq"))
            .env("PATH", &self.bin_path)
            .env("DOCKER_BUILDKIT", "0")
            .env("COMPOSE_BAKE", "false")
            .env("WRQ_POLL_MS", "50")
            .env("WRQ_HTTP_ADDR", "127.0.0.1:0")
            .env("WRQ_PROGRESS_SECS", "0")
            .env("WRQ_RECONNECT_SECS", "2");
        if let Some(fake) = &self.docker {
            command
                .env("WRQ_CONTAINER_SOCKET", fake.socket())
                .env("WRQ_CGROUP_ROOT", fake.cgroup_root())
                .env("WRQ_SUPERVISOR_BIN", self.root().join("bin/wrq-supervisor"));
        }
        if let Some(deadline) = self.scenario_deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "before {args:?}: {}", self.log());
            command
                .env("WRQ_CALL_SECS", remaining.as_secs().clamp(1, 2).to_string())
                .env("WRQ_RECONNECT_SECS", "0");
        }
        command
    }
    fn enable_slow_client(&self) {
        fs::write(self.root().join("state/slow-client"), "").unwrap();
    }
    fn disable_slow_client(&self) {
        fs::remove_file(self.root().join("state/slow-client")).unwrap();
    }
    fn wait_for_slow_calls(&self, count: usize) {
        let started = Instant::now();
        loop {
            let calls =
                fs::read_to_string(self.root().join("state/slow-client-calls")).unwrap_or_default();
            if calls.lines().count() >= count {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(4),
                "too few slow calls: {calls}"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    }
    fn job(&self, script: &str, timeout: &str) {
        fs::write(self.root().join(".wrq.toml"), format!("[jobs.gate]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='{timeout}'\ncompose='compose.yml'\nservice='job'\ncommand=['sh','-c',{}]\n", serde_json::to_string(script).unwrap())).unwrap();
    }
    fn submit(&self) -> String {
        let output = self.cmd(&["submit", "gate"]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }
    /// Prepare the same container job as `submit`, for writing directly to the handoff socket.
    fn handoff_submission(&self) -> Request {
        use base64::{engine::general_purpose::STANDARD, Engine};

        let root = self.root();
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        archive
            .append_path_with_name(root.join("compose.yml"), "compose.yml")
            .unwrap();
        let mut request = Request::new("submit");
        request.submission = Some(wrq_manager::Submission {
            id: uuid::Uuid::new_v4().simple().to_string(),
            source: wrq_manager::Source {
                project: "switch-test".into(),
                worktree: root.display().to_string(),
                agent: None,
                branch: None,
                repository: None,
                owner: None,
            },
            job_file: fs::read_to_string(root.join(".wrq.toml")).unwrap(),
            name: "gate".into(),
            args: Vec::new(),
            archive: STANDARD.encode(archive.into_inner().unwrap().finish().unwrap()),
            lease: None,
            lease_window_ms: None,
            rerun_on_loss: false,
            critical: false,
            no_cache: false,
            tla: None,
            expect_source_sha256: None,
        });
        request
    }
    /// Kill the job's container for memory, as the kernel would, once it runs on the fake.
    fn kill_for_memory(&self) {
        let fake = self.docker.as_ref().unwrap();
        let host = format!(
            "label=wrq.host=client-{}",
            self.root().file_name().unwrap().to_string_lossy()
        );
        let start = Instant::now();
        let id = loop {
            let running = fake.docker(&["ps", "--quiet", "--filter", &host]).text();
            if let Some(id) = running.lines().next() {
                break id.to_owned();
            }
            assert!(start.elapsed() < Duration::from_secs(60), "no job ran");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        };
        fake.kill_for_memory(&id);
    }
    fn per_run_volume(&self) {
        let path = self.root().join("compose.yml");
        let compose = fs::read_to_string(&path).unwrap();
        fs::write(
            path,
            format!("{compose}    volumes: [scratch:/scratch]\nvolumes:\n  scratch: {{}}\n"),
        )
        .unwrap();
    }
    fn docker_ok(&self, args: &[&str]) -> String {
        if let Some(fake) = &self.docker {
            let reply = fake.docker(args);
            assert_eq!(reply.code, 0, "docker {args:?}: {}", reply.stderr);
            return reply.text();
        }
        let output = Command::new("timeout")
            .args(["600", "docker"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "docker {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }
    fn assert_resources(&self, present: bool) {
        let host = format!(
            "label=wrq.host=client-{}",
            self.root().file_name().unwrap().to_string_lossy()
        );
        for kind in ["container", "network", "volume"] {
            let mut args = vec![
                kind,
                "ls",
                "--quiet",
                "--filter",
                &host,
                "--filter",
                "label=wrq.job",
            ];
            if kind == "container" {
                args.push("--all");
            }
            let stdout = self.docker_ok(&args);
            assert_eq!(
                !stdout.trim().is_empty(),
                present,
                "unexpected {kind} resources: {stdout}"
            );
        }
    }
    fn signal(child: &Child, signal: &str) {
        assert!(Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap()
            .success());
    }
    fn restart(&mut self) {
        Self::signal(&self.server, "-KILL");
        assert!(!self.server.wait().unwrap().success());
        self.start_server();
    }
    fn start_server(&mut self) {
        self.spawn_server();
        self.wait_ready();
    }
    /// Start the service and return at once, before it answers.
    fn spawn_server(&mut self) {
        self.spawn_server_as(true);
    }

    fn spawn_server_as(&mut self, launcher_child: bool) {
        self.spawn_server_with_address(launcher_child, "127.0.0.1:0");
    }

    fn spawn_server_with_address(&mut self, launcher_child: bool, address: &str) {
        let root = self.root();
        let log = fs::OpenOptions::new()
            .append(true)
            .open(root.join("server.log"))
            .unwrap();
        let mut command = self.cmd(&[
            "serve",
            "--config",
            "host.toml",
            "--host",
            &format!("client-{}", root.file_name().unwrap().to_string_lossy()),
        ]);
        // Most fixtures signal and inspect the service PID directly.
        if launcher_child {
            command.env("WRQ_LAUNCHER_CHILD", "1");
        }
        self.server = command
            .env("WRQ_HTTP_ADDR", address)
            .env("WRQ_RECONNECT_SECS", self.reconnect_secs)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
    }
}

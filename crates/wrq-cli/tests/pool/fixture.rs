#[test]
fn a_preview_of_another_host_is_refused() {
    let fixture = Fixture::new();
    let suffix = fixture
        .root()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let file = fixture.root().join("preview.sqlite");
    wrq_runner::AdoptionPreview {
        host: Some(format!("a-{suffix}")),
        min_age_s: 86400,
        dangling: false,
        images: vec![],
    }
    .save(&file)
    .unwrap();
    let output = fixture
        .command(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--host",
            &format!("b-{suffix}"),
            "--from-preview",
            file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("differs from --host"));
}

#[test]
fn pool_mgr_key_is_not_in_wrq_status() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use std::fmt::Write as _;

    let mut fixture = Fixture::start_hosts(None, true, false);
    let root = fixture.root();
    let pool = root.join("pool.toml");
    let key_file = "coordinator/private-mgr-key";
    let config = fs::read_to_string(&pool).unwrap();
    fs::write(&pool, format!("{config}[mgr]\nkey_file='{key_file}'\n")).unwrap();
    fixture.start_coordinator();

    let key = fs::read(root.join(key_file)).unwrap();
    assert_eq!(key.len(), 32);
    let mut hex = String::new();
    for byte in &key {
        write!(hex, "{byte:02x}").unwrap();
    }
    let b64 = STANDARD.encode(&key);
    fixture.job("true");
    let id = fixture.submit();
    for args in [&["status", &id][..], &["status", &id, "--json"]] {
        let output = fixture.command(args).output().unwrap();
        assert!(output.status.success());
        assert!(!output.stdout.is_empty());
        for stream in [output.stdout, output.stderr] {
            assert!(!stream.windows(key.len()).any(|part| part == key));
            let text = String::from_utf8_lossy(&stream);
            assert!(!text.contains(&hex));
            assert!(!text.contains(&b64));
            assert!(!text.contains("private-mgr-key"));
        }
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    children: Vec<Child>,
    path: String,
    /// First on the test's `PATH`; dropped after the fixture's own cleanup.
    fake: wrq_runner::MockSocketServer,
}

impl Fixture {
    fn new() -> Self {
        Self::with_contact(None)
    }

    fn with_contact(grace: Option<u64>) -> Self {
        Self::start(grace, false)
    }

    fn start(grace: Option<u64>, b_offline: bool) -> Self {
        Self::start_hosts(grace, b_offline, true)
    }

    fn start_hosts(grace: Option<u64>, b_offline: bool, with_coordinator: bool) -> Self {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        for name in ["a", "b", "coordinator", "bin"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        let docker = wrq_runner::MockSocketServer::start();
        let script = format!(
            r#"#!/bin/sh
if [ "$1" = --context ]; then
    context=$2
    shift 6
    [ -f "$WRQ_POOL_TEST_ROOT/$context/offline" ] && exit 1
    WRQ_ROOT="$WRQ_POOL_TEST_ROOT/$context"; export WRQ_ROOT
    if [ "$2" = runner-cpu-load ] && [ -n "${{WRQ_POOL_CAPTURE_CPU_LOAD:-}}" ]; then
        "$WRQ_POOL_TEST_BIN" "$@" > "$WRQ_POOL_CAPTURE_CPU_LOAD" && cat "$WRQ_POOL_CAPTURE_CPU_LOAD"
        exit $?
    fi
    exec "$WRQ_POOL_TEST_BIN" "$@"
fi
exec {} "$@"
"#,
            docker.bin().join("docker").display()
        );
        fs::write(root.join("bin/docker"), script).unwrap();
        fs::set_permissions(root.join("bin/docker"), fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            root.join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        let host = |cpu| {
            let silent = if grace.is_some() { 1 } else { 2 };
            let grace = grace.unwrap_or(20);
            format!("[cpus]\ntla=[]\ngeneral=[{cpu}]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0\n[contact]\nsilent_after='{silent}s'\ndown_after='2s'\nlost_grace='{grace}s'\n")
        };
        fs::write(root.join("a.toml"), host(4)).unwrap();
        fs::write(root.join("b.toml"), host(5)).unwrap();
        let suffix = root.file_name().unwrap().to_string_lossy();
        let pool = ["a", "b"].map(|name| format!("[[hosts]]\nname='{name}-{suffix}'\ncontext='{name}'\nplatform='linux/amd64'\nkinds=['container']\nconfig='{name}.toml'\n")).join("\n");
        fs::write(root.join("pool.toml"), pool).unwrap();
        assert!(Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(&root)
            .status()
            .unwrap()
            .success());
        fs::write(
            root.join(".gitignore"),
            "a/\nb/\ncoordinator/\nbin/\n*.log\n",
        )
        .unwrap();
        fs::write(root.join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    volumes: ['cache:/cache']\n    environment:\n      POOL_VALUE: ${POOL_VALUE:-missing}\nvolumes:\n  cache:\n    external: true\n    name: pool-${POOL_TEST_HOST}-cache\n").unwrap();
        let mut fixture = Self {
            dir,
            children: Vec::new(),
            path,
            fake: docker,
        };
        let hosts: &[&str] = if with_coordinator {
            &["a", "b"]
        } else {
            &["a"]
        };
        for &name in hosts {
            fixture.start_runner(name);
        }
        if b_offline {
            fs::write(root.join("b/offline"), "").unwrap();
        }
        if with_coordinator {
            fixture.start_coordinator();
        }
        fixture
    }

    fn root(&self) -> PathBuf {
        fs::canonicalize(self.dir.path()).unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
        command
            .args(args)
            .current_dir(self.root())
            .env_remove("WRQ_URL")
            .env("XDG_CONFIG_HOME", self.root().join("isolated-config"))
            .env("PATH", &self.path)
            .env("WRQ_CONTAINER_SOCKET", self.fake.socket())
            .env("WRQ_CGROUP_ROOT", self.fake.cgroup_root())
            .env("WRQ_ROOT", self.root().join("coordinator"))
            .env("WRQ_CONTEXT", "coordinator")
            .env("WRQ_POOL_TEST_ROOT", self.root())
            .env("WRQ_POOL_TEST_BIN", env!("CARGO_BIN_EXE_wrq"))
            .env("WRQ_HTTP_ADDR", "127.0.0.1:0")
            .env("WRQ_POLL_MS", "50")
            .env("WRQ_RECONNECT_SECS", "2");
        command
    }

    fn spawn(&mut self, mut command: Command, name: &str) {
        let log = fs::File::create(self.root().join(format!("{name}.log"))).unwrap();
        self.children.push(
            command
                .stdout(log.try_clone().unwrap())
                .stderr(log)
                .spawn()
                .unwrap(),
        );
    }

    fn socket(path: &Path) {
        let start = Instant::now();
        while !path.exists() {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "{}",
                path.display()
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        }
    }

    fn start_runner(&mut self, name: &str) {
        let root = self.root();
        let suffix = root.file_name().unwrap().to_string_lossy();
        let mut command = self.command(&["runner", "--config"]);
        command
            .arg(root.join(format!("{name}.toml")))
            .args(["--host", &format!("{name}-{suffix}")])
            .env("WRQ_ROOT", root.join(name))
            .env("POOL_TEST_HOST", format!("{name}-{suffix}"));
        self.spawn(command, name);
        Self::socket(&root.join(name).join("runner.sock"));
    }

    fn start_coordinator(&mut self) {
        let mut command = self.command(&["coordinate", "--pool"]);
        command.arg(self.root().join("pool.toml"));
        self.spawn(command, "coordinator");
        Self::socket(&self.root().join("coordinator/coordinator.sock"));
    }

    fn job(&self, script: &str) {
        fs::write(self.root().join(".wrq.toml"), format!("[jobs.gate]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='2m'\ncompose='compose.yml'\nservice='job'\nplatforms=['linux/amd64']\nvolumes=['cache']\nenv={{POOL_VALUE='pool-env'}}\ncommand=['sh','-c',{}]\n", serde_json::to_string(script).unwrap())).unwrap();
    }

    fn submit(&self) -> String {
        let output = self.command(&["submit", "gate"]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().into()
    }

    fn status(&self, id: &str) -> Job {
        let mut request = Request::new("status");
        request.id = Some(id.into());
        let mut reply = self.call(&request);
        assert!(reply.error.is_none(), "{:?}", reply.error);
        reply.jobs.remove(0)
    }

    fn call(&self, request: &Request) -> Response {
        let mut child = self
            .command(&["vm", &request.verb])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(child.stdin.take().unwrap(), &request).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        serde_json::from_slice(&output.stdout).unwrap()
    }

    fn running(&self, id: &str) -> Job {
        let start = Instant::now();
        loop {
            let job = self.status(id);
            assert!(job.outcome.is_none(), "{:?}", job.outcome);
            if job.attempt.is_some() {
                return job;
            }
            assert!(
                start.elapsed() < Duration::from_secs(40),
                "{job:?}; coordinator: {}; a: {}; b: {}",
                fs::read_to_string(self.root().join("coordinator.log")).unwrap(),
                fs::read_to_string(self.root().join("a.log")).unwrap(),
                fs::read_to_string(self.root().join("b.log")).unwrap()
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
    }

    fn runner(&self, name: &str, request: &serde_json::Value) -> serde_json::Value {
        let fixture = self.command(&[]);
        let mut child = Command::new(self.root().join("bin/docker"))
            .envs(
                fixture
                    .get_envs()
                    .filter_map(|(key, value)| Some((key, value?))),
            )
            .current_dir(self.root())
            .args(["--context", name])
            .args("exec -i wrq-runner wrq vm".split_whitespace())
            .arg(request["verb"].as_str().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        serde_json::to_writer(&mut input, request).unwrap();
        input.write_all(b"\n").unwrap();
        drop(input);
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

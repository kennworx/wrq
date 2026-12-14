//! Two independent runner processes on the fake Docker. As in client.rs, the transport fixture
//! maps Docker-context exec to the corresponding local vm process; lifecycle calls use the fake.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures identify their call site and JSON fields have asserted shapes"
)]
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use wrq_coordinator::{Job, Request, Response, SqliteStore, Store};

#[test]
fn a_preview_of_another_host_is_refused() {
    let fixture = Fixture::new();
    let suffix = fixture
        .root()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let file = fixture.root().join("preview.json");
    fs::write(
        &file,
        format!(r#"{{"host":"a-{suffix}","min_age_s":86400,"dangling":false,"images":[]}}"#),
    )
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

#[test]
fn pool_runner_restart_adopts_the_same_live_container() {
    let mut fixture = Fixture::start(None, true);
    fixture.job("until test -f /release; do sleep 0.05; done; exit 0");
    let id = fixture.submit();
    let job = fixture.running(&id);
    let mut address = Request::new("pool-runner-address");
    address.id.clone_from(&job.host);
    let reply = fixture.call(&address);
    assert_eq!(reply.error, None);
    assert_eq!(
        reply.pool_runner_address,
        Some(["a".into(), "wrq-runner".into()])
    );
    let mut unknown = address;
    unknown.id = Some("not-in-the-pool".into());
    assert!(fixture.call(&unknown).error.is_some());

    let filter = format!("label=wrq.job={id}");
    let list = ["ps", "--no-trunc", "--quiet", "--filter", &filter];
    let before = fixture.fake.docker(&list);
    assert_eq!(before.code, 0, "{}", before.stderr);
    let container = String::from_utf8(before.stdout).unwrap();
    assert_eq!(container.lines().count(), 1, "{container:?}");
    let container = container.trim();

    let held = fixture.call(&Request::new("queue-hold")).queue_hold;
    assert!(held.is_some());
    let mut runner = fixture.children.remove(0);
    assert!(Command::new("kill")
        .args(["-TERM", &runner.id().to_string()])
        .status()
        .unwrap()
        .success());
    assert!(runner.wait().unwrap().success());
    fixture.start_runner("a");
    let attempt = fixture.runner(
        "a",
        &serde_json::json!({
            "version": wrq_core::PROTOCOL_VERSION, "verb": "runner-poll", "id": id, "after": 0
        }),
    );
    assert_eq!(attempt["attempt"]["phase"], "Running", "{attempt}");
    assert_eq!(attempt["attempt"]["main_container_id"], container);
    let after = fixture.fake.docker(&list);
    assert_eq!(after.code, 0, "{}", after.stderr);
    assert_eq!(String::from_utf8(after.stdout).unwrap().trim(), container);
    assert_eq!(fixture.call(&Request::new("queue-status")).queue_hold, held);

    let release = fixture
        .fake
        .docker(&["exec", container, "touch", "/release"]);
    assert_eq!(release.code, 0, "{}", release.stderr);
    assert!(fixture.command(&["wait", &id]).status().unwrap().success());
    assert_eq!(
        fixture.status(&id).outcome,
        Some(wrq_runner::Outcome::Passed)
    );
}

#[test]
fn docker_pool_resume_checks_the_checkpoint_on_the_owning_host() {
    let mut fixture = Fixture::new();
    assert!(fixture.call(&Request::new("ls")).error.is_none());
    let server = fixture.children.last_mut().unwrap();
    server.kill().unwrap();
    server.wait().unwrap();
    fixture.children.pop();
    fs::remove_file(fixture.root().join("coordinator/coordinator.sock")).unwrap();
    let root = fixture.root();
    let pool_file = root.join("pool.toml");
    fs::write(
        &pool_file,
        fs::read_to_string(&pool_file)
            .unwrap()
            .replace("['container']", "['container','tla']"),
    )
    .unwrap();
    for name in ["a", "b"] {
        let config = root.join(format!("{name}.toml"));
        let cpus = fs::read_to_string(&config)
            .unwrap()
            .replace("tla=[]", "tla=[3]");
        fs::write(
            config,
            format!("{cpus}[sizes.small]\ncpus=1\nmemory='128MiB'\n"),
        )
        .unwrap();
    }
    let mut store = SqliteStore::open(&root.join("coordinator/state.sqlite")).unwrap();
    let mut state = store.load().unwrap().unwrap();
    let host = state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .keys()
        .find(|name| name.starts_with("b-"))
        .unwrap()
        .clone();
    let tree = root.join("coordinator/archives/input");
    fs::create_dir_all(&tree).unwrap();
    fs::write(
        tree.with_extension("tar.gz"),
        "invalid input forces a safe failed start",
    )
    .unwrap();
    let job: Job = serde_json::from_value(serde_json::json!({
        "id":"resume-job","host":host,"source":{"project":"fixture","worktree":"/fixture","agent":null},
        "name":"model","job_file":"[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']\n","args":[],"tree":tree,
        "phase":"Paused","outcome":{"Paused":"at cap"},"submitted_ms":1,"cpu_ids":[],
        "attempt":null,"fault":null,"lease_until":0,"size":"Small",
        "tla":{"configuration":"Spec.cfg","size":"Small","identity":"tlx abc"},
        "checkpoint":{"attempt":"original","recovery":{"cpus":1,"fingerprint":null}}
    })).unwrap();
    state.jobs.insert(job.id.clone(), job);
    store.save(&state).unwrap();
    drop(store);
    // Neither a coordinator-local checkpoint nor one on another runner can satisfy the pin.
    for name in ["a", "coordinator"] {
        fs::create_dir_all(root.join(name).join("attempts/checkpoints/original")).unwrap();
    }
    fixture.start_coordinator();
    let mut request = Request::new("resume");
    request.id = Some("resume-job".into());
    let rejected = fixture.call(&request);
    assert!(
        rejected
            .error
            .as_ref()
            .is_some_and(|error| error.contains("checkpoint") && error.contains("missing")),
        "{rejected:?}"
    );
    assert_eq!(fixture.status("resume-job").attempt_number, 0);
    fs::remove_dir_all(root.join("coordinator/attempts/checkpoints")).unwrap();
    fs::create_dir_all(root.join("b/attempts/checkpoints/original")).unwrap();
    let queued = fixture.call(&request);
    assert!(queued.error.is_none(), "{queued:?}");
    let job = queued.jobs.first().unwrap();
    assert_eq!(job.host.as_ref(), Some(&host));
    assert_eq!(job.phase, wrq_runner::Phase::Queued);
    assert_eq!(job.attempt_number, 1);
    assert!(!root.join("coordinator/attempts/checkpoints").exists());
}

mod image_admission {
    use super::*;

    fn assert_pool_on_a(job: &Job) {
        assert!(job
            .host
            .as_deref()
            .is_some_and(|name| name.starts_with("a-")));
        assert!(job.cpu_ids.is_empty());
        assert_eq!(job.admitted.as_ref().unwrap().pool_size, Some(1));
    }

    fn build(fixture: &Fixture, fail: bool) {
        let root = fixture.root();
        fixture.job("sleep 300");
        let compose = root.join("compose.yml");
        let yaml = fs::read_to_string(&compose).unwrap();
        fs::write(&compose, yaml.replace("image: alpine:3.20", "build: .")).unwrap();
        fs::write(root.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
        let shim = root.join("bin/docker");
        let original = fs::read_to_string(&shim).unwrap();
        let finish = if fail {
            "i=1; while [ $i -le 60 ]; do echo line-$i; i=$((i+1)); done; exit 1"
        } else {
            ":"
        };
        replace_shim(&shim, &format!("#!/bin/sh\nif [ \"$1\" = build ]; then\n  printf '%s\\n' \"$WRQ_ROOT\" >> '{0}/bin/builds'\n  echo \"starting-${{WRQ_ROOT##*/}}\"\n  i=0; while [ ! -e '{0}/bin/release' ] && [ $i -lt 400 ]; do sleep .02; i=$((i+1)); done\n  [ -e '{0}/bin/release' ] || exit 1\n  {finish}\nfi\n{original}", root.display()));
    }

    fn waiting(fixture: &Fixture, id: &str) {
        let start = Instant::now();
        loop {
            let job = fixture.status(id);
            assert_eq!(job.phase, wrq_runner::Phase::Queued, "{job:?}");
            assert!(job.cpu_ids.is_empty() && job.admitted.is_none() && job.host.is_none());
            if job
                .progress
                .and_then(|p| p.waiting_for)
                .is_some_and(|r| r.starts_with("building image ("))
            {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "no image waiting reason"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    }

    fn release(fixture: &Fixture, hosts: &[&str]) {
        let root = fixture.root();
        let builds = fs::read_to_string(root.join("bin/builds")).unwrap();
        let expected = hosts
            .iter()
            .map(|host| format!("{}\n", root.join(host).display()))
            .collect::<String>();
        assert_eq!(builds, expected);
        fs::write(root.join("bin/release"), "").unwrap();
    }

    #[test]
    fn pool_image_build_waits_without_admission_and_shares_failure() {
        let fixture = Fixture::start(None, true);
        build(&fixture, true);
        let ids = [fixture.submit(), fixture.submit()];
        for id in &ids {
            waiting(&fixture, id);
        }
        release(&fixture, &["a"]);
        for id in &ids {
            let output = fixture.command(&["wait", id, "--replay"]).output().unwrap();
            assert_eq!(output.status.code(), Some(70));
            assert!(String::from_utf8_lossy(&output.stderr).contains("image build failed:"));
            let log = String::from_utf8_lossy(&output.stdout);
            assert!(log.starts_with("build: starting-a\n"), "{log}");
            assert!(log.ends_with("build: line-60\n"), "{log}");
            assert_eq!(log.lines().count(), 61, "{log}");
        }
    }

    #[test]
    fn pool_image_build_survives_cancellation_and_coordinator_restart() {
        let mut fixture = Fixture::start(None, true);
        build(&fixture, false);
        let cancelled = fixture.submit();
        waiting(&fixture, &cancelled);
        let output = fixture.command(&["cancel", &cancelled]).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let id = fixture.submit();
        waiting(&fixture, &id);
        let mut coordinator = fixture.children.pop().unwrap();
        coordinator.kill().unwrap();
        coordinator.wait().unwrap();
        fs::remove_file(fixture.root().join("coordinator/coordinator.sock")).unwrap();
        fs::remove_file(fixture.root().join("b/offline")).unwrap();
        shim_exec(
            &fixture,
            "[ \"$context:$*\" = 'a:vm runner-info' ] && sleep .5",
        );
        fixture.start_coordinator();
        waiting(&fixture, &id);
        // Cross the silence threshold, but not the next five-second inventory poll.
        wrq_runner::clock::sleep_blocking(Duration::from_millis(2200));
        waiting(&fixture, &id);
        release(&fixture, &["a"]);
        let job = fixture.running(&id);
        assert_eq!(job.phase, wrq_runner::Phase::Running);
        assert_pool_on_a(&job);
        assert_eq!(
            fs::read_to_string(fixture.root().join("bin/builds"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }

    fn shim_exec(fixture: &Fixture, command: &str) {
        let path = fixture.root().join("bin/docker");
        let script = fs::read_to_string(&path).unwrap();
        replace_shim(
            &path,
            &script.replace("shift 6\n", &format!("shift 6\n{command}\n")),
        );
    }

    fn replace_shim(path: &Path, script: &str) {
        let staged = path.with_extension("new");
        fs::write(&staged, script).unwrap();
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(staged, path).unwrap();
    }

    #[test]
    fn pool_cpuset_exec_defers_while_compose_create_is_in_flight() {
        let fixture = Fixture::new();
        let root = fixture.root();
        let shim = root.join("bin/docker");
        let original = fs::read_to_string(&shim).unwrap();
        replace_shim(&shim, &format!("#!/bin/sh\ncase \"$*\" in\n  compose*' create '*) touch '{0}/bin/creating'; for i in $(seq 1 150); do [ ! -e '{0}/bin/release' ] || break; sleep .02; done; [ -e '{0}/bin/release' ] || exit 1;;\nesac\n{original}", root.display()));
        fixture.job("sleep 300");
        let id = fixture.submit();
        Fixture::socket(&root.join("bin/creating"));
        let host = fixture.status(&id).host.unwrap();
        let name = host.split_once('-').unwrap().0;
        let instance = fs::read_to_string(root.join(name).join("attempts/runner-id")).unwrap();
        let request = serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,
            "verb":"runner-move-cpuset", "id":id, "after":0, "expected_host":host,
            "placement_move":{"instance":instance.trim(), "generation":1, "cpus":[9]}});
        let other = if name == "a" { "b" } else { "a" };
        assert!(fixture.runner(other, &request)["error"]
            .as_str()
            .unwrap()
            .contains("host mismatch"));
        let busy = fixture.runner(name, &request);
        fs::write(root.join("bin/release"), "").unwrap();
        assert!(
            busy["error"]
                .as_str()
                .is_some_and(|error| error.contains("attempt lock busy")),
            "{busy}"
        );
        fixture.running(&id);
        // The runner's background poll can still hold the attempt lock after start.
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let reply = fixture.runner(name, &request);
            if reply["error"].is_null() {
                break;
            }
            assert_eq!(reply["error"], "runner attempt lock busy or poisoned: try_lock failed because the operation would block; retry");
            assert!(Instant::now() < deadline, "{reply}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        assert!(fixture
            .fake
            .calls()
            .iter()
            .any(|call| call.starts_with("update --cpuset-cpus 9 ")));
    }

    #[test]
    fn pool_image_build_waiter_is_placed_again_if_host_goes_silent() {
        // The real pool service checks contact every five seconds; allow seven for placement.
        let fixture = Fixture::start(Some(20), true);
        build(&fixture, true);
        let id = fixture.submit();
        waiting(&fixture, &id);
        let root = fixture.root();
        let log_path = root.join(format!("coordinator/attempts/image-builds/{id}.job-build"));
        let publication = Instant::now();
        let a: serde_json::Value = loop {
            if let Ok(bytes) = fs::read(&log_path) {
                let saved: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                if saved["lines"][0]["text"] == "starting-a" {
                    break saved;
                }
            }
            assert!(publication.elapsed() < Duration::from_secs(2));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        };
        assert_eq!(a["lines"][0]["text"], "starting-a");
        fs::remove_file(root.join("b/offline")).unwrap();
        shim_exec(&fixture, "[ \"$context\" = a ] && context=b");
        let start = Instant::now();
        loop {
            if fs::read_to_string(root.join("bin/builds"))
                .unwrap()
                .lines()
                .count()
                == 2
            {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(7));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        }
        waiting(&fixture, &id);
        release(&fixture, &["a", "b"]);
        let output = fixture
            .command(&["wait", &id, "--replay"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(70));
        assert!(output.stdout.ends_with(b"line-60\n"));
        let b: serde_json::Value = serde_json::from_slice(&fs::read(log_path).unwrap()).unwrap();
        let lines = b["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 62);
        assert_eq!(lines[0], a["lines"][0]);
        assert_eq!(lines[1]["text"], "starting-b");
        assert_eq!(lines[61]["text"], "line-60");
        for (index, line) in lines.iter().enumerate() {
            assert_eq!(line["sequence"], index + 1);
        }
        for (generation, cursor) in a["cursors"].as_object().unwrap() {
            assert_eq!(&b["cursors"][generation], cursor);
        }
        assert_eq!(b["cursors"].as_object().unwrap().len(), 2);
    }

    fn admit_plain(fixture: &Fixture) -> String {
        let compose = fixture.root().join("compose.yml");
        let original = fs::read_to_string(&compose).unwrap();
        fs::write(&compose, original.replace("build: .", "image: alpine:3.20")).unwrap();
        let id = fixture.submit();
        fs::write(compose, original).unwrap();
        id
    }

    #[test]
    fn pool_image_build_rechecks_when_capacity_returns() {
        let fixture = Fixture::start(None, true);
        build(&fixture, false);
        let id = fixture.submit();
        waiting(&fixture, &id);
        let holder = admit_plain(&fixture);
        assert_pool_on_a(&fixture.running(&holder));
        release(&fixture, &["a"]);
        let start = Instant::now();
        let image = loop {
            let output = fixture.fake.docker(&[
                "image",
                "ls",
                "--quiet",
                "--filter",
                "label=wrq.image.runner",
            ]);
            if let Some(image) = output.text().lines().next().filter(|_| {
                fixture
                    .status(&id)
                    .progress
                    .unwrap()
                    .waiting_for
                    .is_none_or(|reason| !reason.starts_with("building image ("))
            }) {
                break image.to_owned();
            }
            assert!(start.elapsed() < Duration::from_secs(3));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        };
        assert_eq!(fixture.fake.docker(&["image", "rm", &image]).code, 0);
        assert!(fixture
            .command(&["cancel", &holder])
            .status()
            .unwrap()
            .success());
        assert_pool_on_a(&fixture.running(&id));
        assert_eq!(
            fs::read_to_string(fixture.root().join("bin/builds"))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }

    #[test]
    fn pool_image_build_copy_does_not_block_an_unrelated_start() {
        let fixture = Fixture::start(None, true);
        build(&fixture, false);
        let root = fixture.root();
        let cp = root.join("bin/cp");
        fs::write(&cp, format!("#!/bin/sh\nif [ \"$1\" = -a ]; then\n touch '{0}/bin/copying'\n i=0; while [ ! -e '{0}/bin/release' ] && [ $i -lt 160 ]; do sleep .02; i=$((i+1)); done\nfi\nexec /bin/cp \"$@\"\n", root.display())).unwrap();
        fs::set_permissions(cp, fs::Permissions::from_mode(0o755)).unwrap();
        let id = fixture.submit();
        let start = Instant::now();
        while !root.join("bin/copying").exists() {
            assert!(start.elapsed() < Duration::from_secs(3));
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        let retained = fixture.runner(
            "a",
            &serde_json::json!({
                "verb": "runner-retain", "version": wrq_core::PROTOCOL_VERSION, "id": "", "after": 0
            }),
        );
        assert!(retained["error"].is_null(), "{retained}");
        let holder = admit_plain(&fixture);
        assert_pool_on_a(&fixture.running(&holder));
        assert!(
            !root.join("bin/builds").exists(),
            "start waited for build preparation"
        );
        fs::write(root.join("bin/release"), "").unwrap();
        assert!(fixture
            .command(&["cancel", &holder])
            .status()
            .unwrap()
            .success());
        assert_pool_on_a(&fixture.running(&id));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            let _signalled = Command::new("kill")
                .args(["-TERM", &child.id().to_string()])
                .status();
            let _waited = child.wait();
        }
        // Remove only the objects that carry one of these two runners' instance ids and their own
        // host name, checked on the inspected labels, including after a panic. A runner that never
        // started has no id and so no objects.
        for name in ["a", "b"] {
            let attempts = self.root().join(name).join("attempts");
            if let Ok(instance) = fs::read_to_string(attempts.join("runner-id")) {
                let instance = instance.trim();
                let filter = format!("label=wrq.image.runner={instance}");
                let images = self
                    .fake
                    .docker(&["image", "ls", "--quiet", "--filter", &filter]);
                for image in images.text().lines() {
                    assert_eq!(self.fake.docker(&["image", "rm", image]).code, 0);
                }
            }
        }
    }
}

#[test]
fn docker_pool_runner_log_records_start_and_poll_phase_marks() {
    let fixture = Fixture::new();
    fixture.job("echo probe");
    let id = fixture.submit();
    let wait = fixture.command(&["wait", &id]);
    let mut bounded = Command::new("timeout");
    bounded
        .arg("4s")
        .arg(wait.get_program())
        .args(wait.get_args())
        .current_dir(fixture.root());
    for (key, value) in wait.get_envs() {
        if let Some(value) = value {
            bounded.env(key, value);
        } else {
            bounded.env_remove(key);
        }
    }
    let output = bounded.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let job = fixture.status(&id);
    let host = job.host.unwrap();
    let log_name = if host.starts_with("a-") {
        "a.log"
    } else {
        "b.log"
    };
    let log = fs::read_to_string(fixture.root().join(log_name)).unwrap();
    let prefix = format!("phase job={id} name=");
    let marks: Vec<_> = log
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix(&prefix)?;
            let (name, time) = rest.split_once(" ms=")?;
            Some((
                name,
                time.split_whitespace().next()?.parse::<u64>().unwrap(),
            ))
        })
        .collect();
    assert!(marks.iter().any(|(name, _)| *name == "exit_noted"));
    let ordered = [
        "runner_start",
        "compose_create_begin",
        "compose_create_end",
        "container_start_begin",
        "container_start_end",
        "exit_seen",
        "outputs_copy_begin",
        "outputs_copy_end",
        "ended_recorded",
        "teardown_begin",
        "teardown_end",
    ];
    let positions: Vec<_> = ordered
        .iter()
        .map(|name| {
            marks
                .iter()
                .position(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("missing {name}: {log}"))
        })
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{marks:?}"
    );
    let times: Vec<_> = positions.iter().map(|index| marks[*index].1).collect();
    assert!(times.windows(2).all(|pair| pair[0] <= pair[1]), "{marks:?}");
    let started = marks
        .iter()
        .find(|(name, _)| *name == "process_started")
        .unwrap()
        .1;
    let exited = marks
        .iter()
        .find(|(name, _)| *name == "process_exited")
        .unwrap()
        .1;
    assert!(
        times[3] <= started && started <= exited && exited <= times[5],
        "{marks:?}"
    );
}

// This case can take just over 5 s: the two-second grace leaves time to observe lost contact
// and its CLI displays before the host-lost outcome, even under load.
#[test]
fn docker_pool_lost_contact_ends_after_grace() {
    lost_contact(false);
}

#[test]
fn docker_pool_returning_runner_reports_finished_job() {
    lost_contact(true);
}

fn lost_contact(returns: bool) {
    let mut fixture = Fixture::with_contact(Some(if returns { 20 } else { 2 }));
    fixture.job("sleep 120");
    let first = fixture.submit();
    let first_job = fixture.running(&first);
    if returns {
        fixture.job("until test -f /release; do sleep 0.05; done; exit 0");
    }
    let second = fixture.submit();
    let second_job = fixture.running(&second);
    assert_ne!(first_job.host, second_job.host);
    let stopped = usize::from(second_job.host.as_ref().unwrap().starts_with("b-"));
    let stopped_name = if stopped == 0 { "a" } else { "b" };
    fs::write(fixture.root().join(stopped_name).join("offline"), "").unwrap();
    fixture.children[stopped].kill().unwrap();
    fixture.children[stopped].wait().unwrap();
    let start = Instant::now();
    loop {
        let job = fixture.status(&second);
        if matches!(job.contact, wrq_core::JobContact::LostContact { .. }) {
            assert!(job.grace_left_secs.is_some());
            for args in [["status", "--all"], ["ls", "--all"]] {
                let output = fixture.command(&args).output().unwrap();
                assert!(output.status.success());
                assert!(String::from_utf8_lossy(&output.stdout).contains("lost contact"));
            }
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "{job:?}");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    }
    if returns {
        // Release the container only after its runner is stopped and lost contact is visible.
        let containers = fixture.fake.docker(&[
            "ps",
            "--quiet",
            "--filter",
            &format!("label=wrq.job={second}"),
        ]);
        assert_eq!(containers.code, 0);
        let container = String::from_utf8(containers.stdout).unwrap();
        let release = fixture
            .fake
            .docker(&["exec", container.trim(), "touch", "/release"]);
        assert_eq!(release.code, 0, "{}", release.stderr);
        let start = Instant::now();
        loop {
            let state = fixture.fake.docker(&["inspect", container.trim()]);
            assert_eq!(state.code, 0);
            let inspected: serde_json::Value = serde_json::from_slice(&state.stdout).unwrap();
            if inspected[0]["State"]["Status"] == "exited" {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "{inspected}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        // The container finished while its runner was stopped; the resumed runner reports it.
        let name = stopped_name;
        let root = fixture.root();
        fs::remove_file(root.join(name).join("offline")).unwrap();
        let suffix = root.file_name().unwrap().to_string_lossy();
        let mut command = fixture.command(&["runner", "--config"]);
        command
            .arg(root.join(format!("{name}.toml")))
            .args(["--host", &format!("{name}-{suffix}")])
            .env("WRQ_ROOT", root.join(name))
            .env("POOL_TEST_HOST", format!("{name}-{suffix}"));
        let log = fs::File::create(root.join(format!("{name}-restart.log"))).unwrap();
        fixture.children[stopped] = command
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let start = Instant::now();
        loop {
            let job = fixture.status(&second);
            if job.outcome.is_some() {
                assert_eq!(job.outcome, Some(wrq_runner::Outcome::Passed));
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{job:?}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
    } else {
        fixture.job("true");
        let queued = fixture.submit();
        assert_eq!(fixture.status(&queued).phase, wrq_runner::Phase::Queued);
        assert!(fixture
            .command(&["cancel", &first])
            .status()
            .unwrap()
            .success());
        let start = Instant::now();
        loop {
            let job = fixture.status(&second);
            if let Some(wrq_runner::Outcome::Error(message)) = job.outcome {
                assert!(message.contains("host lost"));
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{job:?}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
        let start = Instant::now();
        loop {
            let job = fixture.status(&queued);
            if job.outcome.is_some() {
                assert_eq!(job.host, first_job.host);
                assert_eq!(job.outcome, Some(wrq_runner::Outcome::Passed));
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "{job:?}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
        }
    }
}

#[path = "support/runner_contract.rs"]
mod runner_contract;

#[test]
fn docker_pool_relays_streams_environment_and_protocol_errors() {
    let fixture = Fixture::new();
    fixture.job("echo pool-output; echo pool-error >&2; test \"$POOL_VALUE\" = pool-env");
    let id = fixture.submit();
    let output = fixture
        .command(&["wait", &id, "--replay"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("pool-output"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("pool-error"));
    let job = fixture.status(&id);
    let host = if job.host.as_ref().unwrap().starts_with("a-") {
        "a"
    } else {
        "b"
    };
    let other = if host == "a" { "b" } else { "a" };
    assert!(!fixture.root().join(other).join("archives").exists());
    let inventory = fixture.runner(host, &serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"verb":"runner-info","id":"","after":0}));
    assert!(inventory["error"].is_null(), "{inventory}");
    assert_eq!(
        inventory["volumes"].as_array().unwrap().len(),
        1,
        "{inventory}"
    );
    let repeated = fixture.runner(host, &serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"verb":"runner-start","id":id,"job":job,"archive":"ignored on retransmission","after":0}));
    assert_eq!(
        repeated["attempt"]["started_ms"],
        job.attempt.as_ref().unwrap().started_ms
    );
    assert_eq!(
        repeated["attempt"]["platforms"],
        serde_json::json!(["linux/amd64"])
    );
    fixture.job("true");
    let mut declaration = fs::OpenOptions::new()
        .append(true)
        .open(fixture.root().join(".wrq.toml"))
        .unwrap();
    declaration.write_all(b"outputs=['../outside']\n").unwrap();
    drop(declaration);
    let invalid = fixture.submit();
    let output = fixture.command(&["wait", &invalid]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(70),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bad = fixture.runner(
        "a",
        &serde_json::json!({"version":999,"verb":"runner-info","id":"","after":0}),
    );
    assert!(bad["error"].as_str().unwrap().contains("update the runner"));
    let unknown = fixture.runner("a", &serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"verb":"runner-unknown","id":"absent","after":0}));
    assert!(unknown["error"]
        .as_str()
        .unwrap()
        .contains("unknown runner verb"));
}

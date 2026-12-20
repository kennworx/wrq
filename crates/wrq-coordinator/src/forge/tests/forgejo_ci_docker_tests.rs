//! The Forgejo CI path against a fake Forgejo API and a fake `forgejo-runner` image: the service
//! polls, places two waiting handles as CI container jobs that obey the ledger, and a repeated poll
//! or a restart starts nothing new. These run on the fake Docker; the kill of a one-job needs a real
//! one and is in [`e2e`]. Everything created is labelled and removed.
use crate::forgejo_ci_tests::{host, token_file, FakeForgejo, INSTANCE_ROUTE};
use crate::forgejo_job::{ci_job_id, ci_job_request, CiProfile};
use crate::forgejo_registration_tests::{connections, runner_json, TOKEN, UUID};
use crate::{ArchiveLimits, Request, Response, Source, Submission};
use std::{
    fs,
    io::{BufRead, BufReader, Cursor, Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use wrq_runner::{Outcome, Phase};

#[path = "forgejo_ci_e2e_tests.rs"]
mod e2e;

fn docker(args: &[&str]) -> String {
    if let Some(engine) = wrq_runner::MockEngine::current() {
        let reply = engine.docker(args);
        assert_eq!(reply.code, 0, "docker {args:?}: {}", reply.stderr);
        return reply.text().trim().into();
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
    String::from_utf8(output.stdout).unwrap().trim().into()
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(
            started.elapsed() < Duration::from_secs(180),
            "timed out: {what}"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    }
}

/// The fake one-job on the fake Docker: a host of its own, the daemon's socket and an image whose
/// `forgejo-runner` runs on the host, from the container's `/data`. Like the one built for a real
/// Docker it fails unless it can read the config and the registration, sees `DOCKER_HOST` and
/// reaches the daemon, then runs until `/release` exists.
struct OnTheFake {
    host: String,
    image: String,
    _image_guard: crate::docker_fixture_tests::TestImage,
    /// The daemon's socket, a real one, which the one-job's container mounts.
    socket: (PathBuf, std::os::unix::net::UnixListener),
}

impl OnTheFake {
    fn new(fake: &wrq_runner::MockEngine, dir: &Path, host: &str) -> Self {
        let bin = dir.join("image/usr/local/bin");
        fs::create_dir_all(&bin).unwrap();
        let script = bin.join("forgejo-runner");
        fs::write(
            &script,
            "#!/bin/sh\necho \"one-job $*\"\n\
             cat \"$2\" >/dev/null || { echo cannot read config; exit 1; }\n\
             cat .runner >/dev/null 2>&1 || grep -q 'token:' \"$2\" \
             || { echo cannot read registration; exit 1; }\n\
             test \"$DOCKER_HOST\" = unix:///run/wrq-ci/docker.sock || { echo no DOCKER_HOST; exit 1; }\n\
             test -S ../run/wrq-ci/docker.sock || { echo no filtering socket; exit 1; }\n\
             if test \"$5\" = instance-handle; then printf 'task 7 repo is owner/repo\\nBURST';\n\
             else echo 'task 7 repo is owner/repo'; fi\n\
             until test -e ../release; do\n\
               if test -e ../create; then\n\
                 rm ../create\n\
                 curl -fsS --max-time 2 --noproxy '*' --unix-socket ../run/wrq-ci/docker.sock \\\n\
                   -H 'Content-Type: application/json' -d '{\"Image\":\"task\"}' \\\n\
                   http://docker/v1.40/containers/create || exit 1\n\
               fi\n\
               if test -e ../create-tools; then\n\
                 rm ../create-tools\n\
                 curl -sS --max-time 2 --noproxy '*' --unix-socket ../run/wrq-ci/docker.sock \\\n\
                   -H 'Content-Type: application/json' -w '\\n%{http_code}\\n' \\\n\
                   -d '{\"Image\":\"localhost/project:current\",\"Entrypoint\":[\"tail\"],\"hostconfig\":{\"binds\":[\"wrq-tools:/opt/wrq/tools\"],\"mounts\":[{\"type\":\"volume\",\"source\":\"project-cache\",\"target\":\"/cache\"}]}}' \\\n\
                   http://docker/v1.40/containers/create > ../create-result\n\
               fi\n\
               sleep 0.05\n\
             done\n\
             if test \"$5\" = handle-b; then exit 17; fi\n"
                .replace("BURST", &"one-job output\\n".repeat(100)),
        )
        .unwrap();
        fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let image = format!("localhost/wrq-fake-one-job:{host}");
        let test_id = dir.file_name().unwrap().to_string_lossy().into_owned();
        let image_guard = crate::docker_fixture_tests::TestImage::new(&image, &test_id);
        fake.image_with_labels(
            &image,
            &dir.join("image"),
            [("wrq.test.id".into(), test_id)].into(),
        );
        let socket = fs::canonicalize(dir).unwrap().join("docker.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self {
            host: host.to_owned(),
            image,
            _image_guard: image_guard,
            socket: (socket, listener),
        }
    }

    fn socket(&self) -> String {
        self.socket.0.to_string_lossy().into_owned()
    }

    fn assert_create(&self, container: &str, cpuset: &str) {
        docker(&["exec", container, "touch", "/create"]);
        let json = self.answer_create();
        assert_eq!(json["HostConfig"]["CpusetCpus"], cpuset);
        assert!(json["HostConfig"]["Mounts"].is_null());
    }

    fn answer_create(&self) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            assert!(Instant::now() < deadline, "create did not reach upstream");
            let stream = match self.socket.1.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
                    continue;
                }
                Err(error) => panic!("accept upstream create: {error}"),
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            if stream.read_line(&mut line).unwrap() == 0 {
                continue; // Proxy startup checks the upstream connection.
            }
            assert!(line.starts_with("POST /v1.40/containers/create "));
            let mut len = 0;
            loop {
                line.clear();
                assert_ne!(stream.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("content-length: ") {
                    len = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; len];
            stream.read_exact(&mut body).unwrap();
            let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
            stream
                .get_mut()
                .write_all(
                    b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
            return json;
        }
    }
}

struct Service {
    root: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<anyhow::Result<()>>>,
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _joined = thread.join();
        }
    }
}

impl Service {
    fn start(
        root: &Path,
        mut config: wrq_core::HostConfig,
        runner: wrq_runner::RunnerConfig,
        stop: &Arc<AtomicBool>,
    ) -> Self {
        config.disk.min_free_mib = 0;
        config.disk.min_free_percent = 0;
        stop.store(false, Ordering::Relaxed);
        let (thread_root, thread_stop) = (root.to_owned(), Arc::clone(stop));
        let thread = std::thread::spawn(move || {
            crate::service::serve_inner_with_poll(
                &thread_root,
                config,
                runner,
                120_000,
                ArchiveLimits::default(),
                Duration::from_secs(180),
                &thread_stop,
                None,
                None,
                20,
                None,
                None,
                None,
            )
            .map(|_switch| ())
        });
        let service = Self {
            root: root.to_owned(),
            stop: Arc::clone(stop),
            thread: Some(thread),
        };
        wait_for("the coordinator socket", || {
            root.join("coordinator.sock").exists()
        });
        crate::service_tests::wait_recovered(root);
        service
    }

    fn call(&self, request: &Request) -> Response {
        let mut output = Vec::new();
        crate::proxy(
            &self.root,
            &request.verb,
            Cursor::new(format!("{}\n", serde_json::to_string(request).unwrap())),
            &mut output,
        )
        .unwrap();
        let response: Response = serde_json::from_slice(&output).unwrap();
        assert_eq!(response.error, None);
        response
    }

    fn jobs(&self) -> Vec<crate::Job> {
        self.call(&Request::new("ls")).jobs
    }

    fn phase(&self, id: &str) -> Option<Phase> {
        self.jobs()
            .iter()
            .find(|job| job.id == id)
            .map(|job| job.phase)
    }

    fn progress(&self, id: &str) -> String {
        let mut request = Request::new("wait");
        request.id = Some(id.into());
        self.call(&request).progress
    }

    fn submit(&self, id: &str) {
        let mut request = Request::new("submit");
        request.submission = Some(Submission {
            id: id.into(),
            source: Source {
                project: "test".into(),
                worktree: "/test".into(),
                agent: None,
                branch: None,
                repository: None,
                owner: None,
            },
            job_file: "[jobs.test]\nkind='container'\ncpus=4\nmemory='64MiB'\ntimeout='300s'\n\
                       compose='compose.yml'\nservice='job'"
                .into(),
            name: "test".into(),
            args: vec![],
            archive: crate::archive_tests::archive_files(&[(
                "compose.yml",
                "services:\n  job:\n    image: alpine:3.20\n    \
                 command: [sh, -c, 'until test -e /release; do sleep 0.05; done']\n",
            )]),
            lease: Some("fixture-lease".into()),
            lease_window_ms: None,
            rerun_on_loss: false,
            critical: false,
            no_cache: false,
            tla: None,
            expect_source_sha256: None,
        });
        self.call(&request);
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap().unwrap();
    }
}

fn containers(host: &str, job: &str) -> Vec<String> {
    docker(&[
        "ps",
        "--quiet",
        "--filter",
        &format!("label=wrq.job={job}"),
        "--filter",
        &format!("label=wrq.host={host}"),
    ])
    .split_whitespace()
    .map(str::to_owned)
    .collect()
}

fn read_in(container: &str, path: &str) -> String {
    docker(&["exec", container, "cat", path])
}

fn release(host: &str, job: &str) {
    wait_for("the job's container", || !containers(host, job).is_empty());
    docker(&["exec", &containers(host, job)[0], "touch", "/release"]);
}

#[test]
fn pool_forgejo_named_registration_starts_on_the_less_loaded_host() {
    pool_forgejo_named_registration(Card::Present);
}

#[test]
fn pool_forgejo_named_registration_refuses_a_missing_secret() {
    pool_forgejo_named_registration(Card::Absent);
}

#[test]
fn pool_forgejo_named_registration_refuses_a_fifo_without_a_writer() {
    pool_forgejo_named_registration(Card::Fifo);
}

#[test]
fn pool_forgejo_named_registration_retains_the_pin_for_host_local_files() {
    for local_path in [
        "ca_file='/only-on-settings/ca.pem'",
        "docker_socket='/only-on-settings/engine.sock'",
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let pool = forgejo_pool_with_busier_settings_host(dir.path(), "runner:fake", local_path);
        let mut mgr = enqueue_named_forgejo(dir.path(), pool);
        assert_eq!(
            mgr.state
                .pool
                .as_mut()
                .unwrap()
                .admit_next(|_| true)
                .unwrap()
                .host,
            "0",
            "{local_path}"
        );
    }
}

#[derive(Clone, Copy)]
enum Card {
    Present,
    Absent,
    Fifo,
}

fn pool_forgejo_named_registration(card: Card) {
    use crate::runner_transport::RunnerRequest;
    use std::os::unix::fs::PermissionsExt;

    let present = matches!(card, Card::Present);
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let created = OnTheFake::new(&fake, &root, "1");
    // The inspecting runner translates the standard engine path to this fixture's own socket.
    let engine = format!(
        "{}:{}",
        wrq_core::ForgejoConfig::DEFAULT_DOCKER_SOCKET,
        created.socket()
    );
    assert_eq!(
        fake.docker(&["create", "--name", "named-runner", "-v", &engine, "alpine"])
            .code,
        0
    );
    std::env::set_var("WRQ_RUNNER_CONTAINER", "named-runner");
    let secrets = root.join("runner-secrets");
    fs::create_dir(&secrets).unwrap();
    std::env::set_var("WRQ_RUNNER_SECRETS_DIR", &secrets);
    // A deliberately unusable test value, not a Forgejo credential.
    let registration =
        r#"{"uuid":"test-runner","address":"https://forge.invalid/","token":"not-a-credential"}"#;
    let file = secrets.join("ci-card");
    match card {
        Card::Present => {
            fs::write(&file, registration).unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
        }
        Card::Absent => (),
        Card::Fifo => assert!(Command::new("mkfifo")
            .arg("-m")
            .arg("600")
            .arg(file)
            .status()
            .unwrap()
            .success()),
    }
    let pool = forgejo_pool_with_busier_settings_host(&root, &created.image, "");
    let mut mgr = enqueue_named_forgejo(&root, pool);
    let placed = mgr
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    assert_eq!(placed.host, "1");
    let id = placed.admission.id.to_string();
    let mut job = mgr.state.jobs[&id].clone();
    job.host = Some(placed.host);
    job.cpu_ids.clone_from(&placed.admission.cpus);
    let origin = crate::forge_adapter::Forgejo::job_config(&mgr.state, &job).unwrap();
    assert_eq!(origin.api_url, "https://forge.invalid/api/v1");
    let mut request = RunnerRequest::new("runner-start", &id);
    let compose = job.ci.as_ref().unwrap().compose();
    request.archive = Some(crate::archive_tests::archive_files(&[(
        crate::forgejo_job::COMPOSE_FILE,
        &compose,
    )]));
    request.job = Some(job);
    request.admission = Some(placed.admission);
    let payload = serde_json::to_value(&request).unwrap();
    assert_eq!(payload["job"]["ci"]["registration_secret"], "ci-card");
    assert_eq!(payload["job"]["ci"]["registration_file"], "");
    let wire = payload.to_string();
    assert!(!wire.contains("/mgr-only/"));
    assert!(!wire.contains("not-a-credential"));
    let runner_root = root.join("runner");
    let runner = Arc::new(
        wrq_runner::Runner::open(
            runner_root.join("attempts"),
            wrq_runner::RunnerConfig {
                host: "1".into(),
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let reply = forgejo_start_wire(&runner_root, &runner, &wire);
    let containers = containers("1", &id);
    if present {
        assert!(reply.error.is_none(), "{:?}", reply.error);
        assert_eq!(reply.attempt.unwrap().host, "1");
        assert_eq!(read_in(&containers[0], "/data/.runner"), registration);
        release("1", &id);
        wait_for("one-job cleanup", || {
            runner.poll(&id).unwrap().phase == Phase::Ended
        });
        assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
    } else {
        assert_eq!(
            reply.error.as_deref(),
            Some("cannot read Forgejo registration secret \"ci-card\"")
        );
        assert!(reply.safe_to_release);
        assert!(containers.is_empty());
    }
    assert_eq!(fake.docker(&["rm", "named-runner"]).code, 0);
}

fn enqueue_named_forgejo(
    root: &Path,
    pool: wrq_core::Pool,
) -> crate::Coordinator<crate::SqliteStore> {
    let mut mgr = crate::Coordinator::open_pool(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.to_owned(),
        pool,
        120_000,
    )
    .unwrap();
    assert!(mgr
        .place_ci_jobs(&crate::forgejo_ci_tests::waiting(&["named"]), 1, 60_000)
        .unwrap()
        .is_none());
    mgr
}

fn forgejo_pool_with_busier_settings_host(
    root: &Path,
    image: &str,
    extras: &str,
) -> wrq_core::Pool {
    use wrq_core::{HostConfig, JobId, JobKind, JobRequest};

    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let resources = "[cpus]\ngeneral=[0,1,2,3]\ntla=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n";
    let config = HostConfig::parse(&format!(
        "{resources}[forges.forgejo]\nkind='forgejo'\napi_url='https://forge.invalid/api/v1'\n\
         repositories=['owner/repo']\ntoken_file='/mgr-only/token'\nregistration_file='/mgr-only/card'\n\
         registration_secret='ci-card'\nimage={image:?}\nconfig_dir={:?}\ndefault_cpus=2\n{extras}\n",
        root.join("config"),
    ))
    .unwrap();
    let first = &mut pool.hosts.get_mut("0").unwrap().ledger;
    first.reload(config);
    first
        .submit(JobRequest {
            id: JobId::new("holder"),
            kind: JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(128),
            size: None,
        })
        .unwrap();
    first.admit_matching(|_| true).unwrap();
    pool.hosts
        .get_mut("1")
        .unwrap()
        .ledger
        .reload(HostConfig::parse(resources).unwrap());
    pool
}

fn forgejo_start_wire(
    root: &Path,
    runner: &Arc<wrq_runner::Runner>,
    wire: &str,
) -> crate::runner_transport::RunnerReply {
    let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let root = root.to_owned();
    let runner = Arc::clone(runner);
    // Read with a deadline before joining so a stuck open cannot hang the regression test.
    let task = std::thread::spawn(move || {
        crate::runner_service::respond(
            &root,
            &runner,
            &crate::runner_service::AttemptLocks::default(),
            &std::sync::RwLock::new(()),
            server,
            ArchiveLimits::default(),
        );
    });
    writeln!(client, "runner-start\n{wire}").unwrap();
    let reply = serde_json::from_reader(client).expect("runner replied before the read deadline");
    task.join().unwrap();
    reply
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario: place, queue behind a holder, dedupe, restart, run in order"
)]
fn docker_forgejo_ci_places_deduplicates_and_obeys_the_ledger() {
    let fake_docker = wrq_runner::MockEngine::install();
    let info: serde_json::Value =
        serde_json::from_str(&docker(&["info", "--format", "{{json .}}"])).unwrap();
    assert!(info["NCPU"].as_u64().unwrap() >= 4, "needs 4 Docker CPUs");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let created = OnTheFake::new(&fake_docker, dir.path(), "forgejo-ci");

    // The config and the registration live where the service runs, which is also where it
    // copies them from; only the Docker socket is a path of the daemon's host.
    let registration = dir.path().join("registration");
    fs::write(&registration, runner_json()).unwrap();
    fs::set_permissions(
        &registration,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let fake = FakeForgejo::start(&[]);
    let mut config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let mut snapshot = serde_json::to_value(&config).unwrap();
    // Keep the CI cap assertion on the always-on tests pool.
    snapshot["container_memory_cap_mib"] = serde_json::json!(4096);
    snapshot["disk"] = serde_json::json!({"min_free_mib": 0, "min_free_percent": 0});
    config = serde_json::from_value(snapshot).unwrap();
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    // Poll on every service pass here so repeated-handle assertions do not wait on wall time.
    forgejo.poll_interval_secs = 0;
    forgejo.image.clone_from(&created.image);
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.docker_socket = created.socket();
    let ids: Vec<_> = ["handle-a", "handle-b"].map(ci_job_id).into();
    let files: Vec<_> = ["handle-a", "handle-b"]
        .map(|handle| {
            ci_job_request(handle, "owner/repo", CiProfile::DEFAULT, forgejo)
                .unwrap()
                .config_file
        })
        .into();
    let runner = wrq_runner::RunnerConfig {
        host: created.host.clone(),
        stop_grace: Duration::from_secs(1),
        ..wrq_runner::RunnerConfig::default()
    };

    // A test job holds all four CPUs; a second test job waits behind it.
    let service = Service::start(&root, config.clone(), runner.clone(), &stop);
    service.submit("hold");
    wait_for("the holder to run", || {
        service.phase("hold") == Some(Phase::Running)
    });
    service.submit("later");

    // Two handles become two CI jobs, queued ahead of the test job that was waiting first.
    *fake.handles.lock().unwrap() = vec!["handle-a".into(), "handle-b".into()];
    wait_for("both CI jobs to be queued", || {
        ids.iter()
            .all(|id| service.phase(id) == Some(Phase::Queued))
    });
    assert!(service.progress(&ids[0]).starts_with("queued, position 1"));
    assert!(service.progress(&ids[1]).starts_with("queued, position 2"));
    assert!(service.progress("later").starts_with("queued, position 3"));

    // The same handles polled again start nothing new.
    let polled = fake.requests.load(Ordering::SeqCst);
    wait_for("more polls", || {
        fake.requests.load(Ordering::SeqCst) >= polled + 3
    });
    assert_eq!(service.jobs().len(), 4);

    // Room appears: the first CI job runs with the profile's CPUs and the lower container cap.
    release(&created.host, "hold");
    wait_for("the first CI job to run", || {
        service.phase(&ids[0]) == Some(Phase::Running)
    });
    assert_eq!(
        service.phase(&ids[1]),
        Some(Phase::Queued),
        "no room for the second"
    );
    assert_eq!(service.phase("later"), Some(Phase::Queued));
    wait_for("the first CI job's container", || {
        !containers(&created.host, &ids[0]).is_empty()
    });
    let first = containers(&created.host, &ids[0]);
    assert_eq!(first.len(), 1);
    let state = wrq_runner::read_attempt_readonly(&root.join("attempts"), &ids[0])
        .unwrap()
        .unwrap();
    assert_eq!(state.timeout_ms, 10_920_000);
    let inspect: serde_json::Value =
        serde_json::from_str(&docker(&["inspect", &first[0]])).unwrap();
    let container = &inspect[0];
    assert_eq!(container["HostConfig"]["CpusetCpus"], "0-3");
    assert_eq!(container["HostConfig"]["Memory"], 4_u64 << 30);
    // The image says user 1000; the one-job overrides it to root, which is what lets it read the
    // private files and use the root-owned socket (the fake fails to start otherwise).
    assert_eq!(container["Config"]["User"], "0:0");
    assert_eq!(
        container["Config"]["Cmd"],
        serde_json::json!([
            "forgejo-runner",
            "--config",
            "/data/config.yaml",
            "one-job",
            "--handle",
            "handle-a"
        ])
    );
    // The container holds the generated config for its CPUs and the registration, copied in.
    let mounted = read_in(&first[0], "/data/config.yaml");
    assert_eq!(mounted, fs::read_to_string(&files[0]).unwrap().trim());
    assert!(mounted.contains("options: --memory 4096m"));
    assert!(!mounted.contains("--cpuset-cpus"));
    // The fake supplies no workflow metadata; the job starts without a workflow label.
    assert!(!mounted.contains("wrq.source.workflow="));
    let job = service
        .jobs()
        .into_iter()
        .find(|job| job.id == ids[0])
        .unwrap();
    assert!(job.figures_key().is_none());
    assert_eq!(job.admitted.unwrap().cpus, 4);
    let runner_config: serde_norway::Value = serde_norway::from_str(&mounted).unwrap();
    let network = runner_config["container"]["network"].as_str().unwrap();
    assert!(container["NetworkSettings"]["Networks"]
        .get(network)
        .is_some());
    assert_eq!(read_in(&first[0], "/data/.runner"), runner_json());
    assert_eq!(
        docker(&["exec", &first[0], "sh", "-c", "echo $DOCKER_HOST"]),
        "unix:///run/wrq-ci/docker.sock"
    );
    let filter = root
        .join("attempts/ci-sockets")
        .join(&ids[0])
        .join("socket");
    assert!(container["Mounts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| { m["Destination"] == "/run/wrq-ci" && m["Source"].as_str() == filter.to_str() }));
    created.assert_create(&first[0], "0,1,2,3");
    let orphan = root.join("attempts/ci-sockets/ci-orphan/socket");
    fs::create_dir_all(&orphan).unwrap();

    // A restart keeps the container, forgets nothing and starts nothing new, though Forgejo
    // still lists both handles as waiting.
    service.stop();
    let service = Service::start(&root, config.clone(), runner.clone(), &stop);
    let polled = fake.requests.load(Ordering::SeqCst);
    wait_for("polls after the restart", || {
        fake.requests.load(Ordering::SeqCst) >= polled + 3
    });
    assert_eq!(service.jobs().len(), 4);
    assert_eq!(containers(&created.host, &ids[0]), first);
    created.assert_create(&first[0], "0,1,2,3");
    assert!(!orphan.exists());
    assert_eq!(service.phase(&ids[1]), Some(Phase::Queued));

    // A stale upstream for a survivor must not stop recovery or the next job.
    service.stop();
    let saved_upstream = filter.parent().unwrap().join("ci-upstream");
    fs::write(
        saved_upstream,
        root.join("missing-upstream").to_str().unwrap(),
    )
    .unwrap();
    let service = Service::start(&root, config, runner, &stop);
    assert_eq!(containers(&created.host, &ids[0]), first);
    assert!(!filter.join("docker.sock").exists());

    // Each runs in turn, the CI jobs before the waiting test job, and all end cleanly.
    for (index, id) in [&ids[0], &ids[1], &"later".to_owned()]
        .into_iter()
        .enumerate()
    {
        if index == 1 {
            wait_for("the second CI job's container", || {
                !containers(&created.host, id).is_empty()
            });
            let second = containers(&created.host, id);
            assert_eq!(
                read_in(&second[0], "/data/config.yaml"),
                fs::read_to_string(&files[1]).unwrap().trim()
            );
        }
        if index == 0 {
            fake.hold_tasks.store(true, Ordering::SeqCst);
        } else if index == 1 {
            *fake.task_body.lock().unwrap() =
                r#"{"workflow_runs":[{"id":7,"status":"success"}]}"#.into();
        }
        release(&created.host, id);
        if index == 0 {
            wait_for("the delayed task read", || {
                fake.task_requests.load(Ordering::SeqCst) == 1
            });
            wait_for("the second admission during the read", || {
                service.phase(&ids[1]) == Some(Phase::Running)
            });
            let before = service
                .jobs()
                .into_iter()
                .find(|job| job.id == "later")
                .unwrap()
                .lease_until;
            let mut renew = Request::new("wait");
            renew.id = Some("later".into());
            renew.worktree = Some("/test".into());
            renew.lease = Some("fixture-lease".into());
            service.call(&renew);
            let after = service
                .jobs()
                .into_iter()
                .find(|job| job.id == "later")
                .unwrap()
                .lease_until;
            assert!(after > before);
            let finishing = service
                .jobs()
                .into_iter()
                .find(|job| &job.id == id)
                .unwrap();
            assert_eq!(finishing.phase, Phase::Stopping);
            assert!(finishing.cleaning_up);
            assert!(finishing.outcome.is_none());
            fake.hold_tasks.store(false, Ordering::SeqCst);
        }
        wait_for("the job to end", || service.phase(id) == Some(Phase::Ended));
        let job = service
            .jobs()
            .into_iter()
            .find(|job| &job.id == id)
            .unwrap();
        let expected = if index == 0 {
            Outcome::Failed(1)
        } else {
            Outcome::Passed
        };
        assert_eq!(job.outcome, Some(expected), "{id}");
        if index < 2 {
            let (status, exit) = if index == 0 {
                ("failure", 0)
            } else {
                ("success", 17)
            };
            assert_eq!(job.attempts[0].exit_code, Some(exit));
            assert!(job
                .attempt
                .unwrap()
                .diagnostics
                .contains(&format!("forgejo task 7: {status}; one-job exit {exit}")));
        }
    }
    assert!(!filter.exists());
    assert_eq!(
        docker(&[
            "ps",
            "--all",
            "--quiet",
            "--filter",
            &format!("label=wrq.host={}", created.host)
        ]),
        ""
    );
    service.stop();
    assert_eq!(fake_docker.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn pooled_ci_jobs_share_cpuset_and_keep_profile_quota() {
    let fake_docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let created = OnTheFake::new(&fake_docker, dir.path(), "forgejo-pool");
    let registration = dir.path().join("registration");
    fs::write(&registration, runner_json()).unwrap();
    fs::set_permissions(
        &registration,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let fake = FakeForgejo::start(&["pool-a", "pool-b", "pool-c"]);
    let base = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let mut config = wrq_core::HostConfig::parse("[admit_by_history]\ncpu=true\n[cpus]\ngeneral=[0,1,2,3,4,5,6,7]\ntla=[]\n[memory]\ntotal='32GiB'\nreserve='1GiB'\n").unwrap();
    config.disk.min_free_mib = 0;
    config.disk.min_free_percent = 0;
    config.forges = base.forges;
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    forgejo.poll_interval_secs = 0;
    forgejo.image.clone_from(&created.image);
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.docker_socket = created.socket();
    let runner = wrq_runner::RunnerConfig {
        host: created.host.clone(),
        stop_grace: Duration::from_secs(1),
        ..wrq_runner::RunnerConfig::default()
    };
    let service = Service::start(&root, config, runner, &stop);
    let ids = [ci_job_id("pool-a"), ci_job_id("pool-b")];
    for id in &ids {
        wait_for("pooled CI container", || {
            service.phase(id) == Some(Phase::Running) && !containers(&created.host, id).is_empty()
        });
        let config = read_in(&containers(&created.host, id)[0], "/data/config.yaml");
        assert!(!config.contains("--cpuset-cpus"), "{config}");
        assert_eq!(
            fs::read_to_string(root.join("attempts/ci-sockets").join(id).join("ci-cpuset"))
                .unwrap(),
            "0,1,2,3,4,5,6,7"
        );
        assert!(config.contains("--cpus 4"), "{config}");
        assert!(!config.contains("wrq.source.workflow="));
        let job = service
            .jobs()
            .into_iter()
            .find(|job| &job.id == id)
            .unwrap();
        assert!(job.figures_key().is_none());
        assert_eq!(job.admitted.unwrap().cpus, 4);
    }
    let third = ci_job_id("pool-c");
    wait_for("third CI job queued at declared CPUs", || {
        service.phase(&third) == Some(Phase::Queued)
    });
    for id in &ids {
        release(&created.host, id);
        wait_for("pooled CI job to end", || {
            service.phase(id) == Some(Phase::Ended)
        });
    }
    release(&created.host, &third);
    wait_for("third CI job to end", || {
        service.phase(&third) == Some(Phase::Ended)
    });
    service.stop();
    assert_eq!(fake_docker.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn forgejo_workflow_tools_mount_runner_scripts_read_only() {
    workflow_tools(false);
}

#[test]
fn forgejo_workflow_tools_refuse_create_when_scripts_cannot_be_mounted() {
    workflow_tools(true);
}

fn workflow_tools(block_source: bool) {
    let fake_docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let created = OnTheFake::new(&fake_docker, dir.path(), "workflow-tools");
    let fake = FakeForgejo::start(&["tools-handle"]);
    let registration = dir.path().join("registration");
    fs::write(&registration, runner_json()).unwrap();
    fs::set_permissions(
        &registration,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let mut config = host(
        &fake.url,
        &token_file(dir.path()),
        dir.path().to_str().unwrap(),
    );
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    forgejo.image.clone_from(&created.image);
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.docker_socket = created.socket();
    let runner = wrq_runner::RunnerConfig {
        host: created.host.clone(),
        ..wrq_runner::RunnerConfig::default()
    };
    let service = Service::start(&root, config, runner, &Arc::new(AtomicBool::new(false)));
    let id = ci_job_id("tools-handle");
    wait_for("the tools workflow's one-job", || {
        !containers(&created.host, &id).is_empty()
    });
    let container = containers(&created.host, &id).remove(0);
    if block_source {
        fs::write(
            root.join("attempts/ci-sockets").join(&id).join("tools-bin"),
            "not a directory",
        )
        .unwrap();
    }
    docker(&[
        "exec",
        &container,
        "touch",
        "/create-result",
        "/create-tools",
    ]);
    if block_source {
        let mut result = String::new();
        wait_for("the create response", || {
            let reply = fake_docker.docker(&["exec", &container, "cat", "/create-result"]);
            if reply.code != 0 {
                return false;
            }
            result = reply.text().trim().into();
            result.lines().last().is_some_and(|line| line.len() == 3)
        });
        assert!(
            result.contains("cannot mount wrq tools scripts"),
            "{result}"
        );
        assert!(result.ends_with("502"), "{result}");
        while let Ok((stream, _)) = created.socket.1.accept() {
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut request = String::new();
            // Only the socket's startup connection check can reach the engine.
            assert_eq!(
                BufReader::new(stream).read_line(&mut request).unwrap(),
                0,
                "{request}"
            );
        }
    } else {
        let json = created.answer_create();
        assert_eq!(json["Image"], "localhost/project:current");
        assert_eq!(json["Entrypoint"], serde_json::json!(["tail"]));
        assert_eq!(
            json["HostConfig"]["Binds"],
            serde_json::json!(["wrq-tools:/opt/wrq/tools"])
        );
        assert!(json["HostConfig"].get("binds").is_none());
        assert!(json["HostConfig"].get("mounts").is_none());
        assert_eq!(
            json["HostConfig"]["Mounts"][0],
            serde_json::json!({"Type": "volume", "Source": "project-cache", "Target": "/cache"})
        );
        let mount = &json["HostConfig"]["Mounts"][1];
        assert_eq!(mount["Target"], "/opt/wrq/bin");
        assert_eq!(mount["Type"], "bind");
        assert_eq!(mount["ReadOnly"], true);
        for script in ["wrq-tools-exec", "wrq-tools-install", "wrq-tools-env"] {
            assert!(Path::new(mount["Source"].as_str().unwrap())
                .join(script)
                .is_file());
        }
    }
    release(&created.host, &id);
    wait_for("the tools workflow to end", || {
        service.phase(&id) == Some(Phase::Ended)
    });
    service.stop();
    assert_eq!(fake_docker.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn docker_forgejo_instance_scope_runs_a_job_of_an_unlisted_repository() {
    let fake_docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let created = OnTheFake::new(&fake_docker, dir.path(), "forgejo-instance");
    let registration = dir.path().join("registration");
    fs::write(&registration, connections()).unwrap();
    fs::set_permissions(
        &registration,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    // Waiting handles are served only on the admin route for the unlisted repository.
    let fake = FakeForgejo::start_at(INSTANCE_ROUTE, &["instance-handle"]);
    *fake.task_body.lock().unwrap() = r#"{"workflow_runs":[{"id":7,"status":"success"}]}"#.into();
    let mut config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    config.disk.min_free_mib = 0;
    config.disk.min_free_percent = 0;
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    forgejo.scope = wrq_core::ForgejoScope::Instance;
    forgejo.repositories = vec![];
    forgejo.image.clone_from(&created.image);
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.docker_socket = created.socket();
    let id = ci_job_id("instance-handle");
    let runner = wrq_runner::RunnerConfig {
        log_cap: 1024,
        host: created.host.clone(),
        stop_grace: Duration::from_secs(1),
        ..wrq_runner::RunnerConfig::default()
    };
    let service_config = config.clone();
    let service = Service::start(&root, config, runner.clone(), &stop);
    wait_for("the CI job to run", || {
        service.phase(&id) == Some(Phase::Running)
    });
    let job = service.jobs().into_iter().find(|job| job.id == id).unwrap();
    assert_eq!(job.source.project, "repo-42");
    wait_for("the CI job's container", || {
        !containers(&created.host, &id).is_empty()
    });
    let container = containers(&created.host, &id);
    // A connections registration is in the container's config, announced with labels, and is no
    // `.runner`; the host's copy of the config (it holds the token) is gone and the token is in
    // no argument or environment of the container.
    let mounted: serde_norway::Value =
        serde_norway::from_str(&read_in(&container[0], "/data/config.yaml")).unwrap();
    let options = mounted["container"]["options"].as_str().unwrap();
    assert!(
        options.contains("--label wrq.source.project=repo-42"),
        "{options}"
    );
    assert!(
        options.contains("--label wrq.source.repo_id=42"),
        "{options}"
    );
    assert!(options.contains("--label wrq.name=gate"), "{options}");
    let connection = &mounted["server"]["connections"]["forgejo"];
    assert_eq!(connection["token"], TOKEN);
    assert_eq!(connection["uuid"], UUID);
    assert!(connection["labels"]
        .as_sequence()
        .is_some_and(|labels| !labels.is_empty()));
    if let Some(engine) = wrq_runner::MockEngine::current() {
        assert!(!engine
            .container_dir(&container[0])
            .is_some_and(|dir| dir.join("data/.runner").exists()));
    } else {
        assert!(!Command::new("docker")
            .args(["exec", &container[0], "test", "-e", "/data/.runner"])
            .status()
            .unwrap()
            .success());
    }
    let inspected = docker(&["inspect", "--format", "{{json .Config}}", &container[0]]);
    assert!(!inspected.contains(TOKEN), "{inspected}");
    let host_config = ci_job_request(
        "instance-handle",
        "repo-42",
        CiProfile::DEFAULT,
        service_config.only_forgejo().unwrap(),
    )
    .unwrap()
    .config_file;
    // The service removes it once the start returns, which is after the container is there.
    wait_for("the host's copy of the config to be removed", || {
        !host_config.exists()
    });
    service.stop();
    release(&created.host, &id);
    let mut retention = runner.clone();
    retention.retention_age = Duration::ZERO;
    let standalone = wrq_runner::Runner::open(root.join("attempts"), retention).unwrap();
    wait_for("maintenance to settle the attempt locally", || {
        standalone.maintain().unwrap();
        standalone
            .recover_attempt(&id)
            .is_ok_and(|attempt| attempt.cleaned)
    });
    assert!(
        standalone.directory(&id).exists(),
        "no coordinator confirmation yet"
    );
    let retained = standalone.recover_attempt(&id).unwrap();
    assert!(retained.replay_line_count().unwrap() >= 100);
    assert_eq!(fake.task_requests.load(Ordering::SeqCst), 0);
    drop(standalone);
    let service = Service::start(&root, service_config, runner, &stop);
    wait_for("the recovered job to settle from Forgejo", || {
        service.phase(&id) == Some(Phase::Ended)
    });
    let ended = service.jobs().into_iter().find(|job| job.id == id).unwrap();
    assert_eq!(ended.outcome, Some(Outcome::Passed));
    assert_eq!(ended.attempts[0].exit_code, Some(0));
    assert_eq!(fake.task_requests.load(Ordering::SeqCst), 1);
    service.stop();
    assert_eq!(fake_docker.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

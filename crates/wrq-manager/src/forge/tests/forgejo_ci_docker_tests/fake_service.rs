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

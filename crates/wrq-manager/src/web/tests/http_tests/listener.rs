#[test]
fn http_waits_for_initialization_and_closes_on_startup_failure() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (_lock, _listener, _path) = crate::service::claim(root.path()).unwrap();
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    let mut socket = TcpStream::connect(http.address()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    write!(
        socket,
        "GET /api/v1/status HTTP/1.0\r\nHost: fixture\r\n\r\n"
    )
    .unwrap();
    let mut bytes = [0; 1024];
    assert!(
        socket.read(&mut bytes).is_err(),
        "answered before initialization"
    );
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let result = crate::service::serve_inner(
        root.path(),
        config,
        wrq_runner::RunnerConfig::default(),
        120_000,
        crate::ArchiveLimits::default(),
        Duration::from_secs(180),
        &Arc::default(),
        None,
        Some(http),
    );
    assert!(result
        .err()
        .unwrap()
        .to_string()
        .contains("another coordinator"));
    match socket.read(&mut bytes) {
        Ok(count) => assert!(!bytes[..count].windows(5).any(|part| part == b" 200 ")),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset),
    }
}

#[test]
fn dropped_operation_returns_retryable_error() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    for path in [
        "/api/not-found",
        "/api/v1/client/replay?id=job&seq=0&offset=0",
    ] {
        let address = http.address();
        let client = std::thread::spawn(move || {
            let mut socket = TcpStream::connect(address).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            write!(socket, "GET {path} HTTP/1.0\r\nHost: fixture\r\n\r\n").unwrap();
            let mut response = String::new();
            socket.read_to_string(&mut response).unwrap();
            response
        });
        http.drop_test_operation();
        let response = client.join().unwrap();
        assert!(response.contains(" 503 "), "{response}");
        assert!(
            response.contains("the runner dropped the request before answering (snapshot); retry"),
            "{response}"
        );
        assert!(!response.contains("receiving on a closed channel"));
    }
}

#[test]
fn failed_enqueue_reports_request_was_not_accepted() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    http.close_test_operations();
    let mut socket = TcpStream::connect(http.address()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(
        socket,
        "POST /api/v1/queue/hold HTTP/1.0\r\nHost: fixture\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.contains(" 503 "), "{response}");
    assert!(
        response.contains("did not accept the request (queue-hold); retry"),
        "{response}"
    );
}

#[test]
fn lost_mutation_reply_reports_unknown_outcome() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let client = std::thread::spawn(move || {
        let mut socket = TcpStream::connect(address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            socket,
            "POST /api/v1/queue/hold HTTP/1.0\r\nHost: fixture\r\nContent-Length: 0\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    });
    http.execute_then_drop_test_operation(&mut coordinator);
    assert!(coordinator
        .handle(&Request::new("queue-status"), crate::service::now())
        .unwrap()
        .queue_hold
        .is_some());
    let response = client.join().unwrap();
    assert!(response.contains(" 500 "), "{response}");
    assert!(response.contains("outcome is unknown"), "{response}");
    assert!(!response.contains("retry"), "{response}");
    assert!(
        !response.contains("receiving on a closed channel"),
        "{response}"
    );
}

#[test]
fn http_read_does_not_wait_for_a_slow_loop_pass() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let pass = std::thread::spawn(move || {
        wait.recv().unwrap();
        http.poll(&mut coordinator).unwrap();
    });
    std::thread::spawn(move || {
        let mut socket = TcpStream::connect(address).unwrap();
        write!(
            socket,
            "GET /api/v1/queue HTTP/1.0\r\nHost: fixture\r\n\r\n"
        )
        .unwrap();
        let mut bytes = [0; 1024];
        send.send(socket.read(&mut bytes).unwrap()).unwrap();
    });
    let response = receive.recv_timeout(Duration::from_secs(2));
    release.send(()).unwrap();
    pass.join().unwrap();
    assert!(response.unwrap() > 0);
}

#[test]
fn concurrent_http_reads_are_accepted_in_one_poll() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.set_handler_barrier(std::sync::Arc::new(std::sync::Barrier::new(20)));
    http.poll(&mut coordinator).unwrap();
    let mut sockets: Vec<_> = (0..20)
        .map(|_| {
            let mut socket = TcpStream::connect(http.address()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            write!(
                socket,
                "GET /api/v1/hosts HTTP/1.0\r\nHost: fixture\r\n\r\n"
            )
            .unwrap();
            socket
        })
        .collect();
    let mut bytes = [0; 1024];
    for socket in &mut sockets {
        assert!(socket.read(&mut bytes).is_ok());
    }
}

#[test]
fn slow_read_log_names_path_without_query() {
    let slow =
        crate::http::slow_read_line("/api/fake-slow?token=secret", Duration::from_millis(101))
            .unwrap();
    assert_eq!(
        slow,
        "wrq: slow HTTP read elapsed_ms=101 path=\"/api/fake-slow\""
    );
    assert!(crate::http::slow_read_line("/api/fake-slow", Duration::from_millis(100)).is_none());
}

#[test]
fn api_responses_report_server_timing() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    // This test checks HTTP headers, not ledger persistence or response bodies.
    let store = SqliteStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut coordinator = Manager::open(store, root.path().into(), config, 120_000).unwrap();
    let job = crate::fixtures::container_submission("job-1").unwrap();
    crate::fixtures::submit(&mut coordinator, job, 1000).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let wake = http.take_wake();
    let address = http.address();
    let guard = Duration::from_secs(2);
    let client = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(guard)
        .build();
    for (method, path, status, needs_snapshot) in [
        ("GET", "/api/v1/queue", 200, false),
        ("GET", "/api/v1/hosts", 200, false),
        ("GET", "/api/v1/client/version", 200, false),
        ("GET", "/api/missing", 404, true),
        ("GET", "/api/v1/jobs/job-1/log/raw", 200, true),
        ("OPTIONS", "/api/v1/queue", 204, false),
    ] {
        let response = std::thread::scope(|scope| {
            let send = || match client
                .request(method, &format!("http://{address}{path}"))
                .call()
            {
                Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                Err(error) => panic!("{method} {path}: {error}"),
            };
            if needs_snapshot {
                let request = scope.spawn(send);
                wake.recv_timeout(guard)
                    .unwrap_or_else(|error| panic!("{path}: no snapshot request: {error}"));
                http.poll_bounded(&mut coordinator).unwrap();
                request.join().unwrap()
            } else {
                send()
            }
        });
        assert_eq!(response.status(), status, "{method} {path}");
        let duration: f64 = response
            .header("Server-Timing")
            .and_then(|timing| timing.strip_prefix("total;dur="))
            .unwrap_or_else(|| panic!("{method} {path}: missing total Server-Timing"))
            .parse()
            .unwrap();
        assert!(duration >= 0.0, "{method} {path}: {duration}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn http_names_its_threads_in_proc() {
    std::thread::Builder::new()
        .name("wrq".into())
        .spawn(|| {
            let root = tempfile::tempdir_in("../../tmp").unwrap();
            let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
            let mut http =
                crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
            http.poll(&mut coordinator).unwrap();
            let mut socket = TcpStream::connect(http.address()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            // Wait for an actual reply, then leave the HTTP/1.1 connection open during the scan.
            socket
                .write_all(b"GET /api/v1/client/version HTTP/1.1\r\nHost: fixture\r\n\r\n")
                .unwrap();
            let mut response = String::new();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut socket), &mut response)
                .unwrap();
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");

            let (send, receive) = mpsc::channel();
            let _task = http.blocking_runtime.spawn_blocking(move || {
                send.send(std::fs::read_to_string("/proc/thread-self/comm"))
                    .unwrap();
            });
            let blocking = receive
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap();
            assert_eq!(blocking.trim_end(), "wrq-io");

            let me = std::fs::read_link("/proc/thread-self").unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            loop {
                let names: Vec<_> = std::fs::read_dir("/proc/self/task")
                    .unwrap()
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| path.file_name() != me.file_name())
                    .filter_map(|path| std::fs::read_to_string(path.join("comm")).ok())
                    .collect();
                let has = |name: &str| names.iter().any(|value| value.trim_end() == name);
                let io_threads = names
                    .iter()
                    .filter(|name| name.trim_end() == "wrq-io")
                    .count();
                if !has("wrq") && io_threads >= 1 {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "unexpected thread names: {names:?}"
                );
                wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn live_cpu_advances_while_the_coordinator_tick_is_stalled() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Arc::new(
        wrq_runner::Runner::open(
            root.path().join("attempts"),
            wrq_runner::RunnerConfig {
                host: "test".into(),
                ..wrq_runner::RunnerConfig::default()
            },
        )
        .unwrap(),
    );
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-2").unwrap(),
        1_000,
    )
    .unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "test").unwrap();
    http.attach_live_runner(&runner);
    let now = crate::service::now();
    for id in ["job-1", "job-2"] {
        let mut attempt = crate::level_facts_tests::attempt_after(id, 0, &[]);
        attempt.started_ms = now.saturating_sub(60_000);
        attempt.usage.cpu_sampled_at_ms = Some(now.saturating_sub(50_000));
        coordinator.observed(id, Ok(attempt), false).unwrap();
    }
    let instance = format!("wrq.runner={}", runner.instance());
    for (name, id) in [("job-1", "job-1"), ("job-2", "job-2"), ("sidecar", "job-2")] {
        fake.docker(&[
            "create",
            "--name",
            name,
            "--label",
            &instance,
            "--label",
            &format!("wrq.job={id}"),
            "alpine:3.20",
        ]);
        fake.join_network(name, "stats-publish-network", &[]);
        fake.set_memory_use(name, 1 << 20);
        if name != "sidecar" {
            fake.set_cpu_usec(name, 0);
        }
    }
    http.poll(&mut coordinator).unwrap();
    http.publish_list_snapshot(&mut coordinator);
    // Hold the coordinator at this snapshot; only the sampler and HTTP workers run.
    runner.sample_stats();
    runner.sample_stats();
    let get = |path| -> serde_json::Value {
        let url = format!("http://{}{path}", http.address());
        serde_json::from_reader(
            ureq::get(&url)
                .timeout(Duration::from_secs(2))
                .call()
                .unwrap()
                .into_reader(),
        )
        .unwrap()
    };
    let page = get("/api/v1/jobs");
    let detail = get("/api/v1/jobs/job-1");
    let status = get("/api/v1/client/status");
    let mut other_host = coordinator.state.jobs["job-1"].clone();
    let original = other_host.meter.used_at_ms;
    other_host.attempt.as_mut().unwrap().host = "other-host".into();
    crate::live_readings::status(&runner, &mut other_host);
    assert_eq!(other_host.meter.used_at_ms, original);
    let mut ended = coordinator.state.jobs["job-1"].clone();
    ended.phase = wrq_runner::Phase::Ended;
    crate::live_readings::status(&runner, &mut ended);
    assert_eq!(ended.meter.used_at_ms, original);
    let detail_at = detail["series"].as_array().unwrap().last().unwrap()["t"]
        .as_u64()
        .unwrap();
    assert!(
        detail["elapsed_s"]
            .as_u64()
            .unwrap()
            .saturating_sub(detail_at)
            <= 2
    );
    for id in ["job-1", "job-2", "sidecar"] {
        fake.docker(&["rm", "-f", id]);
    }
    for id in ["job-1", "job-2"] {
        let row = page
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        let sampled = row["cpu_series"].as_array().unwrap().last().unwrap()["t"]
            .as_u64()
            .unwrap();
        let age = row["elapsed_s"].as_u64().unwrap().saturating_sub(sampled);
        assert!(age <= 2, "{id} still shows the tick's {age} s old reading");
        if id == "job-2" {
            assert_eq!(row["cpu_reading_partial"], true);
            assert_eq!(
                row["cpu_reading_reason"],
                "container sidecar has no CPU rate: CPU counter unavailable"
            );
        }
        let reading = status["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == id)
            .unwrap();
        let at = reading["meter"]["used_at"]
            .as_str()
            .and_then(wrq_core::UnixMillis::from_utc_text)
            .unwrap()
            .as_millis();
        assert!(crate::service::now().saturating_sub(at) <= 2_000);
    }
}

#[test]
fn stalled_tick_status_keeps_all_active_jobs_and_bounds_level_series() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Arc::new(
        wrq_runner::Runner::open(
            root.path().join("attempts"),
            wrq_runner::RunnerConfig::default(),
        )
        .unwrap(),
    );
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let levels: Vec<_> = (1..=1000)
        .map(|depth| crate::level_facts_tests::record("level", depth))
        .collect();
    for n in 1..=6 {
        let id = format!("job-{n}");
        if n > 1 {
            crate::fixtures::submit(
                &mut coordinator,
                crate::fixtures::container_submission(&id).unwrap(),
                1_000,
            )
            .unwrap();
        }
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = wrq_runner::Phase::Running;
        if n == 1 {
            job.tla = crate::manager_tests::tla_submission().tla;
        }
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&id, 0, &[]));
        attempt.level_series.clone_from(&levels);
        job.attempt = Some(attempt);
    }
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("queued").unwrap(),
        1_000,
    )
    .unwrap();
    coordinator.recovering = Some(6);
    coordinator.recovery_checked = Some(2);
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.attach_live_runner(&runner);
    http.poll(&mut coordinator).unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let reply: serde_json::Value = serde_json::from_reader(
        ureq::get(&format!("http://{}/api/v1/client/status", http.address()))
            .timeout(Duration::from_secs(2))
            .call()
            .unwrap()
            .into_reader(),
    )
    .unwrap();
    let jobs = reply["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 7, "active jobs were omitted by the fallback");
    assert_eq!(reply["job_counts"]["running"], 6);
    assert_eq!(reply["job_counts"]["queued"], 1);
    assert_eq!(reply["recovering"], 6);
    assert_eq!(reply["recovery_checked"], 2);
    for job in jobs {
        assert!(job["progress"].is_object());
        if job["id"] == "queued" {
            assert!(job["progress"]["position"].is_number());
        } else {
            assert_eq!(job["attempt"]["level_series"].as_array().unwrap().len(), 32);
        }
        if job["id"] == "job-1" {
            assert!(job["progress"]["tla"].is_object());
        }
    }
}

#[test]
fn version_handler_answers_without_an_operation_poll() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    for path in ["version", "versions"] {
        let mut socket = TcpStream::connect(http.address()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            socket,
            "GET /api/v1/client/{path} HTTP/1.0\r\nHost: fixture\r\n\r\n"
        )
        .unwrap();
        // No further operation poll: the handler must answer during the blocked pass.
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(
            response.starts_with("HTTP/1.0 200") || response.starts_with("HTTP/1.1 200"),
            "{response}"
        );
        assert!(response
            .to_ascii_lowercase()
            .contains("server-timing: total;dur="));
    }
    assert_eq!(http.ask_count().load(Ordering::Relaxed), 0);
}

#[test]
fn generated_version_route_matches_exec() {
    let fixture = Fixture::with_state(|coordinator| coordinator.recovering = Some(2));
    let generated = wrq_api::client::wrq::client_version::request(
        &format!("http://{}", fixture.address),
        &wrq_api::client::wrq::client_version::Request {},
    )
    .unwrap();
    let (status, value) = fixture.get(generated.uri().path());
    assert_eq!(status, 200);
    let response: wrq_api::types::ClientVersion = serde_json::from_value(value).unwrap();
    let exec = fixture.call(Request::new("version")).unwrap();
    assert_eq!(response.version, exec.version);
    assert_eq!(response.runner_version, exec.runner_version);
    assert_eq!(response.runner_sha256, exec.runner_sha256);
    assert_eq!(response.recovering, Some(2));
    let (code, _, _) = fixture.raw("POST", generated.uri().path());
    assert_eq!(code, 405);
    let (code, value) = fixture.get("/api/v1/status");
    assert_eq!(code, 200);
    assert!(value.get("recovering").is_some());
}

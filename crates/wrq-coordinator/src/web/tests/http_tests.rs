use crate::{Coordinator, Request, SqliteStore};
use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

type Configure = Box<dyn FnOnce(&mut Coordinator<SqliteStore>) + Send>;

enum Command {
    Call(
        Box<Request>,
        mpsc::SyncSender<anyhow::Result<crate::Response>>,
    ),
    Configure(Configure, mpsc::SyncSender<()>),
}

#[path = "../../ended/tests/ended_client_list_tests.rs"]
mod ended_client_list_tests;
#[path = "http_model_submit_tests.rs"]
mod model_submit_tests;
#[path = "old_job_detail_tests.rs"]
mod old_job_detail_tests;
#[path = "old_replay_wire_tests.rs"]
mod old_replay_wire_tests;
#[path = "replay_wait_tests.rs"]
mod replay_wait_tests;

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
    let mut coordinator = Coordinator::open(store, root.path().into(), config, 120_000).unwrap();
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
        let at = reading["meter"]["used_at_ms"].as_u64().unwrap();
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
            job.tla = crate::coordinator_tests::tla_submission().tla;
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

#[test]
fn oversized_submit_is_rejected_before_the_body_arrives() {
    let fixture = Fixture::new();
    let mut socket = TcpStream::connect(&fixture.address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    write!(socket, "POST /api/v1/client/submit HTTP/1.0\r\nHost: fixture\r\nContent-Type: multipart/form-data; boundary=x\r\nContent-Length: 68157441\r\n\r\n").unwrap();
    let mut response = [0; 512];
    let n = socket.read(&mut response).unwrap();
    assert!(String::from_utf8_lossy(&response[..n]).starts_with("HTTP/1.0 413"));
}

#[test]
fn submit_rejects_wrong_media_and_corrupt_archive() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let fixture = Fixture::new();
    let request = "POST /api/v1/client/submit HTTP/1.0\r\nHost: fixture\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\n{}";
    let mut socket = TcpStream::connect(&fixture.address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.0 415"), "{response}");

    for archive in ["", "not a gzip tar"] {
        let mut submission = crate::fixtures::container_submission("invalid").unwrap();
        submission.archive = STANDARD.encode(archive);
        let mut exec = Request::new("submit");
        exec.submission = Some(submission.clone());
        let expected = fixture.call(exec).unwrap_err();
        let input = wrq_api::client::wrq::client_submit::Request {
            id: Some(submission.id),
            project: Some(submission.source.project),
            worktree: Some(submission.source.worktree),
            agent: submission.source.agent,
            branch: submission.source.branch,
            repository: None,
            owner: None,
            name: Some(submission.name),
            args: submission.args,
            kind: None,
            configuration: None,
            size: None,
            identity: None,
            x_wrq_lease: None,
            x_wrq_lease_window_ms: None,
            x_wrq_rerun_on_loss: None,
            x_wrq_critical: None,
            x_wrq_no_cache: None,
            x_wrq_expect_source_sha256: None,
            body: wrq_api::client::wrq::client_submit::Form {
                archive: wrq_api::types::UploadFile {
                    filename: None,
                    content_type: Some("application/gzip".into()),
                    contents: archive.as_bytes().to_vec().into(),
                },
                job_file: submission.job_file,
            },
        };
        let request = wrq_api::client::wrq::client_submit::request(
            &format!("http://{}", fixture.address),
            &input,
        )
        .unwrap();
        let mut socket = TcpStream::connect(&fixture.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "POST {} HTTP/1.0\r\nHost: fixture\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
            request.uri().path_and_query().unwrap(),
            request.headers()["content-type"].to_str().unwrap(),
            request.body().len()
        )
        .unwrap();
        socket.write_all(request.body()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(!response.starts_with("HTTP/1.0 200"), "{response}");
        assert!(
            response.contains(&expected.to_string()),
            "{response}; expected {expected}"
        );
    }
}

#[test]
fn submit_rejects_unbounded_or_invalid_metadata() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let fixture = Fixture::new();
    let submission = crate::fixtures::container_submission("id").unwrap();
    for (id, args, header) in [
        (None, vec![], ""),
        (Some("x".repeat(1025)), vec![], ""),
        (Some("id".into()), vec!["x".into(); 33], ""),
        (Some("id".into()), vec!["x".repeat(1025)], ""),
        (Some("id".into()), vec![], "X-Wrq-Rerun-On-Loss: yes\r\n"),
    ] {
        let input = wrq_api::client::wrq::client_submit::Request {
            id,
            project: Some("p".into()),
            worktree: Some("/w".into()),
            agent: None,
            branch: None,
            repository: None,
            owner: None,
            name: Some("gate".into()),
            args,
            kind: None,
            configuration: None,
            size: None,
            identity: None,
            x_wrq_lease: None,
            x_wrq_lease_window_ms: None,
            x_wrq_rerun_on_loss: None,
            x_wrq_critical: None,
            x_wrq_no_cache: None,
            x_wrq_expect_source_sha256: None,
            body: wrq_api::client::wrq::client_submit::Form {
                archive: wrq_api::types::UploadFile {
                    filename: None,
                    content_type: None,
                    contents: STANDARD.decode(&submission.archive).unwrap().into(),
                },
                job_file: submission.job_file.clone(),
            },
        };
        let request = wrq_api::client::wrq::client_submit::request(
            &format!("http://{}", fixture.address),
            &input,
        )
        .unwrap();
        let mut socket = TcpStream::connect(&fixture.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "POST {} HTTP/1.0\r\nHost: fixture\r\nContent-Type: {}\r\n{header}Content-Length: {}\r\n\r\n",
            request.uri().path_and_query().unwrap(),
            request.headers()["content-type"].to_str().unwrap(),
            request.body().len()
        )
        .unwrap();
        socket.write_all(request.body()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.0 400"), "{response}");
    }
}

#[test]
fn model_submit_rejects_partial_or_mismatched_metadata() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let fixture = Fixture::new();
    let submission = crate::fixtures::container_submission("model-mismatch").unwrap();
    let input = wrq_api::client::wrq::client_submit::Request {
        id: Some(submission.id),
        project: Some(submission.source.project),
        worktree: Some(submission.source.worktree),
        agent: None,
        branch: None,
        repository: None,
        owner: None,
        name: Some(submission.name),
        args: vec![],
        kind: None,
        configuration: None,
        size: None,
        identity: None,
        x_wrq_lease: None,
        x_wrq_lease_window_ms: None,
        x_wrq_rerun_on_loss: None,
        x_wrq_critical: None,
        x_wrq_no_cache: None,
        x_wrq_expect_source_sha256: None,
        body: wrq_api::client::wrq::client_submit::Form {
            archive: wrq_api::types::UploadFile {
                filename: None,
                content_type: Some("application/gzip".into()),
                contents: STANDARD.decode(submission.archive).unwrap().into(),
            },
            job_file: submission.job_file,
        },
    };
    let request = wrq_api::client::wrq::client_submit::request(
        &format!("http://{}", fixture.address),
        &input,
    )
    .unwrap();
    for extra in [
        "&kind=tla",
        "&kind=tla&configuration=Spec.cfg&identity=tlx%20abc",
    ] {
        let mut socket = TcpStream::connect(&fixture.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "POST {}{} HTTP/1.0\r\nHost: fixture\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n",
            request.uri().path_and_query().unwrap(),
            extra,
            request.headers()["content-type"].to_str().unwrap(),
            request.body().len()
        )
        .unwrap();
        socket.write_all(request.body()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.0 400"), "{response}");
    }
}

#[test]
fn generated_submit_matches_exec_and_retries() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let _fake = wrq_runner::MockEngine::install();
    let exec = Fixture::new();
    let http = Fixture::new();
    let mut submission = crate::fixtures::container_submission("http-submit").unwrap();
    submission.lease = Some("secret-lease".into());
    submission.rerun_on_loss = true;
    submission.lease_window_ms = Some(1_320_500);
    submission.source.owner = Some("guest".into());
    submission.args = vec!["first".into(), "second,arg".into()];
    let mut call = Request::new("submit");
    call.submission = Some(submission.clone());
    let expected = exec.call(call).unwrap();
    let input = wrq_api::client::wrq::client_submit::Request {
        id: Some(submission.id.clone()),
        project: Some(submission.source.project.clone()),
        worktree: Some(submission.source.worktree.clone()),
        agent: submission.source.agent.clone(),
        branch: submission.source.branch.clone(),
        repository: None,
        owner: submission.source.owner.clone(),
        name: Some(submission.name.clone()),
        args: submission.args.clone(),
        kind: None,
        configuration: None,
        size: None,
        identity: None,
        x_wrq_lease: submission.lease.clone(),
        x_wrq_lease_window_ms: submission.lease_window_ms.map(|ms| ms.to_string()),
        x_wrq_rerun_on_loss: submission.rerun_on_loss.then(|| "true".into()),
        x_wrq_critical: submission.critical.then(|| "true".into()),
        x_wrq_no_cache: None,
        x_wrq_expect_source_sha256: None,
        body: wrq_api::client::wrq::client_submit::Form {
            archive: wrq_api::types::UploadFile {
                filename: None,
                content_type: Some("application/gzip".into()),
                contents: STANDARD.decode(&submission.archive).unwrap().into(),
            },
            job_file: submission.job_file.clone(),
        },
    };
    for _ in 0..2 {
        let request = wrq_api::client::wrq::client_submit::request(
            &format!("http://{}", http.address),
            &input,
        )
        .unwrap();
        let mut socket = TcpStream::connect(&http.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(socket, "POST {} HTTP/1.0\r\nHost: fixture\r\nContent-Type: {}\r\nX-Wrq-Lease: {}\r\nX-Wrq-Lease-Window-Ms: {}\r\nX-Wrq-Rerun-On-Loss: {}\r\nContent-Length: {}\r\n\r\n", request.uri().path_and_query().unwrap(), request.headers()["content-type"].to_str().unwrap(), request.headers()["x-wrq-lease"].to_str().unwrap(), request.headers()["x-wrq-lease-window-ms"].to_str().unwrap(), request.headers()["x-wrq-rerun-on-loss"].to_str().unwrap(), request.body().len()).unwrap();
        socket.write_all(request.body()).unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.0 200"), "{response}");
        let actual: serde_json::Value = serde_json::from_str(body).unwrap();
        let typed: wrq_api::types::ClientStatus =
            serde_json::from_value(serde_json::to_value(&expected).unwrap()).unwrap();
        let mut expected = serde_json::to_value(typed).unwrap()["jobs"][0].clone();
        let mut actual = actual["jobs"][0].clone();
        assert!(
            actual["lease_until"].as_u64().unwrap()
                >= actual["submitted_ms"].as_u64().unwrap() + 1_320_500
        );
        // Separate coordinator roots and submission clocks are fixture-specific.
        for key in ["tree", "submitted_ms", "lease_until"] {
            actual.as_object_mut().unwrap().remove(key);
            expected.as_object_mut().unwrap().remove(key);
        }
        assert_eq!(actual, expected);
        assert_eq!(actual["source"]["owner"], "guest");
    }
    let mut status = Request::new("status");
    status.id = Some(submission.id.clone());
    assert!(http.call(status).unwrap().jobs[0].rerun_on_loss);
    let (code, detail) = http.get("/api/v1/jobs/http-submit");
    assert_eq!(code, 200);
    assert_eq!(detail["source"]["owner"], "guest");
}

#[test]
fn generated_cancel_matches_exec_for_id_scope_and_refusal() {
    let (seed_tx, seed_rx) = mpsc::sync_channel(2);
    let setup = |coordinator: &mut Coordinator<SqliteStore>| {
        let mut other = crate::fixtures::container_submission("other").unwrap();
        other.source.worktree = "/other".into();
        crate::fixtures::submit(coordinator, other, 3000).unwrap();
        let latest = crate::fixtures::container_submission("latest").unwrap();
        crate::fixtures::submit(coordinator, latest, 2000).unwrap();
        seed_tx.send(coordinator.state.clone()).unwrap();
    };
    let exec_fixture = Fixture::with_state(setup);
    let http_fixture = Fixture::with_state(setup);
    let seeds = [seed_rx.recv().unwrap(), seed_rx.recv().unwrap()];
    for (id, worktree) in [
        (Some("job-1"), None),
        (Some("job-1"), Some("/a")),
        (None, Some("/a")),
        (Some("missing"), None),
    ] {
        for (fixture, seed) in [&exec_fixture, &http_fixture].into_iter().zip(&seeds) {
            let seed = seed.clone();
            fixture.configure(move |coordinator| coordinator.state = seed);
        }
        let mut request = Request::new("cancel");
        request.id = id.map(str::to_owned);
        request.worktree = worktree.map(str::to_owned);
        let generated = wrq_api::client::wrq::client_cancel::request(
            &format!("http://{}", http_fixture.address),
            &wrq_api::client::wrq::client_cancel::Request {
                body: serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap(),
            },
        )
        .unwrap();
        let body = std::str::from_utf8(generated.body()).unwrap();
        let (status, value) = http_fixture.json("POST", generated.uri().path(), body);
        match exec_fixture.call(request) {
            Ok(exec) => {
                assert_eq!(status, 200, "{value}");
                let _: wrq_api::types::ClientStatus =
                    serde_json::from_value(value.clone()).unwrap();
                if id.is_none() {
                    assert_eq!(exec.jobs[0].id, "latest");
                }
                assert_eq!(value["jobs"][0]["id"], exec.jobs[0].id);
                assert_eq!(
                    value["jobs"][0]["phase"],
                    serde_json::to_value(&exec.jobs[0].phase).unwrap()
                );
            }
            Err(error) => {
                let expected = crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION);
                assert_eq!(value["error"], expected.error.unwrap());
                assert_eq!(value["code"], expected.code);
                assert_ne!(status, 200);
            }
        }
    }
}

#[test]
fn manager_credential_controls_foreign_jobs() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let path = dir.path().join("manager");
    let secret = uuid::Uuid::new_v4().simple().to_string();
    std::fs::write(&path, &secret).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let fixture = Fixture::with_state(|coordinator| {
        let mut config = coordinator.state.ledger.config().clone();
        config.manager_credential_file = Some(path.clone());
        coordinator.state.ledger.reload(config);
        for (id, worktree, project) in [
            ("other", "/other", "target"),
            ("tree", "/other", "separate"),
            ("project", "/elsewhere", "target"),
            ("resolved-ci", "/ci", "repo-27"),
            ("unknown-ci", "/ci", "repo-28"),
            ("passed", "/past", "finished"),
        ] {
            let mut job = crate::fixtures::container_submission(id).unwrap();
            job.source.worktree = worktree.into();
            job.source.project = project.into();
            crate::fixtures::submit(coordinator, job, 1).unwrap();
            let job = coordinator.state.jobs.get_mut(id).unwrap();
            if worktree == "/ci" {
                let mut source = forgejo_source();
                source.project = if id == "resolved-ci" {
                    "owner/repo"
                } else {
                    project
                }
                .into();
                job.forgejo = Some(source);
            } else if id == "passed" {
                job.phase = wrq_runner::Phase::Ended;
                job.outcome = Some(wrq_runner::Outcome::Passed);
            }
        }
    });
    let mut body = serde_json::to_value(Request::new("cancel")).unwrap();
    body["id"] = "other".into();
    body["worktree"] = "/a".into();
    for credential in [None, Some(uuid::Uuid::new_v4().to_string())] {
        if let Some(credential) = credential {
            body["manager_credential"] = credential.into();
        }
        let (status, value) = fixture.json("POST", "/api/v1/client/cancel", &body.to_string());
        assert_eq!(status, 400);
        assert_eq!(
            value["error"],
            "job other belongs to worktree /other\nManager credential absent or invalid"
        );
    }
    let mut unscoped = Request::new("cancel");
    unscoped.id = Some("other".into());
    fixture.call(unscoped).unwrap_err();
    body["manager_credential"] = secret.clone().into();
    let (status, value) = fixture.json("POST", "/api/v1/client/cancel", &body.to_string());
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["jobs"][0]["manager_note"], "cancelled by the Manager");
    assert!(!value.to_string().contains(&secret));
    let (_, detail) = fixture.get("/api/v1/jobs/other");
    assert_eq!(detail["note"], "cancelled by the Manager");
    assert!(!detail.to_string().contains(&secret));

    let mut bulk = Request::new("cancel-all");
    fixture.call(bulk.clone()).unwrap_err();
    bulk.manager_credential = crate::model::ManagerCredential::read(&path);
    fixture.call(bulk.clone()).unwrap_err();
    bulk.worktree = Some("/other".into());
    let reply = fixture.call(bulk.clone()).unwrap();
    assert_eq!(
        reply
            .jobs
            .iter()
            .map(|job| job.id.as_str())
            .collect::<Vec<_>>(),
        ["tree"]
    );
    bulk.worktree = None;
    bulk.cancel_project = Some("target".into());
    let (status, value) = fixture.json(
        "POST",
        "/api/v1/client/cancel-all",
        &serde_json::to_string(&bulk).unwrap(),
    );
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(value["jobs"][0]["id"], "project");
    assert!(!format!("{bulk:?}").contains(&secret));
    let mut cancel = Request::new("cancel");
    cancel
        .manager_credential
        .clone_from(&bulk.manager_credential);
    cancel.worktree = Some("/past".into());
    let passed = fixture.call(cancel.clone()).unwrap().jobs.remove(0);
    assert_eq!(passed.outcome, Some(wrq_runner::Outcome::Passed));
    assert_eq!(passed.manager_note, None);
    cancel.id = Some("other".into());
    fixture.configure(|coordinator| {
        coordinator
            .state
            .jobs
            .get_mut("other")
            .unwrap()
            .manager_note = Some("earlier attribution".into())
    });
    let ended = fixture.call(cancel).unwrap().jobs.remove(0);
    assert_eq!(ended.manager_note.as_deref(), Some("earlier attribution"));
    for (project, expected) in [
        ("repo-27", None),
        ("owner/repo", Some("resolved-ci")),
        ("repo-28", Some("unknown-ci")),
    ] {
        bulk.cancel_project = Some(project.into());
        let reply = fixture.call(bulk.clone()).unwrap();
        assert_eq!(reply.jobs.first().map(|job| job.id.as_str()), expected);
    }
}

#[test]
fn manager_credential_is_not_passed_to_an_ordinary_job() {
    use std::os::unix::fs::PermissionsExt as _;

    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let path = dir.path().join("private-manager-file");
    let secret = uuid::Uuid::new_v4().simple().to_string();
    std::fs::write(&path, &secret).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut config = coordinator.state.ledger.config().clone();
    config.manager_credential_file = Some(path.clone());
    coordinator.state.ledger.reload(config);
    let admission = coordinator.state.ledger.admit_all().remove(0);
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.cpu_ids.clone_from(&admission.cpus);
    job.phase = wrq_runner::Phase::Running;
    std::fs::write(
        job.tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine\n    command: [sh, -c, 'echo ordinary; sleep 300']\n",
    )
    .unwrap();
    let runner = wrq_runner::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let attempt = crate::service::start_job(
        coordinator.forge,
        &runner,
        job,
        &admission,
        None,
        None,
        None,
    )
    .unwrap();
    let result = fake.docker(&["inspect", attempt.main_container_id.as_deref().unwrap()]);
    assert_eq!(result.code, 0);
    let inspect: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    cancel.manager_credential = crate::ManagerCredential::read(&path);
    let reply = coordinator.handle(&cancel, 2).unwrap();
    runner.cancel("job-1").unwrap();
    let logs = format!("{:?}", runner.logs("job-1").unwrap());
    assert!(logs.contains("ordinary"));
    for output in [
        inspect[0]["Mounts"].to_string(),
        inspect[0]["Config"]["Env"].to_string(),
        serde_json::to_string(&reply).unwrap(),
        logs,
    ] {
        assert!(!output.contains(&secret));
        assert!(!output.contains(path.to_str().unwrap()));
    }
}

#[test]
fn other_worktree_job_controls_are_refused_by_http_and_exec() {
    let _fake = wrq_runner::MockEngine::install();
    for verb in ["cancel", "priority", "pause", "resume"] {
        let setup = |coordinator: &mut Coordinator<SqliteStore>| {
            let mut other = crate::fixtures::container_submission("other").unwrap();
            other.source.worktree = "/other".into();
            crate::fixtures::submit(coordinator, other, 1).unwrap();
        };
        let exec = Fixture::with_state(setup);
        let http = Fixture::with_state(setup);
        let mut request = Request::new(verb);
        request.id = Some("other".into());
        request.worktree = Some("/a".into());
        request.priority = Some(7);
        let value = serde_json::to_value(&request).unwrap();
        macro_rules! generated {
            ($route:ident, $type:ty) => {{
                let body: $type = serde_json::from_value(value.clone()).unwrap();
                wrq_api::client::wrq::$route::request(
                    &format!("http://{}", http.address),
                    &wrq_api::client::wrq::$route::Request { body },
                )
                .unwrap()
            }};
        }
        let generated = match verb {
            "cancel" => generated!(client_cancel, wrq_api::types::ClientCancelRequest),
            "priority" => generated!(client_priority, wrq_api::types::ClientPriorityRequest),
            "pause" => generated!(client_pause, wrq_api::types::ClientPauseRequest),
            _ => generated!(client_resume, wrq_api::types::ClientResumeRequest),
        };
        let (status, response) = http.json(
            "POST",
            generated.uri().path(),
            std::str::from_utf8(generated.body()).unwrap(),
        );
        let error = exec.call(request).unwrap_err();
        let expected = crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION);
        assert_eq!(
            expected.error.as_deref(),
            Some("job other belongs to worktree /other"),
            "{verb}"
        );
        assert_eq!(expected.code, 64);
        assert_eq!(status, 400);
        assert_eq!(response["error"], expected.error.unwrap());
        assert_eq!(response["code"], expected.code);
    }
}

fn model_control_success_matches_exec(
    verb: &'static str,
    exec: &Fixture,
    http: &Fixture,
    seeds: &[crate::State; 2],
) {
    let id = crate::coordinator_tests::tla_submission().id;
    for (fixture, seed) in [exec, http].into_iter().zip(seeds) {
        let seed = seed.clone();
        let id = id.clone();
        fixture.configure(move |coordinator| {
            coordinator.state = seed;
            if matches!(verb, "freeze" | "unfreeze") {
                coordinator
                    .state
                    .ledger
                    .withdraw(&wrq_core::JobId::new("job-1"));
                coordinator.state.ledger.admit_all();
                coordinator.state.jobs.get_mut(&id).unwrap().phase = wrq_runner::Phase::Running;
            }
            if verb == "release" {
                let mut hold = Request::new("hold");
                hold.id = Some(id.clone());
                coordinator.handle(&hold, 2).unwrap();
            }
        });
    }
    let mut request = Request::new(verb);
    request.id = Some(id);
    if verb == "hold" {
        request.reason = Some("maintenance".into());
    }
    let body = serde_json::to_string(&request).unwrap();
    let (status, value) = http.json("POST", &format!("/api/v1/client/{verb}"), &body);
    let expected = exec.call(request).unwrap();
    assert_eq!(status, 200, "{value}");
    let _: wrq_api::types::ClientStatus = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(value["jobs"][0]["id"], expected.jobs[0].id);
    assert_eq!(value["jobs"][0]["frozen"], expected.jobs[0].frozen);
    assert_eq!(
        value["jobs"][0]["held"],
        serde_json::json!(expected.jobs[0].held)
    );
}

#[test]
fn generated_job_and_model_controls_match_exec() {
    let (exec, http, seeds) = job_control_fixtures();
    for verb in ["freeze", "unfreeze", "hold", "release"] {
        model_control_success_matches_exec(verb, &exec, &http, &seeds);
    }
    job_controls_match_exec(false, &exec, &http, &seeds);
    job_controls_match_exec(true, &exec, &http, &seeds);
}

fn model_control_refusal_matches_exec(verb: &str, exec: &Fixture, http: &Fixture) {
    let mut request = Request::new(verb);
    request.id = Some("missing".into());
    let body = serde_json::to_string(&request).unwrap();
    let (status, value) = http.json("POST", &format!("/api/v1/client/{verb}"), &body);
    let expected = crate::service::error_response(
        &exec.call(request).unwrap_err(),
        wrq_core::PROTOCOL_VERSION,
    );
    assert_ne!(status, 200);
    assert_eq!(value["error"], expected.error.unwrap());
    assert_eq!(value["code"], expected.code);
}

#[test]
fn generated_model_control_refusals_match_exec() {
    let exec = Fixture::new();
    let http = Fixture::new();
    for verb in ["freeze", "unfreeze", "hold", "release"] {
        model_control_refusal_matches_exec(verb, &exec, &http);
    }
}

fn job_control_fixtures() -> (Fixture, Fixture, [crate::State; 2]) {
    let (seed_tx, seed_rx) = mpsc::sync_channel(2);
    let setup = |coordinator: &mut Coordinator<SqliteStore>| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[2,3,4,5,6,7,8,9]\ngeneral=[0,1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        crate::fixtures::submit(coordinator, crate::coordinator_tests::tla_submission(), 1)
            .unwrap();
        seed_tx.send(coordinator.state.clone()).unwrap();
    };
    let exec_fixture = Fixture::with_state(setup);
    let http_fixture = Fixture::with_state(setup);
    let seeds = [seed_rx.recv().unwrap(), seed_rx.recv().unwrap()];
    (exec_fixture, http_fixture, seeds)
}

fn job_controls_match_exec(
    scoped: bool,
    exec_fixture: &Fixture,
    http_fixture: &Fixture,
    seeds: &[crate::State; 2],
) {
    // Restore each independent interface's original state before each parity case.
    for (verb, valid) in [
        ("priority", true),
        ("priority", false),
        ("pause", true),
        ("pause", false),
        ("resume", true),
        ("resume", false),
    ] {
        let id = crate::coordinator_tests::tla_submission().id;
        for (fixture, seed) in [exec_fixture, http_fixture].into_iter().zip(seeds) {
            let seed = seed.clone();
            let id = id.clone();
            fixture.configure(move |coordinator| {
                coordinator.state = seed;
                if verb == "pause" && valid {
                    coordinator
                        .state
                        .ledger
                        .withdraw(&wrq_core::JobId::new("job-1"));
                    coordinator.state.ledger.admit_all();
                    coordinator.state.jobs.get_mut(&id).unwrap().phase = wrq_runner::Phase::Running;
                }
                if verb == "resume" && valid {
                    coordinator
                        .state
                        .ledger
                        .withdraw(&wrq_core::JobId::new(&id));
                    std::fs::create_dir_all(
                        coordinator.root.join("attempts/checkpoints").join(&id),
                    )
                    .unwrap();
                    let job = coordinator.state.jobs.get_mut(&id).unwrap();
                    job.phase = wrq_runner::Phase::Paused;
                    job.outcome = Some(wrq_runner::Outcome::Paused("paused on request".into()));
                    job.checkpoint = Some(wrq_runner::Checkpoint {
                        attempt: id.clone(),
                        recovery: wrq_runner::Recovery {
                            cpus: 4,
                            fingerprint: None,
                        },
                    });
                }
            });
        }
        let mut request = Request::new(verb);
        request.id = Some(if valid { id.clone() } else { "missing".into() });
        if scoped {
            request.worktree = Some(crate::coordinator_tests::tla_submission().source.worktree);
        }
        if verb == "priority" {
            request.priority = Some(42);
        }
        if verb == "resume" {
            request.resume = Some(crate::Resume {
                size: Some(wrq_core::Size::Medium),
                timeout_secs: Some(7200),
                memory_mib: Some(2048),
            });
        }
        let body = serde_json::to_string(&request).unwrap();
        let (status, value) = http_fixture.json("POST", &format!("/api/v1/client/{verb}"), &body);
        match exec_fixture.call(request) {
            Ok(exec) => {
                assert!(valid, "{verb} unexpectedly succeeded");
                assert_eq!(status, 200, "{verb}: {value}");
                let _: wrq_api::types::ClientStatus =
                    serde_json::from_value(value.clone()).unwrap();
                assert_eq!(value["jobs"][0]["id"], exec.jobs[0].id);
                assert_eq!(
                    value["jobs"][0]["phase"],
                    serde_json::to_value(&exec.jobs[0].phase).unwrap()
                );
                assert_eq!(
                    value["jobs"][0]["priority"],
                    serde_json::to_value(exec.jobs[0].priority).unwrap()
                );
                assert_eq!(
                    value["jobs"][0]["pause_requested"],
                    exec.jobs[0].pause_requested
                );
                assert_eq!(
                    value["jobs"][0]["resume"],
                    serde_json::to_value(&exec.jobs[0].resume).unwrap()
                );
            }
            Err(error) => {
                assert!(!valid, "{verb}: {error}");
                let expected = crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION);
                assert_ne!(status, 200, "{verb}");
                assert_eq!(value["error"], expected.error.unwrap(), "{verb}");
                assert_eq!(value["code"], expected.code, "{verb}");
            }
        }
    }
}

fn queue_control_fixture() -> Fixture {
    Fixture::with_state(|coordinator| {
        coordinator.config_path = Some(coordinator.root.join("reload-test.toml"));
    })
}

#[test]
fn generated_queue_controls_match_exec() {
    let _fake = wrq_runner::MockEngine::install();
    let exec_fixture = queue_control_fixture();
    let http_fixture = queue_control_fixture();
    for (verb, held, valid_config, reason) in [
        ("queue-hold", false, true, None),
        ("queue-hold", false, true, Some("maintenance")),
        ("queue-hold", true, true, Some("maintenance")),
        ("queue-release", true, true, None),
        ("queue-release", false, true, None),
        ("reload", false, true, None),
        ("reload", false, false, None),
    ] {
        for fixture in [&exec_fixture, &http_fixture] {
            fixture.call(Request::new("queue-release")).unwrap();
            if held {
                fixture.call(Request::new("queue-hold")).unwrap();
            }
            std::fs::write(
                fixture.root.path().join("reload-test.toml"),
                if valid_config {
                    "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'"
                } else {
                    "invalid = ["
                },
            )
            .unwrap();
        }
        let mut request = Request::new(verb);
        request.reason = reason.map(str::to_owned);
        let json = serde_json::to_value(&request).unwrap();
        let base = format!("http://{}", http_fixture.address);
        let generated = match verb {
            "queue-hold" => wrq_api::client::wrq::client_queue_hold::request(
                &base,
                &wrq_api::client::wrq::client_queue_hold::Request {
                    body: serde_json::from_value(json).unwrap(),
                },
            )
            .unwrap(),
            "queue-release" => wrq_api::client::wrq::client_queue_release::request(
                &base,
                &wrq_api::client::wrq::client_queue_release::Request {
                    body: serde_json::from_value(json).unwrap(),
                },
            )
            .unwrap(),
            _ => wrq_api::client::wrq::client_reload::request(
                &base,
                &wrq_api::client::wrq::client_reload::Request {
                    body: serde_json::from_value(json).unwrap(),
                },
            )
            .unwrap(),
        };
        let (status, value) = http_fixture.json(
            "POST",
            generated.uri().path(),
            std::str::from_utf8(generated.body()).unwrap(),
        );
        match exec_fixture.call(request) {
            Ok(exec) => {
                assert_eq!(status, 200, "{verb}: {value}");
                if verb == "reload" {
                    let _: wrq_api::types::ClientReload =
                        serde_json::from_value(value.clone()).unwrap();
                    assert_eq!(
                        value["switching_to"],
                        serde_json::to_value(exec.switching_to).unwrap()
                    );
                } else {
                    let _: wrq_api::types::ClientQueueStatus =
                        serde_json::from_value(value.clone()).unwrap();
                    assert_eq!(
                        value["queue_hold"]["reason"],
                        serde_json::to_value(exec.queue_hold.map(|hold| hold.reason)).unwrap()
                    );
                }
            }
            Err(error) => {
                assert!(
                    verb != "reload" || !valid_config,
                    "reload unexpectedly refused: {error}"
                );
                let expected = crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION);
                assert_ne!(status, 200, "{verb}");
                let actual = value["error"]
                    .as_str()
                    .unwrap()
                    .replace(&http_fixture.root.path().display().to_string(), "<root>");
                let expected_message = expected
                    .error
                    .unwrap()
                    .replace(&exec_fixture.root.path().display().to_string(), "<root>");
                assert_eq!(actual, expected_message, "{verb}");
                assert_eq!(value["code"], expected.code, "{verb}");
            }
        }
    }
}

#[test]
fn generated_versions_route_matches_exec_inventory() {
    let fixture = Fixture::new();
    let dir = fixture.root.path().join("versions/1.0.0");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest.toml"),
        format!(
            "version='1.0.0'\nprotocol={}\nledger_schema=1\n",
            wrq_core::PROTOCOL_VERSION
        ),
    )
    .unwrap();
    std::fs::write(dir.join("bad"), "1.0.0\nconfig refused\n").unwrap();
    let (status, value) = fixture.get("/api/v1/client/versions");
    assert_eq!(status, 200);
    let exec = serde_json::to_value(fixture.call(Request::new("versions")).unwrap()).unwrap();
    assert_eq!(value["runner_versions"], exec["runner_versions"]);
    assert_eq!(value["runner_version"], exec["runner_version"]);
    assert_eq!(
        value["runner_versions"][0]["bad"],
        "config refused (recorded when newest 1.0.0; a newer candidate permits retry)"
    );
}

#[test]
fn ended_job_read_does_not_query_run_history_totals() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
        rusqlite::Connection::open(coordinator.root.join("state.sqlite"))
            .unwrap()
            .execute_batch("DROP TABLE run_series")
            .unwrap();
    });
    let (status, body) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["state"], "ended");
    assert_eq!(fixture.get("/api/v1/config").0, 500);
}

#[test]
fn generated_status_and_ls_match_exec() {
    let fixture =
        Fixture::with_state(|coordinator| coordinator.local_host = Some("fixture".into()));
    for (verb, query, worktree, id) in [
        ("status", "", None, None),
        ("status", "?worktree=%2Fmissing", Some("/missing"), None),
        ("ls", "?id=job-1", None, Some("job-1")),
    ] {
        let mut request = Request::new(verb);
        request.worktree = worktree.map(str::to_owned);
        request.id = id.map(str::to_owned);
        let mut exec = serde_json::to_value(fixture.call(request).unwrap()).unwrap();
        if verb == "ls" {
            let summary: wrq_api::types::ClientLs = serde_json::from_value(exec).unwrap();
            exec = serde_json::to_value(summary).unwrap();
            for job in exec["jobs"].as_array_mut().unwrap() {
                if job["attempt_number"] == 0 {
                    job.as_object_mut().unwrap().remove("attempt_number");
                    job.as_object_mut().unwrap().remove("attempts");
                }
            }
        }
        let (status, mut value) = fixture.get(&format!("/api/v1/client/{verb}{query}"));
        assert_eq!(status, 200);
        if verb == "ls" {
            assert!(value
                .as_object_mut()
                .unwrap()
                .remove("snapshot_age_ms")
                .unwrap()
                .is_u64());
        }
        if verb == "status" && worktree.is_none() {
            assert_eq!(value["job_counts"]["queued"], 1);
            value.as_object_mut().unwrap().remove("job_counts");
        }
        if verb == "status" {
            for job in value["jobs"].as_array_mut().unwrap() {
                job.as_object_mut().unwrap().remove("waiting");
            }
        }
        assert_eq!(value, exec);
    }
}

#[test]
fn ls_exposes_multiple_attempts_but_not_single_attempt_details() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut single = coordinator.state.jobs["job-1"].clone();
        single.id = "single".into();
        coordinator.state.jobs.insert(single.id.clone(), single);
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt_number = 2;
        job.attempts.push(wrq_runner::AttemptEnd {
            attempt: 0,
            exit_code: Some(0),
            signal: wrq_runner::Signal::None,
            oom_killed: false,
            error: None,
            reason: wrq_runner::EndReason::Exited,
            ran_s: 10,
            started_at: Some(0),
            ended_at: Some(10_000),
            waited_s: Some(5),
        });
    });
    let (status, value) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(value["jobs"][0]["attempt_number"], 2);
    assert_eq!(value["jobs"][0]["attempt_lines"], 0);
    assert_eq!(value["jobs"][0]["attempts"][0]["ran_s"], 10);
    let (_, single) = fixture.get("/api/v1/client/ls?id=single");
    assert!(single["jobs"][0].get("attempt_number").is_none());
    assert!(single["jobs"][0].get("attempt_lines").is_none());
    assert!(single["jobs"][0].get("attempts").is_none());
}

#[test]
fn client_ls_keeps_resume_facts_for_a_first_attempt_pause() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused("at its 1200s cap".into()));
        job.size = Some(wrq_core::Size::Medium);
        job.attempts = serde_json::from_value(serde_json::json!([
            {"attempt":0,"exit_code":75,"signal":"None","oom_killed":false,"error":null,"reason":"Cap","ran_s":1260}
        ])).unwrap();
    });
    let (status, value) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    let job = &value["jobs"][0];
    assert_eq!(job["size"], "Medium");
    assert_eq!(job["attempts"][0]["ran_s"], 1260);
    assert!(job.get("attempt_number").is_none());
}

#[test]
fn client_ls_uses_the_current_attempt_count() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt_number = 1;
        job.attempt_lines = Some(23);
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":0, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    let (status, value) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(value["jobs"][0]["attempt_lines"], 23);
}

#[test]
fn listing_counts_a_truncated_line_once_after_observation() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator
            .state
            .jobs
            .get_mut("job-1")
            .unwrap()
            .attempt_number = 1;
        let attempt = crate::level_facts_tests::attempt_after("job-1-1", 0, &[]);
        let mut value = serde_json::to_value(attempt).unwrap();
        value["phase"] = serde_json::json!("Running");
        value["log"] = serde_json::json!([{"sequence":2,"newline":true,"timestamp_ms":0,"service":"job","stream":"Stdout","text":"start [wrq: middle of long line omitted] end"}]);
        value["next_log_sequence"] = serde_json::json!(2);
        value["truncated_lines"] = serde_json::json!(1);
        coordinator
            .observed("job-1", Ok(serde_json::from_value(value).unwrap()), false)
            .unwrap();
    });
    let (status, value) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(value["jobs"][0]["attempt_lines"], 1);
}

#[test]
fn ls_does_not_scan_the_log_per_request() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt_number = 1;
        job.attempt_lines = Some(23);
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":0, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    let before = crate::http_logs::OPEN_COUNT.load(Ordering::Relaxed);
    for _ in 0..100 {
        let (status, value) = fixture.get("/api/v1/client/ls?id=job-1");
        assert_eq!(status, 200);
        assert_eq!(value["jobs"][0]["attempt_lines"], 23);
    }
    assert_eq!(crate::http_logs::OPEN_COUNT.load(Ordering::Relaxed), before);
}

#[test]
fn status_with_job_id_looks_up_an_old_ended_job() {
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for n in 0..110 {
            let mut job = template.clone();
            job.id = format!("ended-{n:03}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, value) = fixture.get("/api/v1/client/status?id=ended-000");
    assert_eq!(status, 200);
    let jobs = value["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], "ended-000");
}

#[test]
fn large_unfiltered_client_errors_have_a_reason() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut template = coordinator.state.jobs["job-1"].clone();
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("job-1", 0, &[]));
        attempt.series = (0..3)
            .map(|n| crate::ResourceSample {
                timestamp_ms: n * 1000,
                cpu_millis: 500,
                memory: 64 * 1024 * 1024,
                containers: std::collections::BTreeMap::default(),
            })
            .collect();
        template.attempt = Some(attempt);
        for n in 0..30 {
            template.references.push(crate::JobReference {
                source: template.source.clone(),
                name: format!("model-configuration-{n}-{}", "long-name".repeat(10)),
                submitted_ms: Some(n),
            });
        }
        for n in 0..3_000 {
            let mut job = template.clone();
            job.id = format!("ended-{n:05}");
            job.phase = wrq_runner::Phase::Ended;
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        let mut active = template;
        active.id = "active".into();
        active.phase = wrq_runner::Phase::Running;
        coordinator.state.jobs.insert(active.id.clone(), active);
    });
    for path in ["/api/v1/client/status", "/api/v1/client/ls"] {
        let (status, _, body) = fixture.raw("GET", path);
        eprintln!("{path}: status={status}, bytes={}", body.len());
        assert_eq!(status, 200, "{path}: {}", String::from_utf8_lossy(&body));
        assert!(body.len() <= 1_048_576, "{path}");
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(body["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|job| job["id"] == "active"));
        if path.ends_with("status") {
            assert_eq!(body["job_counts"]["ended"], 3_000);
            assert_eq!(body["job_counts"]["running"], 1);
        }
    }
}

#[test]
fn scoped_status_with_model_series_stays_within_response_limit() {
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for n in 0..10 {
            let mut job = template.clone();
            job.id = if n == 4 {
                "job-1".into()
            } else {
                format!("model-{n}")
            };
            job.source.worktree = "/models".into();
            job.job_file = "[jobs.model]\nkind='quint'\nmodel='model.qnt'".into();
            job.tla = Some(wrq_core::TlaInput {
                configuration: "model.qnt".into(),
                size: None,
                identity: "test".into(),
            });
            job.written_bytes = Some(176_000_000_000);
            job.phase = match n.cmp(&4) {
                std::cmp::Ordering::Less => wrq_runner::Phase::Ended,
                std::cmp::Ordering::Equal => wrq_runner::Phase::Running,
                std::cmp::Ordering::Greater => wrq_runner::Phase::Queued,
            };
            if n < 5 {
                let mut attempt = crate::AttemptStatus::from(
                    &crate::level_facts_tests::attempt_after(&job.id, 0, &[]),
                );
                attempt.log_lines = (n < 4).then_some([87, 263, 531, 2231][n.min(3)]);
                if n < 4 {
                    attempt.facts = Some(wrq_runner::ExecFacts {
                        output_truncated: false,
                        exit_status: Some(0),
                        signal: None,
                        elapsed_ms: 100_000,
                        cap_exhausted: false,
                        cap_reason: None,
                        pause_kind: None,
                        simulate_capped: false,
                        tla: wrq_runner::TlaFacts::default(),
                    });
                }
                attempt.level_series = (1..=1000)
                    .map(|depth| crate::level_facts_tests::record("level", depth))
                    .collect();
                job.attempt = Some(attempt);
            }
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        let mut request = Request::new("status");
        request.worktree = Some("/models".into());
        let response = coordinator.handle(&request, 1).unwrap();
        let job = response
            .jobs
            .iter()
            .find(|job| job.id == "model-3")
            .unwrap();
        let value = serde_json::to_value(job).unwrap();
        eprintln!("field | encoded bytes (job with 2231 log lines)");
        for (key, field) in value.as_object().unwrap() {
            eprintln!("{key} | {}", serde_json::to_vec(field).unwrap().len());
        }
        for (key, field) in value["attempt"].as_object().unwrap() {
            eprintln!(
                "attempt.{key} | {}",
                serde_json::to_vec(field).unwrap().len()
            );
        }
    });
    log(&fixture, &[(1, "Stdout", "model output", true)], false);
    let (status, _, body) = fixture.raw("GET", "/api/v1/client/status?worktree=%2Fmodels");
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert!(body.len() <= 1_048_576);
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["truncated"], true);
    assert!(body["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|job| job["id"] == "job-1"));
    let model = body["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == "model-3")
        .unwrap();
    assert_eq!(
        model["attempt"]["level_series"].as_array().unwrap().len(),
        32
    );
    assert_eq!(model["attempt"]["level_series"][0]["from_depth"], 969);
    let (status, replay) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(status, 200);
    assert_eq!(replay["text"], "model output\n");
    let (status, unfiltered) = fixture.get("/api/v1/client/status");
    assert_eq!(status, 200);
    assert_eq!(unfiltered["jobs"].as_array().unwrap().len(), 10);
    assert_eq!(unfiltered["truncated"], true);
}

fn scoped_status_pair(first_phase: wrq_runner::Phase) -> Fixture {
    Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for (id, phase) in [
            ("first", first_phase),
            ("second", wrq_runner::Phase::Running),
        ] {
            let mut job = template.clone();
            job.id = id.into();
            job.source.worktree = "/pair".into();
            // Each job fits alone; together the names plus JSON fields cross 900,000 bytes.
            job.name = "x".repeat(450_000);
            job.phase = phase;
            job.ended_ms = (phase == wrq_runner::Phase::Ended).then_some(1);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    })
}

#[test]
fn scoped_status_omits_jobs_before_exceeding_the_limit() {
    let fixture = scoped_status_pair(wrq_runner::Phase::Ended);
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/client/status?worktree=%2Fpair");
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert!(
        bytes.len() <= 900_000,
        "status returned {} bytes",
        bytes.len()
    );
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["truncated"], true);
    assert_eq!(body["omitted"], 1);
    let jobs = body["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], "second");
    assert_eq!(jobs[0]["phase"], "Running");
    let cursor = body["next"].as_str().unwrap();
    let (status, page) = fixture.get(&format!(
        "/api/v1/client/ls?worktree=%2Fpair&before={cursor}"
    ));
    assert_eq!(status, 200);
    let jobs = page["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], "first");
    assert_eq!(jobs[0]["phase"], "Ended");
}

#[test]
fn scoped_status_omits_live_jobs_when_they_alone_are_too_large() {
    let fixture = scoped_status_pair(wrq_runner::Phase::Running);
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/client/status?worktree=%2Fpair");
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    assert!(
        bytes.len() <= 900_000,
        "status returned {} bytes",
        bytes.len()
    );
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["truncated"], true);
    assert_eq!(body["omitted"], 1);
    let jobs = body["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["phase"], "Running");
}

#[test]
fn oversized_status_omits_the_job_in_every_scope() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "x".repeat(1_100_000);
    });
    for path in [
        "/api/v1/client/status",
        "/api/v1/client/status?worktree=%2Fa",
    ] {
        let (status, _, body) = fixture.raw("GET", path);
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["truncated"], true);
        assert_eq!(body["omitted"], 1);
    }
}

#[test]
fn status_caps_a_single_oversized_level_record() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("job-1", 0, &[]));
        let mut level = crate::level_facts_tests::record("level", 1);
        level.kind = "x".repeat(1_100_000);
        attempt.level_series.push(level);
        job.attempt = Some(attempt);
    });
    let (status, body) = fixture.get("/api/v1/client/status?worktree=%2Fa");
    assert_eq!(status, 200);
    assert_eq!(body["truncated"], true);
    assert_eq!(
        body["jobs"][0]["attempt"]["level_series"],
        serde_json::json!([])
    );
}

#[test]
fn status_limits_large_ended_records_by_bytes() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut template = coordinator.state.jobs["job-1"].clone();
        template.references.push(crate::JobReference {
            source: template.source.clone(),
            name: "large-model-name".repeat(1000),
            submitted_ms: Some(1),
        });
        for n in 0..150 {
            let mut job = template.clone();
            job.id = format!("ended-{n:03}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, body) = fixture.get("/api/v1/client/status");
    assert_eq!(status, 200, "{body}");
    let jobs = body["jobs"].as_array().unwrap();
    assert!(jobs.len() < 101);
    assert_eq!(body["job_counts"]["ended"], 150);
    assert!(jobs.iter().any(|job| job["id"] == "job-1"));
    assert_eq!(jobs[1]["id"], "ended-149");
}

#[test]
fn client_ls_limits_ended_jobs_in_large_snapshot() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        // With the four active jobs this is one more than the explicit maximum of 200.
        for n in 0..197 {
            let mut job = template.clone();
            job.id = format!("ended-{n:05}");
            job.phase = wrq_runner::Phase::Ended;
            job.submitted_ms = n;
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        for (id, phase) in [
            ("running", wrq_runner::Phase::Running),
            ("stopping", wrq_runner::Phase::Stopping),
            ("paused", wrq_runner::Phase::Paused),
        ] {
            let mut job = template.clone();
            job.id = id.into();
            job.phase = phase;
            coordinator.state.jobs.insert(id.into(), job);
        }
    });
    let (status, body) = fixture.get("/api/v1/client/ls");
    assert_eq!(status, 200);
    let jobs = body["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 50);
    for (index, id) in ["job-1", "running", "stopping", "paused"]
        .iter()
        .enumerate()
    {
        assert_eq!(jobs[index]["id"], *id);
    }
    assert_eq!(jobs[4]["id"], "ended-00196");
    assert_eq!(jobs[49]["id"], "ended-00151");
    assert!(!jobs.iter().any(|job| job["id"] == "ended-00000"));
    let mut ids: Vec<String> = jobs
        .iter()
        .map(|job| job["id"].as_str().unwrap().to_owned())
        .collect();
    let mut next = body["next"].as_str().map(str::to_owned);
    assert_eq!(next.as_deref(), Some("ended-00151"));
    for size in [137, 14] {
        let cursor = next.take().unwrap();
        let (status, page) = fixture.get(&format!("/api/v1/client/ls?limit=137&before={cursor}"));
        assert_eq!(status, 200);
        let jobs = page["jobs"].as_array().unwrap();
        assert_eq!(jobs.len(), size);
        ids.extend(
            jobs.iter()
                .map(|job| job["id"].as_str().unwrap().to_owned()),
        );
        next = page["next"].as_str().map(str::to_owned);
    }
    assert_eq!(next, None);
    let mut expected: Vec<String> = ["job-1", "running", "stopping", "paused"]
        .iter()
        .map(|id| (*id).to_owned())
        .collect();
    expected.extend((0..197).rev().map(|n| format!("ended-{n:05}")));
    assert_eq!(ids, expected);
    let (status, body) = fixture.get("/api/v1/client/ls?before=missing");
    assert_ne!(status, 200);
    assert!(body.to_string().contains("missing"));
    let (status, body) = fixture.get("/api/v1/client/ls?limit=999");
    assert_eq!(status, 200);
    assert_eq!(body["jobs"].as_array().unwrap().len(), 200);
    let (status, _) = fixture.get("/api/v1/client/ls?limit=0");
    assert_eq!(status, 400);
    let (status, _) = fixture.get("/api/v1/client/ls?limit=invalid");
    assert_eq!(status, 400);
    let (status, body) = fixture.get("/api/v1/client/ls?worktree=%2Fmissing");
    assert_eq!(status, 200);
    assert_eq!(body["jobs"].as_array().unwrap().len(), 0);
    assert!(body.get("next").is_none());
    let (status, body) = fixture.get("/api/v1/client/ls?id=ended-00000");
    assert_eq!(status, 200);
    assert_eq!(body["jobs"][0]["id"], "ended-00000");
}

#[test]
fn page_jobs_pagination_covers_large_snapshot() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        // Three ended jobs beyond the first page exercise two continuation pages.
        for n in 0..103 {
            let mut job = template.clone();
            job.id = format!("ended-{n:05}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        let mut active = template;
        active.id = "active".into();
        coordinator.state.jobs.insert(active.id.clone(), active);
    });
    let (status, all) = fixture.get("/api/v1/jobs?all=1");
    assert_eq!(status, 200);
    assert_eq!(all.as_array().unwrap().len(), 105);
    let mut expected = vec!["active".into(), "job-1".into()];
    expected.extend((0..103).rev().map(|n| format!("ended-{n:05}")));
    let mut ids = Vec::new();
    let mut path = "/api/v1/jobs".to_owned();
    for (size, expected_cursor) in [
        (102, Some("ended-00003")),
        (2, Some("ended-00001")),
        (1, None),
    ] {
        let (status, headers, bytes) = fixture.raw("GET", &path);
        assert_eq!(status, 200);
        assert!(bytes.len() < 200_000, "{} bytes", bytes.len());
        let page: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(page.len(), size);
        ids.extend(
            page.iter()
                .map(|job| job["id"].as_str().unwrap().to_owned()),
        );
        let next = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("X-Wrq-Next-Before"))
            .map(|(_, cursor)| cursor.as_str());
        assert_eq!(next, expected_cursor);
        if let Some(cursor) = next {
            path = format!("/api/v1/jobs?limit=2&before={cursor}");
        }
    }
    assert_eq!(ids, expected);
}

#[test]
fn page_jobs_cuts_at_encoded_size() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut template = coordinator.state.jobs["job-1"].clone();
        template.source.project = "p".repeat(512);
        template.source.worktree = "w".repeat(512);
        for n in 0..250 {
            let mut job = template.clone();
            job.id = format!("ended-{n:03}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, headers, bytes) = fixture.raw("GET", "/api/v1/jobs?limit=200&before=ended-249");
    assert_eq!(status, 200);
    assert!(bytes.len() < 200_000);
    let page: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
    assert!(page.len() < 200);
    let next = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("X-Wrq-Next-Before"))
        .unwrap();
    assert_eq!(page.last().unwrap()["id"], next.1);
}

#[test]
fn page_jobs_truncates_oversized_display_strings() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.source.project = "é".repeat(150_000);
        job.cpu_ids = (0..100_000).collect();
    });
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/jobs?limit=200");
    assert_eq!(status, 200);
    assert!(bytes.len() < 4096, "{} bytes", bytes.len());
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(jobs[0]["id"], "job-1");
    let typed: wrq_api::types::PageJobsRow = serde_json::from_value(jobs[0].clone()).unwrap();
    assert!(matches!(
        typed,
        wrq_api::types::PageJobsRow::PageJobRecord(_)
    ));
    assert_eq!(jobs[0]["truncated"], true);
    assert_eq!(jobs[0]["cpu_ids"].as_array().unwrap().len(), 64);
    let project = jobs[0]["source"]["project"].as_str().unwrap();
    assert!(project.len() <= 512);
    assert!(project.ends_with('…'));
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(detail["source"]["project"].as_str().unwrap().len(), 300_000);
    assert_eq!(detail["cpu_ids"].as_array().unwrap().len(), 100_000);
}

#[test]
fn page_jobs_checks_cursors_and_limits() {
    let fixture = Fixture::new();
    let request = wrq_api::client::wrq::jobs::request(
        "http://localhost",
        &wrq_api::client::wrq::jobs::Request {
            project: None,
            worktree: None,
            kind: None,
            outcome: None,
            limit: Some("2".into()),
            before: Some("job-1".into()),
            all: Some("1".into()),
        },
    )
    .unwrap();
    assert_eq!(
        request.uri().path_and_query().unwrap().as_str(),
        "/api/v1/jobs?limit=2&before=job-1&all=1"
    );
    for path in [
        "/api/v1/jobs?limit=0",
        "/api/v1/jobs?limit=bad",
        "/api/v1/jobs?limit=2&before=missing",
    ] {
        assert_eq!(fixture.raw("GET", path).0, 400, "{path}");
    }
    let (status, headers, bytes) = fixture.raw("GET", "/api/v1/jobs?limit=2&before=job-1");
    assert_eq!(status, 200);
    assert_eq!(bytes, b"[]");
    assert!(!headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("X-Wrq-Next-Before")));
    assert_eq!(fixture.raw("GET", "/api/v1/jobs?before=job-1").2, b"[]");
    assert_eq!(fixture.raw("GET", "/api/v1/jobs?before=missing").0, 400);
}

#[test]
fn page_jobs_truncates_nested_maps_and_arrays() {
    let map = (0..100)
        .map(|n| (format!("key-{n:03}"), serde_json::json!(["x".repeat(600)])))
        .collect();
    let mut value = serde_json::Value::Object(map);
    assert!(crate::http::truncate_page_text(&mut value));
    let object = value.as_object().unwrap();
    assert_eq!(object.len(), 64);
    assert_eq!(object["key-000"][0].as_str().unwrap().len(), 512);
    let mut unchanged = serde_json::json!({"a": ["short"]});
    assert!(!crate::http::truncate_page_text(&mut unchanged));
}

#[test]
fn page_jobs_keeps_normal_display_strings() {
    let fixture = Fixture::new();
    fixture.set_page_now(10_000);
    let (status, legacy) = fixture.get("/api/v1/jobs?all=1");
    assert_eq!(status, 200);
    fixture.set_page_now(11_000);
    let (status, mut paged) = fixture.get("/api/v1/jobs?limit=200");
    assert_eq!(status, 200);
    let mut expected = legacy[0].clone();
    expected.as_object_mut().unwrap().remove("platforms");
    expected.as_object_mut().unwrap().remove("cache_id");
    // The fixture job was submitted at 1,000 ms. Check each age at its own
    // fetch time, then compare the rest of the row, including display strings.
    for (row, age) in [(&mut expected, 9), (&mut paged[0], 10)] {
        let actual = row.as_object_mut().unwrap().remove("queued_s_ago");
        assert_eq!(actual, Some(serde_json::json!(age)));
    }
    assert_eq!(paged[0], expected);
}

#[test]
fn client_ls_publishes_known_written_bytes() {
    for expected in [Some(1_610_612_736), Some(0), None] {
        let fixture = Fixture::with_state(|coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.phase = wrq_runner::Phase::Ended;
            job.written_bytes = expected;
        });
        let (status, _, bytes) = fixture.raw("GET", "/api/v1/jobs?limit=200");
        assert_eq!(status, 200);
        let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let row = page
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "job-1")
            .unwrap();
        assert_eq!(
            row.get("written_bytes").and_then(serde_json::Value::as_u64),
            expected
        );
        let (status, _, bytes) = fixture.raw("GET", "/api/v1/client/ls?limit=200");
        assert_eq!(status, 200);
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let row = value["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "job-1")
            .unwrap();
        assert_eq!(
            row.get("written_bytes").and_then(serde_json::Value::as_u64),
            expected
        );
    }
}

#[test]
fn running_writes_reach_client_summary_and_web_view() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":0, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0, "peak_cpu_millis":0, "memory":0, "peak_memory":0, "written_bytes":104_857_600}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/jobs?limit=200");
    assert_eq!(status, 200);
    let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(page[0]["written_bytes"], 104_857_600);
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/client/ls?limit=200");
    assert_eq!(status, 200);
    let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(page["jobs"][0]["attempt"]["written_bytes"], 104_857_600);
}

#[test]
fn scratch_directory_reaches_client_status_contract() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "scratch_dir":"/srv/ci/scratch/instance/project/job", "started_ms":0, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0, "peak_cpu_millis":0, "memory":0, "peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    for route in ["/api/v1/client/status", "/api/v1/client/ls"] {
        let (status, value) = fixture.get(route);
        assert_eq!(status, 200);
        assert_eq!(
            value["jobs"][0]["attempt"]["scratch_dir"],
            "/srv/ci/scratch/instance/project/job"
        );
        let _: wrq_api::types::ClientLs = serde_json::from_value(value).unwrap();
    }
}

#[test]
fn image_build_warning_reaches_client_job_summaries() {
    let warning = "wrq: warning: alias belongs to another repository";
    let fixture = Fixture::with_state(|coordinator| {
        coordinator
            .state
            .jobs
            .get_mut("job-1")
            .unwrap()
            .image_build_warning = Some(warning.into());
    });
    for route in ["/api/v1/client/ls", "/api/v1/client/ls?id=job-1"] {
        let (status, value) = fixture.get(route);
        assert_eq!(status, 200);
        let reply: wrq_api::types::ClientLs = serde_json::from_value(value).unwrap();
        assert_eq!(
            reply.jobs[0].image_build_warning.as_deref(),
            Some(warning),
            "{route}"
        );
    }
}

#[test]
fn client_ls_limits_encoded_size() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut template = coordinator.state.jobs["job-1"].clone();
        template.name = "large-model-name".repeat(1000);
        for n in 0..150 {
            let mut job = template.clone();
            job.id = format!("ended-{n:03}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/client/ls?limit=200");
    assert_eq!(status, 200);
    assert!(bytes.len() < 900 * 1024);
    let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(page["next"].is_string());
    assert!(page["jobs"].as_array().unwrap().len() < 101);
}

#[test]
fn client_ls_large_pages_cover_jobs_in_order() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut template = coordinator.state.jobs["job-1"].clone();
        template.attempt = Some(crate::AttemptStatus {
            timeout_ms: None,
            level_series: (1..=1)
                .map(|n| crate::level_facts_tests::record("level", n))
                .collect(),
            level_sequence: 1,
            facts: None,
            host: "local".into(),
            started_ms: 0,
            ended_ms: Some(100),
            memory_limit: 1 << 29,
            usage: wrq_runner::ResourceUse::default(),
            last_output_ms: None,
            steps: vec![wrq_runner::Step {
                timestamp_ms: 10,
                depth: 1,
                name: "compile project".into(),
                status: "passed".into(),
            }],
            diagnostics: vec![],
            cpu_history: crate::model::CpuHistory::default(),
            series: vec![crate::ResourceSample {
                timestamp_ms: 100,
                cpu_millis: 500,
                memory: 1024,
                containers: [(
                    "job".into(),
                    wrq_runner::ContainerMemory {
                        anon_mib: 1,
                        file_mib: 2,
                        active_file_mib: 1,
                        current_mib: 3,
                        container_name: None,
                    },
                )]
                .into_iter()
                .collect(),
            }],
            frozen: false,
            overload_freeze: None,
            runner_instance: None,
            pause_requested: false,
            oom_reason: None,
            scratch_dir: None,
            log_lines: None,
        });
        template.tree = "/home/sergey/projects/example/worktree".into();
        template.job_file = "path/to/project/.wrq.toml".into();
        for n in 0..5_000 {
            let mut job = template.clone();
            job.id = format!("ended-{n:05}");
            job.phase = wrq_runner::Phase::Ended;
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        for n in 0..49 {
            let mut job = template.clone();
            job.id = format!("active-{n:02}");
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let mut expected: Vec<_> = (0..49).map(|n| format!("active-{n:02}")).collect();
    expected.push("job-1".into());
    expected.extend((0..5_000).rev().map(|n| format!("ended-{n:05}")));
    let mut ids = Vec::new();
    let mut path = "/api/v1/client/ls".to_owned();
    let start = std::time::Instant::now();
    loop {
        let (status, headers, bytes) = fixture.raw("GET", &path);
        if ids.is_empty() {
            let timing = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("server-timing"))
                .unwrap();
            eprintln!(
                "first page: {} bytes, HTTP {:?}, {}: {}",
                bytes.len(),
                start.elapsed(),
                timing.0,
                timing.1
            );
            assert!(start.elapsed() < Duration::from_secs(2));
            let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(page["jobs"].as_array().unwrap().len(), 50);
        }
        assert_eq!(status, 200);
        assert!(bytes.len() < 1024 * 1024);
        let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let jobs = page["jobs"].as_array().unwrap();
        assert_ne!(jobs.len(), 0);
        let listed = &jobs[0];
        assert!(
            listed["attempt"].get("level_series").is_none(),
            "listing must omit level series"
        );
        assert!(serde_json::to_vec(listed).unwrap().len() < 1000);
        assert!(listed.get("id").is_some());
        assert!(listed.get("source").is_some());
        assert!(listed.get("phase").is_some());
        if ids.is_empty() {
            eprintln!(
                "listed job bytes: {}",
                serde_json::to_vec(&jobs[1]).unwrap().len()
            );
        }
        ids.extend(
            jobs.iter()
                .map(|job| job["id"].as_str().unwrap().to_owned()),
        );
        match page["next"].as_str() {
            Some(cursor) => path = format!("/api/v1/client/ls?limit=200&before={cursor}"),
            None => break,
        }
    }
    assert_eq!(ids, expected);
    let (status, detail) = fixture.get("/api/v1/client/status?id=active-00");
    assert_eq!(status, 200);
    assert!(detail["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|job| job["id"] == "active-00"
            && job["attempt"]["level_series"]
                .as_array()
                .is_some_and(|series| !series.is_empty())));
}

#[test]
fn client_ls_returns_a_single_job_over_the_page_bound() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "x".repeat(930_000);
        let mut second = job.clone();
        second.id = "second".into();
        second.name = "small".into();
        coordinator.state.jobs.insert(second.id.clone(), second);
    });
    let (status, first) = fixture.get("/api/v1/client/ls");
    assert_eq!(status, 200);
    assert_eq!(first["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(first["next"], "job-1");
    let (status, second) = fixture.get("/api/v1/client/ls?before=job-1");
    assert_eq!(status, 200);
    assert_eq!(second["jobs"][0]["id"], "second");
    assert!(second.get("next").is_none());
}

#[test]
fn client_ls_default_pages_active_first() {
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for n in 0..149 {
            let mut job = template.clone();
            job.id = format!("active-{n:03}");
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        for n in 0..500 {
            let mut job = template.clone();
            job.id = format!("ended-{n:03}");
            job.phase = wrq_runner::Phase::Ended;
            job.submitted_ms = n;
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, first) = fixture.get("/api/v1/client/ls");
    assert_eq!(status, 200);
    assert_eq!(first["jobs"].as_array().unwrap().len(), 50);
    assert_eq!(first["jobs"][49]["id"], "active-049");
    assert_eq!(first["next"], "active-049");
    let (status, second) = fixture.get("/api/v1/client/ls?before=active-049");
    assert_eq!(status, 200);
    assert_eq!(second["jobs"][0]["id"], "active-050");
    let (status, few_active) = fixture.get("/api/v1/client/ls?id=ended-001");
    assert_eq!(status, 200);
    assert_eq!(few_active["jobs"].as_array().unwrap().len(), 1);
}

#[test]
fn client_ls_preserves_scoped_reference_and_host_state() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.host = Some("fixture".into());
        job.source.owner = Some("alice".into());
        let mut source = job.source.clone();
        source.worktree = "/reference".into();
        source.owner = Some("bob".into());
        job.references.push(crate::JobReference {
            source,
            name: "reference-name".into(),
            submitted_ms: Some(123),
        });
    });
    let (status, body) = fixture.get("/api/v1/client/ls?worktree=%2Freference");
    assert_eq!(status, 200);
    assert_eq!(body["jobs"][0]["name"], "reference-name");
    assert_eq!(body["jobs"][0]["source"]["worktree"], "/reference");
    assert_eq!(body["jobs"][0]["source"]["owner"], "alice");
    assert_eq!(body["jobs"][0]["host_state"], "up");
}

#[test]
fn client_ls_caps_active_jobs_too() {
    let fixture = Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for n in 0..250 {
            let mut job = template.clone();
            job.id = format!("active-{n:03}");
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, body) = fixture.get("/api/v1/client/ls?limit=200");
    assert_eq!(status, 200);
    assert_eq!(body["jobs"].as_array().unwrap().len(), 200);
}

#[test]
fn generated_other_reads_match_exec() {
    use crate::Store;
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.local_host = Some("fixture".into());
        let entry = crate::store_tests::run("a", "Spec.cfg", 100);
        coordinator
            .store
            .record_run(&entry, &[crate::store_tests::level(1)])
            .unwrap();
    });
    let mut runs = Request::new("runs");
    let mut query = crate::history_query_tests::query();
    query.complete = Some(true);
    query.comparable = Some(true);
    runs.runs = Some(query);
    let mut series = Request::new("series");
    series.id = Some("a".into());
    for (path, request) in [
        ("/api/v1/client/capabilities", Request::new("capabilities")),
        ("/api/v1/client/queue-status", Request::new("queue-status")),
        ("/api/v1/client/runs?project=p&job=model&configuration=Spec.cfg&complete=true&comparable=true", runs),
        ("/api/v1/client/series?id=a", series),
    ] {
        let exec = serde_json::to_value(fixture.call(request).unwrap()).unwrap();
        let (status, value) = fixture.get(path);
        assert_eq!(status, 200, "{path}");
        assert_eq!(value, exec, "{path}");
    }
    assert_eq!(
        fixture
            .raw(
                "GET",
                "/api/v1/client/runs?project=p&job=model&configuration=x&complete=bad"
            )
            .0,
        400
    );
}

#[test]
fn generated_series_refusal_matches_exec_error() {
    let fixture = Fixture::new();
    let mut request = Request::new("series");
    request.id = Some("missing".into());
    let error = fixture.call(request).unwrap_err();
    let (status, value) = fixture.get("/api/v1/client/series?id=missing");
    assert_eq!(status, 404);
    assert_eq!(value["error"], error.to_string());
    assert_eq!(value["code"], 64);
}

#[test]
fn generated_runs_rejects_missing_parameters_and_invalid_flags() {
    let fixture = Fixture::new();
    for query in [
        "job=model&configuration=x",
        "project=p&configuration=x",
        "project=p&job=model",
        "project=p&job=model&configuration=x&comparable=bad",
    ] {
        assert_eq!(
            fixture
                .raw("GET", &format!("/api/v1/client/runs?{query}"))
                .0,
            400
        );
    }
}

#[test]
fn jobs_list_contract_matches_mixed_http_answers() {
    let fixture = Fixture::with_state(|coordinator| {
        let container = coordinator.state.jobs.get_mut("job-1").unwrap();
        container.phase = wrq_runner::Phase::Ended;
        container.outcome = Some(wrq_runner::Outcome::Failed(7));
        container.source.branch = Some("feature".into());
        container.forgejo = Some(forgejo_source());
        let mut tla = container.clone();
        tla.forgejo = None;
        tla.id = "tla-1".into();
        tla.name = "model".into();
        tla.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
        tla.tla = Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "test".into(),
        });
        tla.phase = wrq_runner::Phase::Running;
        tla.outcome = None;
        tla.source.branch = None;
        tla.source.project = "models".into();
        tla.source.worktree = "/models".into();
        let mut quint = tla.clone();
        quint.id = "quint-1".into();
        quint.name = "q".into();
        quint.job_file = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']".into();
        quint.phase = wrq_runner::Phase::Paused;
        quint.outcome = Some(wrq_runner::Outcome::Paused("paused for test".into()));
        let mut capped = quint.clone();
        capped.id = "cap-1".into();
        capped.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::Cap,
            "at cap",
        )));
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("cap-1", 0, &[]));
        attempt.level_series = crate::progress_tests::shrinking_series();
        attempt.usage.container_count = Some(3);
        capped.attempt = Some(attempt);
        let mut early = capped.clone();
        early.id = "early-1".into();
        early.attempt.as_mut().unwrap().level_series.truncate(1);
        early.attempt.as_mut().unwrap().usage.container_count = None;
        coordinator.state.jobs.insert(tla.id.clone(), tla);
        coordinator.state.jobs.insert(quint.id.clone(), quint);
        coordinator.state.jobs.insert(capped.id.clone(), capped);
        coordinator.state.jobs.insert(early.id.clone(), early);
    });
    for (suffix, expected) in [
        ("", 5),
        ("?kind=tla", 1),
        ("?outcome=failed", 1),
        ("?project=models", 4),
        ("?worktree=%2Fmodels", 4),
        ("?project=not-found", 0),
        ("?worktree=not-found", 0),
    ] {
        let (status, value) = fixture.get(&format!("/api/v1/jobs{suffix}"));
        assert_eq!(status, 200);
        assert_eq!(value.as_array().unwrap().len(), expected, "{suffix}");
        if suffix.is_empty() {
            let jobs = value.as_array().unwrap();
            assert_eq!(jobs.len(), 5);
            let ci = jobs.iter().find(|job| job["id"] == "job-1").unwrap();
            assert_eq!(ci["forgejo"]["project"], "sergey/ruex");
            assert_eq!(ci["forgejo"]["run"], 2739);
            let cap = jobs.iter().find(|job| job["id"] == "cap-1").unwrap();
            assert!(cap["forgejo"].is_null());
            assert_eq!(cap["container_count"], 3);
            assert_eq!(cap["pause"]["kind"], "cap");
            assert_eq!(cap["pause"]["tla"]["progress"]["estimate"]["state"], "eta");
            let early = jobs.iter().find(|job| job["id"] == "early-1").unwrap();
            assert!(early["container_count"].is_null());
            assert_eq!(
                early["pause"]["tla"]["progress"]["estimate"]["state"],
                "withheld"
            );
        }
        let typed: Vec<wrq_api::types::PageJobsRow> =
            serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value, "{suffix}");
    }
}

pub(crate) fn forgejo_source() -> crate::ForgejoSource {
    crate::ForgejoSource {
        forge_name: None,
        forge: "forgejo".into(),
        repo_id: 2,
        run_id: 99,
        project: "sergey/ruex".into(),
        commit: Some("3a4b5c6d".into()),
        run: Some(2739),
        r#ref: Some("main".into()),
        branch: None,
        branch_checked: false,
        run_url: Some("https://git.example/runs/2739".into()),
        title: None,
        workflow_id: None,
        actor: None,
        event: None,
        resolved_repository: true,
    }
}

fn contract_fixture() -> Fixture {
    Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]);
        pool.hosts.get_mut("0").unwrap().ledger.reload(
            wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1]\ntopology=[{id=0,kind='performance',core_id=0,siblings=[0]},{id=1,kind='efficiency',core_id=1,siblings=[1]}]\npolicy='prefer-performance'\nmix=false\n[cpus.jobs]\ngate='require-efficiency'\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[container]\nmemory_cap='512MiB'\n[tools]\nmax_size='10GiB'\n[forges.forgejo]\nkind = 'forgejo'\napi_url='http://forgejo/api/v1'\nrepositories=['owner/repo']\ntoken_file='/token'\nfreeze_cap_secs=30").unwrap(),
        );
        for (host, id) in [("0", "occupying-0"), ("1", "occupying-1")] {
            let ledger = &mut pool.hosts.get_mut(host).unwrap().ledger;
            ledger
                .submit_with_tmpfs(
                    wrq_core::JobRequest {
                        id: wrq_core::JobId::new(id),
                        kind: wrq_core::JobKind::Container,
                        priority: None,
                        cpus: Some(1),
                        memory_mib: Some(100),
                        size: None,
                    },
                    "fixture",
                    50,
                )
                .unwrap();
            ledger.admit_next().unwrap();
        }
        let host = &mut pool.hosts.get_mut("0").unwrap().ledger;
        host.observe_disk(vec![wrq_core::DiskSpace {
            filesystem: "fixture".into(),
            free_bytes: 100_000_000_000,
            total_bytes: 200_000_000_000,
        }]);
        pool.hosts
            .get_mut("1")
            .unwrap()
            .ledger
            .freeze(&wrq_core::JobId::new("occupying-1"));
        pool.submit(wrq_core::PoolJob {
            source: None,
            name: None,
            request: wrq_core::JobRequest {
                id: wrq_core::JobId::new("waiting"),
                kind: wrq_core::JobKind::Tla,
                priority: None,
                cpus: None,
                memory_mib: None,
                size: Some(wrq_core::Size::Small),
            },
            platforms: None,
            volumes: std::collections::BTreeSet::new(),
            pinned: Some("0".into()),
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            requires_privileged: false,
            ci: false,
        })
        .unwrap();
        coordinator.state.pool = Some(pool);
        let mut running = coordinator.state.jobs["job-1"].clone();
        running.id = "occupying-0".into();
        running.phase = wrq_runner::Phase::Running;
        running.attempt = Some(crate::AttemptStatus::from(
            &crate::level_facts_tests::attempt_after("occupying-0", 0, &[]),
        ));
        coordinator.state.jobs.insert(running.id.clone(), running);
    })
}

// The marker is emitted on the wire for older readers, not represented by the
// current generated types. Require it in every pool before comparing the rest.
fn strip_legacy_pool_mode(pool: &mut serde_json::Value) {
    if let Some(pool) = pool.as_object_mut() {
        assert_eq!(pool.remove("mode"), Some(serde_json::json!("limit")));
    }
}

pub(crate) fn assert_host_contract(mut answer: serde_json::Value) {
    let typed: Vec<wrq_api::types::Host> = serde_json::from_value(answer.clone()).unwrap();
    for host in answer.as_array_mut().unwrap() {
        strip_legacy_pool_mode(&mut host["tests_pool"]);
        if let Some(pool) = host.get_mut("lent_pool") {
            strip_legacy_pool_mode(pool);
        }
        for phase in ["running", "frozen"] {
            for admission in host[phase].as_array_mut().unwrap() {
                strip_legacy_pool_mode(&mut admission["tests_pool"]);
            }
        }
    }
    assert_eq!(serde_json::to_value(typed).unwrap(), answer);
}

fn assert_host_config_contract(mut config: serde_json::Value) {
    let typed: wrq_api::types::HostConfig = serde_json::from_value(config.clone()).unwrap();
    strip_legacy_pool_mode(&mut config["tests_pool"]);
    assert_eq!(serde_json::to_value(typed).unwrap(), config);
}

fn assert_config_response_contract(mut answer: serde_json::Value) {
    let typed: wrq_api::types::ConfigResponse = serde_json::from_value(answer.clone()).unwrap();
    if let Some(hosts) = answer.get_mut("hosts") {
        for host in hosts.as_array_mut().unwrap() {
            strip_legacy_pool_mode(&mut host["config"]["tests_pool"]);
        }
    } else {
        strip_legacy_pool_mode(&mut answer["config"]["tests_pool"]);
    }
    assert_eq!(serde_json::to_value(typed).unwrap(), answer);
}

#[path = "previous_host_types_tests.rs"]
mod previous_host_types;

#[test]
fn state_volume_hosts_response_decodes_with_the_previous_client() {
    use serde_json::json;
    let sizes = json!({"database_bytes":11,"backups_bytes":12,"attempts_bytes":13,"archives_bytes":0,"samples_bytes":15,"partial":true,"incomplete":{"attempts":"partial","archives":"unknown"}});
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
        let reply = crate::runner_transport::RunnerReply {
            host: Some("0".into()),
            ..Default::default()
        };
        let mut wire = serde_json::to_value(reply).unwrap();
        wire["state_volume"] = sizes.clone();
        let reply = serde_json::from_value(wire).unwrap();
        crate::pool_service::settle_task(coordinator, "@0", Ok(reply), 1).unwrap();
    });
    let (status, mut value) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(value[0]["state_volume"], sizes);
    assert_host_contract(value.clone());
    let decoded: Vec<previous_host_types::Host> = serde_json::from_value(value.clone()).unwrap();
    value[0].as_object_mut().unwrap().remove("state_volume");
    let old: Vec<previous_host_types::Host> = serde_json::from_value(value).unwrap();
    assert_eq!(decoded, old);
}

#[test]
fn hosts_and_ledger_contract_matches_http_answers() {
    let fixture = contract_fixture();
    for path in ["/api/v1/hosts", "/api/v1/ledger"] {
        let (status, value) = fixture.get(path);
        assert_eq!(status, 200);
        assert_eq!(value.as_array().unwrap().len(), 2);
        assert_eq!(value[0]["running"].as_array().unwrap().len(), 1);
        assert_eq!(value[0]["waiting"].as_array().unwrap().len(), 1);
        assert_eq!(value[0]["disk"].as_array().unwrap().len(), 1);
        assert_eq!(value[0]["tests_pool"]["jobs"].as_array().unwrap().len(), 1);
        assert!(value[0]["running"][0]["tests_pool"].is_object());
        assert_eq!(value[1]["frozen"].as_array().unwrap().len(), 1);
        assert_eq!(value[0]["running"][0]["memory_mib"], 150);
        assert_eq!(value[1]["frozen"][0]["memory_mib"], 150);
        assert_host_contract(value);
    }
    let (_, value) = Fixture::new().get("/api/v1/hosts");
    assert_eq!(value[0].get("cpu_pressure"), Some(&serde_json::Value::Null));
    assert_host_contract(value);
}

#[test]
fn image_hygiene_report_is_shared_by_status_version_and_hosts() {
    let report = wrq_core::ImageReport {
        count: 301,
        wrq_count: 280,
        total_bytes: 1 << 30,
        count_warn: 300,
        warn: true,
        sweep_ms: 1234,
        dangling: Some(75),
        no_progress_passes: Some(3),
        kept: [("used by a container".into(), 301)].into(),
        ..Default::default()
    };
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let store = SqliteStore::open(std::path::Path::new(":memory:")).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let mut coordinator = Coordinator::open(store, root.path().into(), config, 120_000).unwrap();
    coordinator.local_host = Some("fixture".into());
    let expected = serde_json::to_value(&report).unwrap();
    coordinator.state.ledger.image_report = Some(report);
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let wake = http.take_wake();
    let address = http.address();

    // Only status needs a live coordinator operation; the other routes read snapshots.
    let status = std::thread::scope(|scope| {
        let client = scope.spawn(|| image_report_http_json(&address, "/api/v1/client/status"));
        wake.recv_timeout(Duration::from_secs(2))
            .expect("HTTP status did not wake the coordinator");
        http.poll_bounded(&mut coordinator).unwrap();
        client.join().unwrap()
    });
    assert_eq!(status["image_reports"]["fixture"], expected, "HTTP status");
    for verb in ["version", "versions"] {
        let value = image_reports_over_http(&address, verb);
        assert_eq!(value["fixture"], expected, "HTTP {verb}");
    }
    let hosts = image_report_http_json(&address, "/api/v1/hosts");
    assert_eq!(hosts[0]["image_report"], expected);
    for verb in ["status", "version", "versions"] {
        let reply = coordinator
            .handle(&Request::new(verb), crate::service::now())
            .unwrap();
        assert_eq!(
            serde_json::to_value(&reply.image_reports["fixture"]).unwrap(),
            expected,
            "exec {verb}"
        );
    }
}

fn pool_image_reports_fixture(
    root: &std::path::Path,
) -> (Coordinator<SqliteStore>, serde_json::Value) {
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]);
    let config = pool.hosts["0"].ledger.config().clone();
    let store = SqliteStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut coordinator =
        Coordinator::open_with_samples(store, root.into(), config.into(), 120_000, |_| None)
            .unwrap();
    let expected: std::collections::BTreeMap<_, _> = [("0", 301), ("1", 100)]
        .into_iter()
        .map(|(host, count)| {
            let report = wrq_core::ImageReport {
                count,
                count_warn: 300,
                warn: count > 300,
                ..Default::default()
            };
            pool.hosts.get_mut(host).unwrap().ledger.image_report = Some(report.clone());
            (host.to_owned(), report)
        })
        .collect();
    coordinator.state.pool = Some(pool);
    (coordinator, serde_json::to_value(expected).unwrap())
}

fn image_reports_over_http(address: &str, verb: &str) -> serde_json::Value {
    image_report_http_json(address, &format!("/api/v1/client/{verb}"))["image_reports"].clone()
}

fn image_report_http_json(address: &str, path: &str) -> serde_json::Value {
    let response = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(2))
        .build()
        .get(&format!("http://{address}{path}"))
        .call()
        .unwrap_or_else(|err| panic!("HTTP {path}: {err}"));
    assert_eq!(response.status(), 200, "HTTP {path}");
    serde_json::from_reader(response.into_reader())
        .unwrap_or_else(|err| panic!("HTTP {path} body: {err}"))
}

#[test]
fn image_hygiene_reports_each_pool_host_on_http_status() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, expected) = pool_image_reports_fixture(root.path());
    let status = crate::http::get_status_in_process(&mut coordinator);
    assert_eq!(status["image_reports"], expected);
}

#[test]
fn image_hygiene_reports_each_pool_host_on_both_version_transports() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, expected) = pool_image_reports_fixture(root.path());
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    // Version reads use the published snapshot; they need no coordinator polling loop.
    for verb in ["version", "versions"] {
        assert_eq!(
            image_reports_over_http(&http.address(), verb),
            expected,
            "HTTP {verb}"
        );
        let exec = coordinator
            .handle(&Request::new(verb), crate::service::now())
            .unwrap();
        assert_eq!(
            serde_json::to_value(exec.image_reports).unwrap(),
            expected,
            "exec {verb}"
        );
    }
}

#[test]
fn hosts_contract_carries_latest_cpu_pressure() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.cpu_pressure = Some(wrq_core::CpuPressure {
            avg10: 5.0,
            avg60: 3.0,
            load1_per_cpu: 0.7,
        });
    });
    let (status, value) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(
        value[0]["cpu_pressure"],
        serde_json::json!({"avg10": 5.0, "avg60": 3.0, "load1_per_cpu": 0.7})
    );
    assert_host_contract(value);
}

#[test]
fn github_forge_status_is_visible_without_credential_paths() {
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse(
            "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[forges.cloud]\nkind='github'\nrepositories=['owner/repo']\ntoken_file='/unused/github'\njob_label='wrq-ci'\nimage='example.invalid/actions-runner:current'\n",
        )
        .unwrap();
        coordinator.state.ledger = wrq_core::Ledger::new(config);
    });
    let (status, value) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(
        value[0]["forge_status"],
        serde_json::json!({"cloud": "github: active"})
    );
    assert!(!value.to_string().contains("/unused/github"));
    assert_host_contract(value);
}

#[test]
fn queue_contract_matches_http_answer() {
    let fixture = contract_fixture();
    for held in [false, true] {
        if held {
            assert_eq!(
                fixture
                    .json("POST", "/api/v1/queue/hold", "{\"reason\":\"deploy\"}")
                    .0,
                200
            );
        }
        let (status, value) = fixture.get("/api/v1/queue");
        assert_eq!(status, 200);
        assert_eq!(value["queue_hold"].is_object(), held);
        assert_eq!(value["drain"]["jobs"].as_array().unwrap().len(), 1);
        let typed: wrq_api::types::Queue = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value);
    }
}

#[test]
fn disk_write_settings_round_trip_the_config_contract() {
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\ndevice='nvme0n1'\ndaily_write_warn=8\n").unwrap();
    let value = serde_json::to_value(config.disk).unwrap();
    let typed: wrq_api::types::DiskPolicy = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), value);
}

#[test]
fn scratch_storage_round_trips_the_config_contract() {
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[storage]\nscratch_dir='/srv/ci/scratch'\n").unwrap();
    assert_host_config_contract(crate::http::page_config(&config));
}

#[test]
fn admission_switches_round_trip_the_config_contract() {
    let config = wrq_core::HostConfig::parse("lend_tla_as_pool=true\nfreeze_on_overload=true\n[overload_freeze]\nwindow_secs=20\n[admit_by_history]\ncpu=true\nmemory=true\n[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n").unwrap();
    assert_host_config_contract(crate::http::page_config(&config));
}

#[test]
fn fallback_history_distinguishes_missing_corrupt_and_unreadable_files() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let path = root.join(crate::STARTUP_FALLBACK_FILE);
    assert!(crate::startup::fallback_history(root).unwrap().is_null());
    std::fs::write(&path, "invalid").unwrap();
    assert_eq!(
        crate::startup::fallback_history(root).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(path).unwrap();
    assert_eq!(
        crate::startup::fallback_history(root).unwrap_err().kind(),
        std::io::ErrorKind::IsADirectory
    );
}

#[test]
fn pending_startup_fallback_is_hidden_until_the_source_is_excluded() {
    let message = "3.0.0 failed; falling back to 1.0.0";
    let fixture = Fixture::with_state(|coordinator| {
        std::fs::create_dir_all(coordinator.root.join("versions/3.0.0")).unwrap();
        std::fs::write(
            coordinator.root.join(crate::STARTUP_FALLBACK_FILE),
            serde_json::json!({"fallback":{"source":"3.0.0","target":"1.0.0","message":message}})
                .to_string(),
        )
        .unwrap();
    });
    let marker = fixture.root.path().join("versions/3.0.0/failed");
    for pending_marker in [None, Some("unrelated exclusion\n")] {
        if let Some(contents) = pending_marker {
            std::fs::write(&marker, contents).unwrap();
        }
        for route in ["/api/v1/status", "/api/v1/config"] {
            assert!(fixture.get(route).1["startup_fallback"].is_null());
        }
    }
    let previous = "4.0.0 failed; falling back to 3.0.0";
    let root = fixture.root.path();
    std::fs::create_dir(root.join("versions/4.0.0")).unwrap();
    std::fs::write(root.join("versions/4.0.0/failed"), format!("{previous}\n")).unwrap();
    std::fs::write(
        root.join(crate::STARTUP_FALLBACK_FILE),
        serde_json::json!({
            "fallback":{"source":"3.0.0","target":"1.0.0","message":message},
            "previous_fallback":{"source":"4.0.0","target":"3.0.0","message":previous}
        })
        .to_string(),
    )
    .unwrap();
    for route in ["/api/v1/status", "/api/v1/config"] {
        assert_eq!(fixture.get(route).1["startup_fallback"], previous);
    }
    std::fs::write(&marker, format!("{message}\n")).unwrap();
    for route in ["/api/v1/status", "/api/v1/config"] {
        assert_eq!(fixture.get(route).1["startup_fallback"], message);
    }
}

#[test]
fn startup_fallback_is_reported_in_status_and_config() {
    let fixture = Fixture::with_state(|coordinator| {
        std::fs::write(
            coordinator.root.join(crate::STARTUP_FALLBACK_FILE),
            r#"{"message":"2.0.0 failed; falling back to 1.0.0"}"#,
        )
        .unwrap();
    });
    for route in ["/api/v1/status", "/api/v1/config"] {
        assert_eq!(
            fixture.get(route).1["startup_fallback"],
            "2.0.0 failed; falling back to 1.0.0"
        );
    }
}

#[test]
fn storage_mounts_do_not_change_the_config_http_contract() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut config = coordinator.state.ledger.config().clone();
        config.disk.storage_mounts.push(wrq_core::StorageMount {
            host: "/host".into(),
            container: "/mounted".into(),
        });
        coordinator.state.ledger.reload(config);
    });
    let (_, value) = fixture.get("/api/v1/config");
    assert_config_response_contract(value);
}

#[test]
fn older_host_config_without_image_retention_is_readable() {
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let mut value = crate::http::page_config(&config);
    value.as_object_mut().unwrap().remove("image_keep_versions");
    let typed: wrq_api::types::HostConfig = serde_json::from_value(value).unwrap();
    assert!(typed.image_keep_versions.is_none());
}

#[test]
fn config_contract_matches_http_answers() {
    let rich = contract_fixture();
    let (_, value) = rich.get("/api/v1/config");
    let config = &value["hosts"][0]["config"];
    assert!(config["tests_pool"].is_object());
    assert_eq!(config["forgejo"]["freeze_cap_secs"], 30);
    assert_eq!(config["container_memory_cap_mib"], 512);
    assert_eq!(
        config["tools"]["max_size_bytes"],
        10_u64 * 1024 * 1024 * 1024
    );
    assert_eq!(config["may_borrow_tla"], false);
    assert_eq!(config["borrow_tla_max_cpus"], 0);
    let mut older_answer = value;
    older_answer["hosts"][0]["config"]["forgejo"]
        .as_object_mut()
        .unwrap()
        .remove("freeze_cap_secs");
    assert_config_response_contract(older_answer);
    for fixture in [rich, Fixture::new()] {
        let (status, value) = fixture.get("/api/v1/config");
        assert_eq!(status, 200);
        assert_config_response_contract(value);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn hosts_contract_reports_the_local_disk_write_reading() {
    let fixture = Fixture::with_state(|coordinator| {
        let ledger = &mut coordinator.state.ledger;
        let mut config = ledger.config().clone();
        config.disk.device = Some("nvme0n1".into());
        ledger.reload(config);
        ledger.observe_disk_writes(
            Some(wrq_core::DiskWriteReading {
                device: "nvme0n1".into(),
                sampled_at_ms: Some(crate::service::now()),
                written_today_bytes: Some(1_200_000_000_000),
                written_24h_bytes: Some(3_400_000_000_000),
                window_secs: Some(86_401),
                approximate: Some(true),
            }),
            crate::service::now(),
        );
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(hosts[0]["disk_writes"]["level"], "ok");
    assert_eq!(hosts[0]["disk_writes"]["window_secs"], 86_401);
    assert_eq!(
        hosts[0]["disk_writes"]["text"],
        "disk nvme0n1: written today 1.2 TB (approx., from the sampled hours) (warn at 6 TB), last ~24 h 3.4 TB, level ok"
    );
    assert_host_contract(hosts);
}

#[test]
fn hosts_contract_never_reports_stale_device_writes_as_ok() {
    let fixture = Fixture::with_state(|coordinator| {
        let ledger = &mut coordinator.state.ledger;
        let mut config = ledger.config().clone();
        config.disk.device = Some("nvme0n1".into());
        ledger.reload(config);
        let now = crate::service::now();
        ledger.observe_disk_writes(
            Some(wrq_core::DiskWriteReading {
                device: "nvme0n1".into(),
                sampled_at_ms: Some(now - 7_200_000),
                written_today_bytes: Some(123),
                written_24h_bytes: None,
                window_secs: None,
                approximate: None,
            }),
            now,
        );
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert!(hosts[0]["disk_writes"]["written_today_bytes"].is_null());
    assert!(hosts[0]["disk_writes"].get("level").is_none());
}

#[test]
fn hosts_request_does_not_snapshot_ended_jobs() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 1400, (60, 120));
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let address = http.address();
    let started = std::time::Instant::now();
    let client = std::thread::spawn(move || request(&address, "GET", "/api/v1/hosts", ""));
    while !client.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "request timed out"
        );
        http.poll(&mut coordinator).unwrap();
        std::thread::yield_now();
    }
    let (status, hosts) = client.join().unwrap();
    eprintln!("hosts request: {:?}", started.elapsed());
    assert_eq!(status, 200);
    assert!(hosts.is_array());
    assert!(!http.has_snapshot(), "hosts took a whole-state snapshot");
}

#[cfg(target_os = "linux")]
#[test]
fn stats_request_does_not_snapshot_ended_jobs() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 1400, (60, 120));
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let address = http.address();
    let started = std::time::Instant::now();
    let client = std::thread::spawn(move || request(&address, "GET", "/api/v1/stats", ""));
    while !client.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "request timed out"
        );
        http.poll(&mut coordinator).unwrap();
        std::thread::yield_now();
    }
    let (status, stats) = client.join().unwrap();
    eprintln!("stats request: {:?}", started.elapsed());
    assert_eq!(status, 200);
    assert_eq!(stats["runs"], 1400);
    assert!(!http.has_snapshot(), "stats took a whole-state snapshot");
}

#[cfg(target_os = "linux")]
#[test]
fn jobs_request_does_not_snapshot_ended_model_checks() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.name = "model".into();
    job.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    job.tla = Some(wrq_core::TlaInput {
        configuration: "model.tla".into(),
        size: None,
        identity: "test".into(),
    });
    crate::runner_use_tests::ended_jobs(&mut coordinator, 2000, (60, 120));
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let address = http.address();
    let started = std::time::Instant::now();
    let client = std::thread::spawn(move || request(&address, "GET", "/api/v1/jobs", ""));
    while !client.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "request timed out"
        );
        http.poll(&mut coordinator).unwrap();
        std::thread::yield_now();
    }
    let (status, jobs) = client.join().unwrap();
    eprintln!("jobs request: {:?}", started.elapsed());
    assert_eq!(status, 200);
    assert_eq!(jobs.as_array().unwrap().len(), 101);
    assert!(!http.has_snapshot(), "jobs took a whole-state snapshot");
}

#[test]
fn queue_snapshot_reports_unavailable_and_invalid_drain() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    assert_eq!(
        http.unpublished_queue_and_capabilities_status(),
        (true, true)
    );
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.attempt = Some(crate::AttemptStatus::from(
        &crate::level_facts_tests::attempt_after("job-1", 0, &[]),
    ));
    job.job_file = "invalid".into();
    // Publication is synchronous; checking its result needs no listener or loop.
    http.publish_list_snapshot(&mut coordinator);
    let error = http.snapshot_queue_at(0).unwrap_err();
    assert!(
        error.to_string().starts_with("the job file is invalid:"),
        "{error}"
    );
}

#[test]
fn generated_capabilities_read_completes_without_the_loop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _sent = send.send(request(&address, "GET", "/api/v1/client/capabilities", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn generated_queue_read_completes_without_the_loop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _sent = send.send(request(&address, "GET", "/api/v1/client/queue-status", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn queue_read_completes_without_an_operation_on_the_loop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let address = http.address();
    let handlers = http.handler_ids();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut socket = TcpStream::connect(address).unwrap();
        write!(
            socket,
            "GET /api/v1/queue HTTP/1.0\r\nHost: fixture\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        let _sent = send.send(response);
    });
    let start = std::time::Instant::now();
    while handlers.lock().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(2));
        http.poll(&mut coordinator).unwrap();
        std::thread::yield_now();
    }
    let response = receive.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(response.starts_with("HTTP/1.0 200"), "{response}");
    let timing = response
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("server-timing:"))
        .unwrap();
    let millis: f64 = timing
        .split("total;dur=")
        .nth(1)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(millis < 2000.0, "{timing}");
}

#[test]
fn hosts_read_completes_without_an_operation_on_the_loop() {
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 200, (0, 0));
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(request(&address, "GET", "/api/v1/hosts", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn lent_pool_and_job_move_reads_use_published_snapshot_without_the_loop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator.state.ledger.reload(wrq_core::HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[4,5]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n").unwrap());
    coordinator.state.jobs.get_mut("job-1").unwrap().lent_move = Some(crate::model::LentMove {
        at_ms: 123,
        cpu_ids: vec![0, 1],
    });
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let hosts = request(&address, "GET", "/api/v1/hosts", "");
        let job = request(&address, "GET", "/api/v1/jobs/job-1", "");
        let _ = send.send((hosts, job));
    });
    let (hosts, job) = receive.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(hosts.0, 200);
    assert_eq!(hosts.1[0]["lent_pool"]["cpus"], serde_json::json!([4, 5]));
    assert_eq!(job.0, 200);
    assert_eq!(
        job.1["lent_move"],
        serde_json::json!({"at_ms":123,"cpu_ids":[0,1]})
    );
}

#[test]
fn active_detail_snapshot_matches_old_mixed_view() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let base = coordinator.state.jobs["job-1"].clone();
    for (id, phase, held, frozen) in [
        ("running", wrq_runner::Phase::Running, false, false),
        ("waiting", wrq_runner::Phase::Queued, false, false),
        ("held", wrq_runner::Phase::Queued, true, false),
        ("frozen", wrq_runner::Phase::Running, false, true),
    ] {
        let mut job = base.clone();
        job.id = id.into();
        job.phase = phase;
        job.held = held.then(|| "hold".into());
        job.frozen = frozen;
        if phase == wrq_runner::Phase::Running {
            job.attempt = Some(crate::AttemptStatus::from(
                &crate::level_facts_tests::attempt_after(id, 0, &[]),
            ));
        }
        coordinator.state.jobs.insert(id.into(), job);
    }
    let mut model = base.clone();
    model.id = "model".into();
    model.name = "model".into();
    model.phase = wrq_runner::Phase::Running;
    model.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    model.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    let records = [crate::level_facts_tests::record("level", 3)];
    let mut attempt = crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(
        "model", 0, &records,
    ));
    attempt.last_output_ms = Some(7000);
    model.attempt = Some(attempt);
    model.prior_running_ms = 4000;
    coordinator
        .state
        .jobs
        .insert(model.id.clone(), model.clone());
    model.id = "quint".into();
    model.name = "q".into();
    model.resume = Some(crate::Resume {
        timeout_secs: Some(50),
        ..Default::default()
    });
    model.job_file = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']".into();
    coordinator.state.jobs.insert(model.id.clone(), model);
    let mut cache = crate::jobs::ListViewCache::default();
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    for _ in 0..2 {
        let snapshot = cache.publish(&mut coordinator.state, "fixture");
        for now in [10_000, 30_000] {
            for id in ["running", "waiting", "held", "frozen", "model", "quint"] {
                let (old, actual) = http
                    .parity_detail_at(&coordinator.state, &snapshot, id, now)
                    .unwrap();
                assert_eq!(actual, old, "{id} at {now}");
            }
        }
        let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[container]\nmemory_cap='16MiB'\n[sizes.small]\ncpus=2\nmemory='1GiB'\ntime_cap='7m'").unwrap();
        coordinator.state.ledger.reload(config);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn socket_ls_shared_jobs_memory_cost() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 200, (60, 120));
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    let before = crate::allocation_tests::start();
    let shared = snapshot.client_jobs.clone();
    let shared_bytes = before.finish();
    let before = crate::allocation_tests::start();
    let public: Vec<_> = coordinator
        .state
        .jobs
        .values()
        .map(crate::Job::public)
        .collect();
    let public_bytes = before.finish();
    eprintln!(
        "socket ls: {} jobs, shared={shared_bytes} bytes, public clones={public_bytes} bytes",
        shared.len()
    );
    assert_eq!(shared.len(), public.len());
    assert!(shared_bytes < public_bytes);
}

#[cfg(target_os = "linux")]
#[test]
fn active_detail_snapshot_memory_cost() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 200, (60, 120));
    for job in coordinator.state.jobs.values_mut() {
        job.phase = wrq_runner::Phase::Running;
        job.name = "model".into();
        job.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
        job.tla = Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "test".into(),
        });
    }
    let before = crate::allocation_tests::start();
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    let used = before.finish();
    eprintln!(
        "active detail snapshot: {used} bytes for {} jobs",
        snapshot.jobs.len()
    );
    assert_eq!(snapshot.jobs.len(), 201);
}

#[test]
fn fixture_poll_discards_previous_request_costs() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    let _replies = http.enqueue_test_operations(2);
    http.poll(&mut coordinator).unwrap();
    http.poll(&mut coordinator).unwrap();
    assert!(http.take_request_costs().is_empty());
}

#[test]
fn operation_flood_is_bounded_per_drain() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let replies = http.enqueue_test_operations(1000);
    http.poll_bounded(&mut coordinator).unwrap();
    assert_eq!(
        replies
            .iter()
            .filter(|reply| reply.try_recv().is_ok())
            .count(),
        64
    );
}

#[test]
fn loop_request_cost_names_http_path_and_client() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    for (path, expected) in [
        (
            "/api/v1/client/status?secret=value",
            "/api/v1/client/status",
        ),
        ("/api/v1/client/status", "/api/v1/client/status"),
    ] {
        let address = http.address();
        let client = std::thread::spawn(move || request(&address, "GET", path, ""));
        let mut costs = Vec::new();
        let started = std::time::Instant::now();
        while !client.is_finished() {
            assert!(started.elapsed() < Duration::from_secs(2));
            http.poll(&mut coordinator).unwrap();
            costs.extend(http.take_request_costs());
            std::thread::yield_now();
        }
        assert_eq!(client.join().unwrap().0, 200);
        assert_eq!(costs.len(), 1, "{costs:?}");
        assert!(
            costs[0].contains(&format!("path={expected:?}")),
            "{costs:?}"
        );
        assert!(costs[0].contains("client=127.0.0.1:"), "{costs:?}");
        assert!(costs[0].contains("elapsed_ms="), "{costs:?}");
        assert!(!costs[0].contains("secret"), "{costs:?}");
    }
}

#[test]
fn runner_usage_stats_remain_compatible_with_previous_stats() {
    use wrq_api::types::{
        Stats, StatsChoices, StatsForge, StatsMetrics, StatsName, StatsOverview, StatsSize,
        StatsTotals,
    };
    // The Stats wire shape on main before runner usage was added.
    #[derive(serde::Serialize, serde::Deserialize)]
    struct PreviousStats {
        #[serde(skip_serializing_if = "Option::is_none")]
        ci_by_forge: Option<Vec<StatsForge>>,
        window: String,
        runs: u64,
        names: Vec<StatsName>,
        overview: Vec<StatsOverview>,
        sizes: Vec<StatsSize>,
        totals: StatsTotals,
        choices: StatsChoices,
        metrics: Option<StatsMetrics>,
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (status, old) = request(&address, "GET", "/api/v1/stats", "");
    assert_eq!(status, 200);
    assert!(old.get("runner_usage").is_none());
    let _: Stats = serde_json::from_value(old).unwrap();
    let db = rusqlite::Connection::open(root.path().join(crate::sample_store::FILE)).unwrap();
    let minute = i64::try_from(crate::service::now() / 60_000 * 60_000).unwrap() - 60_000;
    db.execute(
        "INSERT INTO runner_usage VALUES (?1, 'fixture', 4000, 128, 4, NULL, NULL, NULL)",
        [minute],
    )
    .unwrap();
    db.execute(
        "INSERT INTO runner_thread_usage VALUES (?1, 'exited', 1000, 0), (?1, 'tick', 3000, 4)",
        [minute],
    )
    .unwrap();
    db.execute("INSERT INTO runner_path_usage VALUES (?1, '/api/v1/jobs/{id}', '2xx', 3, 150, 400, 15, 63), (?1, '/api/v1/jobs/{id}', '4xx', 1, 100, 5, 3, 3), (?1, '/api/v1/status', '2xx', 1, 200, 10, 7, 7)", [minute]).unwrap();
    let hour = minute.div_euclid(3_600_000) * 3_600_000 - 7_200_000;
    db.execute(
        "INSERT INTO runner_usage_rollups VALUES (?1, 'prior', 2000, NULL, 4, NULL, NULL, NULL, 2)",
        [hour],
    )
    .unwrap();
    db.execute("INSERT INTO runner_thread_usage_rollups VALUES (?1, 'prior', 'exited', 250, 0), (?1, 'prior', 'tick', 1750, 4)", [hour]).unwrap();
    db.execute("INSERT INTO runner_path_usage_rollups VALUES (?1, '/api/v1/status', '2xx', 7, 600, 1000, 31, 127)", [hour]).unwrap();
    let (status, new) = request(&address, "GET", "/api/v1/stats?window=24h", "");
    assert_eq!(status, 200);
    let previous: PreviousStats = serde_json::from_value(new.clone()).unwrap();
    let old: Stats = serde_json::from_value(serde_json::to_value(previous).unwrap()).unwrap();
    assert!(old.runner_usage.is_none());
    let new: Stats = serde_json::from_value(new).unwrap();
    let usage = new.runner_usage.unwrap();
    assert_eq!(
        (
            usage.hour.minutes,
            usage.hour.process_cpu_ms,
            usage.hour.exited_cpu_ms
        ),
        (1, 4000, 1000)
    );
    assert_eq!(
        (
            usage.day.minutes,
            usage.day.process_cpu_ms,
            usage.day.exited_cpu_ms
        ),
        (3, 6000, 1250)
    );
    assert_eq!(usage.day.thread_groups.first().unwrap().cpu_ms, 4750);
    let top = usage.hour.top_paths.first().unwrap();
    assert_eq!((top.path.as_str(), top.cpu_us), ("/api/v1/jobs/{id}", 250));
    let top = usage.day.top_paths.first().unwrap();
    assert_eq!((top.path.as_str(), top.cpu_us), ("/api/v1/status", 800));

    let (status, version) = request(&address, "GET", "/api/v1/client/version", "");
    assert_eq!(status, 200);
    let version: wrq_api::types::ClientVersion = serde_json::from_value(version).unwrap();
    let latest = version.runner_usage_minute.unwrap();
    assert_eq!(latest.ts_ms, u64::try_from(minute).unwrap());
    assert_eq!(latest.process_cpu_ms, 4000);
    assert_eq!(latest.rss_mib, Some(128));
    assert_eq!(latest.open_connections, None);
    assert_eq!(latest.thread_groups.first().unwrap().threads, 4);
    assert_eq!(latest.paths.first().unwrap().p99_us, 7);
}

#[test]
fn empty_stats_read_completes_without_loop_operation() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(request(&address, "GET", "/api/v1/stats", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn active_detail_read_completes_without_loop_operation() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(request(&address, "GET", "/api/v1/jobs/job-1", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn jobs_read_completes_without_an_operation_on_the_loop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(request(&address, "GET", "/api/v1/jobs", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn snapshot_jobs_match_old_mixed_view_after_reload() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let base = coordinator.state.jobs["job-1"].clone();
    coordinator.state.ledger.admit_all();
    for (id, phase, held, frozen, priority) in [
        ("running", wrq_runner::Phase::Running, false, false, 1),
        ("stopping", wrq_runner::Phase::Stopping, false, false, 1),
        ("waiting", wrq_runner::Phase::Queued, false, false, 20),
        ("held", wrq_runner::Phase::Queued, true, false, 30),
        ("frozen", wrq_runner::Phase::Running, false, true, 1),
        ("ended", wrq_runner::Phase::Ended, false, false, 1),
    ] {
        let mut job = base.clone();
        job.id = id.into();
        job.phase = phase;
        job.held = held.then(|| "held".into());
        job.frozen = frozen;
        job.priority = Some(priority);
        if phase == wrq_runner::Phase::Stopping {
            job.stopping_ms = Some(6000);
        }
        if matches!(
            phase,
            wrq_runner::Phase::Running | wrq_runner::Phase::Stopping | wrq_runner::Phase::Ended
        ) {
            let mut attempt =
                crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(id, 0, &[]));
            attempt.started_ms = 5000;
            if phase == wrq_runner::Phase::Ended {
                attempt.ended_ms = Some(9000);
                attempt.log_lines = Some(3);
            }
            job.attempt = Some(attempt);
        }
        coordinator.state.jobs.insert(id.into(), job);
        if phase == wrq_runner::Phase::Queued {
            coordinator
                .state
                .ledger
                .submit(wrq_core::JobRequest {
                    id: wrq_core::JobId::new(id),
                    kind: wrq_core::JobKind::Container,
                    priority: Some(priority),
                    cpus: Some(1),
                    memory_mib: Some(64),
                    size: None,
                })
                .unwrap();
            if held {
                coordinator.state.ledger.hold(&wrq_core::JobId::new(id));
            }
        }
    }
    let mut capped = base.clone();
    capped.id = "capped".into();
    capped.name = "model".into();
    capped.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    capped.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    capped.phase = wrq_runner::Phase::Paused;
    capped.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
        wrq_runner::PauseKind::Cap,
        "cap",
    )));
    capped.attempt = Some(crate::AttemptStatus::from(
        &crate::level_facts_tests::attempt_after("capped", 0, &[]),
    ));
    coordinator.state.jobs.insert(capped.id.clone(), capped);
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    let mut cache = crate::jobs::ListViewCache::default();
    for _ in 0..2 {
        let snapshot = cache.publish(&mut coordinator.state, "fixture");
        for now in [10_000, 30_000] {
            let (expected, actual) = http
                .parity_jobs_at(&coordinator.state, &snapshot, now)
                .unwrap();
            assert_eq!(actual, expected);
        }
        let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[container]\nmemory_cap='16MiB'").unwrap();
        coordinator.state.ledger.reload(config);
    }
}

fn assert_jobs_views_match(mut expected: serde_json::Value, mut actual: serde_json::Value) {
    let expected_jobs = expected.as_array_mut().unwrap();
    let actual_jobs = actual.as_array_mut().unwrap();
    assert_eq!(expected_jobs.len(), actual_jobs.len());
    for (expected, actual) in expected_jobs.iter_mut().zip(actual_jobs.iter_mut()) {
        for field in ["queued_s_ago", "elapsed_s"] {
            let before = expected.as_object_mut().unwrap().remove(field).unwrap();
            let after = actual.as_object_mut().unwrap().remove(field).unwrap();
            let before = before.as_u64().unwrap();
            let after = after.as_u64().unwrap();
            assert!(
                after >= before && after - before <= 1,
                "{field}: {before} -> {after}"
            );
        }
    }
    assert_eq!(actual, expected);
}

#[test]
fn jobs_list_matches_the_old_view_for_mixed_jobs_and_filters() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut tla = coordinator.state.jobs["job-1"].clone();
    tla.id = "tla-1".into();
    tla.name = "model".into();
    tla.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    tla.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    tla.phase = wrq_runner::Phase::Ended;
    tla.outcome = Some(wrq_runner::Outcome::Passed);
    tla.ended_ms = Some(2000);
    let mut attempt =
        crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("tla-1", 0, &[]));
    attempt.log_lines = Some(23);
    tla.attempt = Some(attempt);
    let mut quint = tla.clone();
    quint.id = "quint-1".into();
    quint.name = "q".into();
    quint.job_file = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']".into();
    quint.phase = wrq_runner::Phase::Running;
    quint.outcome = None;
    quint.attempt = None;
    quint.source.branch = Some("example".into());
    coordinator.state.jobs.insert(tla.id.clone(), tla);
    coordinator.state.jobs.insert(quint.id.clone(), quint);
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    let boundary = coordinator.state.jobs["job-1"].submitted_ms + 1_000;
    let (before, _) = http
        .parity_jobs_at(&coordinator.state, &snapshot, boundary - 1)
        .unwrap();
    let (_, after) = http
        .parity_jobs_at(&coordinator.state, &snapshot, boundary)
        .unwrap();
    assert_jobs_views_match(before, after);
    for suffix in ["", "?kind=tla", "?project=not-found", "?worktree=not-found"] {
        let query = suffix.strip_prefix('?').unwrap_or("");
        let query = form_urlencoded::parse(query.as_bytes())
            .into_owned()
            .collect();
        let expected = http.old_jobs_view(&coordinator.state, &query).unwrap();
        let address = http.address();
        let path = format!(
            "/api/v1/jobs?all=1&{}",
            suffix.strip_prefix('?').unwrap_or("")
        );
        let client = std::thread::spawn(move || request(&address, "GET", &path, ""));
        let started = std::time::Instant::now();
        while !client.is_finished() {
            assert!(started.elapsed() < Duration::from_secs(5));
            http.poll(&mut coordinator).unwrap();
            std::thread::yield_now();
        }
        let (status, actual) = client.join().unwrap();
        assert_eq!(status, 200);
        assert_jobs_views_match(expected, actual);
    }
}

#[test]
fn jobs_list_caps_cpu_series_without_changing_job_detail() {
    use wrq_runner::Phase;

    let fixture = Fixture::with_state(|coordinator| {
        let mut running = coordinator.state.jobs["job-1"].clone();
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("job-1", 0, &[]));
        attempt.series = (0..121)
            .map(|i| crate::ResourceSample {
                timestamp_ms: attempt.started_ms + i * 1000,
                cpu_millis: i * 50,
                memory: 1024,
                containers: std::collections::BTreeMap::new(),
            })
            .collect();
        running.attempt = Some(attempt);
        running.phase = Phase::Running;
        for (id, phase) in [("ended", Phase::Ended), ("queued", Phase::Queued)] {
            let mut job = running.clone();
            job.id = id.into();
            job.phase = phase;
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        coordinator.state.jobs.insert(running.id.clone(), running);
    });
    for path in ["/api/v1/jobs", "/api/v1/jobs?all=1"] {
        let (status, list) = fixture.get(path);
        assert_eq!(status, 200);
        let rows = list.as_array().unwrap();
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert!(row.get("series").is_none());
            if row["id"] == "job-1" {
                let series = row["cpu_series"].as_array().unwrap();
                assert_eq!(series.len(), 60);
                assert_eq!(
                    series.first().unwrap(),
                    &serde_json::json!({"t": 0, "cpu": 0.0})
                );
                assert_eq!(
                    series.last().unwrap(),
                    &serde_json::json!({"t": 120, "cpu": 6.0})
                );
                assert!(series
                    .windows(2)
                    .all(|pair| pair[0]["t"].as_u64() < pair[1]["t"].as_u64()));
            } else {
                assert!(row.get("cpu_series").is_none());
            }
        }
    }
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert!(detail.get("cpu_series").is_none());
    assert_eq!(detail["series"].as_array().unwrap().len(), 121);
}

#[test]
fn jobs_list_cpu_series_keeps_startup_after_detail_rollover() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut observed = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        observed.phase = wrq_runner::Phase::Running;
        observed.started_ms = crate::service::now() - 240_000;
        observed.usage.cpu_millis = 2700;
        observed.usage.cpu_sampled_at_ms = Some(crate::service::now());
        let mut status = crate::AttemptStatus::from(&observed);
        status.series = (0..120)
            .map(|i| crate::ResourceSample {
                timestamp_ms: observed.started_ms + i * 1000,
                cpu_millis: i * 50,
                memory: 1024,
                containers: std::collections::BTreeMap::new(),
            })
            .collect();
        coordinator.state.jobs.get_mut("job-1").unwrap().attempt = Some(status);
        coordinator.observed("job-1", Ok(observed), false).unwrap();
    });
    let (status, list) = fixture.get("/api/v1/jobs");
    assert_eq!(status, 200);
    let series = list[0]["cpu_series"].as_array().unwrap();
    assert!(series.len() <= 60);
    assert_eq!(
        series.first().unwrap(),
        &serde_json::json!({"t": 0, "cpu": 0.0})
    );
    assert_eq!(series.last().unwrap()["cpu"], 2.7);
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert_eq!(detail["series"].as_array().unwrap().len(), 120);
    assert_eq!(detail["series"][0]["t"], 1);
}

#[test]
fn static_page_paths_are_confined() {
    assert_eq!(crate::http::page_path("/"), Some("index.html"));
    assert_eq!(crate::http::page_path("/jobs/abc"), Some("index.html"));
    for path in [
        "/hosts",
        "/config",
        "/ended",
        "/updates",
        "/stats",
        "/stats/tla",
        "/stats/quint",
        "/stats/tla/org%2Fwrq",
        "/stats/quint/other",
        "/stats/job/org%2Fwrq/gate%20%2F%20lint",
    ] {
        assert_eq!(crate::http::page_path(path), Some("index.html"));
    }
    for path in [
        "/stats/job/project",
        "/stats/job//name",
        "/stats/job/project/name/extra",
        "/stats/tla/project/extra",
        "/stats/unknown",
    ] {
        assert_eq!(crate::http::page_path(path), None);
    }
    assert_eq!(
        crate::http::page_path("/assets/app.js"),
        Some("assets/app.js")
    );
    assert_eq!(crate::http::page_path("/assets/../secret"), None);
    assert_eq!(crate::http::page_path("/history"), None); // no such page
    assert_eq!(crate::http::page_path("/api/v1/jobs"), None);
}

/// A log whose lines name their services: the job's own, a sidecar's, and a wrq marker.
fn service_log(fixture: &Fixture) {
    let directory = fixture.root.path().join("attempts/job-1");
    std::fs::create_dir_all(&directory).unwrap();
    let records: Vec<_> = [
        (1, "job", "Stdout", "test a ... ok"),
        (2, "db", "Stderr", "LOG:  checkpoint starting"),
        (3, "job", "Stderr", "running 1 test"),
        (4, "wrq", "Marker", "wrq: note"),
        (5, "db", "Stdout", "ready"),
    ]
    .iter()
    .map(|(sequence, service, stream, text)| serde_json::json!({
        "sequence":sequence, "stream":stream, "text":text, "newline":true, "timestamp_ms":sequence*1000, "service":service
    }))
    .collect();
    std::fs::write(
        directory.join("state.json"),
        serde_json::to_vec(&serde_json::json!({"phase":"Ended", "log":records})).unwrap(),
    )
    .unwrap();
}

#[test]
fn log_search_contract_matches_http_answers() {
    let fixture = Fixture::new();
    service_log(&fixture);
    for (query, total, returned) in [
        ("?q=TEST", 2, 2),
        ("?q=test&limit=1", 2, 1),
        ("?q=missing", 0, 0),
        ("", 0, 0),
    ] {
        let (status, value) = fixture.get(&format!("/api/v1/jobs/job-1/log/search{query}"));
        assert_eq!(status, 200);
        assert_eq!(value["total_matches"], total);
        assert_eq!(value["matches"].as_array().unwrap().len(), returned);
        assert_eq!(value["scanned"], 5);
        let typed: wrq_api::types::LogSearch = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value, "{query}");
    }
}

#[test]
fn attempt_log_contract_describes_the_bounded_route() {
    let spec = wrq_api::api::wrq::document();
    let operation = &spec["paths"]["/api/v1/jobs/{id}/attempts/{n}/log"]["get"];
    for status in ["200", "400", "404", "410", "503"] {
        assert!(
            operation["responses"][status].is_object(),
            "missing {status}"
        );
    }
}

#[test]
fn log_window_contract_matches_http_answers() {
    let fixture = Fixture::new();
    service_log(&fixture);
    for (query, count) in [
        ("", 5),
        ("?from=1&count=2", 2),
        ("?service=job", 3),
        ("?stream=stderr", 3),
        ("?from=99", 0),
    ] {
        let (status, value) = fixture.get(&format!("/api/v1/jobs/job-1/log{query}"));
        assert_eq!(status, 200);
        assert_eq!(value["count"], count);
        let typed: wrq_api::types::LogWindow = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value, "{query}");
    }
}

#[test]
fn http_log_lines_name_their_service_and_one_service_can_be_asked_for() {
    let fixture = Fixture::new();
    service_log(&fixture);
    let (_, all) = fixture.get("/api/v1/jobs/job-1/log");
    assert_eq!(
        all["services"],
        serde_json::json!(["job", "db", "job", "wrq", "db"])
    );
    // The counts cover the services' lines, not the marker, and ignore the service asked for.
    assert_eq!(all["service_counts"], serde_json::json!({"db":2, "job":2}));
    let (_, main) = fixture.get("/api/v1/jobs/job-1/log?service=job");
    assert_eq!(
        main["lines"],
        serde_json::json!(["test a ... ok", "running 1 test", "wrq: note"])
    );
    assert_eq!(main["total"], 3);
    assert_eq!(main["service_counts"], all["service_counts"]);
    let (_, db_stderr) = fixture.get("/api/v1/jobs/job-1/log?service=db&stream=stderr");
    assert_eq!(
        db_stderr["lines"],
        serde_json::json!(["LOG:  checkpoint starting", "wrq: note"])
    );
    assert_eq!(
        db_stderr["service_counts"],
        serde_json::json!({"db":1, "job":1})
    );
    let mut tail = connect(&fixture, "/api/v1/jobs/job-1/tail?from=0&service=job");
    let mut output = String::new();
    tail.read_to_string(&mut output).unwrap();
    assert!(output.contains("running 1 test") && !output.contains("checkpoint"));
}

#[test]
fn a_job_detail_names_its_service_and_sidecars() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.jobs.get_mut("job-1").unwrap().job_file =
            "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n[jobs.gate.sidecars.db]\ncpus=1\nmemory='128MiB'\n".into();
    });
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(detail["service"], "job");
    assert_eq!(detail["sidecars"], serde_json::json!(["db"]));
    let (_, listing) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(listing["jobs"][0]["main_service"], "job");
    let mut request = Request::new("ls");
    request.id = Some("job-1".into());
    let exec = serde_json::to_value(fixture.call(request).unwrap()).unwrap();
    assert_eq!(exec["jobs"][0]["main_service"], "job");
}

#[test]
fn single_job_listing_preserves_queued_progress() {
    let fixture = Fixture::with_state(|coordinator| {
        let base = coordinator.state.jobs["job-1"].clone();
        for (id, priority) in [("first", 1000), ("second", 999)] {
            let mut job = base.clone();
            job.id = id.into();
            job.phase = wrq_runner::Phase::Queued;
            job.priority = Some(priority);
            if id == "second" {
                job.held = Some("investigating".into());
            }
            coordinator.state.jobs.insert(id.into(), job);
            coordinator
                .state
                .ledger
                .submit(wrq_core::JobRequest {
                    id: wrq_core::JobId::new(id),
                    kind: wrq_core::JobKind::Container,
                    priority: Some(priority),
                    cpus: Some(1),
                    memory_mib: Some(64),
                    size: None,
                })
                .unwrap();
        }
        coordinator
            .state
            .ledger
            .hold(&wrq_core::JobId::new("second"));
    });
    let (_, listing) = fixture.get("/api/v1/client/ls?id=second");
    let (_, status) = fixture.get("/api/v1/client/status");
    let job = status["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["id"] == "second")
        .unwrap();
    assert_eq!(listing["jobs"][0]["progress"], job["progress"]);
    assert_eq!(job["progress"]["position"], 2);
    assert!(job["progress"]["waiting_for"]
        .as_str()
        .unwrap()
        .contains("investigating"));
}

#[test]
fn single_job_listing_bounds_long_queued_reasons() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.held = Some(format!(
            "quoted tests pool: actual room {}",
            "é".repeat(5000)
        ));
    });
    let (_, listing) = fixture.get("/api/v1/client/ls?id=job-1");
    let reason = listing["jobs"][0]["progress"]["waiting_for"]
        .as_str()
        .unwrap();
    assert!(reason.len() <= 4096);
    assert!(reason.ends_with("..."));
}

#[test]
fn single_job_listing_always_names_main_service() {
    let fixture = Fixture::new();
    let (status, listing) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(listing["jobs"][0]["main_service"], "");
}

#[test]
fn http_stream_filter_indexes_only_matching_records() {
    let fixture = Fixture::new();
    log(
        &fixture,
        &[
            (1, "Stdout", "first", true),
            (2, "Stderr", "error", true),
            (3, "Stdout", "last", true),
        ],
        true,
    );
    let page = fixture
        .get("/api/v1/jobs/job-1/log?stream=stdout&from=1&count=1")
        .1;
    assert_eq!(page["total"], 2);
    assert_eq!(page["lines"], serde_json::json!(["last"]));
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/log?stream=none").1["total"],
        0
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log?stream=bad").0, 400);
    let mut body = String::new();
    connect(&fixture, "/api/v1/jobs/job-1/tail?stream=stderr&from=0")
        .read_to_string(&mut body)
        .unwrap();
    assert!(body.contains("error"));
    assert!(!body.contains("first"));
    let mut reset = String::new();
    connect(
        &fixture,
        "/api/v1/jobs/job-1/tail?stream=stdout&from=8&after=8",
    )
    .read_to_string(&mut reset)
    .unwrap();
    assert!(reset.contains("\"reset\":true"), "{reset}");
}

#[test]
fn the_page_of_the_running_version_comes_before_the_volumes_own() {
    let fixture = Fixture::new();
    for (dir, body) in [
        ("ui", "volume"),
        (
            &format!("versions/{}/ui", crate::running_version()),
            "beside",
        ),
    ] {
        let ui = fixture.root.path().join(dir);
        std::fs::create_dir_all(&ui).unwrap();
        std::fs::write(ui.join("index.html"), body).unwrap();
    }
    let mut socket = TcpStream::connect(&fixture.address).unwrap();
    write!(socket, "GET /jobs/job-1 HTTP/1.0\r\nHost: fixture\r\n\r\n").unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.ends_with("beside"), "{response}");
}

#[test]
fn serves_page_and_assets() {
    let fixture = Fixture::new();
    let ui = fixture.root.path().join("ui");
    std::fs::create_dir_all(ui.join("assets")).unwrap();
    std::fs::write(ui.join("index.html"), "page").unwrap();
    std::fs::write(ui.join("assets/app.js"), "script").unwrap();
    std::fs::write(ui.join("assets/app.css"), "style").unwrap();
    for (path, body) in [
        ("/jobs/job-1", "page"),
        ("/assets/app.js", "script"),
        ("/assets/app.css", "style"),
        ("/assets/missing.js", "not found"),
    ] {
        let mut socket = TcpStream::connect(&fixture.address).unwrap();
        write!(socket, "GET {path} HTTP/1.0\r\nHost: fixture\r\n\r\n").unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        assert!(response.ends_with(body), "{response}");
    }
}

/// The status route's answer less `usage`, which says what the process uses and is never the same
/// twice; that it is the runner's line (null off Linux, where `/proc` is not) is checked here.
fn status_without_usage(fixture: &Fixture) -> (u16, serde_json::Value) {
    let (code, mut answer) = fixture.get("/api/v1/status");
    let usage = answer.as_object_mut().unwrap().remove("usage").unwrap();
    if cfg!(target_os = "linux") {
        assert!(
            usage.as_str().unwrap().starts_with("runner uses "),
            "{usage}"
        );
    } else {
        assert!(usage.is_null(), "{usage}: `/proc` is Linux's");
    }
    (code, answer)
}

#[test]
fn the_status_route_says_recovering_only_while_the_start_reconciles() {
    let version = crate::running_version();
    let reconciled = Fixture::new();
    assert_eq!(
        status_without_usage(&reconciled),
        (
            200,
            serde_json::json!({"recovering": null, "queue_hold": null, "version": version, "startup_fallback": null})
        )
    );
    assert_eq!(reconciled.json("POST", "/api/v1/status", "").0, 405);
    let recovering = Fixture::with_state(|coordinator| coordinator.recovering = Some(2));
    assert_eq!(
        status_without_usage(&recovering),
        (
            200,
            serde_json::json!({"recovering": 2, "queue_hold": null, "version": version, "startup_fallback": null})
        )
    );
    // Zero running jobs is still a start that has not finished.
    let empty = Fixture::with_state(|coordinator| coordinator.recovering = Some(0));
    assert_eq!(
        status_without_usage(&empty).1,
        serde_json::json!({"recovering": 0, "queue_hold": null, "version": version, "startup_fallback": null})
    );
}

#[test]
fn status_uses_the_published_queue_hold() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator.recovering = Some(2);
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    coordinator.handle(&Request::new("queue-hold"), 5).unwrap();
    let read = |http: &mut crate::http::HttpServer, coordinator: &mut Coordinator<SqliteStore>| {
        let address = http.address();
        let client = std::thread::spawn(move || request(&address, "GET", "/api/v1/status", ""));
        let start = std::time::Instant::now();
        while !client.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(2));
            http.poll(coordinator).unwrap();
            std::thread::yield_now();
        }
        client.join().unwrap()
    };
    let (status, before) = read(&mut http, &mut coordinator);
    assert_eq!(status, 200);
    assert_eq!(before["recovering"], 2);
    assert!(before["queue_hold"].is_null());
    http.publish_list_snapshot(&mut coordinator);
    let (status, mut after) = read(&mut http, &mut coordinator);
    assert_eq!(status, 200);
    after.as_object_mut().unwrap().remove("usage");
    let expected = serde_json::json!({"recovering": 2, "queue_hold": coordinator.state.queue_hold(), "version": crate::running_version(), "startup_fallback": null});
    assert_eq!(
        serde_json::to_vec(&after).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
}

#[test]
fn status_reads_the_pool_queue_hold_from_the_snapshot() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
        coordinator.handle(&Request::new("queue-hold"), 5).unwrap();
        coordinator.recovering = Some(1);
    });
    let (status, answer) = status_without_usage(&fixture);
    assert_eq!(status, 200);
    assert_eq!(answer["queue_hold"]["since_ms"], 5);
    assert_eq!(answer["recovering"], 1);
}

#[test]
fn held_pool_cutover_sees_pending_starts_without_attempts() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
        coordinator.handle(&Request::new("queue-hold"), 5).unwrap();
        let mut job = coordinator.state.jobs["job-1"].clone();
        assert!(job.attempt.is_none());
        job.phase = wrq_runner::Phase::Running;
        coordinator.state.jobs.insert(job.id.clone(), job.clone());
        job.id = "stopping".into();
        job.phase = wrq_runner::Phase::Stopping;
        coordinator.state.jobs.insert(job.id.clone(), job);
    });
    let (status, queue) = fixture.get("/api/v1/queue");
    assert_eq!(status, 200);
    assert_eq!(queue["queue_hold"]["since_ms"], 5);
    assert_eq!(queue["drain"]["jobs"], serde_json::json!([]));

    let (status, jobs) = fixture.get("/api/v1/jobs?all=1");
    assert_eq!(status, 200);
    let states: std::collections::BTreeMap<_, _> = jobs
        .as_array()
        .unwrap()
        .iter()
        .map(|job| (job["id"].as_str().unwrap(), job["state"].as_str().unwrap()))
        .collect();
    assert_eq!(
        states,
        [("job-1", "running"), ("stopping", "stopping")].into()
    );
}

#[test]
fn the_status_route_carries_the_queue_hold_as_soon_as_it_is_set() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let store = SqliteStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut coordinator = Coordinator::open(store, root.path().into(), config, 120_000).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let wake = http.take_wake();
    let base = format!("http://{}", http.address());
    let guard = Duration::from_secs(2);
    let client = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(guard)
        .build();
    let post = |http: &mut crate::http::HttpServer, coordinator: &mut _, path, body| {
        std::thread::scope(|scope| {
            let request = scope.spawn(|| {
                let response = client
                    .post(&format!("{base}{path}"))
                    .set("Content-Type", "application/json")
                    .send_string(body)
                    .unwrap_or_else(|error| panic!("{path}: {error}"));
                assert_eq!(response.status(), 200, "{path}");
            });
            wake.recv_timeout(guard)
                .unwrap_or_else(|error| panic!("{path}: no queued operation: {error}"));
            http.poll_bounded(coordinator).unwrap();
            request.join().unwrap();
        });
    };
    let status_hold = || {
        let response = client.get(&format!("{base}/api/v1/status")).call().unwrap();
        assert_eq!(response.status(), 200);
        let body: serde_json::Value = serde_json::from_reader(response.into_reader()).unwrap();
        body.get("queue_hold").unwrap().clone()
    };

    post(
        &mut http,
        &mut coordinator,
        "/api/v1/queue/hold",
        "{\"reason\":\"deploying\"}",
    );
    // No intervening poll can publish a hold that the POST forgot to publish.
    let held = status_hold();
    assert_eq!(held["reason"], "deploying");
    assert!(held["since_ms"].as_u64().unwrap() > 0);
    post(&mut http, &mut coordinator, "/api/v1/queue/release", "");
    assert_eq!(status_hold(), serde_json::Value::Null);

    // A hold set before the page asks (as from the CLI's socket) is read too.
    coordinator.handle(&Request::new("queue-hold"), 5).unwrap();
    http.publish_list_snapshot(&mut coordinator);
    assert_eq!(status_hold()["since_ms"], 5);
}

#[test]
fn host_snapshot_publication_cost_with_ended_jobs() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let publish = |snapshots: &_, coordinator: &mut Coordinator<SqliteStore>| {
        let ((), allocations, bytes, _) = crate::allocation_tests::measure(|| {
            crate::http::publish_list_snapshot(snapshots, coordinator);
        });
        (allocations, bytes)
    };
    let baseline = crate::http::ListSnapshots::shared("fixture");
    publish(&baseline, &mut coordinator);
    let (baseline_allocations, baseline_bytes) = publish(&baseline, &mut coordinator);
    let template = coordinator.state.jobs["job-1"].clone();
    for n in 0..32 {
        let mut job = template.clone();
        job.id = format!("ended-{n}");
        job.phase = wrq_runner::Phase::Ended;
        job.attempt = Some(crate::AttemptStatus::from(
            &crate::level_facts_tests::attempt_after(&job.id, 0, &[]),
        ));
        coordinator.state.jobs.insert(job.id.clone(), job);
    }
    let light = crate::http::ListSnapshots::shared("fixture");
    let (light_allocations, light_bytes) = publish(&light, &mut coordinator);
    let levels: Vec<_> = (1..=120)
        .map(|depth| crate::level_facts_tests::record("level", depth))
        .collect();
    for n in 0..32 {
        let job = coordinator
            .state
            .jobs
            .get_mut(&format!("ended-{n}"))
            .unwrap();
        job.attempt
            .as_mut()
            .unwrap()
            .level_series
            .clone_from(&levels);
    }
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let (cold_allocations, cold_bytes) = publish(&snapshots, &mut coordinator);
    // Building compact views can allocate per job, but should not allocate for
    // every level record of ended jobs, even on the first publication.
    assert!(
        cold_allocations <= light_allocations + 128,
        "cold allocations: {cold_allocations} vs {light_allocations}"
    );
    assert!(
        cold_bytes <= light_bytes + 16 * 1024,
        "cold allocation bytes: {cold_bytes} vs {light_bytes}"
    );
    let (allocations, bytes) = publish(&snapshots, &mut coordinator);
    // An unchanged publication can allocate an array of Arc handles, but must not
    // allocate per ended job (for example, by rebuilding its view or cloning its job).
    assert!(
        allocations <= baseline_allocations + 4,
        "{allocations} vs {baseline_allocations}"
    );
    assert!(
        bytes <= baseline_bytes + 1024,
        "{bytes} vs {baseline_bytes} bytes"
    );
    let snapshot = snapshots.lock().unwrap().snapshot.load_full().unwrap();
    assert_eq!(snapshot.jobs.len(), 33);
}

#[test]
fn snapshot_host_matches_live_host_for_mixed_admissions() {
    use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let config = HostConfig::parse("[cpus]\ngeneral=[0,1]\ntla=[2,3]\n[memory]\ntotal='16GiB'\nreserve='1GiB'\n[container]\nmay_borrow_tla=true\nborrow_tla_max_cpus=2\n").unwrap();
    let mut ledger = Ledger::new(config);
    let submit = |ledger: &mut Ledger, id: &str, cpus| {
        ledger
            .submit(JobRequest {
                id: JobId::new(id),
                kind: JobKind::Container,
                priority: None,
                cpus: Some(cpus),
                memory_mib: Some(512),
                size: None,
            })
            .unwrap();
    };
    submit(&mut ledger, "frozen", 1);
    assert_eq!(ledger.admit_all().len(), 1);
    assert!(ledger.freeze(&JobId::new("frozen")));
    submit(&mut ledger, "running", 2);
    assert_eq!(ledger.admit_all().len(), 1);
    submit(&mut ledger, "borrowed", 2);
    assert_eq!(ledger.admit_all()[0].borrowed.len(), 2);
    submit(&mut ledger, "waiting", 1);
    coordinator.state.ledger = ledger;
    let mut input = coordinator.state.host_view_input();
    input.estimate_timings = Some(&[]);
    let expected = serde_json::json!([crate::http_views::host(&input, "fixture")]);
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let address = http.address();
    let client = std::thread::spawn(move || {
        let mut socket = TcpStream::connect(address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(
            socket,
            "GET /api/v1/hosts HTTP/1.0\r\nHost: fixture\r\n\r\n"
        )
        .unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).unwrap();
        response
    });
    let start = std::time::Instant::now();
    while !client.is_finished() {
        assert!(start.elapsed() < Duration::from_secs(2));
        http.poll(&mut coordinator).unwrap();
        std::thread::yield_now();
    }
    let actual = client.join().unwrap();
    let split = actual
        .windows(4)
        .position(|part| part == b"\r\n\r\n")
        .unwrap();
    assert_eq!(
        std::str::from_utf8(&actual[..split])
            .unwrap()
            .split_whitespace()
            .nth(1),
        Some("200")
    );
    assert_eq!(&actual[split + 4..], serde_json::to_vec(&expected).unwrap());
}

#[test]
fn hosts_show_an_ended_job_after_one_publication() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let id = wrq_core::JobId::new("job-1");
    assert_eq!(coordinator.state.ledger.admit_all().len(), 1);
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let read = |http: &mut crate::http::HttpServer, coordinator: &mut Coordinator<SqliteStore>| {
        let address = http.address();
        let client = std::thread::spawn(move || request(&address, "GET", "/api/v1/hosts", ""));
        let start = std::time::Instant::now();
        while !client.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(2));
            http.poll(coordinator).unwrap();
            std::thread::yield_now();
        }
        client.join().unwrap()
    };
    let (_, before) = read(&mut http, &mut coordinator);
    assert_eq!(before[0]["running"].as_array().unwrap().len(), 1);
    assert!(coordinator.state.ledger.finish(&id));
    http.publish_list_snapshot(&mut coordinator);
    let (status, hosts) = read(&mut http, &mut coordinator);
    assert_eq!(status, 200);
    assert_eq!(hosts[0]["running"].as_array().unwrap().len(), 0);
    assert!(hosts[0]["cpus"]
        .as_array()
        .unwrap()
        .iter()
        .all(|cpu| cpu["job"].is_null()));
}

#[test]
fn hosts_refresh_after_queue_hold() {
    let fixture = Fixture::new();
    let (_, before) = fixture.get("/api/v1/hosts");
    assert_eq!(before[0]["waiting"][0]["waiting_for"], "admission");
    assert_eq!(fixture.json("POST", "/api/v1/queue/hold", "{}").0, 200);
    let start = std::time::Instant::now();
    loop {
        let (_, hosts) = fixture.get("/api/v1/hosts");
        if hosts[0]["waiting"][0]["waiting_for"] == "queue held" {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "hosts view did not change after a queue hold: {hosts}"
        );
        std::thread::yield_now();
    }
}

#[test]
fn hosts_before_first_publication_are_retryable() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    assert_eq!(http.unpublished_hosts_status(), 503);
}

#[test]
fn client_status_does_not_add_waiting_details_before_publication() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    let mut response = crate::Response {
        jobs: vec![coordinator.state.jobs["job-1"].clone()],
        ..crate::Response::default()
    };
    http.client_list_context()
        .attach_client_waiting(&mut response)
        .unwrap();
    assert!(response.jobs[0].waiting.is_none());
    assert!(!response.jobs[0].waiting_truncated);
}

#[test]
fn the_queue_route_answers_the_hold_and_what_a_restart_waits_for() {
    let fixture = Fixture::new();
    let (status, free) = fixture.get("/api/v1/queue");
    assert_eq!(status, 200, "{free}");
    assert_eq!(
        free,
        serde_json::json!({"queue_hold": null, "drain": {"jobs": [], "idle_in_s": 0}})
    );
    fixture.json("POST", "/api/v1/queue/hold", "{\"reason\":\"deploying\"}");
    let (_, held) = fixture.get("/api/v1/queue");
    assert_eq!(held["queue_hold"]["reason"], "deploying");
    assert_eq!(held["drain"]["idle_in_s"], 0);
    assert_eq!(fixture.json("POST", "/api/v1/queue", "").0, 405);
}

pub(crate) struct Fixture {
    pub(crate) root: tempfile::TempDir,
    address: String,
    stop: Arc<AtomicBool>,
    task: Option<std::thread::JoinHandle<()>>,
    commands: mpsc::Sender<Command>,
    handler_ids: Arc<std::sync::Mutex<std::collections::HashSet<std::thread::ThreadId>>>,
    ask_count: Arc<std::sync::atomic::AtomicUsize>,
    status_count: Arc<std::sync::atomic::AtomicUsize>,
    poll_clock: crate::http_replay::PollClockControl,
    active_http: Arc<std::sync::atomic::AtomicUsize>,
    replay_context: Arc<crate::http::ContextData>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_state(|_| {})
    }

    pub(crate) fn with_state(configure: impl FnOnce(&mut Coordinator<SqliteStore>)) -> Self {
        Self::with_source(configure, |_| Arc::new(crate::http_attempt_log::NoHistory))
    }

    fn with_three_attempts() -> Self {
        Self::with_source(
            |coordinator| {
                let job = coordinator.state.jobs.get_mut("job-1").unwrap();
                job.attempt_number = 2;
                for attempt in 0..2 {
                    job.attempts.push(wrq_runner::AttemptEnd {
                        attempt,
                        exit_code: Some(0),
                        signal: wrq_runner::Signal::None,
                        oom_killed: false,
                        error: None,
                        reason: wrq_runner::EndReason::Exited,
                        ran_s: 1,
                        started_at: None,
                        ended_at: None,
                        waited_s: None,
                    });
                }
            },
            |root| {
                Arc::new(ThreeHistories {
                    root: root.to_owned(),
                })
            },
        )
    }

    fn with_history() -> Self {
        Self::with_source(
            |coordinator| {
                let job = coordinator.state.jobs.get_mut("job-1").unwrap();
                job.attempt_number = 1;
                job.attempts.push(wrq_runner::AttemptEnd {
                    attempt: 0,
                    exit_code: Some(0),
                    signal: wrq_runner::Signal::None,
                    oom_killed: false,
                    error: None,
                    reason: wrq_runner::EndReason::Exited,
                    ran_s: 1,
                    started_at: None,
                    ended_at: None,
                    waited_s: None,
                });
            },
            |root| {
                Arc::new(TestHistory {
                    root: root.to_owned(),
                })
            },
        )
    }

    fn with_source(
        configure: impl FnOnce(&mut Coordinator<SqliteStore>),
        source: impl FnOnce(&std::path::Path) -> Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
    ) -> Self {
        Self::spawn(configure, source, true)
    }

    fn spawn(
        configure: impl FnOnce(&mut Coordinator<SqliteStore>),
        source: impl FnOnce(&std::path::Path) -> Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
        publish_each_pass: bool,
    ) -> Self {
        Self::spawn_with_replay(configure, source, publish_each_pass, None)
    }

    fn spawn_with_replay(
        configure: impl FnOnce(&mut Coordinator<SqliteStore>),
        source: impl FnOnce(&std::path::Path) -> Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
        publish_each_pass: bool,
        replay: Option<std::net::TcpListener>,
    ) -> Self {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
        configure(&mut coordinator);
        let mut http = crate::http::HttpServer::bind_with_source(
            "127.0.0.1:0",
            root.path(),
            "fixture",
            crate::http::ListSnapshots::shared("fixture"),
            source(root.path()),
        )
        .unwrap()
        .with_replay(replay)
        .unwrap();
        http.publish_list_snapshot(&mut coordinator);
        http.poll(&mut coordinator).unwrap();
        let address = http.address();
        let handler_ids = http.handler_ids();
        let ask_count = http.ask_count();
        let status_count = http.status_count();
        let poll_clock = http.poll_clock();
        let replay_context = http.client_list_context();
        let active_http = Arc::clone(&replay_context.active_http);
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::clone(&stop);
        let (commands, receive) = mpsc::channel::<Command>();
        let task = std::thread::spawn(move || {
            while !running.load(Ordering::Relaxed) {
                http.poll(&mut coordinator).unwrap();
                for command in receive.try_iter() {
                    match command {
                        Command::Call(request, reply) => {
                            let result = coordinator.handle(&request, crate::service::now());
                            http.publish_list_snapshot(&mut coordinator);
                            let _sent = reply.send(result);
                        }
                        Command::Configure(configure, reply) => {
                            configure(&mut coordinator);
                            http.publish_list_snapshot(&mut coordinator);
                            let _sent = reply.send(());
                        }
                    }
                }
                if publish_each_pass {
                    http.publish_list_snapshot(&mut coordinator);
                }
                wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
            }
        });
        Self {
            root,
            address,
            stop,
            task: Some(task),
            commands,
            handler_ids,
            ask_count,
            status_count,
            poll_clock,
            active_http,
            replay_context,
        }
    }

    pub(crate) fn set_page_now(&self, now: u64) {
        *self.replay_context.page_now.lock().unwrap() = Some(now);
    }

    pub(crate) fn get(&self, path: &str) -> (u16, serde_json::Value) {
        self.json("GET", path, "")
    }

    fn call(&self, request: Request) -> anyhow::Result<crate::Response> {
        let (reply, receive) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Call(Box::new(request), reply))
            .map_err(|_error| anyhow::anyhow!("fixture stopped"))?;
        receive.recv_timeout(Duration::from_secs(1))?
    }

    fn configure(&self, configure: impl FnOnce(&mut Coordinator<SqliteStore>) + Send + 'static) {
        let (reply, receive) = mpsc::sync_channel(1);
        self.commands
            .send(Command::Configure(Box::new(configure), reply))
            .unwrap();
        receive.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    /// One request answered with its status, headers and raw body.
    pub(crate) fn raw(&self, method: &str, path: &str) -> (u16, Vec<(String, String)>, Vec<u8>) {
        self.raw_with_headers(method, path, "")
    }

    fn raw_with_headers(
        &self,
        method: &str,
        path: &str,
        headers: &str,
    ) -> (u16, Vec<(String, String)>, Vec<u8>) {
        let mut socket = TcpStream::connect(&self.address).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(
            socket,
            "{method} {path} HTTP/1.0\r\nHost: fixture\r\n{headers}\r\n"
        )
        .unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).unwrap();
        let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let head = String::from_utf8(response[..split].to_vec()).unwrap();
        let mut lines = head.lines();
        let status = lines.next().unwrap().split_whitespace().nth(1).unwrap();
        let headers = lines
            .filter_map(|line| line.split_once(": "))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        (
            status.parse().unwrap(),
            headers,
            response[split + 4..].to_vec(),
        )
    }

    pub(crate) fn json(&self, method: &str, path: &str, body: &str) -> (u16, serde_json::Value) {
        request(&self.address, method, path, body)
    }
}

#[test]
fn jobs_and_hosts_stamp_the_snapshot_they_actually_read() {
    let fixture = Fixture::spawn(
        |_| {},
        |_| Arc::new(crate::http_attempt_log::NoHistory),
        false,
    );
    let stamp = |path| {
        let (status, headers, _) = fixture.raw("GET", path);
        assert_eq!(status, 200);
        let value = headers
            .into_iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("X-Wrq-Snapshot"))
            .expect("snapshot publication header")
            .1;
        let (epoch, seq) = value.split_once(':').unwrap();
        (epoch.to_owned(), seq.parse::<u64>().unwrap())
    };
    let hosts = stamp("/api/v1/hosts");
    assert_eq!(hosts, stamp("/api/v1/jobs"));
    fixture.configure(|_| {});
    let jobs = stamp("/api/v1/jobs");
    assert_eq!(jobs, stamp("/api/v1/hosts"));
    assert_eq!(hosts.0, jobs.0);
    assert!(jobs.1 > hosts.1);
}

/// One HTTP/1.0 request to `address`, answered with its status and JSON body.
fn request(address: &str, method: &str, path: &str, body: &str) -> (u16, serde_json::Value) {
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        socket,
        "{method} {path} HTTP/1.0\r\nHost: fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, serde_json::from_str(body).unwrap())
}

/// GET each of `paths` from a listener on `coordinator`, which the calling thread keeps polling.
pub(crate) fn get_while_serving(
    coordinator: &mut Coordinator<SqliteStore>,
    root: &std::path::Path,
    paths: Vec<String>,
) -> Vec<(u16, serde_json::Value)> {
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root, "fixture").unwrap();
    let address = http.address();
    let client = std::thread::spawn(move || {
        paths
            .iter()
            .map(|path| request(&address, "GET", path, ""))
            .collect::<Vec<_>>()
    });
    while !client.is_finished() {
        http.poll(coordinator).unwrap();
        wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
    }
    client.join().unwrap()
}

#[test]
fn http_config_ledger_history_and_shared_controls() {
    let fixture = Fixture::new();
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(hosts[0]["host"], "fixture");
    assert_eq!(hosts[0]["general_cpus"], serde_json::json!([0, 1]));
    assert_eq!(hosts[0]["free_memory_mib"], 1024);
    assert_eq!(hosts[0]["usable_memory_mib"], 1024);
    assert_eq!(hosts[0]["state"], "up");
    assert_eq!(hosts[0]["waiting"][0]["id"], "job-1");
    let (_, config) = fixture.get("/api/v1/config");
    assert_eq!(config["config"]["general_cpus"], serde_json::json!([0, 1]));
    assert!(config["loaded_ms"].as_u64().unwrap() > 0);
    assert_eq!(config["config"]["history"]["keep_runs"], 50);
    assert_eq!(config["history"]["cap_bytes"], 1u64 << 30);
    assert_eq!(config["history"]["runs"], 0);
    assert_eq!(
        fixture
            .json("PATCH", "/api/v1/jobs/job-1/priority", "{\"priority\":99}")
            .0,
        200
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1").1["priority"], 99);
    assert_eq!(fixture.json("POST", "/api/v1/jobs/job-1/cancel", "").0, 200);
    assert_eq!(fixture.get("/api/v1/jobs/job-1").1["outcome"], "cancelled");
    assert_eq!(
        fixture
            .json("PATCH", "/api/v1/jobs/job-1/priority", "{\"priority\":10}")
            .0,
        409
    );
    assert_eq!(
        fixture
            .get("/api/v1/history?project=test&worktree=%2Fa&kind=container&outcome=cancelled&from=0")
            .1["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let none = serde_json::json!({"total":0, "jobs":[]});
    assert_eq!(fixture.get("/api/v1/history?project=elsewhere").1, none);
    assert_eq!(fixture.get("/api/v1/history?to=0").1, none);
    assert_eq!(fixture.json("POST", "/api/v1/config", "{}").0, 405);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/cancel").0, 405);
    assert_eq!(
        fixture.json("PATCH", "/api/v1/jobs/job-1/priority", "{}").0,
        400
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log?from=bad").0, 400);
}

fn log(fixture: &Fixture, lines: &[(u64, &str, &str, bool)], ended: bool) {
    write_log(&fixture.root.path().join("attempts/job-1"), lines, ended);
}

fn write_log(directory: &std::path::Path, lines: &[(u64, &str, &str, bool)], ended: bool) {
    std::fs::create_dir_all(directory).unwrap();
    let records: Vec<_> = lines.iter().map(|(sequence, stream, text, newline)| serde_json::json!({
        "sequence":sequence, "stream":stream, "text":text, "newline":newline, "timestamp_ms":sequence*1000, "service":"job"
    })).collect();
    std::fs::write(
        directory.join("state.new"),
        serde_json::to_vec(
            &serde_json::json!({"phase":if ended {"Ended"} else {"Running"}, "log":records,"metadata":{"ignored":[{"other":"facts"}]}}),
        )
        .unwrap(),
    )
    .unwrap();
    let path = directory.join("state.json");
    std::fs::rename(directory.join("state.new"), &path).unwrap();
    wrq_runner::publish_log(&path, lines.last().map_or(0, |line| line.0));
}

pub(crate) fn get_build_feed(address: &str, id: &str, seq: u64, offset: u64) -> serde_json::Value {
    let mut socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(socket, "GET /api/v1/client/replay?id={id}&seq={seq}&offset={offset} HTTP/1.0\r\nHost: fixture\r\nwrq-build-feed: 1\r\n\r\n").unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.0 200"), "{response}");
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn save_build_lines(fixture: &Fixture, generation: &str, lines: &[&str], cap: usize) {
    use wrq_runner::{LogLine, Stream};
    let batch = lines
        .iter()
        .enumerate()
        .map(|(i, text)| LogLine {
            sequence: i as u64 + 1,
            text: (*text).into(),
            service: "build:".into(),
            stream: Stream::Stdout,
            timestamp_ms: 0,
            newline: true,
        })
        .collect();
    let root = fixture.root.path();
    let mut log = crate::build_log::BuildLog::read(root, "job-1").unwrap();
    log.save(root, "job-1", vec![(generation.into(), batch)], cap)
        .unwrap();
}

#[test]
fn build_feed_replay_hands_over_and_resumes_at_each_record() {
    let fixture = Fixture::new();
    save_build_lines(&fixture, "old-host/build", &["old build"], 8192);
    let replay = |seq| get_build_feed(&fixture.address, "job-1", seq, 0);
    let live = replay(0);
    assert_eq!(live["text"], "old build\n");
    assert_eq!(live["phase"], "queued");
    assert_eq!(live["service"], "build:");
    save_build_lines(&fixture, "new-host/build", &["new build"], 8192);
    log(
        &fixture,
        &[(1, "Stdout", "first", true), (2, "Stderr", "second", true)],
        true,
    );
    fixture.configure(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
        job.attempt = Some(
            serde_json::from_value(serde_json::json!({
                "host":"local", "started_ms":1, "ended_ms":2, "memory_limit":1,
                "usage":wrq_runner::ResourceUse::default(), "steps":[], "diagnostics":[]
            }))
            .unwrap(),
        );
        coordinator.revision += 1;
    });
    let mut seq = live["next"]["seq"].as_u64().unwrap();
    for (text, service) in [
        ("new build\n", "build:"),
        ("first\n", "job"),
        ("second\n", "job"),
    ] {
        let reply = replay(seq);
        assert_eq!(reply["text"], text);
        assert_eq!(reply["service"], service);
        assert_eq!(reply["gap"], false);
        seq = reply["next"]["seq"].as_u64().unwrap();
    }
    let done = replay(seq);
    assert_eq!(done["text"], "");
    assert_eq!(done["ended"], true);
    assert_eq!(done["next"]["seq"], seq);
    let (_, legacy) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(legacy["text"], "first\n");
    assert_eq!(legacy["next"]["seq"], 2);
}

#[test]
fn job_page_keeps_the_build_log_after_failure() {
    let fixture = Fixture::new();
    let reason = "building image (12 m 40 s, no output for 11 m)";
    fixture.configure(|coordinator| {
        coordinator.state.jobs.get_mut("job-1").unwrap().progress = Some(crate::Progress {
            waiting_for: Some(reason.into()),
            ..crate::Progress::default()
        });
        coordinator.revision += 1;
    });
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job["build_waiting"], reason);
    let (_, list) = fixture.get("/api/v1/jobs");
    assert_eq!(list[0]["build_waiting"], reason);
    save_build_lines(
        &fixture,
        "host/build",
        &["compiling", "compiler failed"],
        8192,
    );
    let (status, live) = fixture.get("/api/v1/jobs/job-1/build-log");
    assert_eq!(status, 200);
    assert_eq!(
        live["lines"],
        serde_json::json!(["compiling", "compiler failed"])
    );

    fixture.configure(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Error(
            "image build failed: exit 1".into(),
        ));
        coordinator.revision += 1;
    });
    let (_, failed) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(failed["note"], "image build failed: exit 1");
    assert!(failed["build_waiting"].is_null());
    assert_eq!(failed["has_build_log"], true);
    let typed: wrq_api::types::JobDetail = serde_json::from_value(failed.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), failed);
    let (_, retained) = fixture.get("/api/v1/jobs/job-1/build-log?from=0");
    assert_eq!(retained, live);
}

#[test]
fn build_feed_replay_resumes_a_partial_record_or_reports_its_compaction() {
    let fixture = Fixture::new();
    let big = "é".repeat(70_000);
    save_build_lines(&fixture, "old-host/build", &["head", &big], 210_000);
    let replay = |seq, offset| get_build_feed(&fixture.address, "job-1", seq, offset);
    let partial = replay(2, 0);
    let offset = partial["next"]["offset"].as_u64().unwrap();
    assert!(offset > 0);
    let suffix = replay(2, offset);
    assert_eq!(
        suffix["text"],
        format!("{}\n", &big[usize::try_from(offset).unwrap()..])
    );
    save_build_lines(&fixture, "new-host/build", &[&big, "tail"], 210_000);
    let omitted = replay(2, offset);
    assert_eq!(omitted["gap"], true);
    assert_eq!(omitted["service"], "build:");
    assert_eq!(omitted["stream"], "marker");
    assert_eq!(omitted["next"]["offset"], 0);
    let next = omitted["next"]["seq"].as_u64().unwrap();
    let resumed = replay(next, 0);
    assert_eq!(resumed["gap"], false);
    assert_eq!(resumed["text"], partial["text"]);
    assert_eq!(resumed["next"]["seq"], 3);
}

#[test]
fn a_replay_without_attempt_behaves_as_today() {
    let fixture = Fixture::with_state(|_| {});
    log(
        &fixture,
        &[(1, "Stdout", "first", true), (2, "Stdout", "second", true)],
        false,
    );
    let (_, reply) = fixture.get("/api/v1/client/replay?id=job-1&seq=2&offset=0");
    assert_eq!(reply["text"], "second\n");
}

#[test]
fn a_replay_response_carries_the_current_attempt_number() {
    let fixture = Fixture::with_state(|_| {});
    log(&fixture, &[(1, "Stdout", "first", true)], false);
    let (_, reply) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(reply["attempt"], 1);
}

#[test]
fn a_replay_whose_attempt_is_older_restarts_at_the_first_line_and_says_so() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator
            .state
            .jobs
            .get_mut("job-1")
            .unwrap()
            .attempt_number = 2
    });
    log(
        &fixture,
        &[(1, "Stdout", "first", true), (2, "Stdout", "second", true)],
        false,
    );
    std::fs::rename(
        fixture.root.path().join("attempts/job-1"),
        fixture.root.path().join("attempts/job-1-2"),
    )
    .unwrap();
    let (_, reply) = fixture.get("/api/v1/client/replay?id=job-1&seq=2&offset=999&attempt=2");
    assert_eq!(reply["attempt"], 3);
    assert_eq!(reply["attempt_changed"], true);
    assert_eq!(reply["text"], "first\nsecond\n");
    assert_eq!(reply["next"]["seq"], 3);
}

#[test]
fn a_replay_with_the_current_attempt_keeps_its_cursor() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt_number = 2;
    write_log(
        &root.path().join("attempts/job-1-2"),
        &[(1, "Stdout", "first", true), (2, "Stdout", "second", true)],
        false,
    );
    // Cursor selection needs a snapshot and its log, not a live coordinator poll.
    let job = &coordinator.state.jobs["job-1"];
    let reply = crate::http_replay::replay_once(
        root.path(),
        job,
        || coordinator.state.memory_cap(job),
        crate::http_replay::Position {
            seq: 2,
            offset: 0,
            attempt: Some(3),
            build_feed: false,
        },
        &crate::replay_index::ReplayIndexes::default(),
    )
    .unwrap();
    assert_eq!(reply.text, "second\n");
    assert_eq!(reply.attempt_changed, Some(false));
}

struct GeneratedHttp;

impl wrq_api::client::Transport for GeneratedHttp {
    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the generated transport returns a future"
    )]
    async fn send(
        &self,
        request: axum::http::Request<axum::body::Bytes>,
    ) -> Result<axum::http::Response<wrq_api::client::ByteStream>, wrq_api::client::TransportError>
    {
        let reply = ureq::get(&request.uri().to_string())
            .call()
            .map_err(wrq_api::client::TransportError::new)?;
        let mut bytes = Vec::new();
        reply
            .into_reader()
            .read_to_end(&mut bytes)
            .map_err(wrq_api::client::TransportError::new)?;
        let stream: wrq_api::client::ByteStream = Box::pin(tokio_stream::once(Ok(bytes.into())));
        axum::http::Response::builder()
            .status(200)
            .body(stream)
            .map_err(wrq_api::client::TransportError::new)
    }
}

#[test]
fn finished_replay_uses_one_coordinator_operation() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
        let mut source = job.source.clone();
        source.owner = Some("bob".into());
        job.references.push(crate::JobReference {
            source,
            name: "referenced-name".into(),
            submitted_ms: Some(42),
        });
    });
    let before = fixture.ask_count.load(Ordering::Relaxed);
    let (code, response) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(code, 200);
    assert_eq!(response["ended"], true);
    assert!(response.get("wait_job").is_some());
    assert_eq!(response["wait_job"]["job"]["name"], "referenced-name");
    assert!(response["wait_job"]["job"]["source"].get("owner").is_none());
    assert_eq!(fixture.ask_count.load(Ordering::Relaxed) - before, 1);
    assert_eq!(fixture.status_count.load(Ordering::Relaxed), 0);
}

#[test]
fn replay_reuses_the_published_job_and_indexes_each_immutable_log_once() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.outcome = None;
    });
    let asks = fixture.ask_count.load(Ordering::Relaxed);
    let scans = crate::http_logs::SCAN_COUNT.load(Ordering::Relaxed);
    let path = "/api/v1/client/replay?id=job-1&seq=2&offset=0&attempt=1";
    log(&fixture, &[(1, "Stdout", "old", true)], false);
    for _ in 0..2 {
        let (status, reply) = fixture.get(path);
        assert_eq!(status, 200, "{reply}");
        assert!(reply["stream"].is_null());
    }
    assert_eq!(
        (
            fixture.ask_count.load(Ordering::Relaxed) - asks,
            crate::http_logs::SCAN_COUNT.load(Ordering::Relaxed) - scans,
        ),
        (0, 1),
        "unchanged replay should not wake the coordinator or rescan the log"
    );

    log(
        &fixture,
        &[(1, "Stdout", "old", true), (2, "Stdout", "new", true)],
        false,
    );
    let (status, reply) = fixture.get(path);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["text"], "new\n");
    assert_eq!(
        crate::http_logs::SCAN_COUNT.load(Ordering::Relaxed) - scans,
        2
    );

    let (_, earlier) = fixture.get("/api/v1/client/replay?id=job-1&seq=2&offset=0&attempt=2");
    assert_eq!(earlier["attempt_changed"], true);
    assert_eq!(earlier["text"], "old\nnew\n");
    fixture.configure(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
    });
    let (_, ended) = fixture.get("/api/v1/client/replay?id=job-1&seq=3&offset=0");
    assert_eq!(ended["ended"], true);
    assert_eq!(ended["exit_code"], 0);

    let attempts = fixture.root.path().join("attempts");
    std::fs::create_dir_all(attempts.join("expired")).unwrap();
    std::fs::write(attempts.join("expired/job-1"), "").unwrap();
    std::fs::remove_file(attempts.join("job-1/state.json")).unwrap();
    let (_, expired) = fixture.get(path);
    assert_eq!(expired["stream"], "marker");
    assert!(expired["text"].as_str().unwrap().contains("logs expired"));
}

#[test]
fn replay_running_and_intermediate_chunks_do_not_request_status() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.outcome = None;
        job.tla = Some(wrq_core::TlaInput {
            configuration: "Model.cfg".into(),
            size: None,
            identity: "tlx:test".into(),
        });
    });
    log(
        &fixture,
        &[(1, "Stdout", "first", true), (2, "Stderr", "second", true)],
        true,
    );
    for query in ["seq=0&offset=0", "seq=0&offset=0", "seq=2&offset=0"] {
        let (status, response) = fixture.get(&format!("/api/v1/client/replay?id=job-1&{query}"));
        assert_eq!(status, 200);
        assert_eq!(response["ended"], false);
        assert_eq!(response["phase"], "running");
        assert_eq!(response["more"], query.starts_with("seq=0&"));
        assert_eq!(
            response.get("wait_job").is_some(),
            query.starts_with("seq=0&")
        );
    }
    // Only the two initial reads ask for job detail; the continuation uses the published view.
    assert_eq!(fixture.ask_count.load(Ordering::Relaxed), 2);
    assert_eq!(fixture.status_count.load(Ordering::Relaxed), 0);
}

#[test]
fn replay_keeps_status_memory_cap_for_outcome_wording() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='32GiB'\nreserve='1GiB'\n[container]\nmemory_cap='8GiB'\n").unwrap();
        coordinator.state.ledger.reload(config);
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Oom);
        job.job_file = job.job_file.replace("128MiB", "22GiB");
    });
    let mut status = Request::new("status");
    status.id = Some("job-1".into());
    let expected = fixture.call(status).unwrap().jobs[0]
        .progress
        .as_ref()
        .unwrap()
        .memory_cap;
    assert!(expected.is_some());
    let (_, response) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    let actual: Option<wrq_core::MemoryCap> =
        serde_json::from_value(response["wait_job"]["job"]["progress"]["memory_cap"].clone())
            .unwrap();
    assert_eq!(actual, expected);
    assert_eq!(fixture.status_count.load(Ordering::Relaxed), 0);
}

#[test]
fn original_selection_survives_status_list_and_wait() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "check".into();
        job.source.worktree = "/original worktree".into();
        job.job_file = "[jobs.check]\nkind='tla'\nspec='Spec'\nsize='big'\npriority=80\ncfgs=[{name='selected.cfg', timeout='42m', autosymmetry=false}, 'other.cfg']".into();
        job.tla = Some(wrq_core::TlaInput {
            configuration: "selected.cfg".into(),
            size: Some(wrq_core::Size::Medium),
            identity: "tlx fixture".into(),
        });
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Cancelled);
    });
    for (url, path) in [
        ("/api/v1/client/status?id=job-1", "/jobs/0"),
        ("/api/v1/client/wait?id=job-1", ""),
    ] {
        let (status, body) = fixture.get(url);
        assert_eq!(status, 200, "{url}: {body}");
        let selection = &body.pointer(path).unwrap()["original_selection"];
        assert_eq!(
            selection["worktree"], "/original worktree",
            "{url}: {selection}"
        );
        assert_eq!(selection["name"], "check");
        assert_eq!(selection["configuration"], "selected.cfg");
        assert_eq!(selection["size"], "big");
        assert_eq!(selection["size_override"], "medium");
        assert_eq!(selection["timeout_secs"], 42 * 60);
        assert_eq!(selection["priority"], 80);
        assert_eq!(selection["autosymmetry"], false);
        assert_eq!(selection["engine"], "tlx");
    }
    let (status, list) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    assert!(list["jobs"][0].get("original_selection").is_none());
    let (status, _, bytes) = fixture.raw_with_headers(
        "GET",
        "/api/v1/client/replay?id=job-1&seq=0&offset=0",
        "wrq-verdict-only: 1\r\n",
    );
    assert_eq!(status, 200);
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        body["wait_job"]["job"]["original_selection"]["configuration"],
        "selected.cfg"
    );
    assert_eq!(body["wait_job"]["job"]["job_file"], "");
}

#[test]
fn original_selection_is_not_replaced_by_a_scoped_alias() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "original".into();
        job.source.worktree = "/original".into();
        job.job_file = "[jobs.original]\nkind='quint'\nmodel='Model.qnt'\nmodule='Model'\ninit='init'\nstep='step'\ninvariants=['safe']\nengine='tlc'".into();
        job.tla = Some(wrq_core::TlaInput {
            configuration: "models/Model.qnt".into(),
            size: None,
            identity: "tlx fixture".into(),
        });
        let mut alias = job.source.clone();
        alias.worktree = "/alias".into();
        job.references.push(crate::JobReference {
            source: alias,
            name: "different-name".into(),
            submitted_ms: Some(123),
        });
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::ResumeFailed,
            "after resume failed; checkpoint fixture",
        )));
    });
    for url in [
        "/api/v1/client/status?id=job-1&worktree=%2Falias",
        "/api/v1/client/ls?id=job-1&worktree=%2Falias",
    ] {
        let (status, body) = fixture.get(url);
        assert_eq!(status, 200, "{url}: {body}");
        let row = &body["jobs"][0];
        assert_eq!(row["name"], "different-name");
        assert_eq!(row["source"]["worktree"], "/alias");
        let selection = &row["original_selection"];
        assert_eq!(selection["name"], "original");
        assert_eq!(selection["worktree"], "/original");
        assert_eq!(selection["configuration"], "models/Model.qnt");
        assert_eq!(selection["invariants"], serde_json::json!(["safe"]));
        assert_eq!(selection["engine"], "tlc");
        let who = if url.contains("/status?") {
            let copy: crate::Job = serde_json::from_value(row.clone()).unwrap();
            let Some(wrq_runner::Outcome::Paused(pause)) = &copy.outcome else {
                panic!("expected paused job: {row}");
            };
            copy.pause_next_steps(pause)[1].clone()
        } else {
            row["next_steps"][1].as_str().unwrap().to_owned()
        };
        assert_eq!(who, "Who: the job owner, from /original.");
    }
}

#[test]
fn original_selection_preserves_test_args_and_omits_missing_declarations() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "test".into();
        job.job_file = "[jobs.test]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5m'\ncompose='compose.yml'\nservice='job'".into();
        job.args = vec!["test(first | second)".into()];
        let mut missing = job.clone();
        missing.job_file.clear();
        missing.id = "missing-declaration".into();
        coordinator.state.jobs.insert(missing.id.clone(), missing);
    });
    let (status, reply) = fixture.get("/api/v1/client/ls?id=job-1");
    assert_eq!(status, 200);
    let selection = &reply["jobs"][0]["original_selection"];
    assert_eq!(selection["kind"], "container");
    assert_eq!(
        selection["args"],
        serde_json::json!(["test(first | second)"])
    );
    assert_eq!(selection["timeout_secs"], 300);
    let (_, old) = fixture.get("/api/v1/client/ls?id=missing-declaration");
    assert!(old["jobs"][0].get("original_selection").is_none());
}

fn replacement_fixture(size: wrq_core::Size) -> (Fixture, String) {
    let mut submission = crate::coordinator_tests::tla_submission();
    submission
        .job_file
        .push_str("\npriority=80\ntimeout='42m'\nautosymmetry=false\nrerun_on_loss=true");
    let id = submission.id.clone();
    let fixture = Fixture::with_state(move |coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse(
            "[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'",
        ).unwrap());
        let job = coordinator.submit(&submission, 0).unwrap();
        coordinator
            .state
            .ledger
            .withdraw(&wrq_core::JobId::new(&job.id));
        let job = coordinator.state.jobs.get_mut(&job.id).unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.size = Some(size);
        job.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::ResumeFailed,
            "after resume failed; checkpoint fixture",
        )));
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: "fixture".into(),
            recovery: wrq_runner::Recovery {
                cpus: 4,
                fingerprint: None,
            },
        });
        let mut alias = job.source.clone();
        alias.worktree = "/alias".into();
        job.references.push(crate::JobReference {
            source: alias,
            name: "other-model".into(),
            submitted_ms: Some(1),
        });
    });
    (fixture, id)
}

#[test]
fn paused_replacement_is_rendered_and_starts_fresh_from_the_saved_declaration() {
    let (fixture, id) = replacement_fixture(wrq_core::Size::Big);
    let command = format!("wrq submit --from {id} --size medium");
    let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    let (_, list) = fixture.get(&format!("/api/v1/client/ls?id={id}&worktree=%2Falias"));
    let (_, status) = fixture.get(&format!("/api/v1/client/status?id={id}&worktree=%2Falias"));
    let (_, wait) = fixture.get(&format!("/api/v1/client/replay?id={id}&seq=0&offset=0"));
    assert_eq!(detail["next_steps"][2], command);
    assert_eq!(detail["next_steps"], list["jobs"][0]["next_steps"]);
    assert_eq!(detail["next_steps"], status["jobs"][0]["next_steps"]);
    assert_eq!(detail["next_steps"], wait["wait_job"]["job"]["next_steps"]);
    assert!(detail["next_steps"][0]
        .as_str()
        .unwrap()
        .contains(&format!("or cancel it: `wrq cancel {id}`")));

    let (code, reply) = fixture.json(
        "POST",
        &format!("/api/v1/client/submit-from?id={id}&worktree=%2Falias&size=medium"),
        "",
    );
    assert_eq!(code, 200, "{reply}");
    let job = &reply["jobs"][0];
    assert_eq!(job["id"], id);
    assert_eq!(job["attempt_number"], 1);
    assert_eq!(job["phase"], "Queued");
    assert!(job["checkpoint"].is_null());
    assert!(job["resume"].is_null());
    assert_eq!(job["source"]["worktree"], "/a");
    assert_eq!(job["name"], "model");
    assert_eq!(job["tla"]["configuration"], "Spec.cfg");
    assert_eq!(job["size"], "Medium");
    assert_eq!(job["priority"], 80);
    assert_eq!(job["tree"], status["jobs"][0]["tree"]);
    let mut status = Request::new("status");
    status.id = Some(id);
    assert!(fixture.call(status).unwrap().jobs[0].rerun_on_loss);
}

#[test]
fn paused_replacement_refused_keeps_the_old_job_and_checkpoint() {
    let (fixture, id) = replacement_fixture(wrq_core::Size::Big);
    fixture.configure(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse(
            "[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='different'",
        ).unwrap());
    });
    for (worktree, size, reason) in [
        ("%2Fother", "medium", "belongs to worktree"),
        ("%2Fa", "big", "smaller size"),
        ("%2Fa", "medium", "engine identity differs"),
    ] {
        let (code, reply) = fixture.json(
            "POST",
            &format!("/api/v1/client/submit-from?id={id}&worktree={worktree}&size={size}"),
            "",
        );
        assert_ne!(code, 200);
        assert!(
            reply["error"]
                .as_str()
                .is_some_and(|error| error.contains(reason)),
            "{reply}"
        );
    }
    fixture.configure(move |coordinator| {
        let job = &coordinator.state.jobs[&id];
        assert_eq!(job.phase, wrq_runner::Phase::Paused);
        assert!(job.checkpoint.is_some());
        assert_eq!(job.attempt_number, 0);
    });
}

#[test]
fn paused_replacement_accepts_an_ended_model_with_retained_inputs() {
    let (fixture, id) = replacement_fixture(wrq_core::Size::Medium);
    let mut cancel = Request::new("cancel");
    cancel.id = Some(id.clone());
    cancel.worktree = Some("/a".into());
    assert_eq!(
        fixture.call(cancel).unwrap().jobs[0].phase,
        wrq_runner::Phase::Ended
    );
    let (code, reply) = fixture.json(
        "POST",
        &format!("/api/v1/client/submit-from?id={id}&worktree=%2Fa&size=small"),
        "",
    );
    assert_eq!(code, 200, "{reply}");
    assert_eq!(reply["jobs"][0]["phase"], "Queued");
    assert_eq!(reply["jobs"][0]["attempt_number"], 1);
}

#[test]
fn paused_replacement_missing_inputs_offers_only_cancellation() {
    let (fixture, id) = replacement_fixture(wrq_core::Size::Medium);
    let missing = id.clone();
    fixture.configure(move |coordinator| {
        let job = &coordinator.state.jobs[&missing];
        std::fs::remove_file(job.tree.with_extension("tar.gz")).unwrap();
    });
    let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(detail["next_steps"][2], format!("wrq cancel {id}"));
    let (code, reply) = fixture.json(
        "POST",
        &format!("/api/v1/client/submit-from?id={id}&worktree=%2Fa&size=small"),
        "",
    );
    assert_ne!(code, 200);
    let reason = reply["error"].as_str().unwrap();
    assert!(
        reason.contains("stored model archive is unavailable"),
        "{reason}"
    );
    assert!(reason.contains("retention.archives"), "{reason}");
    fixture.configure(move |coordinator| {
        let job = &coordinator.state.jobs[&id];
        assert_eq!(job.phase, wrq_runner::Phase::Paused);
        assert!(job.checkpoint.is_some());
    });
}

#[test]
fn client_wait_and_replay_support_bounded_record_cursors() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Failed(7));
        job.name = "gate".into();
        job.job_file = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n[jobs.gate.sidecars.db]\ncpus=1\nmemory='128MiB'\n".into();
    });
    let large = "€".repeat(100_000);
    log(
        &fixture,
        &[(1, "Stdout", &large, true), (3, "Stderr", "tail", true)],
        true,
    );
    let request = wrq_api::client::wrq::client_wait::request(
        &format!("http://{}", fixture.address),
        &wrq_api::client::wrq::client_wait::Request {
            id: Some("job-1".into()),
        },
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let generated = runtime
        .block_on(wrq_api::client::wrq::client_wait::send(
            &GeneratedHttp,
            &format!("http://{}", fixture.address),
            &wrq_api::client::wrq::client_wait::Request {
                id: Some("job-1".into()),
            },
        ))
        .unwrap();
    assert_eq!(generated.exit_code, Some(7));
    let (status, wait) = fixture.get(request.uri().path_and_query().unwrap().as_str());
    assert_eq!(status, 200);
    assert_eq!(wait["ended"], true);
    assert_eq!(wait["exit_code"], 7);
    assert_eq!(wait["outcome"], serde_json::json!({"Failed": 7}));
    let _: wrq_api::types::ClientWaitResult = serde_json::from_value(wait).unwrap();
    let (_, initial) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(
        initial["wait_job"]["job"]["outcome"],
        serde_json::json!({"Failed":7})
    );
    assert_eq!(initial["wait_job"]["job"]["job_file"], "");
    assert_eq!(
        initial["wait_job"]["job"]["original_selection"]["name"],
        "gate"
    );
    assert_eq!(initial["phase"], "ended");
    assert_eq!(initial["more"], true);
    assert_eq!(initial["wait_job"]["main_service"], "job");
    let request = wrq_api::client::wrq::client_replay::request(
        &format!("http://{}", fixture.address),
        &wrq_api::client::wrq::client_replay::Request {
            id: Some("job-1".into()),
            seq: Some("1".into()),
            offset: Some("0".into()),
            attempt: None,
        },
    )
    .unwrap();
    let generated = runtime
        .block_on(wrq_api::client::wrq::client_replay::send(
            &GeneratedHttp,
            &format!("http://{}", fixture.address),
            &wrq_api::client::wrq::client_replay::Request {
                id: Some("job-1".into()),
                seq: Some("1".into()),
                offset: Some("0".into()),
                attempt: None,
            },
        ))
        .unwrap();
    assert_eq!(generated.next.seq, 1);
    let (status, first) = fixture.get(request.uri().path_and_query().unwrap().as_str());
    assert_eq!(status, 200);
    assert!(first.get("wait_job").is_none());
    let _: wrq_api::types::ClientReplay = serde_json::from_value(first.clone()).unwrap();
    let text = first["text"].as_str().unwrap();
    assert_eq!(first["more"], true);
    assert_eq!(text.len(), 131_070);
    assert!(text.len() <= 131_072);
    assert!(text.len() < large.len());
    let seq = first["next"]["seq"].as_u64().unwrap();
    let offset = first["next"]["offset"].as_u64().unwrap();
    let (_, second) = fixture.get(&format!(
        "/api/v1/client/replay?id=job-1&seq={seq}&offset={offset}"
    ));
    let seq = second["next"]["seq"].as_u64().unwrap();
    let offset = second["next"]["offset"].as_u64().unwrap();
    let (_, third) = fixture.get(&format!(
        "/api/v1/client/replay?id=job-1&seq={seq}&offset={offset}"
    ));
    assert_eq!(second["more"], true);
    assert_eq!(third["more"], true);
    let tail_seq = third["next"]["seq"].as_u64().unwrap();
    let tail_offset = third["next"]["offset"].as_u64().unwrap();
    let (_, tail) = fixture.get(&format!(
        "/api/v1/client/replay?id=job-1&seq={tail_seq}&offset={tail_offset}"
    ));
    assert_eq!(tail["text"], "tail\n");
    assert_eq!(tail["more"], false);
    let joined = format!(
        "{text}{}{}",
        second["text"].as_str().unwrap(),
        third["text"].as_str().unwrap()
    );
    assert_eq!(joined, format!("{large}\n"));
    let (_, gap) = fixture.get("/api/v1/client/replay?id=job-1&seq=2&offset=0");
    assert_eq!(gap["gap"], true);
    let (_, empty) = fixture.get("/api/v1/client/replay?id=job-1&seq=99&offset=0");
    assert_eq!(empty["text"], "");
    assert_eq!(empty["ended"], true);
    assert_eq!(empty["more"], false);
    assert_eq!(
        empty["wait_job"]["job"]["outcome"],
        serde_json::json!({"Failed":7})
    );
}

#[test]
fn replay_batches_contiguous_same_stream_records_up_to_chunk_limit() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
    });
    log(
        &fixture,
        &[
            (1, "Stdout", "line-1", true),
            (2, "Stdout", "line-2", true),
            (3, "Stdout", "line-3", false),
            (4, "Stderr", "err-1", true),
            (6, "Stderr", "err-after-gap", true),
        ],
        true,
    );
    // Records 1..=3 share Stdout/job and contiguous sequences: batched into one reply.
    let (status, first) = fixture.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(status, 200);
    assert_eq!(first["text"], "line-1\nline-2\nline-3");
    assert_eq!(first["stream"], "stdout");
    assert_eq!(first["next"]["seq"], 4);
    assert_eq!(first["more"], true);

    // Record 4 is Stderr; stops before record 6 because seq 5 is missing (gap).
    let (status, second) = fixture.get("/api/v1/client/replay?id=job-1&seq=4&offset=0");
    assert_eq!(status, 200);
    assert_eq!(second["text"], "err-1\n");
    assert_eq!(second["stream"], "stderr");
    assert_eq!(second["next"]["seq"], 5);
    assert_eq!(second["gap"], false);
    assert_eq!(second["more"], true);

    // Record 6 reports the gap and finishes the log.
    let (status, third) = fixture.get("/api/v1/client/replay?id=job-1&seq=5&offset=0");
    assert_eq!(status, 200);
    assert_eq!(third["text"], "err-after-gap\n");
    assert_eq!(third["gap"], true);
    assert_eq!(third["more"], false);
    assert_eq!(third["ended"], true);
}

#[test]
fn replay_phase_and_old_shape_compatibility() {
    let _fake = wrq_runner::MockEngine::install();
    for (phase, outcome, expected) in [
        (wrq_runner::Phase::Queued, None, "queued"),
        (wrq_runner::Phase::Running, None, "running"),
        (
            wrq_runner::Phase::Ended,
            Some(wrq_runner::Outcome::Passed),
            "ended",
        ),
    ] {
        let fixture = Fixture::with_state(|coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.phase = phase;
            job.outcome = outcome;
        });
        let (status, mut reply) = fixture.get("/api/v1/client/replay?id=job-1&seq=1&offset=0");
        assert_eq!(status, 200);
        assert_eq!(reply["phase"], expected);
        assert_eq!(reply["more"], false);
        reply.as_object_mut().unwrap().remove("phase");
        reply.as_object_mut().unwrap().remove("more");
        let old: wrq_api::types::ClientReplay = serde_json::from_value(reply).unwrap();
        assert_eq!(old.phase, None);
        assert_eq!(old.more, None);
    }
}

#[test]
fn replay_omits_oversized_details_and_supplies_running_details() {
    let _fake = wrq_runner::MockEngine::install();
    let large = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
        job.name = "x".repeat(70_000);
    });
    let (status, reply) = large.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(status, 200);
    assert_eq!(reply["ended"], true);
    assert!(reply.get("wait_job").is_none());
    let running = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.outcome = None;
    });
    let (status, reply) = running.get("/api/v1/client/replay?id=job-1&seq=0&offset=0");
    assert_eq!(status, 200);
    assert_eq!(reply["ended"], false);
    assert!(reply.get("wait_job").is_some());
}

#[test]
fn client_wait_and_replay_report_log_errors() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt = Some(crate::AttemptStatus::from(
            &crate::level_facts_tests::attempt_after("job-1", 0, &[]),
        ));
    });
    for path in [
        "/api/v1/client/wait?id=nope",
        "/api/v1/client/replay?id=nope&seq=0&offset=0",
    ] {
        assert_eq!(fixture.get(path).0, 404, "{path}");
    }
    let path = "/api/v1/client/replay?id=job-1&seq=1&offset=0";
    assert_eq!(fixture.get(path).0, 500);
    let expired = fixture.root.path().join("attempts/expired/job-1");
    std::fs::create_dir_all(expired.parent().unwrap()).unwrap();
    std::fs::write(&expired, "").unwrap();
    assert_eq!(fixture.get(path).0, 410);
    std::fs::remove_file(expired).unwrap();
    log(&fixture, &[(1, "Stdout", "€", false)], false);
    assert_eq!(
        fixture
            .get("/api/v1/client/replay?id=job-1&seq=1&offset=1")
            .0,
        400
    );
    assert_eq!(
        fixture
            .get("/api/v1/client/replay?id=job-1&seq=1&offset=99")
            .0,
        400
    );
}

#[test]
fn client_ended_verdict_is_bounded_and_checks_log_retention() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Oom);
        job.name = "test".into();
        job.job_file = "[jobs.test]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5m'\ncompose='compose.yml'\nservice='job'".into();
        job.args = vec!["x".repeat(910_000)];
        let mut attempt =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("job-1", 0, &[]));
        attempt.oom_reason = Some(format!("memory quota: {}", "€".repeat(200)));
        attempt.facts = Some(
            serde_json::from_value(serde_json::json!({
                "exit_status":null, "elapsed_ms":1, "cap_exhausted":false,
                "tla":{"errors":["first diagnostic", "x".repeat(100_000)], "out_of_memory":true}
            }))
            .unwrap(),
        );
        job.attempt = Some(attempt);
    });
    let lookup = || {
        let (status, _, body) = fixture.raw_with_headers(
            "GET",
            "/api/v1/client/replay?id=job-1&seq=0&offset=0",
            "wrq-verdict-only: 1\r\n",
        );
        assert!(body.len() < 4_096);
        (
            status,
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
        )
    };
    log(&fixture, &[(1, "Stdout", "not replayed", true)], true);
    let (status, reply) = lookup();
    assert_eq!(status, 200);
    assert_eq!(reply["ended"], true);
    assert_eq!(reply["exit_code"], 137);
    assert_eq!(reply["text"], "");
    assert_eq!(reply["wait_job"]["job"]["outcome"], "Oom");
    assert!(reply["wait_job"]["job"].get("original_selection").is_none());
    let reason = reply["wait_job"]["job"]["attempt"]["oom_reason"]
        .as_str()
        .unwrap();
    assert!(reason.starts_with("memory quota: ") && reason.ends_with('…') && reason.len() <= 512);
    assert_eq!(
        reply["wait_job"]["job"]["attempt"]["facts"]["tla"]["errors"],
        serde_json::json!(["first diagnostic"])
    );
    let path = fixture.root.path().join("attempts/job-1/state.json");
    std::fs::remove_file(&path).unwrap();
    let (status, reply) = lookup();
    assert_eq!(status, 500);
    assert_eq!(reply["code"], 70);
    std::fs::create_dir(&path).unwrap();
    assert_eq!(lookup().0, 500);
    std::fs::remove_dir(&path).unwrap();
    std::os::unix::fs::symlink(&path, &path).unwrap();
    assert_eq!(lookup().0, 500);
    std::fs::remove_file(path).unwrap();
    let expired = fixture.root.path().join("attempts/expired/job-1");
    std::fs::create_dir_all(expired.parent().unwrap()).unwrap();
    std::fs::write(expired, "").unwrap();
    log(&fixture, &[(1, "Stdout", "not replayed", true)], true);
    let (status, reply) = lookup();
    assert_eq!(status, 200);
    assert_eq!(reply["exit_code"], 137);
    assert_eq!(reply["stream"], "marker");
    assert!(reply["text"].as_str().unwrap().contains("logs expired"));
}

#[test]
fn client_lease_renewal_uses_the_exec_grace_and_ownership_rules() {
    use crate::Store as _;
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut submission = crate::fixtures::container_submission("leased").unwrap();
    submission.source.worktree = "/owner".into();
    crate::fixtures::submit(&mut coordinator, submission, crate::service::now()).unwrap();
    coordinator.store.line(None);
    let revision = coordinator.revision;
    let saved_deadline = coordinator.state.jobs.get("leased").unwrap().lease_until;
    let old = crate::service::now() + 5_000;
    coordinator
        .lease_deadlines
        .renew("leased", "secret", old, 0);
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    let address = http.address();
    for (secret, worktree, expected) in [
        (None, "/owner", 400),
        (Some("wrong"), "/owner", 400),
        (Some("secret"), "/other", 400),
        (Some("secret"), "/owner", 200),
    ] {
        let generated = wrq_api::client::wrq::client_lease::request(
            &format!("http://{address}"),
            &wrq_api::client::wrq::client_lease::Request {
                id: Some("leased".into()),
                worktree: Some(worktree.into()),
                x_wrq_lease: secret.map(str::to_owned),
            },
        )
        .unwrap();
        assert!(secret.is_none_or(|value| !generated.uri().to_string().contains(value)));
        let client = std::thread::spawn(move || {
            let mut call = ureq::post(&generated.uri().to_string());
            if let Some(value) = generated.headers().get("x-wrq-lease") {
                call = call.set("X-Wrq-Lease", value.to_str().unwrap());
            }
            match call.call() {
                Ok(response) | Err(ureq::Error::Status(_, response)) => {
                    let status = response.status();
                    (status, response.into_string().unwrap())
                }
                Err(error) => panic!("{error}"),
            }
        });
        while !client.is_finished() {
            http.poll(&mut coordinator).unwrap();
            wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
        }
        let (status, body) = client.join().unwrap();
        assert_eq!(status, expected);
        if expected == 200 {
            let reply: wrq_api::types::ClientLeaseRenewal = serde_json::from_str(&body).unwrap();
            assert!(reply.renewed);
        }
        assert_eq!(coordinator.revision, revision);
        assert!(coordinator.store.line(None).starts_with("saves=0 "));
        let deadline = coordinator
            .lease_deadlines
            .deadline("leased", "secret")
            .unwrap();
        if expected == 200 {
            assert!(deadline > old);
            let saved = SqliteStore::open(&root.path().join("state.sqlite"))
                .unwrap()
                .load()
                .unwrap()
                .unwrap();
            assert_eq!(
                saved.jobs.get("leased").unwrap().lease_until,
                saved_deadline
            );
            assert!(!coordinator.expired(old).contains(&"leased".to_owned()));
            coordinator.cancel_expired(old).unwrap();
            assert_ne!(
                coordinator.state.jobs.get("leased").unwrap().phase,
                wrq_runner::Phase::Ended
            );
            coordinator.cancel_expired(deadline).unwrap();
            assert_eq!(
                coordinator.state.jobs.get("leased").unwrap().outcome,
                Some(wrq_runner::Outcome::Cancelled)
            );
        } else {
            assert_eq!(deadline, old);
        }
    }
}

#[test]
fn poll_clock_only_acknowledges_the_current_sample() {
    use crate::http_replay::{PollClock, TestPollTime, WAIT_POLL_BOUND};

    let clock = PollClock::default();
    let start = std::time::Instant::now();
    let until = start + WAIT_POLL_BOUND;
    let elapsed = Duration::from_millis(1);
    let (pending, observed) = mpsc::channel();
    *clock.control.lock().unwrap() = Some(TestPollTime {
        now: start + elapsed,
        pending: Some(pending),
    });
    clock.signal_pending(until, WAIT_POLL_BOUND);
    assert_eq!(observed.try_recv(), Err(mpsc::TryRecvError::Empty));
    let remaining = WAIT_POLL_BOUND.checked_sub(elapsed).unwrap();
    clock.signal_pending(until, remaining);
    assert_eq!(observed.try_recv(), Ok(remaining));
}

#[test]
fn client_short_polls_return_on_timeout_and_end() {
    use crate::http_replay::{TestPollTime, WAIT_POLL_BOUND};

    // Bounds only for a missing event; the poll deadline itself uses the fixture's clock.
    const GUARD: Duration = Duration::from_secs(2);

    fn start_request(
        fixture: &Fixture,
        method: &'static str,
        path: &'static str,
    ) -> mpsc::Receiver<(u16, serde_json::Value)> {
        let address = fixture.address.clone();
        let (send, receive) = mpsc::channel();
        // Don't join a stalled request when the receive guard fails.
        drop(std::thread::spawn(move || {
            let _sent = send.send(request(&address, method, path, ""));
        }));
        receive
    }

    fn reply(
        receive: &mpsc::Receiver<(u16, serde_json::Value)>,
        case: &str,
        path: &str,
    ) -> serde_json::Value {
        let (status, body) = receive
            .recv_timeout(GUARD)
            .unwrap_or_else(|error| panic!("{case} {path} did not reply: {error:?}"));
        assert_eq!(status, 200, "{case} {path}: {body}");
        body
    }

    fn poll(fixture: &Fixture, path: &'static str) -> mpsc::Receiver<(u16, serde_json::Value)> {
        let (pending, observed) = mpsc::channel();
        *fixture.poll_clock.lock().unwrap() = Some(TestPollTime {
            now: std::time::Instant::now(),
            pending: Some(pending),
        });
        let response = start_request(fixture, "GET", path);
        assert_eq!(
            observed.recv_timeout(GUARD),
            Ok(WAIT_POLL_BOUND),
            "{path} did not start pending with a full deadline"
        );
        response
    }

    let _fake = wrq_runner::MockEngine::install();
    let path = "/api/v1/client/wait?id=job-1";
    {
        let running = Fixture::with_state(|coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.phase = wrq_runner::Phase::Running;
            job.outcome = None;
        });
        let expiry = poll(&running, path);
        let last_increment = Duration::from_millis(1);
        let (pending, observed) = mpsc::channel();
        {
            let mut clock = running.poll_clock.lock().unwrap();
            let time = clock.as_mut().unwrap();
            time.now += WAIT_POLL_BOUND.checked_sub(last_increment).unwrap();
            time.pending = Some(pending);
        }
        assert_eq!(
            observed.recv_timeout(GUARD),
            Ok(last_increment),
            "{path} did not stay pending 1 ms before the deadline"
        );
        running.poll_clock.lock().unwrap().as_mut().unwrap().now += last_increment;
        let expired = reply(&expiry, "expiry", path);
        assert_eq!(expired["ended"], false, "{path}");
        assert!(expired["exit_code"].is_null(), "{path}");
        drop(running);

        let queued = Fixture::new();
        let cancellation = poll(&queued, path);
        let cancel_path = "/api/v1/jobs/job-1/cancel";
        reply(
            &start_request(&queued, "POST", cancel_path),
            "cancel POST",
            cancel_path,
        );
        let ended = reply(&cancellation, "cancelled poll", path);
        assert_eq!(ended["ended"], true, "{path}");
        assert_eq!(ended["exit_code"], 130, "{path}");
        let ended = reply(
            &start_request(&queued, "GET", path),
            "already-ended GET",
            path,
        );
        assert_eq!(ended["ended"], true, "{path}");
    }
}

#[test]
fn client_wait_returns_after_its_bound_and_on_cancel() {
    let _fake = wrq_runner::MockEngine::install();
    let fixture = Fixture::new();
    let started = std::time::Instant::now();
    let (status, waiting) = fixture.get("/api/v1/client/wait?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(waiting["ended"], false);
    assert!(started.elapsed() < Duration::from_secs(4));
    let address = fixture.address.clone();
    let waiting =
        std::thread::spawn(move || request(&address, "GET", "/api/v1/client/wait?id=job-1", ""));
    wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    assert_eq!(fixture.json("POST", "/api/v1/jobs/job-1/cancel", "").0, 200);
    let (_, ended) = waiting.join().unwrap();
    assert_eq!(ended["ended"], true);
    assert_eq!(ended["exit_code"], 130);
}

#[test]
fn http_job_detail_declared_cpus_keeps_original_request() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.name = "gate".into();
        job.job_file = "[jobs.gate]\nkind='container'\ncpus=3\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
        job.admitted = Some(serde_json::from_value(serde_json::json!({"cpus":4, "cpu_rounded_from":3, "pool_size":null, "memory_mib":128, "cap_secs":null, "disk_cap_mib":null})).unwrap());
    });
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert_eq!(detail["cpus"], 3);
    assert_eq!(detail["declared_cpus"], 3);
    assert_eq!(detail["admitted_cpus"], 4);
    let plain = Fixture::new();
    let (_, detail) = plain.get("/api/v1/jobs/job-1");
    assert_eq!(detail["declared_cpus"], detail["cpus"]);
    assert!(detail["admitted_cpus"].is_null());
}

#[test]
fn http_job_detail_reports_usage_profile_minimum() {
    let fixture = Fixture::new();
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert_eq!(detail["usage_profile"]["attempts_used"], 0);
    assert_eq!(
        detail["usage_profile"]["reason"],
        "needs 3 earlier runs, has 0"
    );
    assert!(detail["usage_profile"]["steps"].is_null());
}

#[test]
fn http_job_detail_usage_profile_from_recent_attempts() {
    use crate::sample_store::{ContainerId, Sample, SampleStore};
    let fixture = Fixture::with_state(|coordinator| {
        let now = crate::service::now();
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "gate".into();
        job.job_file = "[jobs.gate]\nkind='container'\ncpus=3\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":now - 15000, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
        let template = job.clone();
        let key = template.figures_key().unwrap();
        let figures = crate::run_figures::RunFigures {
            cpu_mean: 1.0,
            cpu_median: 1.0,
            cpu_p90: 1.0,
            cpu_peak: 1.0,
            memory_peak: 0,
            memory_summed: true,
            throttled_usec: 0,
            contended_share: None,
            frozen_usec: 0,
        };
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        for (ts, cpu) in [(now - 15000, 1.0), (now - 5000, 2.0)] {
            store
                .write(&Sample {
                    container: ContainerId {
                        job_id: "job-1".into(),
                        container_id: "current".into(),
                    },
                    ts_ms: i64::try_from(ts).unwrap(),
                    cpu_usage: cpu,
                    memory_usage: 0,
                    cpu_max: None,
                    interval_ms: None,
                    reading_count: None,
                    memory_max: None,
                    job_name: None,
                    source_project: None,
                    kind: None,
                    host: None,
                    pool: None,
                    service: None,
                    cpu_throttled_usec: None,
                    cpu_pressure_usec: None,
                    host_cpu_pressure: Vec::new(),
                    memory_peak: None,
                    final_cpu_usec: None,
                    final_sample: false,
                })
                .unwrap();
        }
        for n in 0..4 {
            let id = format!("past-{n}");
            let mut past = template.clone();
            past.id.clone_from(&id);
            past.phase = wrq_runner::Phase::Ended;
            past.admitted = Some(serde_json::from_value(serde_json::json!({"cpus":4, "cpu_rounded_from":3, "pool_size":null, "memory_mib":128, "cap_secs":null, "disk_cap_mib":null})).unwrap());
            past.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":1000, "ended_ms":41000, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
            coordinator.state.jobs.insert(id.clone(), past);
            store
                .save_figures(&id, 0, Some(&key), "passed", 41000 + n, &figures)
                .unwrap();
            if n == 3 {
                continue;
            }
            for (ts, cpu) in [(1000, 4.0), (11000, 1.0), (21000, 0.5)] {
                store
                    .write(&Sample {
                        container: ContainerId {
                            job_id: id.clone(),
                            container_id: "c".into(),
                        },
                        ts_ms: ts,
                        cpu_usage: cpu,
                        memory_usage: 0,
                        job_name: None,
                        source_project: None,
                        kind: None,
                        host: None,
                        pool: None,
                        service: None,
                        cpu_throttled_usec: None,
                        cpu_pressure_usec: None,
                        host_cpu_pressure: Vec::new(),
                        memory_peak: None,
                        final_cpu_usec: None,
                        final_sample: false,
                        interval_ms: None,
                        reading_count: None,
                        cpu_max: None,
                        memory_max: None,
                    })
                    .unwrap();
            }
        }
    });
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    let profile = &detail["usage_profile"];
    assert_eq!(profile["attempts_used"], 3);
    assert_eq!(profile["coverage"], "partial");
    assert_eq!(profile["missing_attempts"][0][0], "past-3");
    assert_eq!(profile["steps"][0]["cpu"], 3.0);
    assert_eq!(profile["steps"][0]["attempts"], 3);
    assert_eq!(profile["position"]["cpu_now"], 1.0);
    assert_eq!(profile["position"]["expected_max"], 0.5);
    assert_eq!(profile["own_steps"][0]["elapsed_s"], 0);
    assert_eq!(profile["own_steps"][0]["cpu"], 1.0);
    assert_eq!(profile["own_steps"][1]["elapsed_s"], 10);
    assert_eq!(profile["own_steps"][1]["cpu"], 2.0);
}

#[test]
fn http_ended_job_detail_usage_profile_has_own_series() {
    use crate::sample_store::{ContainerId, Sample, SampleStore};
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "gate".into();
        job.job_file = "[jobs.gate]\nkind='container'\ncpus=3\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
        job.phase = wrq_runner::Phase::Ended;
        job.admitted = Some(serde_json::from_value(serde_json::json!({"cpus":4, "cpu_rounded_from":3, "pool_size":null, "memory_mib":128, "cap_secs":null, "disk_cap_mib":null})).unwrap());
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":1000, "ended_ms":21000, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
        coordinator
            .samples
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .write(&Sample {
                container: ContainerId {
                    job_id: "job-1".into(),
                    container_id: "c".into(),
                },
                ts_ms: 1000,
                cpu_usage: 4.0,
                memory_usage: 0,
                job_name: None,
                source_project: None,
                kind: None,
                host: None,
                pool: None,
                service: None,
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                host_cpu_pressure: Vec::new(),
                memory_peak: None,
                final_cpu_usec: None,
                final_sample: false,
                interval_ms: None,
                reading_count: None,
                cpu_max: None,
                memory_max: None,
            })
            .unwrap();
    });
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(detail["declared_cpus"], 3);
    assert_eq!(detail["admitted_cpus"], 4);
    assert_eq!(detail["usage_profile"]["own_steps"][0]["cpu"], 4.0);
    assert!(detail["usage_profile"]["position"].is_null());
    assert_eq!(detail["usage_profile"]["attempts_used"], 0);
}

#[test]
fn http_job_detail_reports_sample_coverage() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":12345, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert_eq!(detail["resource_figures"]["coverage"], "unknown");
    assert_eq!(
        detail["resource_figures"]["missing_attempts"],
        serde_json::json!([0])
    );
    assert!(detail["resource_figures"]["aggregate"].is_null());
}

#[test]
fn http_ended_job_detail_includes_saved_attempt_figures() {
    use crate::sample_store::SampleStore;
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.attempt = Some(serde_json::from_value(serde_json::json!({
            "host":"fixture", "started_ms":100, "ended_ms":200, "memory_limit":0,
            "usage":{"cpu_millis":1000,"peak_cpu_millis":1500,"memory":100,"peak_memory":200},
            "last_output_ms":150, "steps":[{"timestamp_ms":110,"depth":1,"name":"compile","status":"started"}],
            "series":[{"timestamp_ms":150,"cpu_millis":1000,"memory":100,"containers":{}}], "diagnostics":[]
        })).unwrap());
        let figures = crate::run_figures::RunFigures {
            cpu_mean: 1.0,
            cpu_median: 1.0,
            cpu_p90: 1.5,
            cpu_peak: 2.0,
            memory_peak: 300,
            throttled_usec: 42,
            contended_share: Some(0.5),
            frozen_usec: 0,
            memory_summed: false,
        };
        coordinator
            .samples
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .save_figures("job-1", 0, None, "passed", 200, &figures)
            .unwrap();
    });
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(
        detail["resource_figures"]["attempts"][0]["figures"]["throttled_usec"],
        42
    );
    let typed: wrq_api::types::JobDetail = serde_json::from_value(detail.clone()).unwrap();
    assert_eq!(serde_json::to_value(&typed).unwrap(), detail);
    assert_eq!(typed.steps[0].name, "compile");
    assert_eq!(typed.series.len(), 1);
    assert!(typed.usage_profile.as_ref().unwrap().is_some());
    let figures = typed
        .resource_figures
        .unwrap()
        .unwrap()
        .attempts
        .remove(0)
        .figures
        .unwrap();
    assert_eq!(figures.contended_share, Some(Some(0.5)));
    assert_eq!(detail["resource_figures"]["coverage"], "unknown");
}

#[test]
fn http_job_detail_reports_partial_coverage_for_unknown_attempt_times() {
    use crate::sample_store::{ContainerId, Sample, SampleStore};
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt_number = 1;
        job.attempts.push(wrq_runner::AttemptEnd {
            attempt: 0,
            exit_code: Some(0),
            signal: wrq_runner::Signal::None,
            oom_killed: false,
            error: None,
            reason: wrq_runner::EndReason::Exited,
            ran_s: 1,
            started_at: Some(1),
            ended_at: None,
            waited_s: None,
        });
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":12345, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
        coordinator
            .samples
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .write(&Sample {
                container: ContainerId {
                    job_id: "job-1".into(),
                    container_id: "c".into(),
                },
                ts_ms: 12346,
                cpu_usage: 2.0,
                memory_usage: 100,
                job_name: None,
                source_project: None,
                kind: None,
                host: None,
                pool: None,
                service: None,
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                host_cpu_pressure: Vec::new(),
                memory_peak: None,
                final_cpu_usec: None,
                final_sample: false,
                interval_ms: None,
                reading_count: None,
                cpu_max: None,
                memory_max: None,
            })
            .unwrap();
    });
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(detail["resource_figures"]["coverage"], "partial");
    assert_eq!(
        detail["resource_figures"]["missing_attempts"],
        serde_json::json!([0])
    );
    assert_eq!(detail["resource_figures"]["aggregate"]["cpu_mean"], 2.0);
    assert_eq!(
        detail["resource_figures"]["partial_attempts"],
        serde_json::json!([1])
    );
}

#[test]
fn http_figures_unavailable_does_not_fail_job_detail() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let input = crate::http_figures::Input::new(&coordinator.state.jobs["job-1"]);
    let job = &coordinator.state.jobs["job-1"];
    let mut profile_value = serde_json::json!({});
    crate::http::add_usage_profile(
        None,
        &mut profile_value,
        job,
        coordinator.state.jobs.values(),
        &coordinator.state.ledger.config().admit_by_history,
        100,
    );
    assert!(profile_value["usage_profile"].is_null());
    assert_eq!(
        profile_value["usage_profile_unavailable"],
        "metric store unavailable"
    );
    let logged = AtomicBool::new(false);
    let mut value = serde_json::json!({"id":"job-1"});
    crate::http::attach_resource_figures(None, &logged, &mut value, &input, 100);
    assert_eq!(value["id"], "job-1");
    assert!(value["resource_figures"].is_null());
    assert_eq!(
        value["resource_figures_unavailable"],
        "metric store unavailable"
    );
    let path = dir.path().join("broken.sqlite");
    let store = crate::sample_store::SqliteSampleStore::open(&path).unwrap();
    rusqlite::Connection::open(path)
        .unwrap()
        .execute("DROP TABLE run_figures", [])
        .unwrap();
    let store = std::sync::Mutex::new(store);
    // Use a key with a query, so the missing table is observed even without attempts.
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.job_file = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
    job.name = "gate".into();
    let input = crate::http_figures::Input::new(&job);
    crate::http::attach_resource_figures(Some(&store), &logged, &mut value, &input, 100);
    assert!(logged.load(Ordering::Relaxed));
    assert!(value["resource_figures"].is_null());
    assert_eq!(
        value["resource_figures_unavailable"],
        "metric store unavailable"
    );
}

#[test]
fn http_job_detail_reports_running_samples_and_recent_figures() {
    use crate::sample_store::{ContainerId, Sample, SampleStore};
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.name = "gate".into();
        job.job_file = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='5s'\ncompose='compose.yml'\nservice='job'\n".into();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":12345, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
        let key = crate::run_figures::FiguresKey::Container {
            project: job.source.project.clone(),
            job: job.name.clone(),
        };
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        store
            .write(&Sample {
                container: ContainerId {
                    job_id: "job-1".into(),
                    container_id: "c".into(),
                },
                ts_ms: 12345,
                cpu_usage: 2.0,
                memory_usage: 100,
                job_name: None,
                source_project: None,
                kind: None,
                host: None,
                pool: None,
                service: None,
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                host_cpu_pressure: Vec::new(),
                memory_peak: None,
                final_cpu_usec: None,
                final_sample: false,
                interval_ms: None,
                reading_count: None,
                cpu_max: None,
                memory_max: None,
            })
            .unwrap();
        let figures = crate::run_figures::RunFigures {
            cpu_mean: 1.0,
            cpu_median: 1.0,
            cpu_p90: 1.5,
            cpu_peak: 2.0,
            memory_peak: 300,
            throttled_usec: 42,
            contended_share: None,
            frozen_usec: 0,
            memory_summed: false,
        };
        store
            .save_figures("older", 0, Some(&key), "passed", 1, &figures)
            .unwrap();
    });
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    let figures = &detail["resource_figures"];
    assert_eq!(figures["coverage"], "complete");
    assert_eq!(figures["aggregate"]["cpu_mean"], 2.0);
    assert_eq!(figures["aggregate"]["memory_peak"], 100.0);
    assert_eq!(figures["last_n"]["cpu_p90_median"], 1.5);
    assert_eq!(figures["last_n"]["memory_peak_max"], 300);
}

#[test]
fn http_job_detail_reports_current_attempt_start() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":12345, "ended_ms":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_ms":null, "steps":[], "diagnostics":[]})).unwrap());
    });
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1").1["attempt_started_ms"],
        12345
    );
}

#[test]
fn http_current_attempt_logs_keep_the_stable_job_url() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt_number = 1;
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
    });
    log(&fixture, &[(1, "Stdout", "current attempt", true)], true);
    std::fs::rename(
        fixture.root.path().join("attempts/job-1"),
        fixture.root.path().join("attempts/job-1-1"),
    )
    .unwrap();
    log(&fixture, &[(1, "Stdout", "old attempt", true)], true);
    assert_eq!(fixture.get("/api/v1/jobs/job-1").1["attempt_number"], 1);
    let (status, window) = fixture.get("/api/v1/jobs/job-1/log");
    assert_eq!(status, 200);
    assert_eq!(window["lines"], serde_json::json!(["current attempt"]));
    for route in [
        "/api/v1/jobs/job-1/log/raw",
        "/api/v1/jobs/job-1/tail?from=0",
    ] {
        let mut body = String::new();
        connect(&fixture, route).read_to_string(&mut body).unwrap();
        assert!(body.contains("current attempt"), "{body}");
        assert!(!body.contains("old attempt"), "{body}");
    }
}

#[test]
fn http_paused_job_keeps_its_state_when_runner_logs_expire() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
        job.host = Some("fixture".into());
    });
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = "job-1".into();
    attempt.host = "fixture".into();
    attempt.outcome = Some(wrq_runner::Outcome::Paused("at cap".into()));
    let state = fixture.root.path().join("attempts/job-1/state.json");
    std::fs::create_dir_all(state.parent().unwrap()).unwrap();
    std::fs::write(&state, serde_json::to_vec(&attempt).unwrap()).unwrap();

    crate::pool_service::cache(fixture.root.path(), &attempt, true).unwrap();

    assert_eq!(fixture.get("/api/v1/jobs/job-1/log?from=0").0, 410);
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(detail["state"], "paused");
    assert_eq!(detail["outcome"], "paused");
}

fn connect(fixture: &Fixture, path: &str) -> std::io::BufReader<TcpStream> {
    connect_http(fixture, path, "1.0")
}

fn connect_http(fixture: &Fixture, path: &str, version: &str) -> std::io::BufReader<TcpStream> {
    use std::io::BufRead;
    let mut socket = TcpStream::connect(&fixture.address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(socket, "GET {path} HTTP/{version}\r\nHost: fixture\r\n\r\n").unwrap();
    let mut reader = std::io::BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert!(line.contains("200"), "{line}");
    let mut timing = false;
    loop {
        line.clear();
        assert_ne!(
            reader.read_line(&mut line).unwrap(),
            0,
            "connection closed in headers"
        );
        if line == "\r\n" {
            break;
        }
        timing |= line
            .to_ascii_lowercase()
            .starts_with("server-timing: total;dur=");
    }
    assert!(timing, "missing Server-Timing for {path}");
    reader
}

#[test]
fn http_raw_streams_and_live_tail_preserve_output() {
    use std::io::BufRead;
    let fixture = Fixture::new();
    log(
        &fixture,
        &[(1, "Stdout", "first", true), (2, "Stderr", "second", false)],
        false,
    );
    for (suffix, expected) in [
        ("", "first\nsecond"),
        ("?stream=stdout", "first\n"),
        ("?stream=stderr", "second"),
    ] {
        let mut reader = connect(&fixture, &format!("/api/v1/jobs/job-1/log/raw{suffix}"));
        let mut output = String::new();
        reader.read_to_string(&mut output).unwrap();
        assert_eq!(output, expected);
    }
    let mut tail = connect(&fixture, "/api/v1/jobs/job-1/tail?from=0");
    let mut event = String::new();
    tail.read_line(&mut event).unwrap();
    assert!(event.starts_with("data: "));
    let page: serde_json::Value = serde_json::from_str(event.trim_start_matches("data: ")).unwrap();
    assert_eq!(page["lines"], serde_json::json!(["first", "second"]));
    assert_eq!(page["streams"], serde_json::json!(["stdout", "stderr"]));
    log(
        &fixture,
        &[
            (1, "Stdout", "first", true),
            (2, "Stderr", "second", false),
            (3, "Stderr", "third", true),
        ],
        true,
    );
    loop {
        event.clear();
        let count = tail.read_line(&mut event).unwrap();
        assert_ne!(count, 0, "tail ended before new output");
        if event.starts_with("data: ") {
            break;
        }
    }
    let page: serde_json::Value = serde_json::from_str(event.trim_start_matches("data: ")).unwrap();
    assert_eq!(page["lines"], serde_json::json!(["third"]));
    assert_eq!(page["from"], 2);
    assert_eq!(fixture.get("/api/v1/jobs").0, 200);
}

#[test]
fn http_tail_starts_at_current_end_and_reports_expiration() {
    use std::io::BufRead;
    let fixture = Fixture::new();
    log(
        &fixture,
        &[(1, "Stdout", "head", true), (2, "Stderr", "old tail", true)],
        false,
    );
    let mut tail = connect(&fixture, "/api/v1/jobs/job-1/tail");
    log(
        &fixture,
        &[
            (1, "Stdout", "head", true),
            (10, "Stderr", "new tail", true),
        ],
        false,
    );
    let mut line = String::new();
    loop {
        line.clear();
        assert!(tail.read_line(&mut line).unwrap() > 0);
        if line.starts_with("data: ") {
            break;
        }
    }
    let page: serde_json::Value = serde_json::from_str(line.trim_start_matches("data: ")).unwrap();
    assert_eq!(page["sequences"], serde_json::json!([9, 10]));
    assert_eq!(page["reset"], true);
    std::fs::create_dir_all(fixture.root.path().join("attempts/expired")).unwrap();
    std::fs::write(
        fixture.root.path().join("attempts/expired/job-1"),
        "expired",
    )
    .unwrap();
    std::fs::remove_file(fixture.root.path().join("attempts/job-1/state.json")).unwrap();
    let mut ending = String::new();
    tail.read_to_string(&mut ending).unwrap();
    assert!(ending.contains("event: error\ndata: {\"error\":\"logs expired\"}"));
    assert_eq!(fixture.get("/api/v1/config").0, 200);
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.task.take().unwrap().join().unwrap();
    }
}

#[test]
fn two_earlier_attempts_and_current_have_distinct_logs() {
    let fixture = Fixture::with_three_attempts();
    for (number, text) in [(1, "first"), (2, "second"), (3, "current")] {
        let directory = fixture
            .root
            .path()
            .join("attempts")
            .join(format!("attempt-{number}"));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("state.json"), serde_json::to_vec(&serde_json::json!({"phase":"Ended","log":[{"sequence":1,"stream":"Stdout","text":text,"newline":true,"timestamp_ms":1,"service":"job"}]})).unwrap()).unwrap();
    }
    for (number, text) in [(1, "first"), (2, "second"), (3, "current")] {
        let (status, page) = fixture.get(&format!("/api/v1/jobs/job-1/attempts/{number}/log"));
        assert_eq!(status, 200);
        assert_eq!(page["lines"], serde_json::json!([text]));
    }
}

struct ThreeHistories {
    root: std::path::PathBuf,
}
impl crate::http_attempt_log::HistoricalLogSource for ThreeHistories {
    fn historical(
        &self,
        job: &crate::Job,
        number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        assert_eq!(job.id, "job-1");
        Ok(crate::historical_cache::HistoricalLog {
            lease: None,
            path: self
                .root
                .join("attempts")
                .join(format!("attempt-{number}"))
                .join("state.json"),
            stale_as_of: None,
        })
    }
    fn retention(&self, host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        crate::http_attempt_log::HistoricalLogSource::retention(&ExpiredHistory, host)
    }
}

#[test]
fn remote_http_reports_expiration_without_inventing_a_policy() {
    struct RemoteExpired;
    impl crate::runner_transport::RunnerClient for RemoteExpired {
        fn call(
            &self,
            request: &crate::runner_transport::RunnerRequest,
        ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
            anyhow::ensure!(
                request.verb == "runner-log-check" && request.id == "job-1",
                "unexpected runner request"
            );
            Ok(crate::runner_transport::RunnerReply {
                host: Some("fixture".into()),
                log_state: Some(crate::historical_cache::Remote::Expired),
                ..Default::default()
            })
        }
    }
    let fixture = Fixture::with_source(
        |coordinator| {
            coordinator.state.jobs.get_mut("job-1").unwrap().host = Some("fixture".into());
        },
        |root| {
            let mut runners = crate::runner_transport::Runners::new();
            runners.insert("fixture".into(), Arc::new(RemoteExpired));
            Arc::new(crate::http_attempt_log::RemoteHistory::new(
                root.to_owned(),
                runners,
                crate::http::ListSnapshots::shared("fixture"),
            ))
        },
    );
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 410);
    assert!(body.get("retention_age_s").is_none());
}

#[test]
fn local_http_reads_each_recorded_attempt_and_its_markers() {
    let fixture = Fixture::with_source(
        |coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.host = Some("fixture".into());
            job.attempt_number = 2;
            for attempt in 0..2 {
                job.attempts.push(wrq_runner::AttemptEnd {
                    attempt,
                    exit_code: Some(0),
                    signal: wrq_runner::Signal::None,
                    oom_killed: false,
                    error: None,
                    reason: wrq_runner::EndReason::Exited,
                    ran_s: 1,
                    started_at: None,
                    ended_at: None,
                    waited_s: None,
                });
            }
        },
        |root| {
            Arc::new(crate::http_attempt_log::LocalHistory::new(
                root.to_owned(),
                "fixture".into(),
                (&wrq_runner::RunnerConfig::default()).into(),
            ))
        },
    );
    for (number, id, text) in [
        (1, "job-1", "first"),
        (2, "job-1-1", "second"),
        (3, "job-1-2", "current"),
    ] {
        let dir = fixture.root.path().join("attempts").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("state.json"), serde_json::to_vec(&serde_json::json!({"id":id,"host":"fixture","phase":"Ended","log":[
            {"sequence":1,"stream":"Stderr","text":text,"newline":true,"timestamp_ms":1,"service":"job"},
            {"sequence":2,"stream":"Marker","text":"omitted","newline":true,"timestamp_ms":2,"service":"wrq"}
        ]})).unwrap()).unwrap();
        let (status, body) = fixture.get(&format!(
            "/api/v1/jobs/job-1/attempts/{number}/log?stream=stderr&from=0&count=2"
        ));
        assert_eq!(status, 200);
        assert_eq!(body["lines"], serde_json::json!([text, "omitted"]));
    }
}

#[test]
fn local_http_serves_kept_and_expired_attempt_logs() {
    let fixture = Fixture::with_source(
        |coordinator| {
            coordinator.state.jobs.get_mut("job-1").unwrap().host = Some("fixture".into());
        },
        |root| {
            Arc::new(crate::http_attempt_log::LocalHistory::new(
                root.to_owned(),
                "fixture".into(),
                (&wrq_runner::RunnerConfig::default()).into(),
            ))
        },
    );
    crate::fixtures::long_log(fixture.root.path(), "Ended", 10).unwrap();
    let path = fixture.root.path().join("attempts/job-1/state.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    state["id"] = serde_json::json!("job-1");
    state["host"] = serde_json::json!("fixture");
    std::fs::write(path, serde_json::to_vec(&state).unwrap()).unwrap();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log?from=1&count=1");
    assert_eq!(status, 200);
    assert_eq!(body["lines"], serde_json::json!(["line 1"]));
    std::fs::create_dir_all(fixture.root.path().join("attempts/expired")).unwrap();
    std::fs::write(fixture.root.path().join("attempts/expired/job-1"), "").unwrap();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 410);
    assert_eq!(
        body["retention_age_s"],
        wrq_runner::RunnerConfig::default().retention_age.as_secs()
    );
}

struct TestHistory {
    root: std::path::PathBuf,
}

impl crate::http_attempt_log::HistoricalLogSource for TestHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Ok(crate::historical_cache::HistoricalLog {
            lease: None,
            path: self.root.join("attempts/job-1/state.json"),
            stale_as_of: None,
        })
    }
    fn retention(&self, _host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        Some(crate::historical_log::RetentionPolicy {
            retention_age_secs: 123,
            disk_floor_bytes: 0,
            log_cap_bytes: 100,
        })
    }
}

struct RemovedHistory(std::path::PathBuf);

impl crate::http_attempt_log::HistoricalLogSource for RemovedHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        let path = self.0.join("attempts/job-1/state.json");
        std::fs::remove_file(&path).map_err(|_| crate::historical_log::HistoricalLog::Missing)?;
        Ok(crate::historical_cache::HistoricalLog {
            lease: None,
            path,
            stale_as_of: None,
        })
    }

    fn retention(&self, _host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        None
    }
}

#[test]
fn selected_attempt_log_removed_before_open_is_unavailable() {
    let fixture = Fixture::with_source(|_| {}, |root| Arc::new(RemovedHistory(root.to_owned())));
    crate::fixtures::long_log(fixture.root.path(), "Ended", 10).unwrap();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 404);
    assert_eq!(body["error"], "missing or legacy");
}

#[test]
fn an_unconfigured_source_reports_not_yet_available() {
    let fixture = Fixture::new();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 503);
    assert_eq!(body["error"], "historical log source not yet available");
}

struct StaleHistory(std::path::PathBuf);
impl crate::http_attempt_log::HistoricalLogSource for StaleHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Ok(crate::historical_cache::HistoricalLog {
            lease: None,
            path: self.0.join("attempts/job-1/state.json"),
            stale_as_of: Some(42),
        })
    }
    fn retention(&self, host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        crate::http_attempt_log::HistoricalLogSource::retention(&ExpiredHistory, host)
    }
}

#[test]
fn a_stale_cached_log_is_served_with_stale_as_of() {
    let fixture = Fixture::with_source(|_| {}, |root| Arc::new(StaleHistory(root.to_owned())));
    crate::fixtures::long_log(fixture.root.path(), "Ended", 10).unwrap();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 200);
    assert_eq!(body["stale_as_of"], 42);
}

#[test]
fn an_unknown_attempt_number_is_404() {
    let fixture = Fixture::with_history();
    for number in [0, 3, 999] {
        let (status, body) = fixture.get(&format!("/api/v1/jobs/job-1/attempts/{number}/log"));
        assert_eq!(status, 404);
        assert_eq!(body["error"], "no such attempt");
    }
}

#[test]
fn search_and_raw_of_an_earlier_attempt_are_405() {
    let fixture = Fixture::with_history();
    for operation in ["search?q=needle", "raw"] {
        let (status, body) = fixture.get(&format!("/api/v1/jobs/job-1/attempts/1/log/{operation}"));
        assert_eq!(status, 405);
        assert_eq!(body["error"], "not available for an earlier attempt");
    }
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/attempts/3/log/search").0,
        404
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/attempts/1/other").0, 404);
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/attempts/2/log/search").0,
        404
    );
}

#[test]
fn the_current_attempt_route_is_unchanged() {
    let fixture = Fixture::new();
    crate::fixtures::long_log(fixture.root.path(), "Ended", 10).unwrap();
    let (status, body) = fixture.get("/api/v1/jobs/job-1/log?from=1&count=1");
    assert_eq!(status, 200);
    assert_eq!(body["lines"], serde_json::json!(["line 1"]));
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log/search?q=Needle").0, 200);
    assert_eq!(fixture.raw("GET", "/api/v1/jobs/job-1/log/raw").0, 200);
}

struct CacheErrorHistory(bool);
impl crate::http_attempt_log::HistoricalLogSource for CacheErrorHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Err(if self.0 {
            crate::historical_log::HistoricalLog::CacheBusy
        } else {
            crate::historical_log::HistoricalLog::CacheUnavailable
        })
    }
    fn retention(&self, _host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        None
    }
}

#[test]
fn cache_faults_do_not_claim_the_host_is_unreachable() {
    for (busy, error) in [
        (true, "historical log cache busy; retry"),
        (false, "historical log cache unavailable"),
    ] {
        let fixture = Fixture::with_source(|_| {}, |_| Arc::new(CacheErrorHistory(busy)));
        let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
        assert_eq!(status, 503);
        assert_eq!(body["error"], error);
    }
}

struct OfflineHistory;
impl crate::http_attempt_log::HistoricalLogSource for OfflineHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Err(crate::historical_log::HistoricalLog::Unreachable)
    }
    fn retention(&self, host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        crate::http_attempt_log::HistoricalLogSource::retention(&ExpiredHistory, host)
    }
}

#[test]
fn an_unreachable_host_without_cache_is_503() {
    let fixture = Fixture::with_source(|_| {}, |_| Arc::new(OfflineHistory));
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 503);
    assert_eq!(body["error"], "host unreachable");
}

struct MissingHistory;
impl crate::http_attempt_log::HistoricalLogSource for MissingHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Err(crate::historical_log::HistoricalLog::Missing)
    }
    fn retention(&self, host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        crate::http_attempt_log::HistoricalLogSource::retention(&ExpiredHistory, host)
    }
}

#[test]
fn a_missing_attempt_is_404_with_a_reason() {
    let fixture = Fixture::with_source(|_| {}, |_| Arc::new(MissingHistory));
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 404);
    assert_eq!(body["error"], "missing or legacy");
}

struct ExpiredHistory;
impl crate::http_attempt_log::HistoricalLogSource for ExpiredHistory {
    fn historical(
        &self,
        _job: &crate::Job,
        _number: u32,
    ) -> Result<crate::historical_cache::HistoricalLog, crate::historical_log::HistoricalLog> {
        Err(crate::historical_log::HistoricalLog::Expired)
    }
    fn retention(&self, _host: &str) -> Option<crate::historical_log::RetentionPolicy> {
        Some(crate::historical_log::RetentionPolicy {
            retention_age_secs: 123,
            disk_floor_bytes: 0,
            log_cap_bytes: 100,
        })
    }
}

#[test]
fn an_expired_attempt_is_410_with_the_retention_age() {
    let fixture = Fixture::with_source(|_| {}, |_| Arc::new(ExpiredHistory));
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log");
    assert_eq!(status, 410);
    assert_eq!(body["retention_age_s"], 123);
}

#[test]
fn historical_log_filters_keep_markers() {
    let fixture = Fixture::with_history();
    service_log(&fixture);
    let (status, body) = fixture.get("/api/v1/jobs/job-1/attempts/1/log?service=db&stream=stderr");
    assert_eq!(status, 200);
    assert_eq!(
        body["lines"],
        serde_json::json!(["LOG:  checkpoint starting", "wrq: note"])
    );
}

#[test]
fn a_kept_old_attempt_log_is_served_in_windows() {
    let fixture = Fixture::with_history();
    crate::fixtures::long_log(fixture.root.path(), "Ended", 10).unwrap();
    let (status, page) = fixture.get("/api/v1/jobs/job-1/attempts/1/log?from=1&count=2");
    assert_eq!(status, 200);
    assert_eq!(page["lines"], serde_json::json!(["line 1", "Needle 2"]));
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/attempts/1/log?from=bad").0,
        400
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/attempts/no/log").0, 404);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/attempts/1").0, 404);
    std::fs::remove_file(fixture.root.path().join("attempts/job-1/state.json")).unwrap();
    assert_eq!(fixture.get("/api/v1/jobs/job-1/attempts/1/log").0, 404);
}

#[test]
fn http_jobs_match_the_prototype_without_private_submission_data() {
    let fixture = Fixture::new();
    let (status, jobs) = fixture.get("/api/v1/jobs");
    assert_eq!(status, 200);
    assert_eq!(jobs[0]["id"], "job-1");
    assert_eq!(jobs[0]["state"], "queued");
    assert_eq!(jobs[0]["cpus"], 1);
    assert_eq!(jobs[0]["mem_gib"], 0.125);
    assert_eq!(jobs[0]["position"], 1);
    assert!(!jobs.to_string().contains("secret"));
    assert!(jobs[0].get("job_file").is_none());
    let (status, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    assert_eq!(detail["attempt_number"], 0);
    assert_eq!(
        detail.get("attempt_started_ms"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(detail["steps"], serde_json::json!([]));
    assert_eq!(detail["series"], serde_json::json!([]));
    assert_eq!(fixture.get("/api/v1/jobs/missing").0, 404);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log").1["total"], 0);
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/log/search?q=text").1["scanned"],
        0
    );
}

#[test]
fn reused_log_scan_preserves_records_and_errors() {
    let fixture = Fixture::new();
    log(&fixture, &[], true);
    let path = fixture.root.path().join("attempts/job-1/state.json");
    for (data, valid) in [
        (
            r#"{"phase":"Ended","next_log_sequence":5,"log":[{"sequence":1,"newline":true,"timestamp_ms":3,"service":"one","stream":"Stdout","text":"hello"},{"sequence":4,"newline":false,"timestamp_ms":8,"service":"two","stream":"Stderr","text":"escaped \\\"text\\\""}]}"#,
            true,
        ),
        (
            r#"{"phase":"Ended","log":[{"sequence":1,"newline":true,"timestamp_ms":3,"service":"one","stream":"Stdout"}]}"#,
            false,
        ),
        (
            r#"{"phase":"Ended","log":[{"sequence":1,"newline":true,"timestamp_ms":"bad","service":"one","stream":"Stdout","text":"hi"}]}"#,
            false,
        ),
        (
            r#"{"phase":"Ended","log":[{"sequence":1,"newline":true,"timestamp_ms":3,"service":"one","stream":"Stdout","text":"hi"},{"sequence":2,"newline":true,"timestamp_ms":4,"service":"two","stream":"Stdout"}]}"#,
            false,
        ),
    ] {
        std::fs::write(&path, data).unwrap();
        let mut old = Vec::new();
        let a = crate::http_logs::scan(
            crate::http_logs::LogSource::File(std::fs::File::open(&path).unwrap()),
            |i, line| {
                old.push((i, line));
                Ok(())
            },
        );
        let mut new = Vec::new();
        let b = crate::http_logs::scan_reusing(
            crate::http_logs::LogSource::File(std::fs::File::open(&path).unwrap()),
            |i, line| {
                new.push((i, line.clone()));
                Ok(())
            },
        );
        assert_eq!(a.is_ok(), valid);
        assert_eq!(b.is_ok(), valid);
        assert_eq!(old, new);
        if let (Ok(a), Ok(b)) = (a, b) {
            assert_eq!((a.total, a.ended), (4, true));
            assert_eq!((a.total, a.ended), (b.total, b.ended));
            assert_eq!(
                new.iter()
                    .map(|(_, line)| (line.sequence, line.stream, line.text.as_str(), line.newline))
                    .collect::<Vec<_>>(),
                [
                    (1, wrq_runner::Stream::Stdout, "hello", true),
                    (
                        3,
                        wrq_runner::Stream::Marker,
                        "wrq: output omitted by retention",
                        true
                    ),
                    (4, wrq_runner::Stream::Stderr, "escaped \\\"text\\\"", false),
                    (
                        5,
                        wrq_runner::Stream::Marker,
                        "wrq: output omitted by retention",
                        true
                    ),
                ]
            );
        }
    }
}

#[test]
fn http_windows_and_search_stream_a_long_log() {
    let fixture = Fixture::new();
    let text = "x".repeat(64);
    let needle = format!("Needle {text}");
    let get = |path: &str| {
        let (status, headers, body) =
            fixture.raw_with_headers("GET", path, "X-Wrq-Measure-Allocations: 1\r\n");
        assert_eq!(status, 200);
        let peak = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("X-Wrq-Peak-Live-Bytes"))
            .unwrap()
            .1
            .parse::<isize>()
            .unwrap();
        (
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            peak,
        )
    };
    let measure = |count: u64| {
        let lines: Vec<_> = (0..count)
            .map(|i| {
                let stream = if i % 2 == 0 { "Stdout" } else { "Stderr" };
                let line = if i % (count / 4) == 0 { &needle } else { &text };
                (i + 1, stream, line.as_str(), true)
            })
            .collect();
        log(&fixture, &lines, true);
        let (page, window_peak) = get(&format!(
            "/api/v1/jobs/job-1/log?from={}&count=20",
            count - 2
        ));
        assert_eq!(page["from"], count - 2);
        assert_eq!(page["count"], 2);
        assert_eq!(page["total"], count);
        assert_eq!(page["lines"], serde_json::json!([text, text]));
        assert_eq!(page["streams"], serde_json::json!(["stdout", "stderr"]));
        assert_eq!(page["sequences"], serde_json::json!([count - 1, count]));
        let (search, search_peak) = get("/api/v1/jobs/job-1/log/search?q=NEEDLE&limit=2");
        assert_eq!(search["matches"], serde_json::json!([0, count / 4]));
        assert_eq!(search["total_matches"], 4);
        assert_eq!(search["scanned"], count);
        (window_peak, search_peak)
    };
    let small = measure(16);
    let large = measure(1024);
    // Response sizes and line lengths stay nearly constant. Allow 16 KiB of
    // growth, less than 17 bytes per additional record, and bound fixed memory too.
    assert!(
        large.0 <= small.0 + 16 * 1024 && large.1 <= small.1 + 16 * 1024,
        "handler peak live bytes (window, search): {small:?} at 16 records, {large:?} at 1024"
    );
    assert!(
        large.0 < 512 * 1024 && large.1 < 512 * 1024,
        "handler peak live bytes: {large:?}"
    );
}

#[test]
fn http_log_windows_clamp_and_raw_download_crosses_the_chunk_boundary() {
    use std::fmt::Write as _;

    let fixture = Fixture::new();
    // One more than the maximum page; the raw body also exceeds a 16 KiB chunk.
    let lines = 2001;
    crate::fixtures::long_log(fixture.root.path(), "Ended", lines).unwrap();
    let (status, past_end) = fixture.get("/api/v1/jobs/job-1/log?from=999999&count=1");
    assert_eq!(status, 200);
    assert_eq!(past_end["from"], lines);
    assert_eq!(past_end["count"], 0);
    let (status, page) = fixture.get("/api/v1/jobs/job-1/log?count=999999");
    assert_eq!(status, 200);
    assert_eq!(page["count"], 2000);
    assert_eq!(page["total"], lines);

    let mut expected = String::new();
    for index in 0..lines {
        let prefix = if index % (lines / 5) == 0 {
            "Needle"
        } else {
            "line"
        };
        writeln!(expected, "{prefix} {index}").unwrap();
    }
    assert!(expected.len() > 16 * 1024);
    let (status, _, body) = fixture.raw("GET", "/api/v1/jobs/job-1/log/raw");
    assert_eq!(status, 200);
    assert_eq!(body, expected.as_bytes());
}

#[test]
fn http_retention_reconnect_expiration_and_bad_requests() {
    let fixture = Fixture::new();
    log(
        &fixture,
        &[(1, "Stdout", "head", true), (8, "Stderr", "tail", true)],
        true,
    );
    let (_, page) = fixture.get("/api/v1/jobs/job-1/log");
    assert_eq!(page["total"], 3);
    assert_eq!(
        page["streams"],
        serde_json::json!(["stdout", "marker", "stderr"])
    );
    let mut tail = connect(&fixture, "/api/v1/jobs/job-1/tail?after=2");
    let mut output = String::new();
    tail.read_to_string(&mut output).unwrap();
    assert!(output.contains("omitted by retention"));
    assert!(output.contains("\"reset\":true"));
    log(&fixture, &[(1, "Stdout", "head", true)], true);
    let path = fixture.root.path().join("attempts/job-1/state.json");
    let mut saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    saved["next_log_sequence"] = serde_json::json!(10);
    std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/log").1["sequences"],
        serde_json::json!([1, 10])
    );
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/log/raw?stream=other").0,
        400
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/tail?from=bad").0, 400);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log?count=-1").0, 400);
    assert_eq!(
        fixture.json("DELETE", "/api/v1/jobs/job-1/log/raw", "").0,
        405
    );
    std::fs::write(
        fixture.root.path().join("attempts/job-1/state.json"),
        "broken",
    )
    .unwrap();
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log").0, 500);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log/raw").0, 500);
    std::fs::write(fixture.root.path().join("attempts/job-1/state.json"), "[]").unwrap();
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log").0, 500);
    std::fs::write(fixture.root.path().join("attempts/job-1/state.json"), "{}").unwrap();
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log").0, 500);
    std::fs::remove_file(fixture.root.path().join("attempts/job-1/state.json")).unwrap();
    std::os::unix::fs::symlink(
        "state.json",
        fixture.root.path().join("attempts/job-1/state.json"),
    )
    .unwrap();
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log").0, 500);
    std::fs::remove_file(fixture.root.path().join("attempts/job-1/state.json")).unwrap();
    std::fs::create_dir_all(fixture.root.path().join("attempts/expired")).unwrap();
    std::fs::write(
        fixture.root.path().join("attempts/expired/job-1"),
        "expired",
    )
    .unwrap();
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log").0, 410);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log/raw").0, 410);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/tail").0, 410);
    assert_eq!(fixture.get("/api/v1/jobs/job-1").0, 200);
}

#[test]
fn http_details_show_steps_series_and_live_ledger() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.admit_all();
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_ms":1000, "ended_ms":null, "memory_limit":134_217_728,
            "usage":{"cpu_millis":500,"peak_cpu_millis":1000,"memory":67_108_864,"peak_memory":100_663_296}, "last_output_ms":2000,
            "steps":[{"timestamp_ms":1000,"depth":1,"name":"compile","status":"started"},{"timestamp_ms":3000,"depth":1,"name":"compile","status":"passed in 2s"}],
            "diagnostics":[],"series":[{"timestamp_ms":2000,"cpu_millis":500,"memory":67_108_864,"containers":{"db":{"anon_mib":1,"file_mib":2,"active_file_mib":1,"current_mib":4}}}]})).unwrap());
    });
    log(
        &fixture,
        &[
            (1, "Stdout", "[step 1 compile: started]", true),
            (2, "Stdout", "[step 1 compile: passed in 2s]", true),
        ],
        false,
    );
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(detail["steps"][0]["state"], "passed");
    assert_eq!(detail["steps"][0]["duration_s"], 2);
    assert_eq!(detail["steps"][0]["line"], 0);
    assert_eq!(
        detail["series"][0],
        serde_json::json!({"t":1,"cpu":0.5,"mem_gib":0.0625,"containers":{"db":{"anon_mib":1,"file_mib":2,"active_file_mib":1,"current_mib":4}}})
    );
    assert_eq!(detail["peak_mem_gib"], 0.09375);
    assert_eq!(detail["lines"], 2);
    let (_, ledger) = fixture.get("/api/v1/ledger");
    assert_eq!(
        ledger[0]["tests_pool"]["jobs"],
        serde_json::json!([{"id":"job-1","cpus":1}])
    );
    assert_eq!(ledger[0]["free_memory_mib"], 896);
}

#[test]
fn http_failed_control_commit_preserves_the_job() {
    let fixture = Fixture::new();
    rusqlite::Connection::open(fixture.root.path().join("state.sqlite")).unwrap().execute_batch("CREATE TRIGGER refuse_update BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT,'test fault'); END;").unwrap();
    assert_eq!(
        fixture
            .json("PATCH", "/api/v1/jobs/job-1/priority", "{\"priority\":99}")
            .0,
        500
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1").1["priority"], 100);
    assert_eq!(fixture.json("POST", "/api/v1/jobs/job-1/cancel", "").0, 500);
    assert_eq!(fixture.get("/api/v1/jobs/job-1").1["state"], "queued");
    let huge = format!("{{\"priority\":1{}}}", " ".repeat(1100));
    assert_eq!(
        fixture
            .json("PATCH", "/api/v1/jobs/job-1/priority", &huge)
            .0,
        413
    );
}

#[test]
fn http_hosts_show_idle_tla_cpus_when_general_cpus_are_full() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(
            wrq_core::HostConfig::parse(
                "[cpus]\ntla=[1]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
            )
            .unwrap(),
        );
        let mut request = Request::new("submit");
        let mut submission = crate::coordinator_tests::submission();
        submission.id = "job-2".into();
        request.submission = Some(submission);
        coordinator.handle(&request, 2000).unwrap();
        for admission in coordinator.state.ledger.admit_all() {
            let job = coordinator
                .state
                .jobs
                .get_mut(&admission.id.to_string())
                .unwrap();
            job.phase = wrq_runner::Phase::Running;
            job.cpu_ids = admission.cpus;
        }
    });
    let (_, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(
        hosts[0]["cpus"],
        serde_json::json!([
            {"id":1,"job":null,"borrowed":false}, {"id":0,"job":null,"borrowed":false}
        ])
    );
    assert_eq!(hosts[0]["tests_pool"]["used"], 1);
    assert_eq!(hosts[0]["free_cpus"], serde_json::json!([1]));
    assert_eq!(hosts[0]["free_memory_mib"], 896);
}

#[test]
fn http_burst_reuses_a_bounded_set_of_threads() {
    let fixture = Fixture::new();
    // A stalled body occupies one handler while fast requests continue.
    let mut stalled = TcpStream::connect(&fixture.address).unwrap();
    write!(stalled, "PATCH /api/v1/jobs/job-1/priority HTTP/1.1\r\nHost: fixture\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{{\r\n").unwrap();
    for _ in 0..40 {
        assert_eq!(fixture.get("/api/v1/status").0, 200);
    }
    std::thread::scope(|scope| {
        for _ in 0..16 {
            let address = &fixture.address;
            scope.spawn(move || assert_eq!(request(address, "GET", "/api/v1/status", "").0, 200));
        }
    });
    let count = fixture.handler_ids.lock().unwrap().len();
    eprintln!("{count} handler threads for the burst");
    assert!(count <= 32, "{count} handler threads for the burst");
    drop(stalled);
}

#[test]
fn http_bounds_concurrent_tails_and_shuts_them_down() {
    let fixture = Fixture::new();
    let tails: Vec<_> = (0..32)
        .map(|_| connect(&fixture, "/api/v1/jobs/job-1/tail"))
        .collect();
    assert_eq!(fixture.get("/api/v1/jobs").0, 503);
    drop(fixture);
    drop(tails);
}

#[test]
fn http_pipelined_overload_keeps_coordinator_commands_available() {
    let fixture = Fixture::new();
    log(&fixture, &[(1, "Stdout", "running", true)], false);
    let mut first = connect_http(&fixture, "/api/v1/jobs/job-1/tail", "1.1");
    let tails: Vec<_> = (0..31)
        .map(|_| connect(&fixture, "/api/v1/jobs/job-1/tail"))
        .collect();
    write!(first.get_mut(), "GET /api/v1/config HTTP/1.1\r\nHost: fixture\r\n\r\nGET /api/v1/config HTTP/1.1\r\nHost: fixture\r\n\r\n").unwrap();
    let result = (0..100).try_for_each(|_| {
        fixture
            .call(Request::new("ls"))
            .map(|reply| assert_eq!(reply.jobs.len(), 1))
    });
    let (stopped, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        drop(fixture);
        let _sent = stopped.send(());
    });
    let shutdown = receive.recv_timeout(Duration::from_secs(1));
    // Release the sequential writer even on failure, so fixture shutdown is bounded.
    drop(first);
    drop(tails);
    result.expect("pipelined overload blocked coordinator commands");
    shutdown.expect("pipelined overload blocked coordinator shutdown");
}

#[test]
fn http_preflight_matches_the_prototype_lan_access() {
    let fixture = Fixture::new();
    let mut socket = TcpStream::connect(&fixture.address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        socket,
        "OPTIONS /api/v1/jobs/job-1/priority HTTP/1.0\r\nHost: fixture\r\n\r\n"
    )
    .unwrap();
    let mut output = String::new();
    socket.read_to_string(&mut output).unwrap();
    assert!(output.starts_with("HTTP/1.0 204"));
    assert!(output
        .to_ascii_lowercase()
        .contains("access-control-allow-origin: *"));
    assert!(output.contains("GET, POST, PATCH, OPTIONS"));
}

#[test]
fn http_shutdown_does_not_wait_for_an_incomplete_control_body() {
    let fixture = Fixture::new();
    let mut socket = TcpStream::connect(&fixture.address).unwrap();
    write!(socket, "PATCH /api/v1/jobs/job-1/priority HTTP/1.1\r\nHost: fixture\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{{\r\n").unwrap();
    // A completed read request proves the listener has accepted the earlier control request.
    assert_eq!(fixture.get("/api/v1/jobs").0, 200);
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(fixture);
        send.send(()).unwrap();
    });
    receive.recv_timeout(Duration::from_secs(1)).unwrap();
    drop(socket);
}

#[test]
fn http_observed_series_is_bounded_and_survives_reopening() {
    let fixture = Fixture::with_state(|coordinator| {
        let attempt: wrq_runner::Attempt = serde_json::from_value(serde_json::json!({
            "id":"job-1","host":"fixture","project_name":"fixture-job-1","tree":".","compose":"compose.yml","service":"job",
            "source_project":"test","source_worktree":"/a","cpu_ids":[0],"memory_limit":134_217_728,
            "phase":"Running","outcome":null,"started_ms":1000,"ended_ms":null,"timeout_ms":5000,"boot_id":"test",
            "outputs":[],"stop_reason":null,"cleaned":false,
            "usage":{"cpu_millis":500,"cpu_sampled_at_ms":2000,"peak_cpu_millis":1000,"memory":67_108_864,"peak_memory":100_663_296},
            "last_output_ms":2000,"steps":[],"diagnostics":[],"log":[],"omitted":0,"seen":{}
        })).unwrap();
        let mut status = crate::AttemptStatus::from(&attempt);
        status.series = (0..120)
            .map(|index| crate::ResourceSample {
                containers: std::collections::BTreeMap::new(),
                timestamp_ms: index,
                cpu_millis: 0,
                memory: 0,
            })
            .collect();
        coordinator.state.jobs.get_mut("job-1").unwrap().attempt = Some(status);
        coordinator
            .observed("job-1", Ok(attempt.clone()), false)
            .unwrap();
        coordinator.observed("job-1", Ok(attempt), false).unwrap();
        // Reopen through the same storage boundary used on service startup.
        *coordinator = Coordinator::open(
            SqliteStore::open(&coordinator.root.join("state.sqlite")).unwrap(),
            coordinator.root.clone(),
            coordinator.state.ledger.config().clone(),
            120_000,
        )
        .unwrap();
    });
    let (_, detail) = fixture.get("/api/v1/jobs/job-1");
    let series = detail["series"].as_array().unwrap();
    assert_eq!(series.len(), 120);
    assert_eq!(series.last().unwrap()["cpu"], 0.5);
    assert_eq!(series.last().unwrap()["mem_gib"], 0.0625);
}

#[test]
fn http_outcomes_and_stopping_are_public() {
    use wrq_runner::{Outcome, Phase};
    let cases = [
        ("job-1", Some(Outcome::Passed), "outcome", "passed"),
        ("job-2", Some(Outcome::Failed(23)), "outcome", "failed"),
        ("job-3", Some(Outcome::Oom), "outcome", "oom"),
        ("job-4", Some(Outcome::Timeout), "outcome", "timeout"),
        ("job-5", Some(Outcome::Cancelled), "outcome", "cancelled"),
        (
            "job-6",
            Some(Outcome::Error("host lost".into())),
            "outcome",
            "error",
        ),
        ("job-7", None, "state", "stopping"),
    ];
    // These are HTTP representations, not persistence cases. Publish them together
    // so they share one ledger and listener rather than starting a fixture per case.
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let store = SqliteStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut coordinator = Coordinator::open(store, root.path().into(), config, 120_000).unwrap();
    let mut paths = Vec::new();
    for (id, outcome, _, _) in &cases {
        let submission = crate::fixtures::container_submission(id).unwrap();
        crate::fixtures::submit(&mut coordinator, submission, 1000).unwrap();
        let job = coordinator.state.jobs.get_mut(*id).unwrap();
        job.phase = if outcome.is_some() {
            Phase::Ended
        } else {
            Phase::Stopping
        };
        job.outcome.clone_from(outcome);
        paths.push(format!("/api/v1/jobs/{id}"));
    }
    let replies = get_while_serving(&mut coordinator, root.path(), paths);
    assert_eq!(replies.len(), cases.len());
    for ((status, detail), (id, _, field, expected)) in replies.into_iter().zip(cases) {
        assert_eq!(status, 200, "{id}: {detail}");
        assert_eq!(detail[field], expected, "{id}: {detail}");
    }
}

#[test]
fn http_error_outcome_exposes_its_reason() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Error(
            "cannot read container logs: HTTP/1.0 404 Not Found".into(),
        ));
    });
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1").1["note"],
        "cannot read container logs: HTTP/1.0 404 Not Found"
    );
}

#[test]
fn http_error_outcome_keeps_cleanup_fault() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let store = SqliteStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut coordinator = Coordinator::open(store, root.path().into(), config, 120_000).unwrap();
    let cleanup_fault = "attempt cleanup is not complete";
    for id in ["job-1", "job-2"] {
        let submission = crate::fixtures::container_submission(id).unwrap();
        crate::fixtures::submit(&mut coordinator, submission, 1000).unwrap();
        coordinator.state.jobs.get_mut(id).unwrap().fault = Some(cleanup_fault.into());
    }
    let ended = coordinator.state.jobs.get_mut("job-1").unwrap();
    ended.phase = wrq_runner::Phase::Ended;
    ended.outcome = Some(wrq_runner::Outcome::Error("log read failed".into()));

    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let wake = http.take_wake();
    let address = http.address();
    let client = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(2))
        .build();
    let get = |id: &str| -> serde_json::Value {
        let response = client
            .get(&format!("http://{address}/api/v1/jobs/{id}"))
            .call()
            .unwrap();
        assert_eq!(response.status(), 200);
        serde_json::from_reader(response.into_reader()).unwrap()
    };

    // Queued detail uses the published snapshot; ended detail requests a coordinator operation.
    assert_eq!(get("job-2")["note"], cleanup_fault);
    let detail = std::thread::scope(|scope| {
        let request = scope.spawn(|| get("job-1"));
        wake.recv_timeout(Duration::from_secs(2)).unwrap();
        http.poll_bounded(&mut coordinator).unwrap();
        request.join().unwrap()
    });
    assert_eq!(
        detail["note"],
        "log read failed; attempt cleanup is not complete"
    );
}

#[test]
fn http_passed_job_exposes_log_capture_diagnostic() {
    let fixture = Fixture::with_state(|coordinator| {
        let attempt: crate::AttemptStatus = serde_json::from_value(serde_json::json!({
            "host":"fixture", "started_ms":1000, "ended_ms":2000, "memory_limit":123,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_ms":null,"steps":[],"diagnostics":["log capture failed: HTTP 404 (container abc)"]
        })).unwrap();
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
        job.attempt = Some(attempt);
    });
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1").1["note"],
        "log capture failed: HTTP 404 (container abc)"
    );
}

#[test]
fn keyed_ended_detail_and_logs_match_the_pending_legacy_record() {
    use crate::Store as _;

    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Failed(3));
        job.ended_ms = Some(4321);
        job.attempt_number = 1;
        job.attempts.push(wrq_runner::AttemptEnd {
            attempt: 0,
            exit_code: Some(124),
            signal: wrq_runner::Signal::None,
            oom_killed: false,
            error: None,
            reason: wrq_runner::EndReason::Exited,
            ran_s: 1,
            started_at: None,
            ended_at: None,
            waited_s: None,
        });
        coordinator.store.save(&coordinator.state).unwrap();
    });
    write_log(
        &fixture.root.path().join("attempts/job-1-1"),
        &[(1, "Stdout", "kept output", true)],
        true,
    );
    let db = rusqlite::Connection::open(fixture.root.path().join("state.sqlite")).unwrap();
    let pending: bool = db
        .query_row(
            "SELECT kind IS NULL FROM ended_jobs WHERE id='job-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(pending);
    // Make an unchanged copy of the in-memory job the current record, then drop it to force SQL.
    fixture.configure(|coordinator| {
        let _current = coordinator.state.jobs.get_mut("job-1").unwrap();
    });
    let (status, mut legacy) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    let legacy_log = fixture.get("/api/v1/jobs/job-1/log");
    assert_eq!(legacy_log.0, 200);

    fixture.configure(|coordinator| {
        assert!(coordinator.state.jobs.remove("job-1").is_some());
        coordinator.revision += 1;
    });
    let (status, mut keyed) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200, "ended job is present only in the SQLite table");
    let detail: old_job_detail_tests::OldJobDetail = serde_json::from_value(keyed.clone()).unwrap();
    assert_eq!(detail.exit_code, Some(3));
    assert_eq!(detail.ended_ms, Some(4321));
    assert_eq!(detail.pool_mode, None);
    assert_eq!(detail.attempts.len(), 1);
    assert_eq!(serde_json::to_value(detail).unwrap(), keyed);
    for value in [&mut legacy, &mut keyed] {
        value.as_object_mut().unwrap().remove("queued_s_ago");
    }
    assert_eq!(keyed, legacy);
    assert_eq!(fixture.get("/api/v1/jobs/job-1/log"), legacy_log);
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/attempts/1/log/search").0,
        405
    );
    assert_eq!(fixture.get("/api/v1/jobs/job-1/hold").0, 405);
    assert_eq!(fixture.get("/api/v1/jobs/missing/hold").0, 404);
    assert_eq!(fixture.get("/api/v1/jobs/missing").0, 404);
    db.execute("INSERT INTO ended_jobs(id,json) VALUES('broken','{}')", [])
        .unwrap();
    assert_eq!(fixture.get("/api/v1/jobs/broken").0, 500);
}

#[test]
fn ended_http_lists_include_pending_rows_from_the_ledger() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Failed(3));
        job.ended_ms = Some(4321);
        let mut queued = job.clone();
        queued.phase = wrq_runner::Phase::Queued;
        queued.outcome = None;
        queued.ended_ms = None;
        for id in ["a-active", "z-active"] {
            queued.id = id.into();
            coordinator.state.jobs.insert(id.into(), queued.clone());
        }
        coordinator.save_now(4321, "end list fixture").unwrap();
    });
    let client = "/api/v1/client/ls";
    let (status, before) = fixture.get(client);
    assert_eq!(status, 200);
    let ids: Vec<_> = before["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|job| job["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["a-active", "z-active", "job-1"]);

    // Discard the in-memory copy without saving; the pending row remains in SQLite.
    fixture.configure(|coordinator| {
        coordinator.state.jobs.remove("job-1").unwrap();
    });
    let (status, after) = fixture.get(client);
    assert_eq!(status, 200);
    assert_eq!(after["jobs"], before["jobs"]);
}

#[test]
fn http_stopping_job_says_how_long_it_has_been_stopping() {
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        coordinator.cancel("job-1", 5000).unwrap();
        // A second cancel keeps the first one's time.
        coordinator.cancel("job-1", 9000).unwrap();
        assert_eq!(coordinator.state.jobs["job-1"].stopping_ms, Some(5000));
        coordinator.state.jobs.get_mut("job-1").unwrap().stopping_ms =
            Some(crate::service::now().saturating_sub(93_000));
    });
    let stopping_s = fixture.get("/api/v1/jobs/job-1").1["stopping_s"]
        .as_u64()
        .unwrap();
    assert!((93..100).contains(&stopping_s), "{stopping_s}");
    let fixture = Fixture::with_state(|_| {});
    assert!(fixture.get("/api/v1/jobs/job-1").1["stopping_s"].is_null());
}

/// A fixture with `job-1` (a container job) and a model job; the model job runs when `running`.
fn model_fixture(running: bool) -> (Fixture, String) {
    fixture_with_model(running, crate::coordinator_tests::tla_submission())
}

fn fixture_with_model(running: bool, submission: crate::Submission) -> (Fixture, String) {
    let id = submission.id.clone();
    let started = id.clone();
    let fixture = Fixture::with_state(move |coordinator| {
        coordinator.state.ledger.reload(
            wrq_core::HostConfig::parse("[cpus]\ntla=[2,3,4,5]\ngeneral=[0,1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap(),
        );
        let mut submit = Request::new("submit");
        submit.submission = Some(submission);
        coordinator.handle(&submit, 1).unwrap();
        if running {
            coordinator
                .state
                .ledger
                .withdraw(&wrq_core::JobId::new("job-1"));
            coordinator.state.ledger.admit_all();
            coordinator.state.jobs.get_mut(&started).unwrap().phase = wrq_runner::Phase::Running;
        }
    });
    (fixture, id)
}

#[test]
fn http_tla_job_detail_round_trips_the_generated_contract() {
    let mut submission = crate::coordinator_tests::tla_submission();
    submission.job_file = submission.job_file.replace(
        "['Spec.cfg']",
        "['Other.cfg', {name='Spec.cfg',autosymmetry=false}]",
    );
    let (fixture, id) = fixture_with_model(true, submission);
    let (status, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(status, 200);
    let typed: wrq_api::types::JobDetail = serde_json::from_value(detail.clone()).unwrap();
    assert_eq!(typed.tla.as_ref().unwrap().autosymmetry, Some(false));
    assert_eq!(serde_json::to_value(typed).unwrap(), detail);
    let old: old_job_detail_tests::OldJobDetail = serde_json::from_value(detail.clone()).unwrap();
    let mut old_wire = detail;
    old_wire
        .as_object_mut()
        .unwrap()
        .remove("cpu_reading_reason");
    old_wire["tla"]
        .as_object_mut()
        .unwrap()
        .remove("autosymmetry");
    assert_eq!(serde_json::to_value(old).unwrap(), old_wire);
}

/// The fields of a job record that a control can change.
fn controlled(fixture: &Fixture, id: &str) -> serde_json::Value {
    let job = fixture.get(&format!("/api/v1/jobs/{id}")).1;
    serde_json::json!([
        job["state"],
        job["hold"],
        job["pause_requested"],
        job["position"]
    ])
}

#[test]
fn the_http_controls_call_the_same_operations_as_the_cli() {
    // Two fixtures: the page's endpoints drive one, the CLI's requests drive the other.
    let (page, id) = model_fixture(false);
    let (cli, _) = model_fixture(false);
    let mut hold = Request::new("hold");
    hold.id = Some(id.clone());
    hold.reason = Some("nightly build".into());
    cli.call(hold).unwrap();
    let (status, record) = page.json(
        "POST",
        &format!("/api/v1/jobs/{id}/hold"),
        "{\"reason\":\"nightly build\"}",
    );
    assert_eq!(status, 200);
    assert_eq!(record["state"], "held");
    assert_eq!(record["hold"], "nightly build");
    assert_eq!(controlled(&page, &id), controlled(&cli, &id));
    let mut release = Request::new("release");
    release.id = Some(id.clone());
    cli.call(release).unwrap();
    assert_eq!(
        page.json("POST", &format!("/api/v1/jobs/{id}/release"), "")
            .0,
        200
    );
    assert_eq!(controlled(&page, &id), controlled(&cli, &id));
    assert_eq!(controlled(&page, &id)[0], "queued");

    let (page, id) = model_fixture(true);
    let (cli, _) = model_fixture(true);
    for verb in ["pause", "freeze", "unfreeze"] {
        let mut request = Request::new(verb);
        request.id = Some(id.clone());
        cli.call(request).unwrap();
        let (status, record) = page.json("POST", &format!("/api/v1/jobs/{id}/{verb}"), "");
        assert_eq!(status, 200, "{verb}: {record}");
        assert_eq!(controlled(&page, &id), controlled(&cli, &id), "{verb}");
    }
    assert_eq!(
        page.get(&format!("/api/v1/jobs/{id}")).1["pause_requested"],
        true
    );
    // A frozen job reports it; so does the CLI's record of it.
    assert_eq!(
        page.json("POST", &format!("/api/v1/jobs/{id}/freeze"), "")
            .1["state"],
        "frozen"
    );
}

#[test]
fn http_controls_refuse_a_container_job_and_bad_input_explicitly() {
    let (fixture, id) = model_fixture(false);
    for verb in ["pause", "freeze", "unfreeze", "hold", "release", "resume"] {
        let (status, body) = fixture.json("POST", &format!("/api/v1/jobs/job-1/{verb}"), "");
        assert_eq!(status, 409, "{verb}");
        assert!(body["error"].as_str().unwrap().contains(verb), "{body}");
        assert_eq!(fixture.get("/api/v1/jobs/job-1").1["state"], "queued");
    }
    let cases = [
        ("GET", "hold", "", 405),
        ("POST", "log", "", 405),
        ("PATCH", "freeze", "", 405),
        ("POST", "hold", "{\"why\":1}", 400),
        ("POST", "resume", "{\"size\":\"huge\"}", 400),
        // A queued model job is neither frozen nor paused.
        ("POST", "unfreeze", "", 409),
        ("POST", "pause", "", 409),
        ("POST", "resume", "{\"timeout_secs\":60}", 409),
    ];
    for (method, verb, body, expected) in cases {
        assert_eq!(
            fixture
                .json(method, &format!("/api/v1/jobs/{id}/{verb}"), body)
                .0,
            expected,
            "{method} {verb} {body}"
        );
    }
    assert_eq!(fixture.json("POST", "/api/v1/jobs/missing/hold", "").0, 404);
    assert_eq!(controlled(&fixture, &id)[0], "queued");
}

#[test]
fn http_resume_takes_the_overrides_of_wrq_tla_resume_in_its_body() {
    let id = crate::coordinator_tests::tla_submission().id;
    let paused = id.clone();
    let fixture = Fixture::with_state(move |coordinator| {
        coordinator.state.ledger.reload(
            wrq_core::HostConfig::parse("[cpus]\ntla=[2,3,4,5,6,7,8,9]\ngeneral=[0,1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap(),
        );
        let mut submit = Request::new("submit");
        submit.submission = Some(crate::coordinator_tests::tla_submission());
        coordinator.handle(&submit, 1).unwrap();
        coordinator
            .state
            .ledger
            .withdraw(&wrq_core::JobId::new(&paused));
        std::fs::create_dir_all(coordinator.root.join("attempts/checkpoints").join(&paused))
            .unwrap();
        let job = coordinator.state.jobs.get_mut(&paused).unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused("paused on request".into()));
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: paused.clone(),
            recovery: wrq_runner::Recovery {
                cpus: 4,
                fingerprint: None,
            },
        });
    });
    let (status, resumed) = fixture.json(
        "POST",
        &format!("/api/v1/jobs/{id}/resume"),
        "{\"size\":\"medium\",\"timeout_secs\":7200,\"memory_mib\":2048}",
    );
    assert_eq!(status, 200, "{resumed}");
    assert_eq!(resumed["state"], "queued");
    assert_eq!(resumed["size"], "medium");
    assert_eq!(resumed["attempt_number"], 1);
    // A second resume is refused: the job is queued again.
    assert_eq!(
        fixture
            .json("POST", &format!("/api/v1/jobs/{id}/resume"), "")
            .0,
        409
    );
}

#[test]
fn run_history_contract_matches_http_answers() {
    use crate::history_query_tests::hashed;
    use crate::Store;
    let fixture = Fixture::with_state(|coordinator| {
        for (id, outcome) in [
            ("a", wrq_runner::Outcome::Passed),
            ("b", wrq_runner::Outcome::Failed(7)),
            (
                "c",
                wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
                    wrq_runner::PauseKind::Requested,
                    "requested",
                )),
            ),
            ("d", wrq_runner::Outcome::Error("host lost".into())),
        ] {
            let mut entry = hashed(id, 100, "tlx", "spec", "c1");
            entry.outcome = outcome;
            coordinator.store.record_run(&entry, &[]).unwrap();
        }
    });
    for suffix in ["", "&outcome=passed", "&spec=other&comparable=true"] {
        let path =
            format!("/api/v1/history/runs?project=p&job=model&configuration=Spec.cfg{suffix}");
        let (status, value) = fixture.get(&path);
        assert_eq!(status, 200);
        if suffix.is_empty() {
            assert_eq!(value["runs"].as_array().unwrap().len(), 4);
        }
        let typed: wrq_api::types::RunList = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value, "{suffix}");
    }
    for query in [
        "job=model&configuration=x",
        "project=p&configuration=x",
        "project=p&job=model",
    ] {
        let (status, value) = fixture.get(&format!("/api/v1/history/runs?{query}"));
        assert_eq!(status, 400);
        let typed: wrq_api::types::ErrorBody = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value);
    }
}

#[test]
fn http_history_lists_a_keys_runs_with_filters_and_fetches_a_series() {
    use crate::history_query_tests::hashed;
    use crate::Store;
    let fixture = Fixture::with_state(|coordinator| {
        let mut partial = hashed("b", 200, "tlc", "spec", "c1");
        (partial.outcome, partial.complete) = (wrq_runner::Outcome::Timeout, false);
        for entry in [
            hashed("a", 100, "tlx", "spec", "c1"),
            partial,
            hashed("c", 300, "tlx", "edited", "c1"),
        ] {
            let series = [crate::store_tests::level(2)];
            coordinator.store.record_run(&entry, &series).unwrap();
        }
    });
    let key = "project=p&job=model&configuration=Spec.cfg";
    let names = |path: &str| -> Vec<String> {
        let (status, list) = fixture.get(path);
        assert_eq!(status, 200, "{list}");
        list["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|run| format!("{}:{}", run["run"], run["comparable"]))
            .collect()
    };
    let (_, list) = fixture.get(&format!("/api/v1/history/runs?{key}"));
    assert_eq!(list["key"]["configuration"], "Spec.cfg");
    assert_eq!(list["reference"]["spec_hash"], "edited");
    assert_eq!(list["runs"][0]["engine"], "tlx");
    assert_eq!(
        names(&format!("/api/v1/history/runs?{key}&spec=spec")),
        ["\"c\":false", "\"b\":true", "\"a\":true"]
    );
    assert_eq!(
        names(&format!(
            "/api/v1/history/runs?{key}&spec=spec&comparable=false"
        )),
        ["\"c\":false"]
    );
    assert_eq!(
        names(&format!(
            "/api/v1/history/runs?{key}&complete=false&engine=tlc&outcome=timeout"
        )),
        ["\"b\":false"]
    );
    assert_eq!(
        names("/api/v1/history/runs?project=p&job=model&configuration=Nope.cfg"),
        [] as [&str; 0]
    );
    // The series comes on demand and not with the list.
    assert!(list["runs"][0].get("series").is_none());
    let (status, series) = fixture.get("/api/v1/history/runs/a/series");
    assert_eq!(status, 200);
    assert_eq!(series["run"], "a");
    assert_eq!(series["series"][0]["to_depth"], 2);
    // Bad requests are refused explicitly.
    assert_eq!(fixture.get("/api/v1/history/runs/nobody/series").0, 404);
    assert_eq!(
        fixture
            .get("/api/v1/history/runs?job=model&configuration=x")
            .0,
        400
    );
    assert_eq!(
        fixture
            .get(&format!("/api/v1/history/runs?{key}&complete=maybe"))
            .0,
        400
    );
    assert_eq!(
        fixture
            .get(&format!("/api/v1/history/runs?{key}&comparable=1"))
            .0,
        400
    );
    assert_eq!(fixture.json("POST", "/api/v1/history/runs", "").0, 405);
    assert_eq!(
        fixture.json("POST", "/api/v1/history/runs/a/series", "").0,
        405
    );
    // The existing ended-jobs list keeps its route.
    assert_eq!(
        fixture.get("/api/v1/history").1,
        serde_json::json!({"total":0, "jobs":[]})
    );
}

#[test]
fn http_pool_config_lists_every_host_beside_the_history_disk() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.pool = Some(crate::pool_config_tests::pool(&[
            "linux/amd64",
            "linux/arm64",
        ]));
    });
    let (status, config) = fixture.get("/api/v1/config");
    assert_eq!(status, 200);
    let hosts = config["hosts"].as_array().unwrap();
    assert_eq!(hosts.len(), 2);
    assert_eq!(hosts[0]["platform"], "linux/amd64");
    assert_eq!(hosts[1]["platform"], "linux/arm64");
    assert!(config.get("volume_margin").is_some());
    assert_eq!(config["history"]["runs"], 0);
    assert!(config.get("config").is_none());
}

#[test]
fn http_pool_hosts_lists_every_host_of_the_pool() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.pool = Some(crate::pool_config_tests::pool(&[
            "linux/amd64",
            "linux/arm64",
        ]));
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    let hosts = hosts.as_array().unwrap();
    assert_eq!(hosts.len(), 2);
    assert_eq!(hosts[0]["host"], "0");
    assert_eq!(hosts[1]["host"], "1");
}

#[test]
fn http_pool_hosts_say_whether_a_host_is_up_silent_or_down() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
        for time in [0, 31_000] {
            pool.contact("0", wrq_core::HostEvent::Tick, time);
        }
        coordinator.state.pool = Some(pool);
    });
    let (_, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(hosts[0]["state"], "silent");
    assert_eq!(hosts[1]["state"], "up");
}

#[test]
fn the_http_queue_hold_is_the_cli_s_queue_hold() {
    let fixture = Fixture::new();
    let (status, held) = fixture.json("POST", "/api/v1/queue/hold", "{\"reason\":\"deploying\"}");
    assert_eq!(status, 200, "{held}");
    assert_eq!(held["queue_hold"]["reason"], "deploying");
    assert!(held["queue_hold"]["since_ms"].as_u64().unwrap() > 0);
    // The CLI's verbs see the same hold, and release it.
    let listed = fixture.call(Request::new("ls")).unwrap();
    assert_eq!(
        listed.queue_hold.map(|hold| hold.reason),
        Some("deploying".into())
    );
    let (status, free) = fixture.json("POST", "/api/v1/queue/release", "");
    assert_eq!(
        (status, &free["queue_hold"]),
        (200, &serde_json::Value::Null)
    );
    assert!(fixture
        .call(Request::new("ls"))
        .unwrap()
        .queue_hold
        .is_none());
    // A hold without a body has an empty reason.
    let (_, bare) = fixture.json("POST", "/api/v1/queue/hold", "");
    assert_eq!(bare["queue_hold"]["reason"], "");
    for (method, path, body, expected) in [
        ("GET", "/api/v1/queue/hold", "", 405),
        ("PATCH", "/api/v1/queue/release", "", 405),
        ("POST", "/api/v1/queue/pause", "", 404),
        ("POST", "/api/v1/queue/hold", "{\"why\":1}", 400),
    ] {
        assert_eq!(
            fixture.json(method, path, body).0,
            expected,
            "{method} {path}"
        );
    }
}

/// The job list shows the lines an ended job counted when it ended and opens no attempt file for
/// them; the job's own page still counts the file.
#[test]
fn the_job_list_shows_counted_lines_and_the_job_page_counts_the_file() {
    let fixture = Fixture::with_state(|coordinator| {
        crate::fixtures::long_log(&coordinator.root, "Ended", 50).unwrap();
        let mut status =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after("job-1", 0, &[]));
        status.log_lines = Some(3);
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.attempt = Some(status);
    });
    let (_, list) = fixture.get("/api/v1/jobs");
    assert_eq!(list[0]["lines"], 3);
    let (_, page) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(page["lines"], 50);
}

#[test]
fn generated_ui_adapter_handles_all_ui_routes() {
    use axum::body::Body;
    use axum::http::{header, Method, StatusCode};

    assert!(crate::web::http_ui_adapter::handles_ui_path(
        "/api/v1/status"
    ));
    assert!(crate::web::http_ui_adapter::handles_ui_path(
        "/api/v1/jobs/j1/cancel"
    ));
    assert!(!crate::web::http_ui_adapter::handles_ui_path(
        "/api/v1/jobs"
    ));
    assert!(!crate::web::http_ui_adapter::handles_ui_path(
        "/api/v1/jobs//cancel"
    ));
    assert!(!crate::web::http_ui_adapter::handles_ui_path(
        "/api/v1/jobs/j1/unknown"
    ));

    let fixture = Fixture::with_state(|coordinator| {
        crate::fixtures::long_log(&coordinator.root, "Queued", 10).unwrap();
        let mut running = coordinator.state.jobs.get("job-1").unwrap().clone();
        running.id = "job-run".into();
        running.phase = wrq_runner::Phase::Running;
        coordinator.state.jobs.insert("job-run".into(), running);
        let queued = coordinator.state.jobs.get_mut("job-1").unwrap();
        queued.phase = wrq_runner::Phase::Queued;
    });
    let adapter = crate::http_adapter::Adapter::new(Arc::clone(&fixture.replay_context)).unwrap();

    let call = |method: Method, uri: &str, body: &str| -> (StatusCode, String) {
        let mut builder = axum::http::Request::builder().method(method).uri(uri);
        if !body.is_empty() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        let req = builder.body(Body::from(body.to_owned())).unwrap();
        wrq_runner::io_runtime().block_on(async {
            let resp = adapter
                .respond_axum(req, None, std::time::Instant::now())
                .await;
            let status = resp.status();
            let bytes = axum::body::to_bytes(resp.into_body(), 65_536)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        })
    };

    assert_eq!(call(Method::GET, "/api/v1/status", "").0, StatusCode::OK);
    assert_eq!(
        call(Method::POST, "/api/v1/status", "").0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(call(Method::GET, "/api/v1/queue", "").0, StatusCode::OK);
    assert_eq!(
        call(Method::POST, "/api/v1/queue/hold", r#"{"reason":"maint"}"#).0,
        StatusCode::OK
    );
    assert_eq!(
        call(Method::POST, "/api/v1/queue/release", "").0,
        StatusCode::OK
    );
    assert_eq!(
        call(Method::POST, "/api/v1/jobs/missing/cancel", "").0,
        StatusCode::NOT_FOUND
    );
    assert_ne!(
        call(
            Method::PATCH,
            "/api/v1/jobs/job-run/priority",
            r#"{"priority":5}"#
        )
        .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            Method::PATCH,
            "/api/v1/jobs/job-1/priority",
            r#"{"priority":5}"#
        )
        .0,
        StatusCode::OK
    );
    let _ = call(Method::POST, "/api/v1/jobs/job-1/hold", r#"{"reason":"w"}"#);
    let _ = call(Method::POST, "/api/v1/jobs/job-1/release", "");
    let _ = call(Method::POST, "/api/v1/jobs/job-1/pause", "");
    let _ = call(
        Method::POST,
        "/api/v1/jobs/job-1/resume",
        r#"{"size":"small"}"#,
    );
    let _ = call(
        Method::POST,
        "/api/v1/jobs/job-1/resume",
        r#"{"size":"medium"}"#,
    );
    let _ = call(
        Method::POST,
        "/api/v1/jobs/job-1/resume",
        r#"{"size":"big"}"#,
    );
    let _ = call(
        Method::POST,
        "/api/v1/jobs/job-1/resume",
        r#"{"size":"huge"}"#,
    );
    let _ = call(Method::POST, "/api/v1/jobs/job-1/resume", r#"{}"#);
    let _ = call(Method::POST, "/api/v1/jobs/job-1/freeze", "");
    let _ = call(Method::POST, "/api/v1/jobs/job-1/unfreeze", "");
    let _ = call(Method::POST, "/api/v1/jobs/job-1/cancel", "");
}

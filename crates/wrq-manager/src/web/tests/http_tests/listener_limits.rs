// r[verify api.job-detail]
#[test]
fn http_details_show_steps_series_and_live_ledger() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.admit_all();
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.attempt = Some(serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(1000).to_utc_text().unwrap(), "ended_at":null, "memory_limit":134_217_728,
            "usage":{"cpu_millis":500,"peak_cpu_millis":1000,"memory":67_108_864,"peak_memory":100_663_296}, "last_output_at":"1970-01-01T00:00:02.000Z",
            "steps":[{"timestamp":"1970-01-01T00:00:01.000Z","depth":1,"name":"compile","status":"started"},{"timestamp":"1970-01-01T00:00:03.000Z","depth":1,"name":"compile","status":"passed in 2s"}],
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
    rusqlite::Connection::open(fixture.root.path().join("state.sqlite")).unwrap().execute_batch("CREATE TRIGGER refuse_update BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT,'test fault'); END;").unwrap();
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
        let mut submission = crate::manager_tests::submission();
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

fn stalled_control(fixture: &Fixture) -> TcpStream {
    let mut socket = TcpStream::connect(&fixture.address).unwrap();
    write!(socket, "PATCH /api/v1/jobs/job-1/priority HTTP/1.1\r\nHost: fixture\r\nTransfer-Encoding: chunked\r\n\r\n1\r\n{{\r\n").unwrap();
    socket
}

#[test]
fn ordinary_reads_return_503_at_capacity_and_recover_when_one_slot_opens() {
    let fixture = Fixture::new();
    let mut stalled: Vec<_> = (0..32).map(|_| stalled_control(&fixture)).collect();
    let wait_for_active = |count| {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while fixture.active_http.load(Ordering::Acquire) != count {
            assert!(std::time::Instant::now() < deadline, "expected {count} active requests");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(1));
        }
    };
    wait_for_active(32);
    let paths = ["/api/v1/queue", "/api/v1/hosts"];
    for path in paths {
        let (status, body) = fixture.get(path);
        assert_eq!(status, 503, "{path}: {body}");
        assert_eq!(body["error"], "too many HTTP requests");
    }

    drop(stalled.pop().unwrap());
    wait_for_active(31);
    for path in paths {
        assert_eq!(fixture.get(path).0, 200, "{path}");
    }
}

#[test]
fn http_burst_reuses_a_bounded_set_of_threads() {
    let fixture = Fixture::new();
    // A stalled body occupies one handler while fast requests continue.
    let stalled = stalled_control(&fixture);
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
    let socket = stalled_control(&fixture);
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
            "phase":"Running","outcome":null,"started_at":"1970-01-01T00:00:01.000Z","ended_at":null,"timeout":"5s","boot_id":"test",
            "outputs":[],"stop_reason":null,"cleaned":false,
            "usage":{"cpu_millis":500,"cpu_sampled_at_ms":2000,"peak_cpu_millis":1000,"memory":67_108_864,"peak_memory":100_663_296},
            "last_output_at":"1970-01-01T00:00:02.000Z","steps":[],"diagnostics":[],"log":[],"omitted":0,"seen":{}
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
        *coordinator = Manager::open(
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
    let mut coordinator = Manager::open(store, root.path().into(), config, 120_000).unwrap();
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
    let mut coordinator = Manager::open(store, root.path().into(), config, 120_000).unwrap();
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

// r[verify api.job-detail]
#[test]
fn http_passed_job_exposes_log_capture_diagnostic() {
    let fixture = Fixture::with_state(|coordinator| {
        let attempt: crate::AttemptStatus = serde_json::from_value(serde_json::json!({
            "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(1000).to_utc_text().unwrap(), "ended_at":wrq_core::UnixMillis::from_millis(2000).to_utc_text().unwrap(), "memory_limit":123,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_at":null,"steps":[],"diagnostics":["log capture failed: HTTP 404 (container abc)"]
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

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

// r[verify api.service-state]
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
    let read = |http: &mut crate::http::HttpServer, coordinator: &mut Manager<SqliteStore>| {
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
    assert_eq!(answer["queue_hold"]["since"], "1970-01-01T00:00:00.005Z");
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
    assert_eq!(queue["queue_hold"]["since"], "1970-01-01T00:00:00.005Z");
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

// r[verify api.service-state]
#[test]
fn the_status_route_carries_the_queue_hold_as_soon_as_it_is_set() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let store = SqliteStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut coordinator = Manager::open(store, root.path().into(), config, 120_000).unwrap();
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
    assert!(
        wrq_core::UnixMillis::from_utc_text(held["since"].as_str().unwrap())
            .unwrap()
            .as_millis()
            > 0
    );
    post(&mut http, &mut coordinator, "/api/v1/queue/release", "");
    assert_eq!(status_hold(), serde_json::Value::Null);

    // A hold set before the page asks (as from the CLI's socket) is read too.
    coordinator.handle(&Request::new("queue-hold"), 5).unwrap();
    http.publish_list_snapshot(&mut coordinator);
    assert_eq!(status_hold()["since"], "1970-01-01T00:00:00.005Z");
}

#[test]
fn host_snapshot_publication_cost_with_ended_jobs() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let publish = |snapshots: &_, coordinator: &mut Manager<SqliteStore>| {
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
    let read = |http: &mut crate::http::HttpServer, coordinator: &mut Manager<SqliteStore>| {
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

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

// r[verify api.job-order]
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
        "sequence":sequence, "stream":stream, "text":text, "newline":true, "timestamp":wrq_core::UnixMillis::from_millis(sequence*1000).to_utc_text().unwrap(), "service":service
    }))
    .collect();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = "job-1".into();
    let log_lines: Vec<wrq_runner::LogLine> =
        serde_json::from_value(serde_json::Value::Array(records)).unwrap();
    wrq_runner::save_attempt_with_logs_to_db(
        &fixture.root.path().join("attempts"),
        &attempt,
        &log_lines,
    )
    .unwrap();
}

// r[verify api.log-search]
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

// r[verify api.log-window]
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

// r[verify api.log-window]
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

// r[verify api.log-window]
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

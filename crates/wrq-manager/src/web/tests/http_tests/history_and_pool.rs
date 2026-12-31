// r[verify api.run-history]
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

// r[verify api.run-history]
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

// r[verify api.pool-state]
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

// r[verify api.pool-state]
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
    assert!(
        wrq_core::UnixMillis::from_utc_text(held["queue_hold"]["since"].as_str().unwrap())
            .unwrap()
            .as_millis()
            > 0
    );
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

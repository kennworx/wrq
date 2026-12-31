#[test]
fn http_wait_keeps_exit_code_when_final_job_is_unavailable() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let thread = std::thread::spawn(move || {
        server.recv().unwrap().respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":7}"#)).unwrap();
        server
            .recv()
            .unwrap()
            .respond(
                wrq_runner::test_http::Response::from_string("not found").with_status_code(404),
            )
            .unwrap();
    });
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "abc",
            true,
            &mut Vec::new(),
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(7)
    );
    assert_eq!(err, b"wrq: job abc: outcome unavailable\n");
    thread.join().unwrap();
}

#[test]
fn a_wait_of_a_finished_job_makes_at_most_n_requests() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.id = "job".into();
    job.outcome = Some(wrq_runner::Outcome::Passed);
    let wait_job = serde_json::to_value(&job).unwrap();
    let body = serde_json::to_string(&wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let mut requests = Vec::new();
        while let Some(request) = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
        {
            let start = std::time::Instant::now();
            let method = request.method().to_string();
            let path = request.url().to_owned();
            let response = if path.starts_with("/api/v1/client/replay?") {
                serde_json::json!({"next":{"seq":1,"offset":0},"text":"out\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":0,"wait_job":{"main_service":null,"job":wait_job}}).to_string()
            } else {
                body.clone()
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(response))
                .unwrap();
            requests.push((method, path, start.elapsed()));
        }
        requests
    });
    let code = crate::client::http_wait(
        &base,
        "job",
        false,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(code, Some(0));
    let requests = thread.join().unwrap();
    assert!(requests.len() <= 1, "requests: {requests:?}");
}

#[test]
fn replay_job_filters_sidecars_before_ending() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.outcome = Some(wrq_runner::Outcome::Passed);
    let thread = std::thread::spawn(move || {
        let first = serde_json::json!({"next":{"seq":2,"offset":0},"text":"sidecar\n","stream":"stdout","service":"db","gap":false,"ended":false,"exit_code":null,"wait_job":{"main_service":"job","job":job}});
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(
                first.to_string(),
            ))
            .unwrap();
        let second = serde_json::json!({"next":{"seq":3,"offset":0},"text":"main\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":0,"wait_job":{"main_service":"job","job":job}});
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(
                second.to_string(),
            ))
            .unwrap();
    });
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "abc",
            false,
            &mut out,
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(0)
    );
    assert_eq!(out, b"main\n");
    assert_eq!(err, b"wrq: job abc passed (exit 0)\n");
    thread.join().unwrap();
}

#[test]
fn replay_uses_final_job_details_if_outcome_changes() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.outcome = Some(wrq_runner::Outcome::Passed);
    let thread = std::thread::spawn(move || {
        let first = serde_json::json!({"next":{"seq":1,"offset":0},"text":"first\n","stream":"stdout","service":"job","gap":false,"ended":false,"exit_code":null,"wait_job":{"main_service":null,"job":job}});
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(
                first.to_string(),
            ))
            .unwrap();
        job.outcome = Some(wrq_runner::Outcome::Failed(23));
        let last = serde_json::json!({"next":{"seq":2,"offset":0},"text":"last\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":23,"wait_job":{"main_service":null,"job":job}});
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(
                last.to_string(),
            ))
            .unwrap();
    });
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "abc",
            false,
            &mut Vec::new(),
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(23)
    );
    assert_eq!(err, b"wrq: job abc failed (exit 23)\n");
    thread.join().unwrap();
}

#[test]
fn old_replay_response_falls_back_to_three_requests() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let thread = std::thread::spawn(move || {
        let req = server.recv().unwrap();
        assert!(req.url().contains("/replay?"));
        req.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":1,"offset":0},"text":"out\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":23}"#)).unwrap();
        ended_job_fixture(&server, "job", wrq_runner::Outcome::Failed(23));
        assert!(server
            .recv_timeout(std::time::Duration::from_millis(100))
            .unwrap()
            .is_none());
    });
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "job",
            false,
            &mut out,
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(23)
    );
    assert_eq!(out, b"out\n");
    assert_eq!(err, b"wrq: job job failed (exit 23)\n");
    thread.join().unwrap();
}

#[test]
fn wait_dispatch_uses_generated_http_route() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let thread = std::thread::spawn(move || {
        let req = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(req.url(), "/api/v1/client/replay?id=job&seq=0&offset=0");
        req.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":2,"offset":0},"text":"out\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":7}"#)).unwrap();
        ended_job_fixture(&server, "job", wrq_runner::Outcome::Failed(7));
    });
    let mut out = Vec::new();
    let result = crate::client::http_wait(
        &base,
        "job",
        true,
        &mut out,
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result, Some(7));
    assert_eq!(out, b"out\n");
    thread.join().unwrap();
}

#[test]
fn transient_initial_http_failure_is_retried() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let thread = std::thread::spawn(move || {
        let first = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        first
            .respond(
                wrq_runner::test_http::Response::from_string("unavailable").with_status_code(503),
            )
            .unwrap();
        let second = server
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
        second.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":0}"#)).unwrap();
        ended_job_fixture(&server, "job", wrq_runner::Outcome::Passed);
    });
    let result = crate::client::http_wait(
        &base,
        "job",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result, Some(0));
    thread.join().unwrap();
}

// r[verify client.reconnect]
#[test]
fn http_wait_reconnects_at_the_last_cursor_and_reports_gap() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let thread = std::thread::spawn(move || {
        for (url, body, status) in [
            (
                "seq=0&offset=0",
                r#"{"next":{"seq":2,"offset":0},"text":"first\n","stream":"stdout","service":"job","gap":false,"ended":false,"exit_code":null}"#,
                200,
            ),
            ("seq=2&offset=0", "unavailable", 503),
            (
                "seq=2&offset=0",
                r#"{"next":{"seq":5,"offset":0},"text":"last\n","stream":"stdout","service":"job","gap":true,"ended":true,"exit_code":7}"#,
                200,
            ),
        ] {
            let request = server.recv().unwrap();
            assert!(request.url().contains(url));
            request
                .respond(
                    wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                )
                .unwrap();
        }
        ended_job_fixture(&server, "job", wrq_runner::Outcome::Failed(7));
    });
    let mut out = Vec::new();
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait(
            &base,
            "job",
            true,
            &mut out,
            &mut err,
            &std::sync::atomic::AtomicBool::new(false)
        )
        .unwrap(),
        Some(7)
    );
    assert_eq!(out, b"first\nlast\n");
    assert!(String::from_utf8(err)
        .unwrap()
        .contains("wrq: output omitted by retention"));
    thread.join().unwrap();
}

#[test]
fn interrupted_http_wait_stops_before_connecting() {
    let result = crate::client::http_wait(
        "http://127.0.0.1:1",
        "job",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(true),
    )
    .unwrap();
    assert_eq!(result, Some(130));
}

// r[verify client.transport]
#[test]
fn unavailable_http_wait_requests_exec_fallback() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let result = crate::client::http_wait(
        &base,
        "job",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result, None);
}

// r[verify client.transport]
#[test]
fn wait_dispatches_http_with_configured_url() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(config.path().join("wrq")).unwrap();
    std::fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = {base:?}\n"),
    )
    .unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    let thread = std::thread::spawn(move || {
        let req = server.recv().unwrap();
        assert!(req.url().starts_with("/api/v1/client/replay?"));
        req.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":2,"offset":0},"text":"hello\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":7}"#)).unwrap();
        ended_job_fixture(&server, "job", wrq_runner::Outcome::Failed(7));
    });
    let mut out = Vec::new();
    let code = crate::client::wait(
        "job",
        None,
        true,
        &mut out,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(code, 7);
    assert_eq!(out, b"hello\n");
    std::env::remove_var("XDG_CONFIG_HOME");
    thread.join().unwrap();
}

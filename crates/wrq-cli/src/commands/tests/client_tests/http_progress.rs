#[test]
fn silent_http_replay_expires_at_the_ordinary_call_deadline() {
    use crate::http_transport::deadline_fixture::{enable, TICK};
    use std::time::{Duration, Instant};

    enable();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let (finished, done) = std::sync::mpsc::channel();
    let peer = std::thread::spawn(move || {
        let request = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert!(request.url().starts_with("/api/v1/client/replay?"));
        done.recv_timeout(TICK * 20).unwrap();
        drop(request);
    });
    let start = Instant::now();
    let error = crate::client::http_wait(
        &base,
        "job",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap_err();
    let elapsed = start.elapsed();
    finished.send(()).unwrap();
    peer.join().unwrap();
    assert!(error.is::<crate::transport::ConnectionFault>(), "{error:#}");
    assert!(error.to_string().contains("timed out"), "{error:#}");
    assert!((TICK * 10..TICK * 20).contains(&elapsed), "{elapsed:?}");
}

#[test]
fn foreground_wait_follows_short_replays_and_renews_past_twelve_seconds() {
    use crate::http_transport::deadline_fixture::{enable, TICK};
    use std::time::{Duration, Instant};

    enable();
    std::env::set_var("WRQ_POLL_MS", "10");
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let peer = std::thread::spawn(move || {
        let mut polls = 0;
        let mut renewals = 0;
        let mut job = job_with("Running", &serde_json::Value::Null);
        loop {
            let Some(request) = server.recv_timeout(Duration::from_millis(500)).unwrap() else {
                break (polls, renewals);
            };
            if request.url().starts_with("/api/v1/client/lease?") {
                renewals += 1;
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
                continue;
            }
            assert!(request.url().starts_with("/api/v1/client/replay?"));
            assert!(request.url().contains(&format!("seq={polls}&")));
            polls += 1;
            wrq_runner::clock::sleep_blocking(TICK);
            let ended = polls == 13;
            if ended {
                job.outcome = Some(wrq_runner::Outcome::Passed);
            }
            let reply = serde_json::json!({
                "next":{"seq":polls,"offset":0}, "text":"line\n", "stream":"stdout",
                "service":null, "gap":false, "ended":ended, "exit_code":ended.then_some(0),
                "phase":"running", "more":!ended, "wait_job":{"main_service":null,"job":job}
            });
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    reply.to_string(),
                ))
                .unwrap();
        }
    });
    let mut request = wrq_manager::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/work".into());
    let mut out = Vec::new();
    let start = Instant::now();
    let code = crate::client::http_wait_with_lease(
        &base,
        "job",
        true,
        &mut out,
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
        Some(&request),
    )
    .unwrap();
    assert!(start.elapsed() >= TICK * 12);
    assert_eq!(code, Some(0));
    assert_eq!(out, b"line\n".repeat(13));
    let (polls, renewals) = peer.join().unwrap();
    assert_eq!(polls, 13);
    assert!(renewals >= 2);
}

fn http_config(base: &str) -> tempfile::TempDir {
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(config.path().join("wrq")).unwrap();
    std::fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = {base:?}\n"),
    )
    .unwrap();
    std::env::set_var("XDG_CONFIG_HOME", config.path());
    config
}

fn ended_job_fixture(
    server: &wrq_runner::test_http::Server,
    id: &str,
    outcome: wrq_runner::Outcome,
) {
    let mut job = job_with("Ended", &serde_json::Value::Null);
    job.id = id.into();
    job.outcome = Some(outcome);
    let response = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    for _ in 0..2 {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        request
            .respond(wrq_runner::test_http::Response::from_string(body.clone()))
            .unwrap();
    }
}

#[test]
fn progress_read_503_retries_over_http() {
    use std::time::{Duration, Instant};
    struct Clock {
        start: Instant,
        elapsed: Duration,
    }
    impl crate::follow::Sleeper for Clock {
        fn now(&self) -> Instant {
            self.start + self.elapsed
        }
        fn sleep(&mut self, duration: Duration) {
            self.elapsed += duration;
        }
    }
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let response = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job_with(
            "Queued",
            &serde_json::json!({"position":2,"waiting_for":"cpus","tla":null}),
        )],
        truncated: true,
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let thread = std::thread::spawn(move || {
        for (path, status, body) in [
            ("/replay", 200, r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"queued","more":false}"#.to_owned()),
            ("/ls", 503, "unavailable".into()),
            ("/replay", 200, r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"queued","more":false}"#.to_owned()),
            ("/ls", 503, "unavailable".into()),
            ("/replay", 200, r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"queued","more":false}"#.to_owned()),
            ("/ls", 200, body.clone()), ("/status", 200, body),
            ("/replay", 200, r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":0}"#.to_owned()),
        ] {
            let req = server.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
            assert!(req.url().contains(path), "{}", req.url());
            req.respond(wrq_runner::test_http::Response::from_string(body).with_status_code(status)).unwrap();
        }
    });
    let mut client = crate::client::FirstReplay {
        first: None,
        client: crate::follow::HttpReplay::new(base, Duration::from_secs(1)),
        lease: None,
    };
    let mut clock = Clock {
        start: Instant::now(),
        elapsed: Duration::ZERO,
    };
    let mut err = Vec::new();
    let code = crate::follow::follow_job(
        &mut client,
        "abc",
        crate::follow::Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut err,
        &std::sync::atomic::AtomicBool::new(false),
        Duration::ZERO,
        &mut clock,
    )
    .unwrap();
    assert_eq!(code, 0);
    assert!(String::from_utf8(err).unwrap().contains("queued"));
    thread.join().unwrap();
}

#[test]
fn http_wait_does_not_report_running_progress_after_queued_replay() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    std::env::set_var("WRQ_PROGRESS_SECS", "0");
    let response = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job_with("Running", &serde_json::json!({}))],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let thread = std::thread::spawn(move || {
        server.recv().unwrap().respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":1,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"queued","more":false}"#)).unwrap();
        for _ in 0..2 {
            server
                .recv()
                .unwrap()
                .respond(wrq_runner::test_http::Response::from_string(body.clone()))
                .unwrap();
        }
        server.recv().unwrap().respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":1,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":0,"phase":"ended","more":false}"#)).unwrap();
        ended_job_fixture(&server, "abc", wrq_runner::Outcome::Passed);
    });
    let mut err = Vec::new();
    crate::client::http_wait(
        &base,
        "abc",
        true,
        &mut Vec::new(),
        &mut err,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    std::env::remove_var("WRQ_PROGRESS_SECS");
    assert!(!String::from_utf8(err).unwrap().contains("running"));
    thread.join().unwrap();
}

#[test]
fn http_wait_reports_progress_on_the_configured_interval() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    std::env::set_var("WRQ_PROGRESS_SECS", "0");
    let mut job = job_with(
        "Queued",
        &serde_json::json!({"position":2,"waiting_for":"cpus","tla":null}),
    );
    job.main_service = Some(String::new());
    let response = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let thread = std::thread::spawn(move || {
        server.recv().unwrap().respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":1,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"queued"}"#)).unwrap();
        let listing = server.recv().unwrap();
        assert!(listing.url().contains("/ls?"));
        listing
            .respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
        server.recv().unwrap().respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":1,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":0}"#)).unwrap();
        ended_job_fixture(&server, "abc", wrq_runner::Outcome::Passed);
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
        Some(0)
    );
    std::env::remove_var("WRQ_PROGRESS_SECS");
    let err = String::from_utf8(err).unwrap();
    assert!(
        err.contains("wrq: job abc queued, position 2; waiting for cpus\n"),
        "{err}"
    );
    thread.join().unwrap();
}

#[test]
fn http_wait_reports_the_exec_outcome_for_success_and_failure() {
    let timeout = "docker volume inspect wrq-74b03587: still running after 10s";
    for (outcome, code, named_timeout) in [
        (wrq_runner::Outcome::Passed, 0, None),
        (wrq_runner::Outcome::Failed(7), 7, None),
        (
            wrq_runner::Outcome::Error(timeout.into()),
            70,
            Some(timeout),
        ),
    ] {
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
        let mut job = job_with("Ended", &serde_json::Value::Null);
        job.outcome = Some(outcome.clone());
        let explanation = named_timeout.map_or_else(
            || crate::client::job_explanation(&job, &outcome),
            |timeout| format!("error: {timeout}"),
        );
        let expected = format!("wrq: job abc {explanation}\n");
        let response = wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            jobs: vec![job],
            ..Default::default()
        };
        let body = serde_json::to_string(&response).unwrap();
        let thread = std::thread::spawn(move || {
            let first = server
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap()
                .unwrap();
            first.respond(wrq_runner::test_http::Response::from_string(format!(r#"{{"next":{{"seq":2,"offset":0}},"text":"same\n","stream":"stdout","service":"job","gap":false,"ended":true,"exit_code":{code}}}"#))).unwrap();
            for _ in 0..2 {
                let request = server
                    .recv_timeout(std::time::Duration::from_secs(1))
                    .unwrap()
                    .unwrap();
                request
                    .respond(wrq_runner::test_http::Response::from_string(body.clone()))
                    .unwrap();
            }
        });
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(
            crate::client::http_wait(
                &base,
                "abc",
                true,
                &mut out,
                &mut err,
                &std::sync::atomic::AtomicBool::new(false)
            )
            .unwrap(),
            Some(code)
        );
        assert_eq!(out, b"same\n");
        assert_eq!(err, expected.as_bytes());
        thread.join().unwrap();
        std::env::remove_var("XDG_CONFIG_HOME");
    }
}

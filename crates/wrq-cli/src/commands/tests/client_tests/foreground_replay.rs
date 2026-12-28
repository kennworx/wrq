#[test]
fn foreground_replay_details_avoid_job_reads() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    std::env::set_var("WRQ_POLL_MS", "10");
    let thread = std::thread::spawn(move || {
        let mut renewals = 0;
        let mut job = job_with("Running", &serde_json::Value::Null);
        loop {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            if request.url().starts_with("/api/v1/client/lease?") {
                renewals += 1;
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            } else {
                assert!(
                    request.url().starts_with("/api/v1/client/replay?"),
                    "{}",
                    request.url()
                );
                let ended = renewals >= 2;
                if ended {
                    job.outcome = Some(wrq_runner::Outcome::Failed(23));
                }
                let body = serde_json::json!({"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":ended,"exit_code":if ended {Some(23)} else {None},"wait_job":{"main_service":null,"job":job}});
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        body.to_string(),
                    ))
                    .unwrap();
                if ended {
                    break;
                }
            }
        }
        while let Some(request) = server
            .recv_timeout(std::time::Duration::from_millis(100))
            .unwrap()
        {
            assert!(
                request.url().starts_with("/api/v1/client/lease?"),
                "{}",
                request.url()
            );
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    r#"{"renewed":true}"#,
                ))
                .unwrap();
        }
    });
    let mut request = wrq_manager::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait_with_lease(
            &base,
            "abc",
            false,
            &mut Vec::new(),
            &mut err,
            &std::sync::atomic::AtomicBool::new(false),
            Some(&request)
        )
        .unwrap(),
        Some(23)
    );
    assert!(String::from_utf8(err).unwrap().contains("failed (exit 23)"));
    std::env::remove_var("WRQ_POLL_MS");
    thread.join().unwrap();
}

#[test]
fn foreground_http_wait_renews_until_job_ends() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    std::env::set_var("WRQ_POLL_MS", "10");
    let thread = std::thread::spawn(move || {
        let mut renewals = 0;
        loop {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            if request.url().starts_with("/api/v1/client/lease?") {
                renewals += 1;
                assert!(request
                    .headers()
                    .iter()
                    .any(|h| h.field.equiv("X-Wrq-Lease") && h.value.as_str() == "secret"));
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            } else {
                assert!(request.url().starts_with("/api/v1/client/replay?"));
                let ended = renewals >= 2;
                request.respond(wrq_runner::test_http::Response::from_string(format!(r#"{{"next":{{"seq":0,"offset":0}},"text":"","stream":null,"service":null,"gap":false,"ended":{ended},"exit_code":{}}}"#, if ended { "23" } else { "null" }))).unwrap();
                if ended {
                    break;
                }
            }
        }
        let mut job = job_with("Ended", &serde_json::Value::Null);
        job.outcome = Some(wrq_runner::Outcome::Failed(23));
        let body = serde_json::to_string(&wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            jobs: vec![job],
            ..Default::default()
        })
        .unwrap();
        let mut details = 0;
        while details < 2 {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            if request.url().starts_with("/api/v1/client/lease?") {
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            } else {
                details += 1;
                request
                    .respond(wrq_runner::test_http::Response::from_string(body.clone()))
                    .unwrap();
            }
        }
        assert!(server
            .recv_timeout(std::time::Duration::from_millis(30))
            .unwrap()
            .is_none());
    });
    let mut request = wrq_manager::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    let mut err = Vec::new();
    assert_eq!(
        crate::client::http_wait_with_lease(
            &base,
            "abc",
            true,
            &mut Vec::new(),
            &mut err,
            &std::sync::atomic::AtomicBool::new(false),
            Some(&request)
        )
        .unwrap(),
        Some(23)
    );
    assert!(String::from_utf8(err).unwrap().contains("failed (exit 23)"));
    std::env::remove_var("WRQ_POLL_MS");
    thread.join().unwrap();
}

#[test]
fn foreground_http_wait_matches_exec_output_for_failure_and_cancellation() {
    for outcome in [
        wrq_runner::Outcome::Failed(23),
        wrq_runner::Outcome::Cancelled,
    ] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let _config = http_config(&base);
        std::env::set_var("WRQ_POLL_MS", "10");
        let code = outcome.exit_code();
        let mut job = job_with("Ended", &serde_json::Value::Null);
        job.outcome = Some(outcome.clone());
        let explanation = format!(
            "wrq: job abc {}\n",
            crate::client::job_explanation(&job, &outcome)
        );
        let body = serde_json::to_string(&wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            jobs: vec![job],
            ..Default::default()
        })
        .unwrap();
        let thread = std::thread::spawn(move || {
            let mut replay = 0;
            let mut details = 0;
            while details < 2 {
                let request = server
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .unwrap()
                    .unwrap();
                let path = request.url().to_owned();
                if path.starts_with("/api/v1/client/lease?") {
                    request
                        .respond(wrq_runner::test_http::Response::from_string(
                            r#"{"renewed":true}"#,
                        ))
                        .unwrap();
                } else if path.starts_with("/api/v1/client/replay?") {
                    replay += 1;
                    let (text, stream, service) = match replay {
                        1 => ("out\\n", "stdout", "job"),
                        2 => ("err\\n", "stderr", "job"),
                        _ => ("side\\n", "stdout", "db"),
                    };
                    let ended = replay == 3;
                    request.respond(wrq_runner::test_http::Response::from_string(format!(r#"{{"next":{{"seq":{},"offset":0}},"text":"{text}","stream":"{stream}","service":"{service}","gap":false,"ended":{ended},"exit_code":{}}}"#, replay + 1, if ended { code.to_string() } else { "null".into() }))).unwrap();
                } else {
                    details += 1;
                    request
                        .respond(wrq_runner::test_http::Response::from_string(body.clone()))
                        .unwrap();
                }
            }
        });
        let mut request = wrq_manager::Request::new("wait");
        request.lease = Some("secret".into());
        request.worktree = Some("/a".into());
        let mut out = Vec::new();
        let mut err = Vec::new();
        let actual = crate::client::http_wait_with_lease(
            &base,
            "abc",
            true,
            &mut out,
            &mut err,
            &std::sync::atomic::AtomicBool::new(false),
            Some(&request),
        )
        .unwrap();
        assert_eq!(actual, Some(u8::try_from(code).unwrap()));
        let lines = [
            (Stream::Stdout, "job", "out"),
            (Stream::Stderr, "job", "err"),
            (Stream::Stdout, "db", "side"),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (stream, service, text))| LogLine {
            sequence: u64::try_from(index + 1).unwrap(),
            newline: true,
            timestamp_ms: 0,
            service: service.into(),
            stream,
            text: text.into(),
        })
        .collect();
        let mut exec_out = Vec::new();
        let mut exec_err = Vec::new();
        crate::client::replay(lines, None, &mut exec_out, &mut exec_err).unwrap();
        exec_err.extend_from_slice(explanation.as_bytes());
        assert_eq!((out, err), (exec_out, exec_err));
        thread.join().unwrap();
    }
    std::env::remove_var("WRQ_POLL_MS");
}

#[test]
fn interrupted_foreground_http_wait_cancels_the_job() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(root.path())
        .status()
        .unwrap()
        .success());
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(root.path()).unwrap();
    let response = serde_json::to_string(&wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/api/v1/client/cancel");
        request
            .respond(wrq_runner::test_http::Response::from_string(response))
            .unwrap();
    });
    let mut request = wrq_manager::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    assert_eq!(
        crate::client::http_wait_with_lease(
            &base,
            "abc",
            true,
            &mut Vec::new(),
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(true),
            Some(&request)
        )
        .unwrap(),
        Some(130)
    );
    std::env::set_current_dir(previous).unwrap();
    thread.join().unwrap();
}

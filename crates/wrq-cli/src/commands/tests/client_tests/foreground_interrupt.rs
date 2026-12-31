// r[verify client.run-interrupt]
#[test]
fn an_interrupted_run_cancels_its_own_job_over_http() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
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
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        let mut cancels = 0;
        loop {
            let timeout = if cancels == 0 {
                std::time::Duration::from_secs(2)
            } else {
                std::time::Duration::from_millis(100)
            };
            let Some(mut request) = server.recv_timeout(timeout).unwrap() else {
                break;
            };
            if request.url().starts_with("/api/v1/client/replay?") {
                flag.store(true, Ordering::Relaxed);
                request.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null}"#)).unwrap();
            } else if request.url().starts_with("/api/v1/client/lease?") {
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            } else {
                assert_eq!(request.url(), "/api/v1/client/cancel");
                let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
                assert_eq!(body["id"], "submitted-job");
                cancels += 1;
                let response = serde_json::to_string(&wrq_manager::Response {
                    version: wrq_core::PROTOCOL_VERSION,
                    ..Default::default()
                })
                .unwrap();
                request
                    .respond(wrq_runner::test_http::Response::from_string(response))
                    .unwrap();
            }
        }
        cancels
    });
    let mut request = wrq_manager::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    let result = crate::client::http_wait_with_lease(
        &base,
        "submitted-job",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &stop,
        Some(&request),
    );
    std::env::set_current_dir(previous).unwrap();
    assert_eq!(result.unwrap(), Some(130));
    assert_eq!(thread.join().unwrap(), 1);
}

#[test]
fn finished_http_wait_returns_outcome_when_interrupted_at_completion() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let _config = http_config(&base);
    std::env::set_var("WRQ_POLL_MS", "10");
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        let mut replay = 0;
        let mut details = 0;
        let mut job = job_with("Ended", &serde_json::Value::Null);
        job.outcome = Some(wrq_runner::Outcome::Failed(23));
        let body = serde_json::to_string(&wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            jobs: vec![job],
            ..Default::default()
        })
        .unwrap();
        while details < 2 {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            if request.url().starts_with("/api/v1/client/replay?") {
                replay += 1;
                let ended = replay >= 2;
                if ended {
                    flag.store(true, Ordering::Relaxed);
                }
                request.respond(wrq_runner::test_http::Response::from_string(format!(r#"{{"next":{{"seq":0,"offset":0}},"text":"","stream":null,"service":null,"gap":false,"ended":{ended},"exit_code":{}}}"#, if ended { "23" } else { "null" }))).unwrap();
            } else if request.url().starts_with("/api/v1/client/lease?") {
                request
                    .respond(wrq_runner::test_http::Response::from_string(
                        r#"{"renewed":true}"#,
                    ))
                    .unwrap();
            } else {
                assert!(!request.url().contains("cancel"));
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
    let result = crate::client::http_wait_with_lease(
        &base,
        "abc",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &stop,
        Some(&request),
    )
    .unwrap();
    assert_eq!(result, Some(23));
    std::env::remove_var("WRQ_POLL_MS");
    thread.join().unwrap();
}

#[test]
fn lease_failure_display_preserves_the_diagnostic() {
    let failure = crate::client::LeaseFailure(anyhow::anyhow!("lease lost"));
    assert_eq!(failure.to_string(), "lease lost");
}

// r[verify client.reconnect]
#[test]
fn foreground_http_wait_reports_exhausted_lease_reconnect() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::env::set_var("WRQ_POLL_MS", "10");
    std::env::set_var("WRQ_RECONNECT_SECS", "1");
    let thread = std::thread::spawn(move || {
        let mut lease_failed = false;
        let mut replays = 0;
        loop {
            let Some(request) = server
                .recv_timeout(std::time::Duration::from_millis(300))
                .unwrap()
            else {
                break;
            };
            if request.url().starts_with("/api/v1/client/lease?") {
                lease_failed = true;
                request
                    .respond(
                        wrq_runner::test_http::Response::from_string("unavailable")
                            .with_status_code(503),
                    )
                    .unwrap();
            } else {
                replays += 1;
                if replays > 160 {
                    request
                        .respond(
                            wrq_runner::test_http::Response::from_string("unexpected retry")
                                .with_status_code(400),
                        )
                        .unwrap();
                    break;
                }
                request.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null}"#)).unwrap();
            }
        }
        assert!(lease_failed);
    });
    let mut request = wrq_manager::Request::new("wait");
    request.lease = Some("secret".into());
    request.worktree = Some("/a".into());
    let error = crate::client::http_wait_with_lease(
        &base,
        "abc",
        true,
        &mut Vec::new(),
        &mut Vec::new(),
        &std::sync::atomic::AtomicBool::new(false),
        Some(&request),
    )
    .unwrap_err();
    assert!(error.is::<crate::transport::ConnectionFault>(), "{error}");
    assert!(error.to_string().contains("gave up after waiting 1 s"));
    std::env::remove_var("WRQ_POLL_MS");
    std::env::remove_var("WRQ_RECONNECT_SECS");
    thread.join().unwrap();
}

#[test]
fn foreground_http_wait_stops_on_lease_refusal() {
    for status in [404, 409] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        std::env::set_var("WRQ_POLL_MS", "10");
        let response = wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            code: 64,
            error: Some("foreground lease does not match".into()),
            ..Default::default()
        };
        let body = serde_json::to_string(&response).unwrap();
        let thread = std::thread::spawn(move || loop {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap();
            if request.url().starts_with("/api/v1/client/lease?") {
                request
                    .respond(
                        wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                    )
                    .unwrap();
                break;
            }
            request.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null}"#)).unwrap();
        });
        let mut request = wrq_manager::Request::new("wait");
        request.lease = Some("secret".into());
        request.worktree = Some("/a".into());
        let error = crate::client::http_wait_with_lease(
            &base,
            "abc",
            true,
            &mut Vec::new(),
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(false),
            Some(&request),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "foreground lease does not match");
        assert_eq!(
            error
                .downcast_ref::<crate::transport::RemoteFault>()
                .unwrap()
                .code,
            64
        );
        thread.join().unwrap();
    }
    std::env::remove_var("WRQ_POLL_MS");
}

#[test]
fn paused_replacement_cli_uses_only_id_size_and_scope() {
    let run = crate::cli::parse(["wrq", "run", "--from", "abc", "--size", "small"])
        .unwrap()
        .0;
    assert_eq!(
        crate::cli::run(&run, &mut Vec::new()),
        std::process::ExitCode::from(2)
    );
    let command = crate::cli::parse(["wrq", "submit", "--from", "abc", "--size", "small"])
        .unwrap()
        .0;
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let _config = http_config(&format!("http://{}", server.server_addr()));
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(root.path())
        .status()
        .unwrap()
        .success());
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(root.path()).unwrap();
    let mut job = job_with("Queued", &serde_json::Value::Null);
    job.id = "abc".into();
    let reply = serde_json::to_string(&wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(request.method(), &wrq_runner::test_http::Method::Post);
        assert!(request.url().starts_with("/api/v1/client/submit-from?"));
        assert!(request.url().contains("id=abc"));
        assert!(request.url().contains("size=small"));
        assert!(request.url().contains("worktree="));
        request
            .respond(wrq_runner::test_http::Response::from_string(reply))
            .unwrap();
    });
    let mut out = Vec::new();
    let result = crate::cli::run(&command, &mut out);
    std::env::set_current_dir(previous).unwrap();
    thread.join().unwrap();
    assert_eq!(result, std::process::ExitCode::SUCCESS);
    assert_eq!(out, b"abc\n");
}

#[test]
fn foreground_run_uses_http_when_configured() {
    assert!(crate::client::http_wait_allowed("http://runner"));
    assert!(!crate::client::http_wait_allowed(""));
}

#[test]
fn foreground_wait_request_carries_worktree_and_plain_wait_does_not() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap()
        .success());
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let request = crate::client::wait_request("job", Some("lease".into()), &root).unwrap();
    assert_eq!(request.worktree.as_deref(), root.to_str());
    assert_eq!(request.lease.as_deref(), Some("lease"));
    let plain = crate::client::wait_request("job", None, &root).unwrap();
    assert!(plain.worktree.is_none());
    assert!(plain.lease.is_none());
}

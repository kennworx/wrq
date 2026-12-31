use super::{answer as answer_with_fallback, read as read_with_fallback};
use crate::transport::{HttpFault, RemoteFault};
use std::time::Duration;
use wrq_manager::{Reference, Request, Response, RunKey, RunList, RunQuery, RunSeries};

fn answer<T: serde::Serialize, R: std::fmt::Debug>(
    result: Result<T, wrq_api::client::Error<R>>,
) -> anyhow::Result<Option<Response>> {
    answer_with_fallback(result, true, "/api/v1/client/test")
}
fn read(base: &str, request: &Request, timeout: Duration) -> anyhow::Result<Option<Response>> {
    read_with_fallback(base, request, timeout, true)
}

#[test]
fn listing_expansion_only_supplies_missing_view_fields() {
    let mut missing = serde_json::json!({});
    super::expand_listing(&mut missing);
    let mut value = serde_json::json!({"jobs": [null, {"tree":"/real", "attempt": null}, {"attempt":{"host":"actual", "last_output_at":"1970-01-01T00:00:00.042Z"}}]});
    super::expand_listing(&mut value);
    assert_eq!(value["jobs"][1]["tree"], "/real");
    assert_eq!(value["jobs"][2]["attempt"]["host"], "actual");
    assert_eq!(
        value["jobs"][2]["attempt"]["last_output_at"],
        "1970-01-01T00:00:00.042Z"
    );
    assert_eq!(value["jobs"][2]["attempt"]["steps"], serde_json::json!([]));
}

#[test]
fn generated_read_error_paths_are_reported() {
    use wrq_api::client::Error;
    let request_error: Result<serde_json::Value, Error<()>> =
        Err(Error::Request("bad request".into()));
    assert!(answer(request_error)
        .unwrap_err()
        .to_string()
        .contains("bad request"));
    for (status, retryable) in [
        (http::StatusCode::OK, false),
        (http::StatusCode::BAD_GATEWAY, true),
    ] {
        let decode: Result<serde_json::Value, Error<()>> = Err(Error::Decode {
            status,
            message: "bad JSON".into(),
            body: bytes::Bytes::new(),
        });
        let error = answer(decode).unwrap_err();
        assert_eq!(error.is::<HttpFault>(), retryable);
        assert!(error.to_string().contains("bad JSON"));
    }
    let invalid_answer: Result<serde_json::Value, Error<()>> = Ok(serde_json::json!({}));
    answer(invalid_answer).unwrap_err();
    let plain_error: Result<serde_json::Value, Error<()>> = Err(Error::Unlisted {
        status: http::StatusCode::BAD_GATEWAY,
        body: bytes::Bytes::from_static(b"bad"),
    });
    let error = answer(plain_error).unwrap_err();
    assert!(error.to_string().contains("502"));
    assert!(error.downcast_ref::<HttpFault>().is_some());
    let no_message = serde_json::to_vec(&Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Response::default()
    })
    .unwrap();
    let no_message: Result<serde_json::Value, Error<()>> = Err(Error::Unlisted {
        status: http::StatusCode::BAD_GATEWAY,
        body: no_message.into(),
    });
    assert!(answer(no_message).unwrap_err().to_string().contains("502"));
    let bad_request: Result<serde_json::Value, Error<()>> = Err(Error::Unlisted {
        status: http::StatusCode::BAD_REQUEST,
        body: bytes::Bytes::new(),
    });
    assert!(answer(bad_request).unwrap_err().to_string().contains("400"));
    let invalid_version = serde_json::to_value(Response {
        version: u32::MAX,
        ..Response::default()
    })
    .unwrap();
    let invalid_version: Result<_, Error<()>> = Ok(invalid_version);
    assert!(answer(invalid_version)
        .unwrap_err()
        .to_string()
        .contains("protocol mismatch"));
    let refused = serde_json::to_value(Response {
        version: wrq_core::PROTOCOL_VERSION,
        error: Some("refused".into()),
        code: 64,
        ..Response::default()
    })
    .unwrap();
    let refused: Result<_, Error<()>> = Ok(refused);
    assert_eq!(
        answer(refused)
            .unwrap_err()
            .downcast_ref::<RemoteFault>()
            .unwrap()
            .code,
        64
    );
}

#[test]
fn a_write_is_not_retried_after_a_503() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        request
            .respond(
                wrq_runner::test_http::Response::from_string("unavailable").with_status_code(503),
            )
            .unwrap();
        assert!(server
            .recv_timeout(Duration::from_millis(100))
            .unwrap()
            .is_none());
    });
    let mut request = Request::new("cancel");
    request.id = Some("job".into());
    request.worktree = Some("/tree".into());
    let error = read(&base, &request, Duration::from_secs(1)).unwrap_err();
    assert!(error.is::<RemoteFault>());
    assert!(error.to_string().contains("outcome unknown"));
    thread.join().unwrap();
}

#[test]
fn generated_server_errors_retry_only_transient_statuses() {
    for (status, body, retry) in [
        (404, "", true),
        (500, "", false),
        (501, "not implemented", false),
        (502, "bad gateway", true),
        (503, "unavailable", true),
        (504, "timeout", true),
    ] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let thread = std::thread::spawn(move || {
            server
                .recv()
                .unwrap()
                .respond(
                    wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                )
                .unwrap();
        });
        let error = read(&base, &Request::new("ls"), Duration::from_secs(1)).unwrap_err();
        assert_eq!(
            error.downcast_ref::<HttpFault>().is_some(),
            retry,
            "{status}: {error}"
        );
        assert!(error.to_string().contains(&status.to_string()), "{error}");
        assert!(error.to_string().contains("/api/v1/client/ls"), "{error}");
        if !body.is_empty() {
            assert!(error.to_string().contains(body), "{error}");
        }
        thread.join().unwrap();
    }
}

#[test]
fn generated_reads_fall_back_when_connection_cannot_open() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    for verb in [
        "version",
        "versions",
        "status",
        "ls",
        "queue-status",
        "capabilities",
        "series",
        "cancel",
        "priority",
        "pause",
        "resume",
        "queue-hold",
        "queue-release",
        "reload",
    ] {
        assert!(
            read(&base, &Request::new(verb), Duration::from_secs(1))
                .unwrap()
                .is_none(),
            "{verb}"
        );
    }
    let mut runs = Request::new("runs");
    runs.runs = Some(RunQuery {
        key: RunKey {
            project: "p".into(),
            job: "j".into(),
            configuration: "c".into(),
        },
        outcome: None,
        complete: None,
        engine: None,
        spec_hash: None,
        config_hash: None,
        comparable: None,
    });
    assert!(read(&base, &runs, Duration::from_secs(1))
        .unwrap()
        .is_none());
}

fn container_submit(archive: String) -> Request {
    let mut input = Request::new("submit");
    input.submission = Some(wrq_manager::Submission {
        id: "job-123".into(),
        name: "gate".into(),
        source: wrq_manager::Source {
            project: "project".into(),
            worktree: "/work".into(),
            agent: None,
            branch: Some("branch".into()),
            repository: Some("project:test-identity".into()),
            owner: Some("guest".into()),
        },
        job_file: "job file contents".into(),
        args: vec!["a,b".into(), "two".into()],
        archive,
        lease: Some("secret-lease".into()),
        lease_window_ms: Some(1_320_500),
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        tla: None,
        expect_source_sha256: None,
    });
    input
}

#[test]
fn submit_archive_can_reply_after_the_ordinary_call_deadline() {
    use crate::http_transport::deadline_fixture::{configured, enable, slow_reply};

    enable();
    let request = container_submit("YXJjaGl2ZQ==".into());
    let reply = Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Response::default()
    };
    slow_reply(
        "/api/v1/client/submit",
        serde_json::to_vec(&reply).unwrap(),
        |base| {
            let _config = configured(base);
            assert_eq!(
                crate::transport::call(&request).unwrap().version,
                reply.version
            );
        },
    );
}

#[test]
fn model_submit_http_tla_and_quint() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    for (kind, size, size_query) in [
        ("tla", Some(wrq_core::Size::Small), Some("small")),
        ("tla", Some(wrq_core::Size::Medium), Some("medium")),
        ("tla", Some(wrq_core::Size::Big), Some("big")),
        ("quint", None, None),
    ] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let mut input = container_submit(STANDARD.encode(b"archive"));
        let submission = input.submission.as_mut().unwrap();
        submission.job_file = if kind == "tla" { "[jobs.gate]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']" } else { "[jobs.gate]\nkind='quint'\nmodel='model.qnt'\nmodule='M'\ninit='init'\nstep='step'\ninvariants=['Inv']" }.into();
        submission.args.clear();
        submission.no_cache = kind == "tla" && size == Some(wrq_core::Size::Small);
        submission.tla = Some(wrq_core::TlaInput {
            configuration: "model file.cfg".into(),
            size,
            identity: "tlx abc".into(),
        });
        let handle = std::thread::spawn(move || {
            let mut req = server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap();
            assert!(req.url().contains(&format!("kind={kind}")), "{}", req.url());
            assert!(
                req.url().contains("configuration=model+file.cfg"),
                "{}",
                req.url()
            );
            assert!(req.url().contains("identity=tlx+abc"));
            if let Some(size) = size_query {
                assert!(req.url().contains(&format!("size={size}")));
            } else {
                assert!(!req.url().contains("size="));
            }
            assert!(!req.url().contains("secret-lease"));
            assert!(req
                .headers()
                .iter()
                .any(|h| h.field.equiv("X-Wrq-Lease") && h.value.as_str() == "secret-lease"));
            let expect_no_cache = kind == "tla" && size == Some(wrq_core::Size::Small);
            assert_eq!(
                req.headers()
                    .iter()
                    .any(|h| h.field.equiv("X-Wrq-No-Cache") && h.value.as_str() == "true"),
                expect_no_cache
            );
            let mut body = Vec::new();
            req.as_reader().read_to_end(&mut body).unwrap();
            assert!(body.windows(7).any(|bytes| bytes == b"archive"));
            let response = Response {
                version: wrq_core::PROTOCOL_VERSION,
                code: 64,
                error: Some("refused".into()),
                ..Response::default()
            };
            req.respond(
                wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                )
                .with_status_code(400),
            )
            .unwrap();
        });
        assert!(read(&base, &input, Duration::from_secs(2))
            .unwrap_err()
            .to_string()
            .contains("refused"));
        handle.join().unwrap();
    }
}

fn model_request() -> Request {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut request = container_submit(STANDARD.encode(b"archive"));
    let submission = request.submission.as_mut().unwrap();
    submission.job_file = "[jobs.gate]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    submission.args.clear();
    submission.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "tlx abc".into(),
    });
    request
}

#[test]
fn model_submit_checks_metadata_before_connecting() {
    let mut input = model_request();
    input
        .submission
        .as_mut()
        .unwrap()
        .tla
        .as_mut()
        .unwrap()
        .configuration = "x".repeat(1025);
    assert!(read("http://127.0.0.1:1", &input, Duration::from_secs(1))
        .unwrap_err()
        .to_string()
        .contains("configuration"));
    let model = input.submission.as_mut().unwrap().tla.as_mut().unwrap();
    model.configuration = "Spec.cfg".into();
    model.identity = "x".repeat(1025);
    assert!(read("http://127.0.0.1:1", &input, Duration::from_secs(1))
        .unwrap_err()
        .to_string()
        .contains("identity"));
    input.submission.as_mut().unwrap().job_file = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='1GiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'".into();
    assert!(read("http://127.0.0.1:1", &input, Duration::from_secs(1))
        .unwrap_err()
        .to_string()
        .contains("container"));
}

#[test]
fn model_submit_unreachable_falls_back() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    assert!(read(&base, &model_request(), Duration::from_secs(1))
        .unwrap()
        .is_none());
}

#[test]
fn model_submit_refusal_never_falls_back() {
    for status in [400, 413, 415] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let task = std::thread::spawn(move || {
            let req = server
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .unwrap();
            req.respond(
                wrq_runner::test_http::Response::from_string("refused").with_status_code(status),
            )
            .unwrap();
        });
        read(&base, &model_request(), Duration::from_secs(2)).unwrap_err();
        task.join().unwrap();
    }
}

#[test]
fn generated_submit_rejects_invalid_input() {
    read(
        "http://127.0.0.1:1",
        &container_submit("bad base64!".into()),
        Duration::from_secs(1),
    )
    .unwrap_err();
    read(
        "http://127.0.0.1:1",
        &Request::new("submit"),
        Duration::from_secs(1),
    )
    .unwrap_err();
}

#[test]
fn generated_submit_reports_metadata_limits_before_connecting() {
    let mut input = container_submit(String::new());
    input.submission.as_mut().unwrap().args = vec!["x".into(); 33];
    let error = read("http://127.0.0.1:1", &input, Duration::from_secs(1)).unwrap_err();
    assert!(
        error.to_string().contains("at most 32 arguments"),
        "{error}"
    );
    let submission = input.submission.as_mut().unwrap();
    submission.args.clear();
    submission.source.worktree = "x".repeat(1025);
    let error = read("http://127.0.0.1:1", &input, Duration::from_secs(1)).unwrap_err();
    assert!(
        error.to_string().contains("worktree") && error.to_string().contains("1024 bytes"),
        "{error}"
    );
    let submission = input.submission.as_mut().unwrap();
    submission.source.worktree = "w".into();
    submission.args = vec!["x".repeat(1025)];
    let error = read("http://127.0.0.1:1", &input, Duration::from_secs(1)).unwrap_err();
    assert!(
        error.to_string().contains("argument") && error.to_string().contains("1024 bytes"),
        "{error}"
    );
    input.submission.as_mut().unwrap().args = vec!["é".repeat(500); 2];
    let error = read("http://127.0.0.1:1", &input, Duration::from_secs(1)).unwrap_err();
    assert!(error.to_string().contains("4096 bytes"), "{error}");
}

#[test]
fn generated_submit_falls_back_when_address_is_down() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    assert!(read(
        &base,
        &container_submit(STANDARD.encode(b"archive")),
        Duration::from_secs(1)
    )
    .unwrap()
    .is_none());
}

#[test]
fn generated_submit_rejects_oversize_before_connecting() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let input = container_submit(STANDARD.encode(vec![0_u8; 68_157_440]));
    let error = read("http://127.0.0.1:1", &input, Duration::from_secs(1)).unwrap_err();
    assert_eq!(error.to_string(), "submission exceeds 65 MiB body limit");
}

#[test]
fn generated_submit_sends_archive_job_file_and_secret_header() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let mut input = container_submit(STANDARD.encode(b"gzip archive"));
    input.submission.as_mut().unwrap().rerun_on_loss = true;
    let thread = std::thread::spawn(move || {
        let mut req = server
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert!(req.url().starts_with("/api/v1/client/submit?"));
        assert!(req.url().contains("id=job-123"));
        assert!(req.url().contains("owner=guest"));
        assert!(!req.url().contains("secret-lease"));
        assert!(req
            .headers()
            .iter()
            .any(|h| h.field.equiv("X-Wrq-Lease-Window") && h.value.as_str() == "1320500ms"));
        assert!(req
            .headers()
            .iter()
            .any(|h| h.field.equiv("X-Wrq-Lease") && h.value.as_str() == "secret-lease"));
        let mut body = Vec::new();
        req.as_reader().read_to_end(&mut body).unwrap();
        let body = String::from_utf8(body).unwrap();
        assert!(body.contains("gzip archive") && body.contains("job file contents"));
        assert!(req
            .headers()
            .iter()
            .any(|h| h.field.equiv("X-Wrq-Rerun-On-Loss") && h.value.as_str() == "true"));
        let response = Response {
            version: wrq_core::PROTOCOL_VERSION,
            code: 64,
            error: Some("refused".into()),
            ..Response::default()
        };
        req.respond(
            wrq_runner::test_http::Response::from_string(serde_json::to_string(&response).unwrap())
                .with_status_code(400),
        )
        .unwrap();
    });
    let error = read(&base, &input, Duration::from_secs(2)).unwrap_err();
    assert!(error.to_string().contains("refused"));
    thread.join().unwrap();
}

fn check_model_control(verb: &str) {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let mut input = Request::new(verb);
    input.id = Some("job-1".into());
    if verb == "hold" {
        input.reason = Some("maintenance".into());
    }
    let expected = serde_json::to_value(&input).unwrap();
    let path = format!("/api/v1/client/{verb}");
    let thread = std::thread::spawn(move || {
        let mut req = server
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .expect("HTTP control request");
        assert_eq!(req.url(), path);
        assert_eq!(req.method(), &wrq_runner::test_http::Method::Post);
        let body: serde_json::Value = serde_json::from_reader(req.as_reader()).unwrap();
        assert_eq!(body, expected);
        let response = Response {
            version: wrq_core::PROTOCOL_VERSION,
            error: Some("refused".into()),
            code: 64,
            ..Response::default()
        };
        req.respond(
            wrq_runner::test_http::Response::from_string(serde_json::to_string(&response).unwrap())
                .with_status_code(400),
        )
        .unwrap();
    });
    let result = read(&base, &input, Duration::from_secs(2));
    thread.join().unwrap();
    let error = result.unwrap_err();
    assert_eq!(
        error.downcast_ref::<RemoteFault>().unwrap().message,
        "refused"
    );
}

#[test]
fn generated_freeze_uses_http() {
    check_model_control("freeze");
}
#[test]
fn generated_unfreeze_uses_http() {
    check_model_control("unfreeze");
}
#[test]
fn generated_hold_uses_http() {
    check_model_control("hold");
}
#[test]
fn generated_release_uses_http() {
    check_model_control("release");
}

#[test]
fn generated_controls_send_complete_request_and_preserve_refusal() {
    for verb in [
        "priority",
        "pause",
        "resume",
        "queue-hold",
        "queue-release",
        "reload",
    ] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let mut input = Request::new(verb);
        input.id = Some("job-1".into());
        if verb == "priority" {
            input.priority = Some(42);
        }
        if verb == "queue-hold" {
            input.reason = Some("maintenance".into());
        }
        if verb == "resume" {
            input.resume = Some(wrq_manager::Resume {
                size: Some(wrq_core::Size::Medium),
                timeout_secs: Some(7200),
                memory_mib: Some(2048),
            });
        }
        let expected = serde_json::to_value(&input).unwrap();
        let path = format!("/api/v1/client/{verb}");
        let thread = std::thread::spawn(move || {
            let mut req = server
                .recv_timeout(Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(req.url(), path);
            assert_eq!(req.method(), &wrq_runner::test_http::Method::Post);
            let body: serde_json::Value = serde_json::from_reader(req.as_reader()).unwrap();
            assert_eq!(body, expected);
            let response = Response {
                version: wrq_core::PROTOCOL_VERSION,
                code: 64,
                error: Some("refused".into()),
                ..Response::default()
            };
            req.respond(
                wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                )
                .with_status_code(400),
            )
            .unwrap();
        });
        let error = read(&base, &input, Duration::from_secs(2)).unwrap_err();
        let remote = error.downcast_ref::<RemoteFault>().unwrap();
        assert_eq!((remote.code, remote.message.as_str()), (64, "refused"));
        thread.join().unwrap();
    }
}

// r[verify jobs.worktree-scope]
#[test]
fn generated_cancel_sends_scope_and_preserves_refusal() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let mut input = Request::new("cancel");
    input.worktree = Some("/my tree".into());
    let expected = serde_json::to_value(&input).unwrap();
    let thread = std::thread::spawn(move || {
        let mut request = server
            .recv_timeout(Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/api/v1/client/cancel");
        assert_eq!(request.method(), &wrq_runner::test_http::Method::Post);
        let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
        assert_eq!(body, expected);
        let response = Response {
            version: wrq_core::PROTOCOL_VERSION,
            code: 64,
            error: Some("no job in this scope".into()),
            ..Response::default()
        };
        request
            .respond(
                wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                )
                .with_status_code(400),
            )
            .unwrap();
    });
    let error = read(&base, &input, Duration::from_secs(2)).unwrap_err();
    let remote = error.downcast_ref::<RemoteFault>().unwrap();
    assert_eq!(
        (remote.code, remote.message.as_str()),
        (64, "no job in this scope")
    );
    thread.join().unwrap();
}

#[test]
fn generated_read_refusals_keep_exec_code_and_message() {
    for (status, code) in [(400, 64), (404, 64), (500, 70)] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let body = serde_json::to_string(&Response {
            version: wrq_core::PROTOCOL_VERSION,
            code,
            error: Some("coordinator refusal".into()),
            ..Response::default()
        })
        .unwrap();
        let thread = std::thread::spawn(move || {
            server
                .recv()
                .unwrap()
                .respond(
                    wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                )
                .unwrap();
        });
        let error = read(&base, &Request::new("series"), Duration::from_secs(2)).unwrap_err();
        let remote = error.downcast_ref::<RemoteFault>().unwrap();
        assert_eq!(remote.code, code);
        assert!(remote.message.contains("coordinator refusal"));
        thread.join().unwrap();
    }
}

#[test]
fn generated_status_reads_an_old_server_attempt_row() {
    let job: wrq_manager::Job = serde_json::from_value(serde_json::json!({
        "id":"abc", "name":"model", "source":{"project":"test", "worktree":"/a", "agent":null},
        "job_file":"", "args":[], "tree":"", "phase":"Ended", "outcome":null,
        "submitted_at":"1970-01-01T00:00:00.000Z", "cpu_ids":[], "attempt":null, "fault":null, "lease_until":"1970-01-01T00:00:00.000Z",
        "attempts":[{"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10}]
    })).unwrap();
    let response = Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs: vec![job],
        ..Response::default()
    };
    let mut body = serde_json::to_value(response).unwrap();
    let row = body["jobs"][0]["attempts"][0].as_object_mut().unwrap();
    for field in ["started_at", "ended_at", "waited_s"] {
        row.remove(field);
    }
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        let req = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        req.respond(wrq_runner::test_http::Response::from_string(
            body.to_string(),
        ))
        .unwrap();
    });
    let response = read(&base, &Request::new("status"), Duration::from_secs(2))
        .unwrap()
        .unwrap();
    thread.join().unwrap();
    assert_eq!(response.jobs[0].attempts[0].ran_s, 10);
    assert_eq!(response.jobs[0].attempts[0].started_at, None);
    assert_eq!(response.jobs[0].attempts[0].ended_at, None);
    assert_eq!(response.jobs[0].attempts[0].waited_s, None);
}

#[test]
fn generated_reads_match_exec_answers_and_queries() {
    let key = RunKey {
        project: "p & q".into(),
        job: "model".into(),
        configuration: "Spec.cfg".into(),
    };
    let mut runs = Request::new("runs");
    runs.runs = Some(RunQuery {
        key: key.clone(),
        outcome: Some("passed".into()),
        complete: Some(true),
        engine: Some("tlx".into()),
        spec_hash: Some("spec".into()),
        config_hash: Some("cfg".into()),
        comparable: Some(false),
    });
    let mut series = Request::new("series");
    series.id = Some("run 1".into());
    let mut status = Request::new("status");
    status.worktree = Some("/my tree".into());
    let mut ls = Request::new("ls");
    ls.id = Some("job 1".into());
    ls.worktree = Some("/my tree".into());
    for (request, query) in [(status, "worktree=%2Fmy+tree"), (ls, "worktree=%2Fmy+tree&id=job+1"), (Request::new("queue-status"), ""), (Request::new("capabilities"), ""), (runs, "project=p+%26+q&job=model&configuration=Spec.cfg&outcome=passed&complete=true&engine=tlx&spec_hash=spec&config_hash=cfg&comparable=false"), (series, "id=run+1")] {
        let mut response = Response { version: wrq_core::PROTOCOL_VERSION, ..Response::default() };
        match request.verb.as_str() {
            "capabilities" => response.tla_policy = Some(wrq_core::TlaPolicy::default()),
            "runs" => response.runs = Some(RunList { key: key.clone(), reference: Reference::default(), runs: vec![] }),
            "series" => response.series = Some(RunSeries { run: "run 1".into(), series: vec![] }),
            _ => {}
        }
        let body = serde_json::to_string(&response).unwrap();
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let path = format!("/api/v1/client/{}{}{}", request.verb, if query.is_empty() { "" } else { "?" }, query);
        let thread = std::thread::spawn(move || {
            let req = server.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
            assert_eq!(req.url(), path);
            req.respond(wrq_runner::test_http::Response::from_string(body)).unwrap();
        });
        let got = read(&base, &request, Duration::from_secs(2)).unwrap().unwrap();
        thread.join().unwrap();
        assert_eq!(serde_json::to_value(got).unwrap(), serde_json::to_value(response).unwrap());
    }
}

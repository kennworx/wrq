fn hold_private_blocking_reads(
    listener: &crate::replay_listener::Listener,
    context: &crate::http::ContextData,
    release: &tokio::sync::watch::Sender<bool>,
) {
    // Drive the real replay and wait projection dispatch on the private runtime,
    // replacing the blocking work with latches so the loads overlap deterministically.
    let (entered, started) = mpsc::channel();
    let hold = || {
        let blocking = listener.runtime.clone();
        let mut held = release.subscribe();
        let entered = entered.clone();
        move || {
            let _sent = entered.send(());
            let _released = blocking.block_on(held.wait_for(|released| *released));
        }
    };
    let peer = "127.0.0.1:1".parse().unwrap();
    let replays = context.replay_reads.available_permits();
    let waits = context.wait_slots.available_permits();
    for _ in 0..replays {
        let reads = Arc::clone(&context.replay_reads);
        let hold = hold();
        drop(listener.runtime.spawn(async move {
            crate::replay_listener::Direct {
                peer,
                blocking_cpu: Arc::default(),
            }
            .blocking(&reads, hold)
            .await
            .unwrap();
        }));
    }
    for _ in 0..waits {
        let slot = Arc::clone(&context.wait_slots).try_acquire_owned().unwrap();
        let hold = hold();
        drop(listener.runtime.spawn(async move {
            crate::replay_listener::DirectWait {
                peer,
                slot: Arc::new(slot),
            }
            .project(hold)
            .await
            .unwrap();
        }));
    }
    for _ in 0..replays + waits {
        started
            .recv_timeout(Duration::from_secs(1))
            .expect("private blocking read started");
    }
}

fn assert_client_read_parity(
    legacy: &str,
    address: &str,
    method: &str,
    path: &str,
    expected: u16,
    input: &[u8],
) -> Vec<u8> {
    let input_headers = if input.is_empty() {
        String::new()
    } else {
        format!(
            "Content-Type: text/plain\r\nContent-Length: {}\r\n",
            input.len()
        )
    };
    let (status, headers, body) = raw_request(address, method, path, &input_headers, input);
    let (legacy_status, legacy_headers, legacy_body) =
        raw_request(legacy, method, path, &input_headers, input);
    assert_eq!(
        (status, legacy_status),
        (expected, expected),
        "{method} {path}"
    );
    assert!(headers.iter().any(|(key, value)| {
        key.eq_ignore_ascii_case("server-timing") && value.starts_with("total;dur=")
    }));
    assert_eq!(stable_headers(headers), stable_headers(legacy_headers));
    assert_eq!(body, legacy_body, "{method} {path}");
    body
}

#[test]
fn direct_published_client_reads_preserve_legacy_wire() {
    let (fixture, address) = fixture();
    let _full = fixture.replay_context.replay_dispatch.reserve_all();
    let asks = fixture.ask_count.load(Ordering::Relaxed);
    let legacy = &fixture.address;
    for path in [CAPABILITIES, QUEUE_STATUS] {
        let query = format!("{path}?unused=hello%20world");
        assert_client_read_parity(legacy, &address, "GET", &query, 200, b"ignored body");
        assert_eq!(
            assert_client_read_parity(legacy, &address, "HEAD", path, 200, b""),
            b""
        );
        assert_client_read_parity(legacy, &address, "POST", path, 405, b"");
        let too_many_pairs = format!("{path}?{}x=y", "x=y&".repeat(64));
        assert_client_read_parity(legacy, &address, "GET", &too_many_pairs, 400, b"");
        assert_client_read_parity(legacy, &address, "POST", path, 500, &vec![b'x'; 1_048_577]);
    }
    let policy = assert_client_read_parity(legacy, &address, "GET", CAPABILITIES, 200, b"");
    let old: crate::Response = serde_json::from_slice(&policy).unwrap();
    assert_eq!(old.version, wrq_core::PROTOCOL_VERSION);
    assert!(old.tla_policy.is_some());

    let queue = |held| {
        let body = assert_client_read_parity(legacy, &address, "GET", QUEUE_STATUS, 200, b"");
        let old: crate::http_views_tests::legacy::ClientQueueStatus =
            serde_json::from_slice(&body).unwrap();
        assert_eq!(old.version, wrq_core::PROTOCOL_VERSION);
        assert_eq!(old.queue_hold.map(|hold| hold.reason).as_deref(), held);
        old.drain.unwrap()
    };
    assert_eq!(queue(None).jobs, []);
    fixture.configure(|coordinator| {
        coordinator.state.set_queue_hold(Some(wrq_core::QueueHold {
            since: wrq_core::UnixMillis::from_millis(1000),
            reason: "maintenance".into(),
        }));
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        // Keep wall-clock sampling from changing the bytes across requests.
        attempt.started_ms = crate::service::now() + 60_000;
        job.attempt = Some(crate::AttemptStatus::from(&attempt));
    });
    let drain = queue(Some("maintenance"));
    assert_eq!(drain.jobs.len(), 1);
    assert_eq!(drain.jobs[0].id, "job-1");
    assert!(drain.idle_in_s > 0);
    assert_eq!(fixture.ask_count.load(Ordering::Relaxed), asks);
}

#[test]
fn direct_published_client_reads_preserve_snapshot_errors() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.attempt = Some(crate::AttemptStatus::from(
        &crate::level_facts_tests::attempt_after("job-1", 0, &[]),
    ));
    job.job_file = "invalid".into();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    http.poll(&mut coordinator).unwrap();
    let legacy = http.address();
    assert_client_read_parity(&legacy, &address, "GET", QUEUE_STATUS, 400, b"");
    assert_client_read_parity(&legacy, &address, "HEAD", QUEUE_STATUS, 400, b"");
    assert_client_read_parity(&legacy, &address, "GET", CAPABILITIES, 200, b"");

    // Neither listener can ask the tick to fill in a missing publication.
    http.client_list_context().host_snapshot.store(None);
    for path in [CAPABILITIES, QUEUE_STATUS] {
        let body = assert_client_read_parity(&legacy, &address, "GET", path, 503, b"");
        let old: crate::Response = serde_json::from_slice(&body).unwrap();
        assert!(old.error.unwrap().ends_with("snapshot not yet available"));
        assert_client_read_parity(&legacy, &address, "HEAD", path, 503, b"");
    }
}

#[tokio::test]
async fn direct_read_dispatch_bounds_work_and_encoding_off_executor() {
    use axum::{body::Body, http::Request, middleware, response::Response};
    use tokio::sync::Semaphore;
    use tower::ServiceExt;

    let (fixture, _) = fixture();
    let slots = Arc::new(Semaphore::new(1));
    let slot = slots.try_acquire().unwrap();
    let executor = std::thread::current().id();
    let router = crate::http_adapter::read_router(Arc::clone(&fixture.replay_context))
        .layer(middleware::from_fn(
            move |request, next: middleware::Next| async move {
                let response: Response = next.run(request).await;
                // The generated service has serialized the reply at this point.
                assert_ne!(std::thread::current().id(), executor);
                response
            },
        ))
        .layer(middleware::from_fn_with_state(
            crate::replay_listener::ReadDispatch {
                slots: Arc::clone(&slots),
                deadline: crate::replay_listener::ReadDeadline::Unchanged,
            },
            crate::replay_listener::dispatch_read,
        ));
    let request = |path| Request::get(path).body(Body::empty()).unwrap();
    let paths = ["/api/v1/client/versions", CAPABILITIES, QUEUE_STATUS];
    for path in paths {
        let response = router.clone().oneshot(request(path)).await.unwrap();
        assert_eq!(response.status(), 503);
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), br#"{"error":"too many HTTP requests"}"#);
    }
    drop(slot);
    for path in paths {
        let response = router.clone().oneshot(request(path)).await.unwrap();
        assert_eq!(response.status(), 200);
    }
}

#[test]
fn direct_versions_preserve_missing_inventory_and_read_errors() {
    let (fixture, address) = fixture();
    let path = "/api/v1/client/versions";
    let (status, _, body) = direct_raw(&address, "GET", path, "");
    let (legacy_status, _, legacy_body) = fixture.raw("GET", path);
    assert_eq!((status, legacy_status), (200, 200));
    let actual = stable_version_body(&body);
    assert_eq!(actual["runner_versions"], serde_json::json!([]));
    assert_eq!(actual, stable_version_body(&legacy_body));

    std::fs::write(fixture.root.path().join("versions"), b"not a directory").unwrap();
    let (status, headers, body) = direct_raw(&address, "GET", path, "");
    let (legacy_status, legacy_headers, legacy_body) = fixture.raw("GET", path);
    assert_eq!((status, legacy_status), (500, 500));
    assert_eq!(stable_headers(headers), stable_headers(legacy_headers));
    assert_eq!(body, legacy_body);
    let error: crate::Response = serde_json::from_slice(&body).unwrap();
    assert_eq!(error.code, 70);
    let (status, headers, body) = direct_raw(&address, "HEAD", path, "");
    let (legacy_status, legacy_headers, legacy_body) = fixture.raw("HEAD", path);
    assert_eq!((status, legacy_status), (500, 500));
    assert_eq!(stable_headers(headers), stable_headers(legacy_headers));
    assert_eq!(body, legacy_body);
    assert_eq!(body, b"");
    assert_eq!(
        direct_raw(&address, "GET", "/api/v1/client/version", "").0,
        200
    );
}

#[test]
fn direct_versions_preserve_the_legacy_response_size_limit() {
    let (fixture, address) = fixture();
    let dir = fixture.root.path().join("versions/1.0.0");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("failed"), "x".repeat(16 * 1024 * 1024)).unwrap();
    let path = "/api/v1/client/versions";
    let (status, headers, body) = direct_raw(&address, "GET", path, "");
    let (legacy_status, legacy_headers, legacy_body) = fixture.raw("GET", path);
    assert_eq!((status, legacy_status), (413, 413));
    assert_eq!(stable_headers(headers), stable_headers(legacy_headers));
    // The size in the error can differ because usage and route costs are sampled.
    for body in [body, legacy_body] {
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let error = value["error"].as_str().unwrap();
        assert!(error.starts_with("/api/v1/client/versions: response is "));
        assert!(error.ends_with("bytes (limit 16777216)"));
    }
    let (status, headers, body) = direct_raw(&address, "HEAD", path, "");
    let (legacy_status, legacy_headers, legacy_body) = fixture.raw("HEAD", path);
    assert_eq!((status, legacy_status), (200, 200));
    assert_eq!(stable_headers(headers), stable_headers(legacy_headers));
    assert_eq!(body, legacy_body);
}

#[test]
fn direct_version_request_limit_precedes_generated_dispatch() {
    let (fixture, address) = fixture();
    let bytes = vec![b'x'; 1_048_577];
    let mut chunked = b"100001\r\n".to_vec();
    chunked.extend_from_slice(&bytes);
    chunked.extend_from_slice(b"\r\n0\r\n\r\n");
    for (method, path, headers, input) in [
        (
            "GET",
            "/api/v1/client/version",
            "Content-Length: 1048577\r\n",
            bytes.as_slice(),
        ),
        (
            "POST",
            "/api/v1/client/versions",
            "Transfer-Encoding: chunked\r\n",
            chunked.as_slice(),
        ),
        (
            "HEAD",
            "/api/v1/client/versions",
            "Content-Length: 1048577\r\n",
            bytes.as_slice(),
        ),
    ] {
        let (legacy_status, legacy_headers, legacy_body) =
            raw_request(&fixture.address, method, path, headers, input);
        let (status, headers, body) = raw_request(&address, method, path, headers, input);
        assert_eq!((status, legacy_status), (500, 500));
        assert_eq!(stable_headers(headers), stable_headers(legacy_headers));
        assert_eq!(body, legacy_body);
        let expected = b"500 Internal Server Error: request body too large";
        assert_eq!(
            body,
            if method == "HEAD" {
                &b""[..]
            } else {
                expected.as_slice()
            }
        );
    }
    let path = "/api/v1/client/versions";
    let headers = "Content-Length: 1048576\r\n";
    let body = &bytes[..1_048_576];
    let (status, direct, response) = raw_request(&address, "POST", path, headers, body);
    let (legacy_status, legacy, legacy_response) =
        raw_request(&fixture.address, "POST", path, headers, body);
    assert_eq!((status, legacy_status), (405, 405));
    assert_eq!(stable_headers(direct), stable_headers(legacy));
    assert_eq!(response, legacy_response);
}

#[test]
fn direct_listener_omits_other_client_operations() {
    use wrq_api::api::wrq::Operation;

    let (_fixture, address) = fixture();
    assert_eq!(direct_raw(&address, "GET", "/api/v1/status", "").0, 404);
    let submission = Operation::CLIENT_SUBMIT.as_ref().path;
    // The unknown route must answer without waiting for the announced body.
    // Sending that body races the listener closing after its early 404.
    let (status, _, _) = direct_raw(&address, "POST", submission, "Content-Length: 1048577\r\n");
    assert_eq!(
        status, 404,
        "an unmigrated path does not apply the client read cap"
    );
    for operation in Operation::ALL {
        let route = operation.as_ref();
        if !route.path.starts_with("/api/v1/client/")
            || [
                Operation::CLIENT_VERSION,
                Operation::CLIENT_VERSIONS,
                Operation::CLIENT_CAPABILITIES,
                Operation::CLIENT_QUEUE_STATUS,
                Operation::CLIENT_WAIT,
                Operation::CLIENT_LEASE,
                Operation::CLIENT_CANCEL,
                Operation::CLIENT_REPLAY,
                Operation::CLIENT_LS,
                Operation::CLIENT_STATUS,
                Operation::CLIENT_RUNS,
                Operation::CLIENT_SERIES,
            ]
            .iter()
            .any(|allowed| allowed.as_ref().path == route.path)
        {
            continue;
        }
        let (status, _, _) = direct_raw(&address, route.method.as_str(), route.path, "");
        assert_eq!(status, 404, "{} {}", route.method, route.path);
    }
}

fn stable_version_body(body: &[u8]) -> serde_json::Value {
    let mut value: serde_json::Value = serde_json::from_slice(body).unwrap();
    let fields = value.as_object_mut().unwrap();
    for name in ["runner_usage", "runner_cpu", "http_route_costs"] {
        fields.remove(name);
    }
    value
}

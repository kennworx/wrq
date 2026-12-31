#[test]
fn direct_version_reads_preserve_legacy_wire() {
    let (fixture, address) = fixture();
    // Version reads neither need the tick nor compete for replay admission.
    let _full = fixture.replay_context.replay_dispatch.reserve_all();
    let asks = fixture.ask_count.load(Ordering::Relaxed);
    let running = crate::switch::running_version();
    let binary = crate::switch::binary_of(fixture.root.path(), &running);
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    std::fs::write(&binary, b"abc").unwrap();
    for (operation, all) in [("version", false), ("versions", true)] {
        let path = format!("/api/v1/client/{operation}");
        for (method, expected) in [("GET", 200), ("HEAD", 200), ("POST", 405)] {
            let (status, headers, body) = direct_raw(&address, method, &path, "");
            let (legacy_status, legacy_headers, legacy_body) = fixture.raw(method, &path);
            assert_eq!(status, expected, "{method} {path}");
            assert_eq!(status, legacy_status);
            assert!(headers.iter().any(|(key, value)| {
                key.eq_ignore_ascii_case("server-timing") && value.starts_with("total;dur=")
            }));
            let mut stable = stable_headers(headers);
            let mut legacy_stable = stable_headers(legacy_headers);
            if method == "GET" {
                // The sampled CPU and route costs may change between calls.
                assert_eq!(
                    stable.remove("content-length").unwrap(),
                    body.len().to_string()
                );
                assert_eq!(
                    legacy_stable.remove("content-length").unwrap(),
                    legacy_body.len().to_string()
                );
                serde_json::from_slice::<crate::http_route_costs::PreviousClientVersion>(&body)
                    .expect("previous client decodes the private response");
                let actual: crate::Response = serde_json::from_slice(&body).unwrap();
                assert_eq!(actual.version, wrq_core::PROTOCOL_VERSION);
                assert_eq!(actual.runner_version.as_deref(), Some(running.as_str()));
                assert_eq!(
                    actual.runner_sha256.as_deref(),
                    Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
                );
                assert_eq!(actual.runner_versions.is_some(), all);
                assert_eq!(
                    stable_version_body(&body),
                    stable_version_body(&legacy_body)
                );
            } else {
                assert_eq!(body, legacy_body);
            }
            assert_eq!(stable, legacy_stable);
        }
    }
    assert_eq!(fixture.ask_count.load(Ordering::Relaxed), asks);
}

const CANCEL: &str = "/api/v1/client/cancel";

#[test]
fn direct_client_cancel_preserves_legacy_wire() {
    let (fixture, address) = fixture();
    let mut cancel = crate::Request::new("cancel");
    cancel.id = Some("job-1".into());
    cancel.worktree = Some("/foreign".into());
    let foreign = serde_json::to_vec(&cancel).unwrap();
    cancel.worktree = Some("/a".into());
    let own = serde_json::to_vec(&cancel).unwrap();
    cancel.id = Some("missing".into());
    let unknown = serde_json::to_vec(&cancel).unwrap();
    let oversized = vec![b'x'; 1_048_577];
    let bad_query = format!("{CANCEL}?{}", "x=y&".repeat(65));
    for (method, path, media, input, expected) in [
        ("POST", CANCEL, "application/json", foreign.as_slice(), 400),
        ("POST", CANCEL, "application/json", unknown.as_slice(), 400),
        ("POST", CANCEL, "text/plain", own.as_slice(), 415),
        ("POST", CANCEL, "application/json", b"{", 400),
        ("POST", &bad_query, "text/plain", b"{", 400),
        ("POST", &bad_query, "text/plain", oversized.as_slice(), 500),
        ("GET", CANCEL, "application/json", own.as_slice(), 405),
        ("OPTIONS", CANCEL, "application/json", &[][..], 405),
        ("POST", CANCEL, "application/json", own.as_slice(), 200),
    ] {
        let headers = format!(
            "Content-Type: {media}\r\nContent-Length: {}\r\n",
            input.len()
        );
        let call = |address| {
            fixture.configure(|coordinator| {
                let job = coordinator.state.jobs.get_mut("job-1").unwrap();
                job.phase = wrq_runner::Phase::Running;
                job.stopping_ms = None;
            });
            let (status, headers, mut body) = raw_request(address, method, path, &headers, input);
            assert_eq!(status, expected, "{method} {path}");
            assert!(headers.iter().any(|(key, value)| {
                key.eq_ignore_ascii_case("server-timing") && value.starts_with("total;dur=")
            }));
            if status == 200 {
                let answer: crate::Response = serde_json::from_slice(&body).unwrap();
                assert_eq!(answer.jobs[0].phase, wrq_runner::Phase::Stopping);
                let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert!(value["jobs"][0]["stopping_at"].is_string());
                value["jobs"][0]["stopping_at"] = "1970-01-01T00:00:00.000Z".into();
                body = serde_json::to_vec(&value).unwrap();
            }
            fixture.configure(move |coordinator| {
                let phase = coordinator.state.jobs["job-1"].phase;
                assert_eq!(phase == wrq_runner::Phase::Stopping, expected == 200);
            });
            (stable_headers(headers), body)
        };
        let old = call(&fixture.address);
        assert_eq!(call(&address), old);
    }
}

// r[verify jobs.manager-override]
#[test]
fn direct_client_cancel_checks_manager_credential_on_the_tick() {
    use std::os::unix::fs::PermissionsExt as _;

    let (fixture, address) = fixture();
    let file = fixture.root.path().join("manager");
    let credential = crate::ManagerCredential("fixture-manager-credential".into());
    std::fs::write(&file, &credential.0).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    fixture.configure(move |coordinator| {
        let mut config = coordinator.state.ledger.config().clone();
        config.manager_credential_file = Some(file);
        coordinator.state.ledger.reload(config);
    });
    let mut cancel = crate::Request::new("cancel");
    cancel.id = Some("job-1".into());
    cancel.worktree = Some("/foreign".into());
    for (supplied, status) in [
        (crate::ManagerCredential("invalid".into()), 400),
        (credential, 200),
    ] {
        cancel.manager_credential = Some(supplied);
        let input = serde_json::to_vec(&cancel).unwrap();
        let headers = format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            input.len()
        );
        let call = |address| {
            fixture.configure(|coordinator| {
                let job = coordinator.state.jobs.get_mut("job-1").unwrap();
                job.phase = wrq_runner::Phase::Running;
                job.stopping_ms = None;
                job.manager_note = None;
            });
            let (actual, headers, body) = raw_request(address, "POST", CANCEL, &headers, &input);
            assert_eq!(actual, status);
            let answer: crate::Response = serde_json::from_slice(&body).unwrap();
            if status == 200 {
                // The successful privileged cancel stamps the current stop time.
                let mut value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                value["jobs"][0]["stopping_at"] = "1970-01-01T00:00:00.000Z".into();
                assert_eq!(
                    answer.jobs[0].manager_note.as_deref(),
                    Some("cancelled by the Manager")
                );
                assert!(!String::from_utf8(body)
                    .unwrap()
                    .contains("fixture-manager-credential"));
                (stable_headers(headers), value)
            } else {
                assert!(answer
                    .error
                    .unwrap()
                    .contains("Manager credential absent or invalid"));
                (
                    stable_headers(headers),
                    serde_json::from_slice(&body).unwrap(),
                )
            }
        };
        assert_eq!(call(&address), call(&fixture.address));
    }
}

#[test]
fn direct_client_cancel_survives_disconnect_and_refuses_before_enqueue() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    let wake = http.take_wake();
    http.poll_bounded(&mut coordinator).unwrap();
    let context = http.client_list_context();
    let slots = &context.cancel_slots;
    let held = u32::try_from(slots.available_permits() - 1).unwrap();
    let _other_slots = Arc::clone(slots).try_acquire_many_owned(held).unwrap();

    let mut cancel = crate::Request::new("cancel");
    cancel.id = Some("job-1".into());
    let body = serde_json::to_string(&cancel).unwrap();
    let mut socket = connect(&address);
    let peer = socket.local_addr().unwrap();
    write!(socket, "POST {CANCEL} HTTP/1.1\r\nHost: fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    wake.recv_timeout(Duration::from_millis(700)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    socket.shutdown(std::net::Shutdown::Write).unwrap();
    assert_closed(&mut socket);
    drop(socket);
    assert_eq!(slots.available_permits(), 0);

    // A second peer never sends its body. Refusal must not wait for it or the tick.
    let mut refused = connect(&address);
    write!(
        refused,
        "POST {CANCEL} HTTP/1.1\r\nHost: fixture\r\nContent-Length: 10\r\n\r\n"
    )
    .unwrap();
    let (status, _, body) = reply(&mut BufReader::new(refused));
    assert_eq!(status, 503);
    let answer: crate::Response = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        answer.error.as_deref(),
        Some("the runner did not accept the request (cancel); retry")
    );
    assert_eq!(direct_raw(&address, "GET", CAPABILITIES, "").0, 200);
    assert_eq!(
        coordinator.state.jobs["job-1"].phase,
        wrq_runner::Phase::Queued
    );

    http.poll_bounded(&mut coordinator).unwrap();
    assert_eq!(
        coordinator.state.jobs["job-1"].outcome,
        Some(wrq_runner::Outcome::Cancelled)
    );
    http.poll_bounded(&mut coordinator).unwrap();
    let costs = http.take_request_costs();
    assert_eq!(costs.len(), 1, "{costs:?}");
    assert!(costs[0].starts_with(&format!("http path={CANCEL:?} client={peer} elapsed_ms=")));
    wait_for(|| slots.available_permits() == 1);
}

const LEASE: &str = "/api/v1/client/lease";
const LEASE_JOB: &str = "/api/v1/client/lease?id=job-1&worktree=%2Fowner";
const LEASE_HEADER: &str = "X-Wrq-Lease: synthetic-renewal-fixture\r\n";
const LEASE_CREDENTIAL: &str = "synthetic-renewal-fixture";

fn seed_lease(coordinator: &mut crate::Manager<crate::SqliteStore>) {
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.source.worktree = "/owner".into();
    job.lease = Some(LEASE_CREDENTIAL.into());
    coordinator.lease_deadlines.renew_until(
        "job-1",
        LEASE_CREDENTIAL,
        wrq_core::UnixMillis::from_millis(1),
    );
}

#[test]
fn direct_client_lease_preserves_legacy_wire_and_renewal_count() {
    // The previous client only consumes this acknowledgement on success.
    #[derive(serde::Deserialize)]
    struct PreviousRenewal {
        renewed: bool,
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let fixture = Fixture::spawn_with_replay(
        seed_lease,
        |_| Arc::new(crate::http_attempt_log::NoHistory),
        false,
        Some(listener),
    );
    let oversized = vec![b'x'; 1_048_577];
    let malformed = format!("{LEASE_JOB}&{}x=y", "x=y&".repeat(64));
    for (method, path, headers, input, status, renewals) in [
        ("GET", LEASE_JOB, LEASE_HEADER, &[][..], 405, 0),
        ("POST", LEASE_JOB, "", &oversized, 500, 0),
        ("POST", &malformed, LEASE_HEADER, &[], 400, 0),
        ("POST", LEASE, LEASE_HEADER, &[], 400, 0),
        ("POST", LEASE_JOB, "", &[], 400, 0),
        (
            "POST",
            LEASE_JOB,
            "X-Wrq-Lease: synthetic-wrong\r\n",
            &[],
            400,
            0,
        ),
        (
            "POST",
            "/api/v1/client/lease?id=job-1&worktree=/other",
            LEASE_HEADER,
            &[],
            400,
            0,
        ),
        ("POST", LEASE_JOB, LEASE_HEADER, b"ignored body", 200, 1),
    ] {
        let headers = if input.is_empty() {
            headers.to_owned()
        } else {
            format!("{headers}Content-Length: {}\r\n", input.len())
        };
        let call = |address| {
            fixture.configure(|coordinator| {
                seed_lease(coordinator);
                coordinator.lease_revision = 0;
            });
            let (actual_status, wire_headers, body) =
                raw_request(address, method, path, &headers, input);
            assert_eq!(actual_status, status, "{method} {path}");
            assert!(wire_headers.iter().any(|(key, value)| {
                key.eq_ignore_ascii_case("server-timing") && value.starts_with("total;dur=")
            }));
            assert!(!body
                .windows(LEASE_CREDENTIAL.len())
                .any(|bytes| bytes == LEASE_CREDENTIAL.as_bytes()));
            if status == 200 {
                assert!(
                    serde_json::from_slice::<PreviousRenewal>(&body)
                        .unwrap()
                        .renewed
                );
            }
            fixture.configure(move |coordinator| {
                assert_eq!(coordinator.lease_revision, renewals);
                let deadline = coordinator
                    .lease_deadlines
                    .deadline("job-1", LEASE_CREDENTIAL)
                    .unwrap();
                assert_eq!(
                    deadline > wrq_core::UnixMillis::from_millis(1),
                    renewals != 0
                );
            });
            (stable_headers(wire_headers), body)
        };
        assert_eq!(call(&address), call(&fixture.address));
    }

    // After expiry has been settled, the correct credential still gets the
    // existing acknowledgement, but the ended job's deadline does not advance.
    fixture.configure(|coordinator| {
        seed_lease(coordinator);
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.lease_expired = true;
        coordinator
            .lease_deadlines
            .remove("job-1", LEASE_CREDENTIAL);
        coordinator.lease_revision = 0;
    });
    let (status, headers, body) = direct_raw(&address, "POST", LEASE_JOB, LEASE_HEADER);
    let (old_status, old_headers, old_body) =
        fixture.raw_with_headers("POST", LEASE_JOB, LEASE_HEADER);
    assert_eq!((status, old_status), (200, 200));
    assert_eq!(body, old_body);
    assert_eq!(stable_headers(headers), stable_headers(old_headers));
    fixture.configure(|coordinator| {
        assert_eq!(coordinator.lease_revision, 0);
        assert!(coordinator
            .lease_deadlines
            .deadline("job-1", LEASE_CREDENTIAL)
            .is_none());
    });
}

#[test]
fn direct_client_lease_holds_admission_until_the_tick_even_after_reply_loss() {
    use crate::Store as _;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let initial_job = coordinator.state.jobs.get("job-1").unwrap();
    let initial_credential = initial_job.lease.clone();
    let initial_deadline = initial_job.lease_until;
    seed_lease(&mut coordinator);
    let revision = coordinator.lease_revision;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    http.poll(&mut coordinator).unwrap();
    let context = http.client_list_context();
    let slots = &context.lease_slots;
    let held = u32::try_from(slots.available_permits() - 1).unwrap();
    let _other_slots = Arc::clone(slots).try_acquire_many_owned(held).unwrap();
    let mut socket = connect(&address);
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(
        socket,
        "POST {LEASE_JOB} HTTP/1.1\r\nHost: fixture\r\n{LEASE_HEADER}\r\n"
    )
    .unwrap();
    wait_for(|| slots.available_permits() == 0);
    assert_closed(&mut socket);
    assert_eq!(slots.available_permits(), 0);

    // A second renewal is refused before enqueue; an unrelated read can still run.
    let (status, _, body) = direct_raw(&address, "POST", LEASE_JOB, LEASE_HEADER);
    assert_eq!(status, 503);
    let reply: crate::Response = serde_json::from_slice(&body).unwrap();
    assert!(reply.error.unwrap().contains("did not accept"));
    assert_eq!(
        direct_raw(&address, "GET", "/api/v1/client/version", "").0,
        200
    );
    assert_eq!(coordinator.lease_revision, revision);
    http.poll(&mut coordinator).unwrap();
    assert_eq!(coordinator.lease_revision, revision + 1);
    assert_eq!(slots.available_permits(), 1);
    http.poll(&mut coordinator).unwrap();
    assert_eq!(coordinator.lease_revision, revision + 1);
    let saved = crate::SqliteStore::open(&root.path().join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    let saved_job = saved.jobs.get("job-1").unwrap();
    let credential_unchanged = saved_job.lease == initial_credential;
    assert!(credential_unchanged);
    assert_eq!(saved_job.lease_until, initial_deadline);
}

const WAIT: &str = "/api/v1/client/wait";
const WAIT_JOB: &str = "/api/v1/client/wait?id=job-1";

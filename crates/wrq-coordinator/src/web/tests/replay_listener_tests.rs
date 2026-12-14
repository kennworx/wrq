use super::{request, wait_for, Fixture, EOF, ORDINARY};
use crate::replay_http;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{atomic::Ordering, mpsc, Arc},
    time::{Duration, Instant},
};

const DATA: &str = "/api/v1/client/replay?id=job-1&seq=4096&offset=0&attempt=1";

fn fixture() -> (Fixture, String) {
    fixture_for(true)
}

fn fixture_for(direct: bool) -> (Fixture, String) {
    let listener = direct.then(|| TcpListener::bind("127.0.0.1:0").unwrap());
    let address = listener
        .as_ref()
        .map(|listener| listener.local_addr().unwrap().to_string());
    let fixture = Fixture::spawn_with_replay(
        |coordinator| {
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            job.phase = wrq_runner::Phase::Running;
            job.outcome = None;
        },
        |_| Arc::new(crate::http_attempt_log::NoHistory),
        false,
        listener,
    );
    super::log(&fixture, &[(4096, "Stdout", "retained", true)], false);
    let address = address.unwrap_or_else(|| fixture.address.clone());
    (fixture, address)
}

fn connect(address: &str) -> TcpStream {
    let socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_millis(700)))
        .unwrap();
    socket
}

fn get(socket: &mut TcpStream, path: &str) {
    write!(socket, "GET {path} HTTP/1.1\r\nHost: fixture\r\n\r\n").unwrap();
}

fn reply(reader: &mut BufReader<TcpStream>) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut head = String::new();
    reader.read_line(&mut head).unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut headers = Vec::new();
    loop {
        head.clear();
        assert_ne!(reader.read_line(&mut head).unwrap(), 0);
        if head == "\r\n" {
            break;
        }
        let (key, value) = head.trim_end().split_once(": ").unwrap();
        headers.push((key.to_ascii_lowercase(), value.to_owned()));
    }
    let length = headers
        .iter()
        .find(|(key, _)| key == "content-length")
        .map_or(0, |(_, length)| length.parse::<usize>().unwrap());
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    (status, headers, body)
}

#[test]
fn direct_replay_disconnect_returns_shared_slot_before_deadline() {
    let (fixture, address) = fixture();
    let context = &fixture.replay_context;
    let mut socket = connect(&address);
    get(&mut socket, EOF);
    wait_for(|| context.poll_clock.replay_parked.load(Ordering::Acquire) > 0);
    assert!(!context.replay_dispatch.all_slots_available());
    drop(socket);
    let started = Instant::now();
    wait_for(|| context.replay_dispatch.all_slots_available());
    assert!(started.elapsed() < Duration::from_millis(700));
}

#[test]
fn direct_replay_overflow_closes_a_persistent_pipeline_without_blocking_ordinary() {
    let (fixture, address) = fixture();
    let _full = fixture.replay_context.replay_dispatch.reserve_all();
    let mut socket = connect(&address);
    let line = format!("GET {EOF} HTTP/1.1\r\nHost: fixture\r\n\r\n");
    socket
        .write_all(format!("{line}{line}").as_bytes())
        .unwrap();
    assert_eq!(request(&fixture.address, "GET", ORDINARY, "").0, 200);
    let mut reader = BufReader::new(socket);
    let (status, headers, body) = reply(&mut reader);
    assert_eq!(status, 503);
    assert!(headers.contains(&("connection".into(), "close".into())));
    assert_eq!(reader.read(&mut [0; 1]).unwrap(), 0);
    let (legacy_status, legacy_headers, legacy_body) = fixture.raw("GET", EOF);
    assert_eq!((status, body), (legacy_status, legacy_body));
    assert_eq!(stable_headers(headers), stable_headers(legacy_headers));
}

#[test]
fn direct_replay_deadline_closes_a_pipeline_stalled_at_its_first_request() {
    let (fixture, address) = fixture();
    let (release, blocked) = mpsc::channel();
    let (entered, ready) = mpsc::channel();
    let (ack, _ignore) = mpsc::sync_channel(1);
    fixture
        .commands
        .send(super::super::Command::Configure(
            Box::new(move |_| {
                entered.send(()).unwrap();
                let _result = blocked.recv_timeout(Duration::from_secs(4));
            }),
            ack,
        ))
        .unwrap();
    ready.recv_timeout(Duration::from_secs(1)).unwrap();
    let mut socket = connect(&address);
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    get(&mut socket, "/api/v1/client/replay?id=job-1&seq=0&offset=0");
    wait_for(|| !fixture.replay_context.replay_dispatch.all_slots_available());
    let _full = fixture.replay_context.replay_dispatch.reserve_remaining();
    get(&mut socket, EOF);
    let started = Instant::now();
    assert_eq!(request(&fixture.address, "GET", ORDINARY, "").0, 200);
    assert!(started.elapsed() < Duration::from_millis(700));
    assert_closed(&mut socket);
    release.send(()).unwrap();
}

#[tokio::test]
async fn direct_replay_accept_error_backs_off_before_retry() {
    let started = Instant::now();
    crate::replay_listener::backoff_accept_error(std::io::Error::other("fixture accept error"))
        .await;
    assert!(started.elapsed() >= Duration::from_millis(25));
}

fn assert_closed(socket: &mut TcpStream) {
    match socket.read(&mut [0; 1]) {
        Ok(count) => assert_eq!(count, 0),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset),
    }
}

#[test]
fn direct_replay_waits_for_tick_start_and_closes_on_shutdown() {
    use crate::replay_listener::bind;
    assert!(bind(None).unwrap().is_none());
    assert!(bind(Some("".into())).unwrap().is_none());
    bind(Some("invalid".into())).unwrap_err();
    let listener = bind(Some("127.0.0.1:0".into())).unwrap().unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Running;
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    let mut socket = connect(&address);
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    get(&mut socket, EOF);
    assert!(matches!(
        socket.read(&mut [0; 1]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
    http.poll(&mut coordinator).unwrap();
    let context = http.client_list_context();
    wait_for(|| context.poll_clock.replay_parked.load(Ordering::Acquire) > 0);
    drop(http);
    assert_closed(&mut socket);
    assert!(context.replay_dispatch.all_slots_available());
    let prebound = TcpListener::bind("127.0.0.1:0").unwrap();
    drop(crate::replay_listener::Listener::new(prebound, context).unwrap());
}

fn stable_headers(headers: Vec<(String, String)>) -> std::collections::BTreeMap<String, String> {
    headers
        .into_iter()
        .filter_map(|(key, value)| {
            let key = key.to_ascii_lowercase();
            match key.as_str() {
                "content-type" | "content-length" | "access-control-allow-origin" | "allow" => {
                    Some((key, value))
                }
                _ => None,
            }
        })
        .collect()
}

#[test]
fn direct_replay_pipeline_preserves_legacy_wire_and_cursor() {
    let (fixture, address) = fixture();
    let mut socket = connect(&address);
    let line = format!("GET {DATA} HTTP/1.1\r\nHost: fixture\r\n\r\n");
    socket
        .write_all(format!("{line}{line}").as_bytes())
        .unwrap();
    let mut reader = BufReader::new(socket);
    let (legacy_status, legacy_headers, legacy_body) = fixture.raw("GET", DATA);
    for _ in 0..2 {
        let (status, headers, body) = reply(&mut reader);
        assert_eq!(status, 200);
        assert_eq!(status, legacy_status);
        assert_eq!(body, br#"{"next":{"seq":4097,"offset":0},"text":"retained\n","stream":"stdout","service":"job","gap":false,"ended":false,"exit_code":null,"phase":"running","more":false,"attempt":1,"attempt_changed":false}"#);
        assert_eq!(body, legacy_body);
        assert!(headers
            .iter()
            .any(|(key, value)| key == "server-timing" && value.starts_with("total;dur=")));
        assert_eq!(
            stable_headers(headers),
            stable_headers(legacy_headers.clone())
        );
    }
    // An initial cursor exercises the tick bridge; the parked continuation above does not need it.
    let first = "/api/v1/client/replay?id=job-1&seq=0&offset=0";
    let (legacy_status, legacy_headers, legacy_body) = fixture.raw("GET", first);
    get(reader.get_mut(), first);
    let (status, headers, body) = reply(&mut reader);
    assert_eq!((status, &body), (legacy_status, &legacy_body));
    assert_eq!(stable_headers(headers), stable_headers(legacy_headers));
    let old: super::super::old_replay_wire_tests::ClientReplay =
        serde_json::from_slice(&body).unwrap();
    assert_eq!(old.wait_job.unwrap().job.id, "job-1");
    assert_eq!(old.next.seq, 4097);
}

fn direct_raw(
    address: &str,
    method: &str,
    path: &str,
    headers: &str,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    raw_request(address, method, path, headers, b"")
}

fn raw_request(
    address: &str,
    method: &str,
    path: &str,
    headers: &str,
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut socket = connect(address);
    socket
        .set_read_timeout(Some(Duration::from_millis(4000)))
        .unwrap();
    let http_version = if body.is_empty() { "1.0" } else { "1.1" };
    write!(
        socket,
        "{method} {path} HTTP/{http_version}\r\nHost: fixture\r\nConnection: close\r\n{headers}\r\n"
    )
    .unwrap();
    socket.write_all(body).unwrap();
    let mut response = Vec::new();
    socket.read_to_end(&mut response).unwrap();
    let split = response
        .windows(4)
        .position(|part| part == b"\r\n\r\n")
        .unwrap();
    let (head, tail) = response.split_at(split);
    let mut lines = std::str::from_utf8(head).unwrap().lines();
    let status = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|line| line.split_once(": "))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    (status, headers, tail.get(4..).unwrap().to_vec())
}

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
                let stopped = answer.jobs[0].stopping_ms.unwrap();
                body = String::from_utf8(body)
                    .unwrap()
                    .replace(&format!("\"stopping_ms\":{stopped}"), "\"stopping_ms\":0")
                    .into_bytes();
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
                value["jobs"][0]["stopping_ms"] = 0.into();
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

fn seed_lease(coordinator: &mut crate::Coordinator<crate::SqliteStore>) {
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.source.worktree = "/owner".into();
    job.lease = Some(LEASE_CREDENTIAL.into());
    coordinator
        .lease_deadlines
        .renew("job-1", LEASE_CREDENTIAL, 1, 0);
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
                assert_eq!(deadline > 1, renewals != 0);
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

#[test]
fn direct_client_wait_preserves_legacy_wire() {
    #[derive(serde::Deserialize)]
    struct PreviousWait {
        ended: bool,
        exit_code: Option<i32>,
        outcome: Option<wrq_runner::Outcome>,
    }

    let (fixture, address) = fixture();
    let legacy = &fixture.address;
    let _full = fixture.replay_context.replay_dispatch.reserve_all();
    for (method, path, status) in [
        ("GET", WAIT, 400),
        ("GET", "/api/v1/client/wait?id=absent", 404),
        ("HEAD", "/api/v1/client/wait?id=absent", 404),
        ("POST", WAIT, 405),
    ] {
        assert_client_read_parity(legacy, &address, method, path, status, b"");
    }
    let malformed = format!("{WAIT}?{}x=y", "x=y&".repeat(64));
    assert_client_read_parity(legacy, &address, "GET", &malformed, 400, b"");
    assert_client_read_parity(legacy, &address, "POST", WAIT, 500, &vec![b'x'; 1_048_577]);
    let body = assert_client_read_parity(legacy, &address, "GET", WAIT_JOB, 200, b"ignored");
    let quiet: PreviousWait = serde_json::from_slice(&body).unwrap();
    assert!(!quiet.ended);
    assert!(quiet.exit_code.is_none());
    assert!(quiet.outcome.is_none());
    let current: wrq_api::types::ClientWaitResult = serde_json::from_slice(&body).unwrap();
    assert_eq!(current.original_selection.unwrap().name, "gate");
    fixture.configure(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
    });
    let body = assert_client_read_parity(legacy, &address, "GET", WAIT_JOB, 200, b"");
    let prior: PreviousWait = serde_json::from_slice(&body).unwrap();
    assert!(prior.ended);
    assert_eq!(prior.exit_code, Some(0));
    assert_eq!(prior.outcome, Some(wrq_runner::Outcome::Passed));
}

#[test]
fn direct_client_wait_wakes_on_the_same_phase_change_as_legacy() {
    use crate::http_replay::TestPollTime;

    let (fixture, address) = fixture();
    let (pending, observing) = mpsc::channel();
    *fixture.poll_clock.lock().unwrap() = Some(TestPollTime {
        now: Instant::now(),
        pending: Some(pending),
    });
    let mut legacy = BufReader::new(connect(&fixture.address));
    get(legacy.get_mut(), WAIT_JOB);
    observing.recv_timeout(Duration::from_secs(1)).unwrap();
    let mut private = BufReader::new(connect(&address));
    get(private.get_mut(), WAIT_JOB);
    let context = &fixture.replay_context;
    wait_for(|| context.poll_clock.wait_parked.load(Ordering::Acquire) > 0);
    fixture.configure(|coordinator| {
        coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Stopping;
    });
    let (status, headers, body) = reply(&mut private);
    let (legacy_status, legacy_headers, legacy_body) = reply(&mut legacy);
    assert_eq!((status, legacy_status), (200, 200));
    assert_eq!(
        stable_headers(headers.clone()),
        stable_headers(legacy_headers)
    );
    assert_eq!(body, legacy_body);
    assert!(wait_ms(&headers) < 250.0);
}

#[test]
fn direct_client_wait_observes_completion_during_pool_idle() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    http.poll(&mut coordinator).unwrap();
    let context = http.client_list_context();
    let mut client = BufReader::new(connect(&address));
    get(client.get_mut(), WAIT_JOB);
    let guard = Instant::now() + Duration::from_secs(1);
    while context.poll_clock.wait_parked.load(Ordering::Acquire) == 0 {
        assert!(Instant::now() < guard);
        http.poll(&mut coordinator).unwrap();
        std::thread::yield_now();
    }
    // Mirror the pool order: poll the inbox, settle and publish during the tick,
    // then idle longer than the remaining private wait time.
    wrq_runner::clock::sleep_blocking(Duration::from_millis(175));
    http.poll(&mut coordinator).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Ended;
    job.outcome = Some(wrq_runner::Outcome::Passed);
    http.publish_list_snapshot(&mut coordinator);
    crate::pool_service::idle(
        &mut Some(http),
        &mut coordinator,
        &mut crate::service::PassTiming::new(),
    )
    .unwrap();
    let (status, _, body) = reply(&mut client);
    let result: wrq_api::types::ClientWaitResult = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, 200);
    assert!(
        result.ended,
        "completion was published before the wait deadline"
    );
    assert_eq!(result.exit_code, Some(0));

    // Without an HTTP listener the pool keeps the same idle interval.
    let started = Instant::now();
    crate::pool_service::idle(
        &mut None,
        &mut coordinator,
        &mut crate::service::PassTiming::new(),
    )
    .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(100));
}

fn wait_ms(headers: &[(String, String)]) -> f64 {
    headers
        .iter()
        .find(|(key, _)| key == "server-timing")
        .unwrap()
        .1
        .strip_prefix("total;dur=")
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn direct_client_wait_keeps_its_deadline_through_advisory_wakes() {
    let (fixture, address) = fixture();
    let context = &fixture.replay_context;
    let mut socket = BufReader::new(connect(&address));
    get(socket.get_mut(), WAIT_JOB);
    wait_for(|| context.poll_clock.wait_parked.load(Ordering::Acquire) > 0);
    wrq_runner::clock::sleep_blocking(Duration::from_millis(120));
    fixture.configure(|_| {});
    wait_for(|| context.poll_clock.wait_parked.load(Ordering::Acquire) > 1);
    let (status, headers, _) = reply(&mut socket);
    assert_eq!(status, 200);
    assert!((245.0..350.0).contains(&wait_ms(&headers)));
    assert_eq!(context.wait_changes.receiver_count(), 0);
    assert_eq!(context.wait_slots.available_permits(), 32);
}

#[test]
fn direct_client_wait_overload_and_disconnect_leave_ordinary_reads_available() {
    let (fixture, address) = fixture();
    let context = &fixture.replay_context;
    let reserved = Arc::clone(&context.wait_slots)
        .try_acquire_many_owned(27)
        .unwrap();
    let started = Instant::now();
    let parked: Vec<_> = (0..5)
        .map(|_| {
            let mut socket = connect(&address);
            get(&mut socket, WAIT_JOB);
            socket
        })
        .collect();
    wait_for(|| context.poll_clock.wait_parked.load(Ordering::Acquire) >= 5);
    let (status, headers, body) = direct_raw(&address, "GET", WAIT_JOB, "");
    assert_eq!(status, 503);
    assert_eq!(stable_headers(headers)["access-control-allow-origin"], "*");
    assert_eq!(body, br#"{"error":"too many HTTP requests"}"#);
    let (status, post_headers, post_body) = direct_raw(&address, "POST", WAIT, "");
    assert_eq!((status, post_body), (503, body));
    assert!(!stable_headers(post_headers).contains_key("allow"));
    assert_eq!(direct_raw(&address, "GET", CAPABILITIES, "").0, 200);
    assert_eq!(context.wait_changes.receiver_count(), 5);
    drop(parked);
    wait_for(|| context.wait_slots.available_permits() == 5);
    assert!(started.elapsed() < Duration::from_millis(250));
    assert_eq!(context.wait_changes.receiver_count(), 0);
    drop(reserved);
}

#[test]
fn direct_client_wait_bounds_a_stalled_first_tick_read() {
    let (fixture, address) = fixture();
    let (stalled, tick_stalled) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            fixture.configure(move |_| {
                stalled.send(()).unwrap();
                let _resumed = release.recv_timeout(Duration::from_secs(1));
            })
        });
        tick_stalled.recv_timeout(Duration::from_secs(1)).unwrap();
        let (status, headers, _) = direct_raw(&address, "GET", WAIT_JOB, "");
        assert_eq!(status, 503);
        assert!((245.0..350.0).contains(&wait_ms(&headers)));
        assert_eq!(fixture.replay_context.wait_changes.receiver_count(), 0);
        assert_eq!(fixture.replay_context.wait_slots.available_permits(), 31);
        resume.send(()).unwrap();
    });
    wait_for(|| fixture.replay_context.wait_slots.available_permits() == 32);
}

const CAPABILITIES: &str = "/api/v1/client/capabilities";
const QUEUE_STATUS: &str = "/api/v1/client/queue-status";
const LS: &str = "/api/v1/client/ls";

const STATUS: &str = "/api/v1/client/status";
const RUNS: &str = "/api/v1/client/runs";
const RUN_KEY: &str = "project=p&job=model&configuration=Spec.cfg";
const SERIES: &str = "/api/v1/client/series";

#[test]
fn direct_client_series_preserves_levels_validation_and_legacy_wire() {
    use crate::{
        store_tests::{level, run},
        Store as _,
    };

    let (fixture, address) = fixture();
    let levels = vec![level(1), level(3), level(7)];
    let stored = levels.clone();
    fixture.configure(move |coordinator| {
        coordinator
            .store
            .record_run(&run("model+sample", "Spec.cfg", 100), &stored)
            .unwrap();
        coordinator
            .store
            .record_run(&run("empty", "Spec.cfg", 200), &[])
            .unwrap();
    });
    for (id, query, expected) in [
        (
            "model+sample",
            "id=unknown&id=model%2Bsample&unused=x",
            levels.as_slice(),
        ),
        ("empty", "id=empty", &[][..]),
    ] {
        let body = assert_client_read_parity(
            &fixture.address,
            &address,
            "GET",
            &format!("{SERIES}?{query}"),
            200,
            b"ignored",
        );
        let generated: wrq_api::types::ClientSeries = serde_json::from_slice(&body).unwrap();
        let old: crate::Response = serde_json::from_slice(&body).unwrap();
        assert_eq!(generated.version, wrq_core::PROTOCOL_VERSION);
        let series = old.series.unwrap();
        assert_eq!(series.run, id);
        assert_eq!(series.series, expected);
    }
    let pairs = format!("?id=empty&{}", "unused=x&".repeat(64));
    let bytes = format!("?id={}", "x".repeat(4097));
    for (query, status, error) in [
        ("?id=missing", 404, Some("no series stored for run missing")),
        ("?id=", 404, Some("no series stored for run ")),
        ("", 400, Some("series requires a run id")),
        (&pairs, 400, None),
        (&bytes, 400, None),
    ] {
        let body = assert_client_read_parity(
            &fixture.address,
            &address,
            "GET",
            &format!("{SERIES}{query}"),
            status,
            b"",
        );
        if let Some(error) = error {
            let refusal: crate::Response = serde_json::from_slice(&body).unwrap();
            assert_eq!(refusal.version, wrq_core::PROTOCOL_VERSION);
            assert_eq!(refusal.code, 64);
            assert_eq!(refusal.error.as_deref(), Some(error));
        }
    }
}

#[test]
fn direct_client_series_preserves_caps_and_methods() {
    use crate::{
        store_tests::{level, run},
        Store as _,
    };

    let (fixture, address) = fixture();
    fixture.configure(|coordinator| {
        let mut point = level(1);
        point.kind = "x".repeat(16 * 1024 * 1024);
        coordinator
            .store
            .record_run(&run("large", "Spec.cfg", 100), &[point])
            .unwrap();
        coordinator
            .store
            .record_run(&run("small", "Spec.cfg", 100), &[level(1)])
            .unwrap();
    });
    let large_path = format!("{SERIES}?id=large");
    assert_client_read_parity(&fixture.address, &address, "GET", &large_path, 413, b"");
    let path = format!("{SERIES}?id=small");
    for (method, status, input) in [
        ("HEAD", 200, &b""[..]),
        ("POST", 405, &b""[..]),
        ("OPTIONS", 405, &b""[..]),
        ("GET", 500, &vec![b'x'; 1_048_577][..]),
    ] {
        assert_client_read_parity(&fixture.address, &address, method, &path, status, input);
    }

    fixture.configure(|coordinator| {
        rusqlite::Connection::open(coordinator.root.join("state.sqlite"))
            .unwrap()
            .execute_batch("DROP TABLE run_series")
            .unwrap();
    });
    let body = assert_client_read_parity(&fixture.address, &address, "GET", &path, 500, b"");
    let refusal: crate::Response = serde_json::from_slice(&body).unwrap();
    assert_eq!(refusal.code, 70);
    assert!(refusal.error.unwrap().contains("no such table: run_series"));
}

#[test]
fn direct_client_series_bounds_waiting_work_without_stalling_other_reads() {
    use crate::{
        store_tests::{level, run},
        Store as _,
    };
    const SERIES_READS: usize = 4;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let levels: Vec<_> = (1..=1000).map(level).collect();
    coordinator
        .store
        .record_run(&run("large", "Spec.cfg", 100), &levels)
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    http.publish_list_snapshot(&mut coordinator);
    http.poll(&mut coordinator).unwrap();
    let asks = http.ask_count();
    let path = format!("{SERIES}?id=large");
    let mut active: Vec<_> = (0..SERIES_READS).map(|_| connect(&address)).collect();
    for socket in &mut active {
        get(socket, &path);
    }
    // Withhold polling so the reads hold admission while waiting on the coordinator.
    wait_for(|| asks.load(Ordering::Relaxed) == SERIES_READS);
    drop(active.pop().unwrap());
    let (status, _, body) = direct_raw(&address, "GET", &path, "");
    assert_eq!(status, 503);
    assert_eq!(body, br#"{"error":"too many HTTP requests"}"#);
    assert_eq!(direct_raw(&address, "GET", CAPABILITIES, "").0, 200);
    assert_eq!(direct_raw(&address, "GET", LS, "").0, 200);
    assert_eq!(asks.load(Ordering::Relaxed), SERIES_READS);

    http.poll(&mut coordinator).unwrap();
    for socket in active {
        let (status, _, body) = reply(&mut BufReader::new(socket));
        assert_eq!(status, 200);
        let old: crate::Response = serde_json::from_slice(&body).unwrap();
        assert_eq!(old.series.unwrap().series, levels);
    }
}

#[test]
fn direct_client_runs_preserves_filters_and_legacy_wire() {
    use crate::{history_query_tests::hashed, Store as _};

    let (fixture, address) = fixture();
    fixture.configure(|coordinator| {
        let mut partial = hashed("partial", 200, "tlc", "old", "c1");
        partial.complete = false;
        partial.outcome = wrq_runner::Outcome::Timeout;
        for entry in [
            hashed("new", 300, "tlx", "spec", "c2"),
            partial,
            hashed("old", 100, "tlx", "spec", "c1"),
            crate::store_tests::run("other", "Other.cfg", 400),
        ] {
            coordinator.store.record_run(&entry, &[]).unwrap();
        }
    });
    for (query, expected) in [
        (RUN_KEY.to_owned(), &["new", "partial", "old"][..]),
        (format!("{RUN_KEY}&outcome=timeout"), &["partial"][..]),
        (format!("{RUN_KEY}&complete=false"), &["partial"][..]),
        (format!("{RUN_KEY}&engine=tlx"), &["new", "old"][..]),
        (format!("{RUN_KEY}&comparable=true"), &["new"][..]),
        (
            format!("{RUN_KEY}&spec_hash=old&comparable=true"),
            &["partial"][..],
        ),
        (
            format!("{RUN_KEY}&config_hash=c1&comparable=false"),
            &["new"][..],
        ),
        (
            format!("{RUN_KEY}&spec_hash=spec&config_hash=c1&comparable=true"),
            &["old"][..],
        ),
        (
            format!("project=missing&{RUN_KEY}&unknown=x"),
            &["new", "partial", "old"][..],
        ),
        ("project=p&job=other&configuration=Spec.cfg".into(), &[][..]),
    ] {
        let bytes = assert_client_read_parity(
            &fixture.address,
            &address,
            "GET",
            &format!("{RUNS}?{query}"),
            200,
            b"",
        );
        let generated: wrq_api::types::ClientRuns = serde_json::from_slice(&bytes).unwrap();
        let old: crate::Response = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(generated.version, wrq_core::PROTOCOL_VERSION);
        let runs = old.runs.unwrap();
        assert_eq!(runs.key.configuration, "Spec.cfg");
        assert_eq!(
            runs.runs
                .iter()
                .map(|run| run.entry.run.as_str())
                .collect::<Vec<_>>(),
            expected
        );
    }
}

#[test]
fn direct_client_runs_preserves_query_validation() {
    let (fixture, address) = fixture();
    let pairs = format!("{RUN_KEY}&{}", "unknown=x&".repeat(64));
    let bytes = format!("{RUN_KEY}&engine={}", "x".repeat(4097));
    for query in [
        "job=model&configuration=Spec.cfg",
        "project=p&configuration=Spec.cfg",
        "project=p&job=model",
        &format!("{RUN_KEY}&complete=1"),
        &format!("{RUN_KEY}&comparable=False"),
        &pairs,
        &bytes,
    ] {
        assert_client_read_parity(
            &fixture.address,
            &address,
            "GET",
            &format!("{RUNS}?{query}"),
            400,
            b"",
        );
    }
}

#[test]
fn direct_client_runs_preserves_caps_and_storage_errors() {
    use crate::Store as _;

    let (fixture, address) = fixture();
    fixture.configure(|coordinator| {
        let mut entry = crate::store_tests::run("large", "Spec.cfg", 100);
        entry.identity = "x".repeat(16 * 1024 * 1024);
        coordinator.store.record_run(&entry, &[]).unwrap();
    });
    let path = format!("{RUNS}?{RUN_KEY}");
    for (method, status, input) in [
        ("GET", 413, &b"ignored"[..]),
        ("HEAD", 200, &b""[..]),
        ("POST", 405, &b""[..]),
        ("GET", 500, &vec![b'x'; 1_048_577][..]),
    ] {
        assert_client_read_parity(&fixture.address, &address, method, &path, status, input);
    }
    fixture.configure(|coordinator| {
        rusqlite::Connection::open(coordinator.root.join("state.sqlite"))
            .unwrap()
            .execute_batch("DROP TABLE run_history")
            .unwrap();
    });
    let fault = assert_client_read_parity(&fixture.address, &address, "GET", &path, 500, b"");
    let fault: crate::Response = serde_json::from_slice(&fault).unwrap();
    assert!(fault.error.unwrap().contains("no such table: run_history"));
}

#[test]
fn direct_client_runs_bounds_waiting_work_without_stalling_other_reads() {
    use crate::Store as _;
    const RUNS_READS: usize = 4;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut entry = crate::store_tests::run("large", "Spec.cfg", 100);
    entry.identity = "x".repeat(300_000);
    coordinator.store.record_run(&entry, &[]).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    http.publish_list_snapshot(&mut coordinator);
    http.poll(&mut coordinator).unwrap();
    let asks = http.ask_count();
    let path = format!("{RUNS}?{RUN_KEY}");
    let mut active: Vec<_> = (0..RUNS_READS).map(|_| connect(&address)).collect();
    for socket in &mut active {
        get(socket, &path);
    }
    // Withhold polling so four real history reads hold admission at the tick.
    wait_for(|| asks.load(Ordering::Relaxed) == RUNS_READS);
    drop(active.pop().unwrap());
    let (status, _, body) = direct_raw(&address, "GET", &path, "");
    assert_eq!(status, 503);
    assert_eq!(body, br#"{"error":"too many HTTP requests"}"#);
    assert_eq!(direct_raw(&address, "GET", CAPABILITIES, "").0, 200);
    assert_eq!(direct_raw(&address, "GET", LS, "").0, 200);
    assert_eq!(asks.load(Ordering::Relaxed), RUNS_READS);

    // The body deadline still applies; the already admitted reads outlast it.
    let mut incomplete = connect(&address);
    incomplete
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(
        incomplete,
        "GET {path} HTTP/1.1\r\nHost: fixture\r\nContent-Length: 5\r\n\r\nx"
    )
    .unwrap();
    assert_closed(&mut incomplete);
    assert_eq!(asks.load(Ordering::Relaxed), RUNS_READS);
    http.poll(&mut coordinator).unwrap();
    for socket in active {
        let (status, _, body) = reply(&mut BufReader::new(socket));
        assert_eq!(status, 200);
        assert!(body.len() > entry.identity.len());
    }
}

#[test]
fn direct_client_status_preserves_legacy_wire() {
    let (fixture, address) = fixture();
    for (query, ids) in [
        ("", &["job-1"][..]),
        ("?worktree=%2Fa", &["job-1"][..]),
        ("?id=missing&id=job-1", &["job-1"][..]),
        ("?id=missing", &[][..]),
    ] {
        let body = assert_client_read_parity(
            &fixture.address,
            &address,
            "GET",
            &format!("{STATUS}{query}"),
            200,
            b"",
        );
        // Decode the same bytes with both the generated type and the exec reply type.
        let status: wrq_api::types::ClientStatus = serde_json::from_slice(&body).unwrap();
        let old: crate::Response = serde_json::from_slice(&body).unwrap();
        assert_eq!(status.version, wrq_core::PROTOCOL_VERSION);
        assert_eq!(
            old.jobs
                .iter()
                .map(|job| job.id.as_str())
                .collect::<Vec<_>>(),
            ids
        );
    }
}

#[test]
fn direct_client_status_preserves_request_validation() {
    let (fixture, address) = fixture();
    let pairs = format!("{STATUS}?{}id=job-1", "x=y&".repeat(64));
    let bytes = format!("{STATUS}?id={}", "x".repeat(4097));
    let oversized = vec![b'x'; 1_048_577];
    for (method, path, expected, input) in [
        ("GET", pairs.as_str(), 400, &b""[..]),
        ("GET", bytes.as_str(), 400, &b""[..]),
        ("HEAD", pairs.as_str(), 400, &b""[..]),
        ("HEAD", STATUS, 200, &b""[..]),
        ("POST", STATUS, 405, &b""[..]),
        ("POST", STATUS, 500, oversized.as_slice()),
    ] {
        assert_client_read_parity(&fixture.address, &address, method, path, expected, input);
    }
}

#[test]
fn direct_client_status_preserves_published_fallback() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    let runner = Arc::new(
        wrq_runner::Runner::open(
            root.path().join("attempts"),
            wrq_runner::RunnerConfig::default(),
        )
        .unwrap(),
    );
    http.attach_live_runner(&runner);
    http.publish_list_snapshot(&mut coordinator);
    http.poll(&mut coordinator).unwrap();
    // No more tick polls: both handlers must fall back after their synchronous wait.
    let path = format!("{STATUS}?id=job-1");
    let started = Instant::now();
    let (status, headers, body) = direct_raw(&address, "GET", &path, "");
    assert_eq!(status, 200);
    assert!(started.elapsed() >= Duration::from_millis(250));
    assert!(started.elapsed() < Duration::from_secs(1));
    let (old_status, old_headers, old_body) = direct_raw(&http.address(), "GET", &path, "");
    assert_eq!(status, old_status);
    assert_eq!(stable_headers(headers), stable_headers(old_headers));
    assert_eq!(body, old_body);
    let fallback: wrq_api::types::ClientStatus = serde_json::from_slice(&body).unwrap();
    assert_eq!(fallback.jobs[0].id, "job-1");
}

#[test]
fn direct_client_status_saturation_preserves_delayed_replies_and_other_reads() {
    const STATUS_READS: usize = 4;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    http.publish_list_snapshot(&mut coordinator);
    http.poll(&mut coordinator).unwrap();
    let asks = http.ask_count();
    // With no live runner there is no fallback timeout. Stall real status work
    // by withholding the tick, then verify the executor and other reads progress.
    let mut active: Vec<_> = (0..STATUS_READS).map(|_| connect(&address)).collect();
    for socket in &mut active {
        get(socket, STATUS);
    }
    wait_for(|| asks.load(Ordering::Relaxed) == STATUS_READS);
    let (status, _, body) = direct_raw(&address, "GET", STATUS, "");
    assert_eq!(status, 503);
    assert_eq!(body, br#"{"error":"too many HTTP requests"}"#);
    assert_eq!(direct_raw(&address, "GET", CAPABILITIES, "").0, 200);
    assert_eq!(direct_raw(&address, "GET", LS, "").0, 200);
    assert_eq!(asks.load(Ordering::Relaxed), STATUS_READS);
    let mut legacy = connect(&http.address());
    get(&mut legacy, STATUS);
    wait_for(|| asks.load(Ordering::Relaxed) == STATUS_READS + 1);

    // Incomplete bodies still expire at the ordinary two-second bound, including
    // on status. The admitted status requests must survive past that same bound.
    let held = Instant::now();
    let mut incomplete = [STATUS, CAPABILITIES].map(|path| {
        let mut socket = connect(&address);
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "GET {path} HTTP/1.1\r\nHost: fixture\r\nContent-Length: 5\r\n\r\nx"
        )
        .unwrap();
        socket
    });
    for socket in &mut incomplete {
        assert_closed(socket);
    }
    assert!(held.elapsed() >= Duration::from_secs(2));
    assert_eq!(asks.load(Ordering::Relaxed), STATUS_READS + 1);

    http.poll(&mut coordinator).unwrap();
    let (old_status, old_headers, old_body) = reply(&mut BufReader::new(legacy));
    assert_eq!(old_status, 200);
    let old_headers = stable_headers(old_headers);
    for socket in active {
        let (status, headers, body) = reply(&mut BufReader::new(socket));
        assert_eq!(status, old_status);
        assert_eq!(stable_headers(headers), old_headers);
        assert_eq!(body, old_body);
    }
}

// Ignore only the time-varying age, not the rest of the JSON encoding.
fn ls_without_age(body: &[u8]) -> String {
    let body = std::str::from_utf8(body).unwrap();
    let (prefix, suffix) = body.split_once("\"snapshot_age_ms\":").unwrap();
    let age = suffix.split([',', '}']).next().unwrap();
    let _: u64 = age.parse().unwrap();
    let rest = suffix.strip_prefix(age).unwrap();
    format!("{prefix}\"snapshot_age_ms\":0{rest}")
}

fn compare_ls_page(fixture: &Fixture, address: &str, query: &str) -> wrq_api::types::ClientLs {
    let path = format!("{LS}{query}");
    let (status, headers, body) = direct_raw(address, "GET", &path, "");
    let (old_status, old_headers, old_body) = fixture.raw("GET", &path);
    assert_eq!((status, old_status), (200, 200), "{path}");
    let without_length = |headers, len: usize| {
        let mut headers = stable_headers(headers);
        assert_eq!(headers.remove("content-length").unwrap(), len.to_string());
        headers
    };
    assert_eq!(
        without_length(headers, body.len()),
        without_length(old_headers, old_body.len()),
    );
    assert_eq!(ls_without_age(&body), ls_without_age(&old_body));
    // This is the unchanged list wire type that clients decode before expanding summaries.
    serde_json::from_slice(&body).unwrap()
}

#[test]
fn direct_client_ls_preserves_paged_and_keyed_wire() {
    let (fixture, address) = fixture();
    let asks = fixture.ask_count.load(Ordering::Relaxed);
    fixture.configure(|coordinator| {
        let mut ended = coordinator.state.jobs["job-1"].clone();
        ended.phase = wrq_runner::Phase::Ended;
        ended.outcome = Some(wrq_runner::Outcome::Passed);
        for (id, tree, time) in [("ended-new", "/a", 200), ("ended-old", "/other", 100)] {
            ended.id = id.into();
            ended.source.worktree = tree.into();
            ended.ended_ms = Some(time);
            coordinator.state.jobs.insert(id.into(), ended.clone());
        }
        coordinator.save_now(300, "client list parity").unwrap();
        // The ended rows must be read from SQLite, not from the published live jobs.
        coordinator.state.jobs.remove("ended-new").unwrap();
        coordinator.state.jobs.remove("ended-old").unwrap();
    });
    for (query, ids, next) in [
        ("?limit=1", &["job-1"][..], Some("job-1")),
        ("?limit=1&before=job-1", &["ended-new"], Some("ended-new")),
        ("?limit=1&before=ended-new", &["ended-old"], None),
        ("?worktree=%2Fa", &["job-1", "ended-new"], None),
        ("?id=ended-old", &["ended-old"], None),
        ("?id=job-1", &["job-1"], None),
        ("?id=absent", &[], None),
    ] {
        let reply = compare_ls_page(&fixture, &address, query);
        assert_eq!(reply.version, wrq_core::PROTOCOL_VERSION);
        assert_eq!(
            reply
                .jobs
                .iter()
                .map(|job| job.id.as_str())
                .collect::<Vec<_>>(),
            ids
        );
        assert_eq!(reply.next.as_deref(), next);
    }
    assert_eq!(fixture.ask_count.load(Ordering::Relaxed), asks);
}

#[test]
fn direct_client_ls_preserves_validation_and_caps() {
    let (fixture, address) = fixture();
    let legacy = &fixture.address;
    for (method, query, status, input) in [
        ("GET", "?limit=bogus&before=missing", 400, &b"ignored"[..]),
        ("GET", "?limit=0&before=missing", 400, &b""[..]),
        ("GET", "?before=missing", 400, &b""[..]),
        ("HEAD", "?limit=0", 400, &b""[..]),
        ("HEAD", "", 200, &b""[..]),
        ("POST", "", 405, &b""[..]),
        ("GET", "?limit=0", 500, &vec![b'x'; 1_048_577][..]),
    ] {
        assert_client_read_parity(
            legacy,
            &address,
            method,
            &format!("{LS}{query}"),
            status,
            input,
        );
    }
    let too_many_pairs = format!("{LS}?{}limit=0", "x=y&".repeat(64));
    assert_client_read_parity(legacy, &address, "GET", &too_many_pairs, 400, b"");
    fixture.configure(|coordinator| {
        coordinator.state.jobs.get_mut("job-1").unwrap().name = "x".repeat(16 * 1024 * 1024 + 1024);
    });
    let (status, headers, body) = direct_raw(&address, "GET", LS, "");
    let (old_status, old_headers, old_body) = fixture.raw("GET", LS);
    assert_eq!((status, old_status), (413, 413));
    assert_eq!(stable_headers(headers), stable_headers(old_headers));
    for body in [body, old_body] {
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let message = value["error"].as_str().unwrap();
        let count = message
            .strip_prefix("/api/v1/client/ls: response is ")
            .unwrap()
            .strip_suffix(" bytes (limit 16777216)")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        assert!(count > 16 * 1024 * 1024);
    }
    assert_client_read_parity(legacy, &address, "HEAD", LS, 200, b"");
}

#[test]
fn direct_client_ls_saturation_leaves_ordinary_reads_available() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator.state.jobs.get_mut("job-1").unwrap().name = "large".repeat(100_000);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture")
        .unwrap()
        .with_replay(Some(listener))
        .unwrap();
    http.poll(&mut coordinator).unwrap();
    drop(coordinator);

    // Hold an exclusive rollback-journal lock so the first four real list reads
    // cannot finish. The fifth must be refused while ordinary reads still progress.
    let db = rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap();
    let journal: String = db
        .query_row("PRAGMA journal_mode = DELETE", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal, "delete");
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    std::thread::scope(|scope| {
        let (outcomes, replies) = mpsc::channel();
        for _ in 0..5 {
            let outcomes = outcomes.clone();
            let address = &address;
            scope.spawn(move || {
                let (status, _, body) = direct_raw(address, "GET", LS, "");
                outcomes.send((status, body)).unwrap();
            });
        }
        drop(outcomes);
        let (status, body) = replies.recv_timeout(Duration::from_millis(900)).unwrap();
        assert_eq!(status, 503);
        assert_eq!(body, br#"{"error":"too many HTTP requests"}"#);
        assert_eq!(direct_raw(&address, "GET", CAPABILITIES, "").0, 200);
        db.execute_batch("ROLLBACK").unwrap();
        for _ in 0..4 {
            let (status, body) = replies.recv_timeout(Duration::from_millis(900)).unwrap();
            assert_eq!(status, 200);
            assert!(body.len() > 500_000);
        }
    });
    // An admitted list can still return the legacy reply after the body deadline.
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let mut delayed = connect(&address);
    delayed
        .set_read_timeout(Some(Duration::from_millis(2300)))
        .unwrap();
    get(&mut delayed, LS);
    assert!(matches!(
        delayed.read(&mut [0; 1]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
    db.execute_batch("ROLLBACK").unwrap();
    assert_eq!(reply(&mut BufReader::new(delayed)).0, 200);

    // No tick is running to refill the publication or handle a request for it.
    http.client_list_context().host_snapshot.store(None);
    assert_client_read_parity(&http.address(), &address, "GET", LS, 400, b"");
    let body = assert_client_read_parity(
        &http.address(),
        &address,
        "GET",
        &format!("{LS}?limit=0&before=missing"),
        400,
        b"",
    );
    let fault: crate::Response = serde_json::from_slice(&body).unwrap();
    assert_eq!(fault.error.as_deref(), Some("limit must be positive"));
}

// Needs seven seconds to exercise the production list cutoff with work still in flight.
#[test]
fn direct_client_ls_mixed_load_and_expiry_hold_execution_bounds() {
    use axum::middleware;
    use tokio::sync::watch;

    let (fixture, _) = fixture_for(false);
    let context = &fixture.replay_context;
    let (release, held) = watch::channel(false);
    let (started, list_started) = mpsc::channel();
    let ls = crate::http_adapter::ls_router(Arc::clone(context)).layer(middleware::from_fn(
        move |request, next: middleware::Next| {
            let mut held = held.clone();
            let started = started.clone();
            async move {
                let _sent = started.send(());
                drop(held.wait_for(|released| *released).await);
                next.run(request).await
            }
        },
    ));
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap().to_string();
    let mut listener =
        crate::replay_listener::Listener::with_ls_router(socket, Arc::clone(context), ls).unwrap();
    listener.start();

    hold_private_blocking_reads(&listener, context, &release);

    let mut lists: Vec<_> = (0..4).map(|_| connect(&address)).collect();
    let admitted = Instant::now();
    for list in &mut lists {
        list.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        get(list, LS);
    }
    for _ in 0..4 {
        list_started.recv_timeout(Duration::from_secs(1)).unwrap();
    }
    assert_eq!(direct_raw(&address, "GET", CAPABILITIES, "").0, 200);

    // Neither an unfinished list body nor an ordinary read body gets seven seconds.
    let mut slow_bodies = [LS, CAPABILITIES].map(|path| {
        let mut socket = connect(&address);
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            socket,
            "GET {path} HTTP/1.1\r\nHost: fixture\r\nContent-Length: 5\r\n\r\nx"
        )
        .unwrap();
        socket
    });
    for socket in &mut slow_bodies {
        assert_closed(socket);
    }
    for list in &mut lists {
        assert_closed(list);
    }
    assert!(admitted.elapsed() >= Duration::from_secs(7));
    // Closing all four sockets did not release the still-running blocking work.
    assert_eq!(direct_raw(&address, "GET", LS, "").0, 503);
    release.send(true).unwrap();
    wait_for(|| direct_raw(&address, "GET", LS, "").0 == 200);
}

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
            since_ms: 1000,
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

#[test]
fn direct_replay_head_matches_legacy_length_with_and_without_admission() {
    let (fixture, address) = fixture();
    let dispatch = &fixture.replay_context.replay_dispatch;
    for full in [false, true] {
        let _full = full.then(|| {
            // The legacy reply can reach the client before its replay slot is returned.
            wait_for(|| dispatch.all_slots_available());
            dispatch.reserve_all()
        });
        let (status, headers, body) = direct_raw(&address, "HEAD", DATA, "");
        let (legacy_status, legacy_headers, legacy_body) = fixture.raw("HEAD", DATA);
        assert_eq!(status, if full { 503 } else { 200 });
        assert_eq!((status, body), (legacy_status, legacy_body));
        assert_eq!(stable_headers(headers), stable_headers(legacy_headers));
    }
}

#[test]
fn direct_replay_does_not_wait_for_a_contended_peer_report() {
    let (fixture, address) = fixture();
    let _writer = crate::replay_listener::hold_diagnostic_slot();
    for path in [DATA, DATA, EOF] {
        assert_eq!(direct_raw(&address, "GET", path, "").0, 200);
    }
    assert_eq!(
        fixture
            .replay_context
            .replay_dispatch
            .peer_counts("127.0.0.1".parse().unwrap()),
        Some((3, 1))
    );
}

#[test]
fn direct_replay_matches_legacy_gap_attempt_build_verdict_and_fault_bytes() {
    use super::super::{old_replay_wire_tests::ClientReplay, save_build_lines};
    let (fixture, address) = fixture();
    let read = |id: &str, seq, attempt, headers, status| {
        let path = format!("/api/v1/client/replay?id={id}&seq={seq}&offset=0&attempt={attempt}");
        let golden = fixture.raw_with_headers("GET", &path, headers);
        let actual = direct_raw(&address, "GET", &path, headers);
        assert_eq!(golden.0, status, "{path}");
        assert_eq!((actual.0, &actual.2), (golden.0, &golden.2), "{path}");
        assert_eq!(stable_headers(actual.1), stable_headers(golden.1));
        actual.2
    };
    let gap = read("job-1", 4095, 1, "", 200);
    assert_eq!(gap, br#"{"next":{"seq":4097,"offset":0},"text":"retained\n","stream":"stdout","service":"job","gap":true,"ended":false,"exit_code":null,"phase":"running","more":false,"attempt":1,"attempt_changed":false}"#);
    assert!(serde_json::from_slice::<ClientReplay>(&gap).unwrap().gap);
    let changed: ClientReplay = serde_json::from_slice(&read("job-1", 4097, 2, "", 200)).unwrap();
    assert_eq!(changed.attempt_changed, Some(true));
    assert_eq!(changed.next.seq, 4097);
    assert_eq!(changed.text, "retained\n");
    save_build_lines(&fixture, "fixture/build", &["building"], 8192);
    let build: ClientReplay =
        serde_json::from_slice(&read("job-1", 1, 1, "wrq-build-feed: 1\r\n", 200)).unwrap();
    assert_eq!(build.service.as_deref(), Some("build:"));
    assert_eq!(build.text, "building\n");
    let _missing = read("missing", 0, 1, "", 404);
    let attempts = fixture.root.path().join("attempts");
    std::fs::create_dir_all(attempts.join("expired")).unwrap();
    std::fs::write(attempts.join("expired/job-1"), "").unwrap();
    std::fs::remove_file(attempts.join("job-1/state.json")).unwrap();
    let _expired = read("job-1", 4097, 1, "", 410);
    fixture.configure(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Failed(23));
    });
    for headers in ["", "wrq-verdict-only: 1\r\n"] {
        let verdict: ClientReplay =
            serde_json::from_slice(&read("job-1", 0, 1, headers, 200)).unwrap();
        assert!(verdict.ended);
        assert_eq!(verdict.exit_code, Some(23));
        assert_eq!(verdict.wait_job.unwrap().job.id, "job-1");
        if headers.is_empty() {
            assert!(verdict.text.contains("logs expired"));
        } else {
            assert!(verdict.text.is_empty());
        }
    }
}

#[test]
fn direct_replay_admission_precedes_body_and_query_validation() {
    let (fixture, address) = fixture();
    let bad = format!("GET {}?seq=bad HTTP/1.1\r\nHost: fixture\r\nContent-Length: 10\r\nExpect: 100-continue\r\n\r\n", replay_http::PATH);
    for (slots, status, body) in [
        (false, 400, replay_http::UNEXPECTED_BODY),
        (true, 503, replay_http::FULL),
    ] {
        let _full = slots.then(|| fixture.replay_context.replay_dispatch.reserve_all());
        let mut socket = connect(&address);
        socket.write_all(bad.as_bytes()).unwrap();
        let response = reply(&mut BufReader::new(socket));
        assert_eq!(
            (response.0, response.2.as_slice()),
            (status, body.as_bytes())
        );
    }
}

#[test]
fn direct_replay_advisory_wake_reuses_the_original_deadline() {
    let (fixture, address) = fixture();
    let clock = &fixture.replay_context.poll_clock;
    let mut socket = connect(&address);
    socket
        .set_read_timeout(Some(Duration::from_millis(1400)))
        .unwrap();
    let started = Instant::now();
    get(&mut socket, EOF);
    wait_for(|| clock.replay_parked.load(Ordering::Acquire) == 1);
    wrq_runner::clock::sleep_blocking(Duration::from_millis(500));
    wrq_runner::publish_log(&fixture.root.path().join("attempts/job-1/state.json"), 4097);
    wait_for(|| clock.replay_parked.load(Ordering::Acquire) == 2);
    let (status, _, body) = reply(&mut BufReader::new(socket));
    assert_eq!(status, 200);
    assert_eq!(body, br#"{"next":{"seq":4097,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null,"phase":"running","more":false,"attempt":1,"attempt_changed":false}"#);
    assert!((Duration::from_secs(1)..Duration::from_millis(1400)).contains(&started.elapsed()));
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "load measurement: offers 1,000 loopback connections to the HTTP listener"]
fn direct_replay_cost_legacy() {
    measure(false);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "load measurement: matched to the legacy workload"]
fn direct_replay_cost_tokio() {
    measure(true);
}

#[cfg(target_os = "linux")]
fn usage() -> Vec<String> {
    std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("VmRSS:") || line.starts_with("Threads:"))
        .map(str::to_owned)
        .collect()
}

#[cfg(target_os = "linux")]
fn measure(direct: bool) {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        task::JoinSet,
    };
    #[derive(Debug, Ord, PartialOrd, Eq, PartialEq)]
    enum Outcome {
        Status(u16),
        Closed,
        Io(std::io::ErrorKind),
        Deadline,
    }

    let (fixture, address) = fixture_for(direct);
    assert_eq!(
        reply(&mut {
            let mut socket = connect(&address);
            get(&mut socket, DATA);
            BufReader::new(socket)
        })
        .0,
        200
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let before = super::cpu_ticks();
    let idle = usage();
    let start = Instant::now();
    runtime.block_on(async {
        let mut clients = JoinSet::new();
        let offer = |clients: &mut JoinSet<Outcome>, n| {
            for _ in 0..n {
                let address = address.clone();
                clients.spawn(async move {
                    let answer = tokio::time::timeout(Duration::from_millis(2600), async move {
                        let mut socket = TcpStream::connect(address).await?;
                        socket.write_all(format!("GET {EOF} HTTP/1.1\r\nHost: fixture\r\nConnection: close\r\n\r\n").as_bytes()).await?;
                        let mut bytes = Vec::new();
                        let received = socket.read_to_end(&mut bytes).await;
                        if let Some(status) = std::str::from_utf8(&bytes).ok()
                            .and_then(|text| text.split_whitespace().nth(1))
                            .and_then(|status| status.parse().ok()) {
                            return Ok(Outcome::Status(status));
                        }
                        received.map(|_| Outcome::Closed)
                    }).await;
                    match answer {
                        Ok(Ok(outcome)) => outcome,
                        Ok(Err(error)) => Outcome::Io(error.kind()),
                        Err(_) => Outcome::Deadline,
                    }
                });
            }
        };
        offer(&mut clients, 256);
        let clock = &fixture.replay_context.poll_clock;
        tokio::time::timeout(Duration::from_millis(950), async {
            while clock.replay_parked.load(Ordering::Acquire) < 256 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }).await.expect("256 real parks before the first expires");
        let parked = usage();
        offer(&mut clients, 744);
        tokio::time::sleep(Duration::from_millis(40)).await;
        let burst = usage();
        let probe_start = Instant::now();
        let probe = request(&fixture.address, "GET", ORDINARY, "").0;
        let probe_us = probe_start.elapsed().as_micros();
        let mut statuses = std::collections::BTreeMap::new();
        while let Some(result) = clients.join_next().await {
            *statuses.entry(result.unwrap()).or_insert(0u32) += 1;
        }
        let ticks = super::cpu_ticks() - before;
        eprintln!("replay load: direct={direct} offered=1000 parks={} statuses={statuses:?} wall_ms={} cpu_ticks={ticks} idle={idle:?} parked={parked:?} burst={burst:?} probe={probe}/{probe_us}us", clock.replay_parked.load(Ordering::Acquire), start.elapsed().as_millis());
        eprintln!("replay route costs: {}", serde_json::to_string(&crate::http_route_costs::report()).unwrap());
        assert_eq!(statuses.values().sum::<u32>(), 1000);
        assert_eq!(probe, 200);
    });
}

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
    let wake = http.wake_sender();
    let receive = http.take_wake();
    // The wake returns control before the listener finishes writing the reply.
    let mut server = Some(http);
    crate::pool_service::idle(
        &mut server,
        &mut coordinator,
        &mut crate::service::PassTiming::new(),
        &receive,
        &wake,
        Duration::from_millis(500),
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

    // Without HTTP a socket request between the tick and the wait must still wake it.
    let (wake, receive) = std::sync::mpsc::channel();
    wake.send(()).unwrap();
    let started = Instant::now();
    crate::pool_service::idle(
        &mut None,
        &mut coordinator,
        &mut crate::service::PassTiming::new(),
        &receive,
        &wake,
        Duration::from_secs(3),
    )
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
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

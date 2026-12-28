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

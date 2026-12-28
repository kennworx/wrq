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
    wrq_runner::delete_attempt_from_db(&attempts, "job-1").unwrap();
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
    wrq_runner::publish_log(&fixture.root.path().join("attempts/job-1"), 4097);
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

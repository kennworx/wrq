#[test]
fn service_replay_reports_attempt_identity() {
    use crate::Store;
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt_number = 2;
    coordinator.store.save(&coordinator.state).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let host = format!("replay-{}", root.file_name().unwrap().to_string_lossy());
    let http = crate::http::HttpServer::bind("127.0.0.1:0", &root, &host).unwrap();
    let address = http.address();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner_with_poll(
                &root,
                config,
                wrq_runner::RunnerConfig {
                    host,
                    ..Default::default()
                },
                120_000,
                ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                None,
                Some(http),
                100,
                None,
                None,
                None,
            )
        });
        wait_recovered(&root);
        let result = ureq::get(&format!(
            "http://{address}/api/v1/client/replay?id=job-1&seq=9&offset=0&attempt=2"
        ))
        .call();
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
        let response: serde_json::Value =
            serde_json::from_reader(result.unwrap().into_reader()).unwrap();
        assert_eq!(response["attempt"], 3);
        assert_eq!(response["attempt_changed"], true);
        assert_eq!(response["next"]["seq"], 0);
    });
}

#[test]
fn service_loop_answers_a_parsed_socket_request() {
    service_with_pending_request(false);
}

#[test]
fn service_stop_answers_a_pending_socket_request() {
    service_with_pending_request(true);
}

fn service_with_pending_request(stop_before_loop: bool) {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let coordinator = crate::fixtures::basic(&root).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let host = format!("pending-{}", root.file_name().unwrap().to_string_lossy());
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (entered, ready) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner_with_poll(
                &root,
                config,
                wrq_runner::RunnerConfig {
                    host,
                    ..Default::default()
                },
                120_000,
                ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                None,
                None,
                100,
                None,
                None,
                Some(crate::service::LoopPause {
                    fixture: None,
                    after_end: None,
                    entered,
                    release: resume,
                }),
            )
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut socket = UnixStream::connect(root.join("coordinator.sock")).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        writeln!(
            socket,
            "status\n{}",
            serde_json::to_string(&Request::new("status")).unwrap()
        )
        .unwrap();
        // The acceptor processes connections in order. This snapshot-only reply proves
        // the earlier status request was queued before the service loop is released.
        assert!(blocked_socket_ls(&root).error.is_none());
        if stop_before_loop {
            stop.store(true, Ordering::Relaxed);
        }
        release.send(()).unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).unwrap();
        let response: crate::Response = serde_json::from_str(&line).unwrap();
        assert!(response.error.is_none());
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
    });
}

#[test]
fn socket_only_service_publishes_a_shared_list_snapshot() {
    list_snapshot_while_loop_is_blocked(false);
}

#[test]
fn socket_and_http_answer_from_the_snapshot_while_the_loop_is_blocked() {
    list_snapshot_while_loop_is_blocked(true);
}

fn list_snapshot_while_loop_is_blocked(serve_http: bool) {
    use crate::Store;
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let host = format!("snapshot-{}", root.file_name().unwrap().to_string_lossy());
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 3, (60, 120));
    coordinator.handle(&Request::new("queue-hold"), 5).unwrap();
    coordinator.store.save(&coordinator.state).unwrap();
    let config = coordinator.state.ledger.config().clone();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", &root, &host).unwrap();
    let http_snapshots = crate::http::list_snapshots(Some(&http), &host);
    crate::http::publish_list_snapshot(&http_snapshots, &mut coordinator);
    if serve_http {
        // The receiver opens on the first poll; park the loop after it has started.
        http.poll(&mut coordinator).unwrap();
    }
    let expected = http_snapshots.lock().unwrap().snapshot.load_full().unwrap();
    let expected_jobs: Vec<_> = expected
        .client_jobs
        .iter()
        .map(|job| {
            let mut value = serde_json::to_value(job.public()).unwrap();
            value.as_object_mut().unwrap().remove("lease_until");
            value
        })
        .collect();
    assert_eq!(expected_jobs.len(), 4);
    assert!(expected.ledger.queue_hold().is_some());
    drop(coordinator);
    let address = http.address();
    let http = serve_http.then_some(http);
    let snapshots = crate::http::list_snapshots(http.as_ref(), &host);
    let observed = Arc::clone(&snapshots);
    let client_root = root.clone();
    let shutdown = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&shutdown);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        crate::service::serve_inner_with_poll(
            &root,
            config,
            wrq_runner::RunnerConfig {
                host,
                ..Default::default()
            },
            120_000,
            ArchiveLimits::default(),
            Duration::from_secs(180),
            &stop,
            None,
            http,
            100,
            None,
            Some(snapshots),
            Some(crate::service::LoopPause {
                fixture: None,
                after_end: None,
                entered: entered_tx,
                release: release_rx,
            }),
        )
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let start = Instant::now();
    loop {
        if observed.lock().unwrap().snapshot.load_full().is_some() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "snapshot was not published"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    let actual = observed.lock().unwrap().snapshot.load_full().unwrap();
    let actual_jobs: Vec<_> = actual
        .client_jobs
        .iter()
        .map(|job| {
            let mut value = serde_json::to_value(job.public()).unwrap();
            value.as_object_mut().unwrap().remove("lease_until");
            value
        })
        .collect();
    let leased = actual
        .client_jobs
        .iter()
        .find(|job| job.id == "job-1")
        .unwrap();
    assert!(leased.public().lease_until >= crate::service::now() + 119_000);
    assert_eq!(actual_jobs, expected_jobs);
    assert_eq!(actual.ledger.queue_hold(), expected.ledger.queue_hold());
    let mut output = Vec::new();
    let request = format!(
        "{}\n",
        serde_json::to_string(&Request::new("queue-status")).unwrap()
    );
    crate::proxy(
        &client_root,
        "queue-status",
        Cursor::new(request),
        &mut output,
    )
    .unwrap();
    let response: crate::Response = serde_json::from_slice(&output).unwrap();
    assert!(response.error.is_none());
    assert_eq!(response.queue_hold, expected.ledger.queue_hold().cloned());
    let response = std::thread::scope(|scope| {
        let socket = scope.spawn(|| blocked_socket_ls(&client_root));
        if serve_http {
            let http = ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(2))
                .build();
            let response = http
                .get(&format!("http://{address}/api/v1/status"))
                .call()
                .unwrap();
            let reply: serde_json::Value = serde_json::from_reader(response.into_reader()).unwrap();
            assert_eq!(reply["version"], crate::running_version());
        }
        socket.join().unwrap()
    });
    assert!(response.error.is_none());
    assert_eq!(response.jobs.len(), 4);
    assert_eq!(response.queue_hold, expected.ledger.queue_hold().cloned());
    release_tx.send(()).unwrap();
    shutdown.store(true, Ordering::Relaxed);
    thread.join().unwrap().unwrap();
}

fn blocked_socket_ls(root: &std::path::Path) -> crate::Response {
    use std::io::{BufRead, BufReader, Write};
    let mut socket =
        std::os::unix::net::UnixStream::connect(root.join("coordinator.sock")).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    writeln!(
        socket,
        "ls\n{}",
        serde_json::to_string(&Request::new("ls")).unwrap()
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

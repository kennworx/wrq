#[test]
fn opening_the_store_propagates_image_schedule_and_database_errors() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let ledger = root.path().join("custom.sqlite");
    let store =
        crate::service::open_store_with_image_schedule(root.path(), &ledger, "1.0.0", &[]).unwrap();
    assert!(ledger.is_file());
    assert!(!root.path().join("state.sqlite").exists());
    drop(store);
    std::fs::create_dir(root.path().join("versions")).unwrap();
    std::fs::write(root.path().join("versions/image-prune-schedule.sqlite"), "invalid").unwrap();
    assert!(crate::service::open_store_with_image_schedule(
        root.path(),
        &ledger,
        "1.0.0",
        &["wrq-job:current".into()]
    )
    .is_err());
    let other = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(other.path().join("state.sqlite")).unwrap();
    assert!(crate::service::open_store_with_image_schedule(
        other.path(),
        &other.path().join("state.sqlite"),
        "1.0.0",
        &[]
    )
    .is_err());
}

#[test]
fn sqlite_maintenance_is_scheduled_without_blocking_the_loop() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let _store = crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut task = None;
    let mut at = Instant::now();
    crate::service::sqlite_maintenance_tick(
        dir.path(),
        &mut task,
        &mut at,
        Duration::from_secs(60),
    );
    assert!(task.is_none());
    crate::service::sqlite_maintenance_tick(dir.path(), &mut task, &mut at, Duration::ZERO);
    task.take().unwrap().join().unwrap();
    let bad = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir(bad.path().join("state.sqlite")).unwrap();
    crate::service::sqlite_maintenance_tick(bad.path(), &mut task, &mut at, Duration::ZERO);
    task.take().unwrap().join().unwrap();
}

#[test]
fn socket_accepts_connections_while_the_loop_is_blocked_and_preserves_order() {
    use std::io::Write;
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_millis(100));
    let mut first = UnixStream::connect(&path).unwrap();
    let mut second = UnixStream::connect(&path).unwrap();
    for (client, verb) in [(&mut first, "status"), (&mut second, "priority")] {
        writeln!(
            client,
            "{verb}\n{}",
            serde_json::to_string(&Request::new(verb)).unwrap()
        )
        .unwrap();
    }
    // No service loop is receiving: the acceptor must parse both requests on its own.
    for expected in ["status", "priority"] {
        let (_, request) = acceptor
            .receive
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert_eq!(request.verb, expected);
    }
    let listener = acceptor
        .stop(|_, _| panic!("unexpected pending request"))
        .unwrap();
    assert_eq!(
        listener.local_addr().unwrap().as_pathname(),
        Some(path.as_path())
    );
}

#[test]
fn deadline_preserves_socket_backlog_wake() {
    use std::io::Write;
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let (send, receive) = std::sync::mpsc::channel();
    let acceptor = crate::service::SocketAcceptor::with_wake(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
        send.clone(),
    );
    let mut clients = Vec::new();
    for _ in 0..2 {
        let mut socket = UnixStream::connect(&path).unwrap();
        writeln!(
            socket,
            "queue-hold\n{}",
            serde_json::to_string(&Request::new("queue-hold")).unwrap()
        )
        .unwrap();
        clients.push(socket);
    }
    receive.recv_timeout(Duration::from_secs(1)).unwrap();
    receive.recv_timeout(Duration::from_secs(1)).unwrap();
    send.send(()).unwrap(); // A second wake is coalesced as the deadline expires.
    let deadline = Instant::now()
        .checked_sub(Duration::from_millis(1))
        .unwrap();
    assert!(!crate::service::coalesce_wakes(&receive, &send, deadline));
    let _first = acceptor.receive.try_recv().unwrap();
    assert!(
        receive.try_recv().is_ok(),
        "remaining socket must wake the next idle wait"
    );
    assert!(acceptor.receive.try_recv().is_ok());
    drop(clients);
    acceptor.stop(|_, _| {}).unwrap();
}

#[test]
fn socket_operation_wakes_the_service_loop() {
    use std::io::Write;
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (wake, receive) = std::sync::mpsc::channel();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let acceptor = crate::service::SocketAcceptor::with_wake(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
        wake,
    );
    let mut client = UnixStream::connect(&path).unwrap();
    writeln!(
        client,
        "queue-hold\n{}",
        serde_json::to_string(&Request::new("queue-hold")).unwrap()
    )
    .unwrap();
    // A generous deadlock guard, not a responsiveness requirement.
    receive.recv_timeout(Duration::from_secs(3)).unwrap();
    let (_, request) = acceptor.receive.try_recv().unwrap();
    assert_eq!(request.verb, "queue-hold");
    acceptor.stop(|_, _| {}).unwrap();
}

#[test]
fn exit_wake_returns_to_service_pass_before_deadline() {
    use std::os::unix::net::UnixListener;
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let listener = UnixListener::bind(dir.path().join("socket")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let (wake, receive) = std::sync::mpsc::channel();
    let acceptor = crate::service::SocketAcceptor::with_wake(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
        wake.clone(),
    );
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    runner.set_exit_wake(wake.clone());
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo done']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    runner
        .start(wrq_runner::RunRequest {
            id: "wake-test",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let started = Instant::now();
    crate::service::wait_for_tick(
        &mut None,
        &mut coordinator,
        Duration::from_secs(3),
        &receive,
        &wake,
        &acceptor,
        &runner,
        &snapshots,
    )
    .unwrap();
    // Allow loaded hosts time to schedule the exit wake, well before the tick.
    assert!(started.elapsed() < Duration::from_secs(2));
    runner.poll("wake-test").unwrap();
    acceptor.stop(|_, _| {}).unwrap();
}

#[test]
fn idle_service_answers_http_operation_before_tick() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::os::unix::net::UnixListener;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", dir.path(), "fixture").unwrap();
    let address = http.address();
    let wake = http.wake_sender();
    let receive = http.take_wake();
    let listener = UnixListener::bind(dir.path().join("socket")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::with_wake(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
        wake.clone(),
    );
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    http.poll_bounded(&mut coordinator).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    let body = serde_json::to_string(&cancel).unwrap();
    let tick = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let service_tick = tick.clone();
    let service_wake = wake.clone();
    let service = std::thread::spawn(move || {
        let start = Instant::now();
        crate::service::wait_for_tick_with_clock(
            &mut Some(http),
            &mut coordinator,
            Duration::from_secs(3600),
            &receive,
            &service_wake,
            &acceptor,
            &runner,
            &snapshots,
            || {
                if service_tick.load(std::sync::atomic::Ordering::SeqCst) {
                    start + Duration::from_secs(3601)
                } else {
                    start
                }
            },
        )
        .unwrap();
        acceptor.stop(|_, _| {}).unwrap();
    });
    let mut socket = TcpStream::connect(address).unwrap();
    // A generous deadlock guard; the test clock independently holds the tick.
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(socket, "POST /api/v1/client/cancel HTTP/1.0\r\nHost: fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut response = String::new();
    let read = socket.read_to_string(&mut response);
    tick.store(true, std::sync::atomic::Ordering::SeqCst);
    let _sent = wake.send(());
    service.join().unwrap();
    read.unwrap();
    assert!(
        response.starts_with("HTTP/1.0 200") || response.starts_with("HTTP/1.1 200"),
        "{response}"
    );
}

#[test]
fn idle_service_answers_socket_operation_before_tick() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let (wake, receive) = std::sync::mpsc::channel();
    let acceptor = crate::service::SocketAcceptor::with_wake(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
        wake.clone(),
    );
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let tick = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let service_tick = tick.clone();
    let service_wake = wake.clone();
    let service = std::thread::spawn(move || {
        let start = Instant::now();
        crate::service::wait_for_tick_with_clock(
            &mut None,
            &mut coordinator,
            Duration::from_secs(3600),
            &receive,
            &service_wake,
            &acceptor,
            &runner,
            &snapshots,
            || {
                if service_tick.load(std::sync::atomic::Ordering::SeqCst) {
                    start + Duration::from_secs(3601)
                } else {
                    start
                }
            },
        )
        .unwrap();
        acceptor.stop(|_, _| {}).unwrap();
    });
    let mut socket = UnixStream::connect(path).unwrap();
    // A generous deadlock guard; the test clock keeps the tick blocked independently.
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    writeln!(
        socket,
        "queue-hold\n{}",
        serde_json::to_string(&Request::new("queue-hold")).unwrap()
    )
    .unwrap();
    let mut line = String::new();
    let read = BufReader::new(socket).read_line(&mut line);
    tick.store(true, std::sync::atomic::Ordering::SeqCst);
    // A disconnected receiver means the service already observed the tick.
    let _sent = wake.send(());
    service.join().unwrap();
    read.unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert!(response.queue_hold.is_some());
}

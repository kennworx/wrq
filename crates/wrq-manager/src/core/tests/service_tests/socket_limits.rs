#[test]
fn socket_forwards_queue_writes_in_order() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_secs(1));
    let mut coordinator = crate::progress_tests::coordinator(&dir);
    let mut clients = Vec::new();
    for verb in ["queue-hold", "queue-release"] {
        let mut client = UnixStream::connect(&path).unwrap();
        writeln!(
            client,
            "{verb}\n{}",
            serde_json::to_string(&Request::new(verb)).unwrap()
        )
        .unwrap();
        clients.push(client);
    }
    for (client, verb) in clients.iter().zip(["queue-hold", "queue-release"]) {
        let (socket, request) = acceptor
            .receive
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert_eq!(request.verb, verb);
        crate::service::respond_parsed(
            &mut coordinator,
            &|_, _| anyhow::bail!("unexpected logs"),
            socket,
            &request,
            &|_| {},
        );
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        let response: crate::Response = serde_json::from_str(&line).unwrap();
        assert!(response.error.is_none());
        assert_eq!(response.queue_hold.is_some(), verb == "queue-hold");
    }
    acceptor
        .stop(|_, _| panic!("unexpected pending request"))
        .unwrap();
}

#[test]
fn socket_waits_for_the_request_body_after_the_verb() {
    use std::io::{ErrorKind, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut client = UnixStream::connect(&path).unwrap();
    client.write_all(b"status\n").unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_secs(2));

    // The proxy writes the verb and JSON separately. A gap must not get an error reply.
    client.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let error = client.read(&mut [0]).unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut));
    writeln!(client, "{}", serde_json::to_string(&Request::new("status")).unwrap()).unwrap();
    let (_, request) = acceptor.receive.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(request.verb, "status");
}

#[test]
fn socket_rejects_oversized_silent_and_pending_requests_without_the_loop() {
    use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 512, Duration::from_millis(100));
    let mut oversized = UnixStream::connect(&path).unwrap();
    // The body crosses the cap before the newline, so only the newline can race the close.
    write!(oversized, "ls\n{}", "x".repeat(513)).unwrap();
    if let Err(error) = oversized.write_all(b"\n") {
        assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
    }
    oversized
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut line = String::new();
    let mut reply = BufReader::new(oversized);
    reply.read_line(&mut line).unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert_eq!(
        response.error.as_deref(),
        Some("JSON request missing or exceeds size cap")
    );
    // Closing with an unread newline can report a reset instead of EOF.
    match reply.read(&mut [0]) {
        Ok(bytes) => assert_eq!(bytes, 0, "unexpected data after size-cap error"),
        Err(error) => assert_eq!(error.kind(), ErrorKind::ConnectionReset, "{error}"),
    }
    let silent = UnixStream::connect(&path).unwrap();
    silent
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    line.clear();
    BufReader::new(&silent).read_line(&mut line).unwrap();
    assert!(line.contains("error"));
    acceptor.receive.try_recv().unwrap_err();
    let mut pending = UnixStream::connect(&path).unwrap();
    pending
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(
        pending,
        "status\n{}",
        serde_json::to_string(&Request::new("status")).unwrap()
    )
    .unwrap();
    // A subsequent malformed request is answered only after the pending one was parsed.
    let mut barrier = UnixStream::connect(&path).unwrap();
    barrier
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(barrier, "ls\ninvalid").unwrap();
    line.clear();
    BufReader::new(&barrier).read_line(&mut line).unwrap();
    assert!(line.contains("error"));
    let mut coordinator = crate::progress_tests::coordinator(&dir);
    let listener = acceptor
        .stop(|socket, request| {
            crate::service::respond_parsed(
                &mut coordinator,
                &|_, _| anyhow::bail!("unexpected logs"),
                socket,
                &request,
                &|_| {},
            );
        })
        .unwrap();
    assert_eq!(
        listener.local_addr().unwrap().as_pathname(),
        Some(path.as_path())
    );
    line.clear();
    BufReader::new(&pending).read_line(&mut line).unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert!(response.error.is_none());
}

#[test]
fn socket_backpressure_keeps_all_requests_in_order() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_secs(1));
    let mut clients = Vec::new();
    for index in 0..40 {
        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = Request::new("status");
        request.id = Some(index.to_string());
        writeln!(
            client,
            "status\n{}",
            serde_json::to_string(&request).unwrap()
        )
        .unwrap();
        clients.push(client);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while acceptor.parsed_count.load(Ordering::Acquire) < 33 {
        assert!(Instant::now() < deadline, "33 requests were not parsed");
        std::thread::yield_now();
    }
    for (index, client) in clients.iter().enumerate() {
        let (mut socket, request) = acceptor
            .receive
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        assert_eq!(request.id.as_deref(), Some(index.to_string().as_str()));
        writeln!(socket, "ok").unwrap();
        let mut reply = String::new();
        BufReader::new(client).read_line(&mut reply).unwrap();
        assert_eq!(reply, "ok\n");
    }
    acceptor
        .stop(|_, _| panic!("unexpected pending request"))
        .unwrap();
}

#[test]
fn socket_stop_drains_a_request_blocked_on_the_full_channel() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_secs(1));
    let mut clients = Vec::new();
    for index in 0..33 {
        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = Request::new("status");
        request.id = Some(index.to_string());
        writeln!(
            client,
            "status\n{}",
            serde_json::to_string(&request).unwrap()
        )
        .unwrap();
        clients.push(client);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while acceptor.parsed_count.load(Ordering::Acquire) < 33 {
        assert!(Instant::now() < deadline, "33 requests were not parsed");
        std::thread::yield_now();
    }
    // Stop must drain the blocked send but leave the next connection for the new service.
    let mut queued = UnixStream::connect(&path).unwrap();
    writeln!(
        queued,
        "queue-hold\n{}",
        serde_json::to_string(&Request::new("queue-hold")).unwrap()
    )
    .unwrap();
    let mut seen = 0;
    let listener = acceptor
        .stop(|mut socket, request| {
            assert_eq!(request.id.as_deref(), Some(seen.to_string().as_str()));
            seen += 1;
            writeln!(socket, "ok").unwrap();
        })
        .unwrap();
    assert_eq!(seen, 33);
    assert_eq!(
        listener.local_addr().unwrap().as_pathname(),
        Some(path.as_path())
    );
    for client in &clients {
        let mut reply = String::new();
        BufReader::new(client).read_line(&mut reply).unwrap();
        assert_eq!(reply, "ok\n");
    }
    let next = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_secs(1));
    let (_, request) = next.receive.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(request.verb, "queue-hold");
    next.stop(|_, _| panic!("unexpected pending request")).unwrap();
}

#[test]
fn socket_drop_unblocks_a_full_channel() {
    use std::io::Write;
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_secs(1));
    let mut clients = Vec::new();
    for _ in 0..33 {
        let mut client = UnixStream::connect(&path).unwrap();
        writeln!(
            client,
            "status\n{}",
            serde_json::to_string(&Request::new("status")).unwrap()
        )
        .unwrap();
        clients.push(client);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while acceptor.parsed_count.load(Ordering::Acquire) < 33 {
        assert!(Instant::now() < deadline, "33 requests were not parsed");
        std::thread::yield_now();
    }
    drop(acceptor);
}

#[test]
fn socket_rejects_a_request_after_its_deadline() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_nanos(1));
    let mut client = UnixStream::connect(&path).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let _written = writeln!(
        client,
        "ls\n{}",
        serde_json::to_string(&Request::new("ls")).unwrap()
    );
    let mut reply = String::new();
    BufReader::new(&client).read_line(&mut reply).unwrap();
    assert!(reply.contains("request timed out"));
    acceptor.receive.try_recv().unwrap_err();
    acceptor.stop(|_, _| panic!("unexpected request")).unwrap();
}

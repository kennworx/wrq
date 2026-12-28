#[test]
fn http_read_retries_a_broken_response_then_succeeds() {
    use std::io::{Read, Write};
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", listener.local_addr().unwrap()),
    )
    .unwrap();
    let body = serde_json::to_string(&wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("retry-test".into()),
        ..Default::default()
    })
    .unwrap();
    listener.set_nonblocking(true).unwrap();
    let thread = std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
        for index in 0..3 {
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < end =>
                    {
                        wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept: {error}"),
                }
            };
            let mut buf = [0; 2048];
            assert!(socket.read(&mut buf).unwrap() > 0);
            if index < 2 {
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{",
                    )
                    .unwrap();
            } else {
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        }
    });
    let out = configured(home.path(), &fake, &["version", "--runner"])
        .env("WRQ_RECONNECT_SECS", "2")
        .env("WRQ_POLL_MS", "5")
        .output()
        .unwrap();
    thread.join().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("runner retry-test"));
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn http_read_exhaustion_names_last_failure_and_count() {
    use std::io::{Read, Write};
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", listener.local_addr().unwrap()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buf = [0; 2048];
        assert!(socket.read(&mut buf).unwrap() > 0);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{")
            .unwrap();
    });
    let out = configured(home.path(), &fake, &["version", "--runner"])
        .env("WRQ_RECONNECT_SECS", "1")
        .env("WRQ_POLL_MS", "200")
        .output()
        .unwrap();
    thread.join().unwrap();
    let error = text(&out.stderr);
    assert_eq!(out.status.code(), Some(69), "{error}");
    assert!(error.contains("HTTP request failed"), "{error}");
    assert!(error.contains("Connection Failed"), "{error}");
    assert!(error.contains("gave up after waiting 1 s"), "{error}");
    let count: u64 = error
        .split(" failed calls")
        .next()
        .unwrap()
        .split_whitespace()
        .last()
        .unwrap()
        .parse()
        .unwrap();
    assert!(count >= 2, "{error}");
    assert_eq!(fake.calls(), Vec::<String>::new());
}

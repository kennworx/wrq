#[test]
fn generated_replay_maps_cursor_and_chunk() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(request.url(), "/api/v1/client/replay?id=job&seq=4&offset=2");
        request.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":5,"offset":0},"text":"hello\n","stream":"stdout","service":"job","gap":true,"ended":true,"exit_code":7,"phase":"ended","more":true}"#)).unwrap();
    });
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    let reply = client.replay("job", Cursor { seq: 4, offset: 2 }).unwrap();
    assert_eq!(reply.text, "hello\n");
    assert_eq!(reply.next, Cursor { seq: 5, offset: 0 });
    assert_eq!(reply.stream, Some(wrq_runner::Stream::Stdout));
    assert_eq!(reply.service.as_deref(), Some("job"));
    assert!(reply.gap && reply.ended);
    assert_eq!(reply.exit_code, Some(7));
    assert_eq!(reply.phase, "ended");
    assert!(reply.more);
    thread.join().unwrap();
}

// r[verify client.transport]
#[test]
fn generated_replay_refusal_is_not_a_connection_fault() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string("denied").with_status_code(403))
            .unwrap();
    });
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    let error = client
        .replay("job", Cursor { seq: 0, offset: 0 })
        .err()
        .unwrap();
    assert!(error.is::<crate::transport::RemoteFault>());
    thread.join().unwrap();
}

#[test]
fn generated_replay_classifies_streams_and_errors() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        for (body, status) in [
            (
                r#"{"next":{"seq":1,"offset":0},"text":"x","stream":"stderr","service":"job","gap":false,"ended":false,"exit_code":null}"#,
                200,
            ),
            (
                r#"{"next":{"seq":1,"offset":0},"text":"x","stream":"marker","service":null,"gap":false,"ended":false,"exit_code":null,"phase":"running","more":false}"#,
                200,
            ),
            (
                r#"{"next":{"seq":1,"offset":0},"text":"x","stream":"unknown","service":null,"gap":false,"ended":false,"exit_code":null}"#,
                200,
            ),
            (
                r#"{"next":{"seq":1,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":false,"exit_code":null}"#,
                200,
            ),
            ("invalid json", 200),
            ("unavailable", 503),
            ("404 page not found", 404),
        ] {
            server
                .recv()
                .unwrap()
                .respond(
                    wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                )
                .unwrap();
        }
    });
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    let cursor = Cursor { seq: 0, offset: 0 };
    let old_reply = client.replay("job", cursor).unwrap();
    assert_eq!(old_reply.stream, Some(wrq_runner::Stream::Stderr));
    assert_eq!(old_reply.phase, "");
    assert!(old_reply.more);
    let reply = client.replay("job", cursor).unwrap();
    assert_eq!(reply.stream, Some(wrq_runner::Stream::Marker));
    assert_eq!(reply.phase, "running");
    assert!(!reply.more);
    assert!(client.replay("job", cursor).is_err());
    let empty = client.replay("job", cursor).unwrap();
    assert_eq!(empty.phase, "");
    assert!(!empty.more);
    let decode = client.replay("job", cursor).err().unwrap();
    assert!(!decode.is::<crate::transport::HttpFault>());
    assert!(decode.to_string().contains("could not be decoded"));
    for _ in 0..2 {
        assert!(client
            .replay("job", cursor)
            .err()
            .unwrap()
            .is::<crate::transport::HttpFault>());
    }
    thread.join().unwrap();
}

#[test]
fn generated_replay_preserves_remote_errors_and_transport_cuts() {
    use std::io::{Read, Write};
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let response = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        error: Some("no such job".into()),
        code: 64,
        ..Default::default()
    };
    let body = serde_json::to_string(&response).unwrap();
    let thread = std::thread::spawn(move || {
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(body).with_status_code(404))
            .unwrap();
        server
            .recv()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string("failed").with_status_code(500))
            .unwrap();
    });
    let cursor = Cursor { seq: 0, offset: 0 };
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    let error = client.replay("job", cursor).err().unwrap();
    assert_eq!(
        error
            .downcast_ref::<crate::transport::RemoteFault>()
            .unwrap()
            .message,
        "no such job"
    );
    assert_eq!(
        client
            .replay("job", cursor)
            .err()
            .unwrap()
            .downcast_ref::<crate::transport::RemoteFault>()
            .unwrap()
            .code,
        70
    );
    thread.join().unwrap();
    let mut malformed = super::HttpReplay::new("http://runner?bad".into(), Duration::from_secs(1));
    assert!(malformed.replay("job", cursor).is_err());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buffer = [0; 1024];
        assert!(socket.read(&mut buffer).unwrap() > 0);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{}")
            .unwrap();
    });
    let mut client = super::HttpReplay::new(base, Duration::from_secs(1));
    assert!(client
        .replay("job", cursor)
        .err()
        .unwrap()
        .is::<crate::transport::HttpFault>());
    thread.join().unwrap();
}

#[test]
fn reports_progress_while_following() {
    struct ProgressFake(usize);
    impl ReplayClient for ProgressFake {
        fn replay(&mut self, _: &str, _: Cursor) -> Result<Chunk> {
            self.0 += 1;
            Ok(Chunk {
                text: String::new(),
                stream: None,
                service: None,
                next: Cursor {
                    seq: self.0 as u64,
                    offset: 0,
                },
                gap: false,
                ended: self.0 == 2,
                exit_code: (self.0 == 2).then_some(0),
                phase: "queued".into(),
                more: false,
            })
        }
        fn progress(&mut self, _: &str) -> Result<Option<String>> {
            Ok(Some("queued, position 2".into()))
        }
    }
    std::env::set_var("WRQ_PROGRESS_SECS", "0");
    let mut err = Vec::new();
    follow_job(
        &mut ProgressFake(0),
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut err,
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut |_| {},
    )
    .unwrap();
    std::env::remove_var("WRQ_PROGRESS_SECS");
    assert_eq!(err, b"wrq: job job queued, position 2\n");
}

#[test]
fn progress_is_optional_for_replay_clients() {
    std::env::set_var("WRQ_PROGRESS_SECS", "0");
    let mut client = Fake(VecDeque::from([
        Ok(Chunk {
            text: String::new(),
            stream: None,
            service: None,
            next: Cursor { seq: 1, offset: 0 },
            gap: false,
            ended: false,
            exit_code: None,
            phase: "queued".into(),
            more: false,
        }),
        Ok(Chunk {
            text: String::new(),
            stream: None,
            service: None,
            next: Cursor { seq: 1, offset: 0 },
            gap: false,
            ended: true,
            exit_code: Some(0),
            phase: "ended".into(),
            more: false,
        }),
    ]));
    let mut err = Vec::new();
    follow_job(
        &mut client,
        "job",
        Cursor { seq: 0, offset: 0 },
        None,
        &mut Vec::new(),
        &mut err,
        &AtomicBool::new(false),
        Duration::ZERO,
        &mut |_| {},
    )
    .unwrap();
    std::env::remove_var("WRQ_PROGRESS_SECS");
    assert_eq!(err, b"");
}

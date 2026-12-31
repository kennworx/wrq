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

// r[verify api.replay-pressure]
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

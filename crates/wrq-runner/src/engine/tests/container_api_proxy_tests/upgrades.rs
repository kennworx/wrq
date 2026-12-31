#[test]
fn ci_socket_streams_upgraded_exec_both_ways() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let upstream = dir.path().join("engine");
    let listener = UnixListener::bind(&upstream).unwrap();
    // State paths can exceed sockaddr_un even though the container's mount path is short.
    let runner = Runner::open(dir.path().join("a".repeat(110)), crate::RunnerConfig::default()).unwrap();
    runner
        .start_container_api_proxy("ci-missing", &upstream.with_extension("missing"), &[2])
        .unwrap_err();
    let source = runner
        .start_container_api_proxy("ci-upgrade", &upstream, &[2])
        .unwrap();
    let mount = dir.path().join("mounted");
    std::os::unix::fs::symlink(source, &mount).unwrap();
    let socket = mount.join("docker.sock");
    discard_startup_probe(&listener);
    let daemon = thread::spawn(move || {
        let mut stream = accept(&listener);
        assert!(headers(&mut stream).contains("upgrade: tcp\r\n"));
        let mut body = [0; 2];
        stream.read_exact(&mut body).unwrap();
        assert_eq!(&body, b"{}");
        stream.get_mut().write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\nout").unwrap();
        let mut input = [0; 2];
        stream.read_exact(&mut input).unwrap();
        assert_eq!(&input, b"in");
        stream
    });
    let mut stream = dial(&socket);
    stream.write_all(b"POST /exec/id/start HTTP/1.1\r\nHost: engine\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Length: 2\r\n\r\n{}").unwrap();
    let mut stream = BufReader::new(stream);
    assert!(headers(&mut stream).starts_with("HTTP/1.1 101"));
    let mut output = [0; 3];
    stream.read_exact(&mut output).unwrap();
    assert_eq!(&output, b"out");
    let refusal = std::process::Command::new("bash")
        .args(["just/tests/runner-restart-test.sh", "mid-exec"])
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .output()
        .unwrap();
    assert!(
        refusal.status.success(),
        "{}{}",
        String::from_utf8_lossy(&refusal.stdout),
        String::from_utf8_lossy(&refusal.stderr)
    );
    stream.get_mut().write_all(b"in").unwrap();
    let mut engine = daemon.join().unwrap();
    // A restart must close both ends even if neither peer has hung up.
    drop(runner);
    assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    assert_eq!(engine.read(&mut [0]).unwrap(), 0);
}

#[tokio::test]
async fn ci_socket_finishes_with_or_without_an_upgrade() {
    const UPGRADE: &str = "Connection: Upgrade\r\nUpgrade: tcp\r\n";
    const CLOSE: &str = "Connection: close\r\n";
    for (request, response, payload) in [
        (
            UPGRADE,
            format!("101 Switching Protocols\r\n{UPGRADE}"),
            "out",
        ),
        // A 101 from the engine cannot upgrade a client that didn't ask for it.
        (CLOSE, format!("101 Switching Protocols\r\n{UPGRADE}"), ""),
        (
            CLOSE,
            format!("200 OK\r\n{CLOSE}Content-Length: 3\r\n"),
            "out",
        ),
    ] {
        finish_connection(request, &response, payload).await;
    }
}

async fn finish_connection(request: &str, response: &str, payload: &str) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let upstream = dir.path().join("engine");
    let listener = tokio::net::UnixListener::bind(&upstream).unwrap();
    let (client, proxy) = UnixStream::pair().unwrap();
    let placement = Arc::new(Placement {
        upstream,
        dir: dir.path().to_owned(),
        owner: None,
        quota_dir: dir.path().join("attempt"),
        tools_source: tokio::sync::OnceCell::new(),
        gate: tokio::sync::Mutex::new(()),
        runtime: tokio::runtime::Handle::current(),
    });
    let engine = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = tokio::io::BufReader::new(stream);
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        let stream = stream.get_mut();
        stream
            .write_all(format!("HTTP/1.1 {response}\r\nout").as_bytes())
            .await
            .unwrap();
        stream.shutdown().await.unwrap();
        assert_eq!(stream.read(&mut [0]).await.unwrap(), 0);
    };
    let client = async {
        let mut client = client;
        client
            .write_all(format!("POST /exec/id/start HTTP/1.1\r\nHost: engine\r\n{request}Content-Length: 0\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut client = tokio::io::BufReader::new(client);
        let mut status = String::new();
        client.read_line(&mut status).await.unwrap();
        assert_eq!(
            status.trim_end(),
            format!("HTTP/1.1 {}", response.lines().next().unwrap())
        );
        client.get_mut().shutdown().await.unwrap();
        let mut rest = String::new();
        client.read_to_string(&mut rest).await.unwrap();
        assert_eq!(rest.split_once("\r\n\r\n").unwrap().1, payload);
    };
    // Await the relay itself: seeing upgraded bytes alone doesn't prove it finished.
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(connection(proxy, placement), engine, client);
    })
    .await
    .unwrap_or_else(|_| panic!("connection did not finish after EOF: {request:?}, {response:?}"));
}

#[cfg(target_os = "linux")]
#[test]
#[expect(
    unsafe_code,
    reason = "set a valid listener's backlog to zero to fill it deterministically"
)]
fn ci_socket_start_fails_promptly_when_upstream_backlog_is_full() {
    use std::os::fd::AsRawFd;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let upstream = dir.path().join("engine");
    let listener = UnixListener::bind(&upstream).unwrap();
    // SAFETY: listener keeps this socket descriptor open throughout the call.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
    let queued = Client::connect(&upstream).unwrap();
    let runner = Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let start = thread::spawn(move || {
        let _sent = send.send(runner.start_container_api_proxy("ci-blocked", &upstream, &[2]));
    });
    let result = receive.recv_timeout(Duration::from_secs(2));
    drop((queued, listener));
    start.join().unwrap();
    let error = result
        .expect("upstream backlog stalled socket startup")
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("cannot start Forgejo filtering socket"));
}

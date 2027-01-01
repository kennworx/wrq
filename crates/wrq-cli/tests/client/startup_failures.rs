/// A version whose manifest cannot serve the current clients is refused by `wrq reload` with the
/// reason: the service keeps its process and binary and goes on answering.
#[test]
fn reload_refuses_a_version_that_fails_the_check_and_changes_nothing() {
    let fixture = Fixture::new();
    let before = fixture.running_binary();
    let binary = fixture.place_version("999.0.0");
    fs::write(
        binary.with_file_name("manifest.toml"),
        "version = '999.0.0'\nprotocol = 99\nledger_schema = 1\n",
    )
    .unwrap();
    let refused = fixture.cmd(&["reload"]).output().unwrap();
    assert_eq!(refused.status.code(), Some(64));
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(message.contains("version 999.0.0 is refused"), "{message}");
    assert!(message.contains("protocol 99"), "{message}");
    assert_eq!(fixture.running_binary(), before);
    fixture.wait_ready();
    assert!(!fixture.log().contains("switching to version"));
}

#[test]
fn wait_binary_tolerates_a_missing_exe_during_exec() {
    // Linux can briefly have no /proc/<pid>/exe while the process execs a version.
    let expected = Path::new("/version/wrq");
    let mut calls = 0;
    Fixture::wait_binary(expected, || {
        calls += 1;
        if calls == 1 {
            Err(std::io::Error::from(std::io::ErrorKind::NotFound))
        } else {
            Ok(expected.to_path_buf())
        }
    });
    assert_eq!(calls, 2);
}

#[test]
fn bounded_fixture_client_stops_when_the_proxy_gets_no_reply() {
    use std::os::unix::net::UnixListener;

    let fixture = Fixture::start(
        Fixture::DEFAULT_HOST,
        "8",
        &[],
        Some(wrq_runner::MockSocketServer::start()),
        Some(Instant::now() + Duration::from_secs(9)),
    );
    let root = fixture.root().join("no-reply");
    fs::create_dir(&root).unwrap();
    let listener = UnixListener::bind(root.join("coordinator.sock")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let client = fixture
        .cmd(&["ls", "--all", "--json"])
        .env("WRQ_ROOT", root)
        .env("WRQ_CALL_SECS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let peer_deadline = Instant::now() + Duration::from_secs(3);
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < peer_deadline, "proxy never connected");
                wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            }
            Err(error) => panic!("accepting proxy: {error}"),
        }
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut verb = String::new();
    BufReader::new(&socket).read_line(&mut verb).unwrap();
    assert_eq!(verb, "ls\n");

    // The peer never sends a reply; close it only when the client returns or the fail-safe fires.
    let output = std::thread::scope(|scope| {
        let (finished, wait) = std::sync::mpsc::channel::<()>();
        scope.spawn(move || {
            let _finished_or_timed_out =
                wait.recv_timeout(peer_deadline.saturating_duration_since(Instant::now()));
            drop(socket);
        });
        let output = client.wait_with_output().unwrap();
        drop(finished);
        output
    });
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(69), "{stderr}");
    assert_eq!(stderr, "wrq: Docker exec did not answer within 1 s\n");
}

/// A version blocked during recovery is given up with that step named.
/// The previous version runs again in the same process, and the failed version is not retried.
#[test]
fn a_version_that_never_becomes_ready_is_rolled_back_and_not_tried_again() {
    let deadline = Instant::now() + Duration::from_secs(5);
    let fixture = Fixture::start(
        TWO_CPUS,
        "8",
        &[("WRQ_READY_SECS", "1")],
        Some(wrq_runner::MockSocketServer::start()),
        Some(deadline),
    );
    let (pid, before) = (fixture.server.id(), fixture.running_binary());
    let binary = fixture.place_version("999.0.0");
    // Block the switched version's engine calls until the failed marker is written.
    // Recovery needs the engine even on an empty ledger, to look for orphaned resources.
    let marker = binary.with_file_name("failed");
    let block_file = fixture.root().join("state/block-switch-recovery");
    fs::write(&block_file, "").unwrap();
    let marker_hook = marker.clone();
    let block_hook = block_file.clone();
    fixture
        .docker
        .as_ref()
        .unwrap()
        .on_call(move |_engine, _op| {
            if block_hook.exists() {
                while !marker_hook.exists() {
                    wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
                }
            }
            None
        });
    let reload = || {
        let output = fixture.cmd(&["reload"]).output().unwrap();
        assert!(output.status.success(), "{output:?}\n{}", fixture.log());
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(
        reload(),
        "host config reloaded; switching to version 999.0.0\n"
    );

    // The marker precedes exec and the version log precedes reconciliation. Wait for
    // the restored process to publish readiness before sending another command.
    let exe = format!("/proc/{pid}/exe");
    let state = fixture.root().join("state");
    let original = wrq_manager::running_version();
    let log = loop {
        let failed = marker.exists();
        let running = fs::read_link(&exe);
        let startup = wrq_manager::Startup::read(&state);
        if failed
            && running.as_ref().is_ok_and(|path| path == &before)
            && startup
                .as_ref()
                .is_some_and(|s| s.pid == pid && s.version == original && s.step == "service up")
        {
            let log = fixture.log();
            // The watchdog writes the reason before exec; earlier reads can see an empty file.
            let why = fs::read_to_string(&marker).unwrap_or_else(|error| {
                panic!(
                    "reading {} after rollback: {error}\n{log}",
                    marker.display()
                )
            });
            assert!(why.contains("did not become ready in 1s"), "{why}\n{log}");
            assert!(why.contains("last startup step: reconcile"), "{why}\n{log}");
            break log;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "rollback to {before:?} not observed at PID {pid}: executable={running:?}, startup={startup:?}, failed marker={:?}\n{}",
            fs::read_to_string(&marker),
            fixture.log()
        );
        wrq_runner::clock::sleep_blocking(left.min(Duration::from_millis(20)));
    };
    assert_eq!(log.matches("wrq: running version").count(), 3, "{log}");
    assert_eq!(reload(), "host config reloaded\n");
}

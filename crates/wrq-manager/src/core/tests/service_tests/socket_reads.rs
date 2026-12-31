#[test]
fn socket_status_sees_acknowledged_write_and_never_waits_for_pending_write() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut coordinator = crate::progress_tests::coordinator(&dir);
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let acceptor = crate::service::SocketAcceptor::with_snapshots(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
    );
    let mut write = UnixStream::connect(&path).unwrap();
    write
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(
        write,
        "queue-hold\n{}",
        serde_json::to_string(&Request::new("queue-hold")).unwrap()
    )
    .unwrap();
    let (socket, request) = acceptor
        .receive
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    let status = || {
        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        writeln!(
            client,
            "queue-status\n{}",
            serde_json::to_string(&Request::new("queue-status")).unwrap()
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        serde_json::from_str::<crate::Response>(&line).unwrap()
    };
    assert!(status().queue_hold.is_none());
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        crate::service::respond_parsed(
            &mut coordinator,
            &|_, _| anyhow::bail!("unexpected logs"),
            socket,
            &request,
            &|coordinator| {
                crate::http::publish_list_snapshot(&snapshots, coordinator);
                entered_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            },
        );
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(status().queue_hold.is_some());
    write
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let mut byte = [0];
    let error = std::io::Read::read(&mut &write, &mut byte).unwrap_err();
    assert!(matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
    write
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    release_tx.send(()).unwrap();
    let mut line = String::new();
    BufReader::new(write).read_line(&mut line).unwrap();
    assert!(serde_json::from_str::<crate::Response>(&line)
        .unwrap()
        .queue_hold
        .is_some());
    assert!(status().queue_hold.is_some());
    thread.join().unwrap();
    acceptor
        .stop(|_, _| panic!("unexpected forwarded request"))
        .unwrap();
}

// r[verify jobs.lease-scope]
#[test]
fn socket_wait_scopes_lease_renewal_but_not_reads() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut submission = crate::fixtures::container_submission("owned").unwrap();
    submission.source.worktree = "/owner".into();
    submission.lease = Some("lease".into());
    crate::fixtures::submit(&mut coordinator, submission, 1).unwrap();
    coordinator.store.line(None);
    let revision = coordinator.revision;
    for (tree, lease, code) in [
        (Some("/other"), Some("lease"), 64),
        (Some("/other"), None, 0),
        (Some("/owner"), Some("lease"), 0),
        (None, Some("lease"), 0),
    ] {
        let mut request = Request::new("wait");
        request.id = Some("owned".into());
        request.worktree = tree.map(str::to_owned);
        request.lease = lease.map(str::to_owned);
        let (client, server) = UnixStream::pair().unwrap();
        let reader = std::thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(client).read_line(&mut line).unwrap();
            serde_json::from_str::<crate::Response>(&line).unwrap()
        });
        crate::service::respond_parsed(
            &mut coordinator,
            &|_, _| anyhow::bail!("unexpected logs"),
            server,
            &request,
            &|_| {},
        );
        let response = reader.join().unwrap();
        assert_eq!(response.code, code);
        assert_eq!(coordinator.revision, revision);
        assert!(coordinator.store.line(None).starts_with("saves=0 "));
        if code == 64 {
            assert_eq!(
                response.error.as_deref(),
                Some("job owned belongs to worktree /owner")
            );
        }
    }
}

#[test]
fn socket_wait_without_observed_attempt_preserves_client_cursor() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut submission = crate::fixtures::container_submission("leased").unwrap();
    submission.lease = Some("secret".into());
    crate::fixtures::submit(&mut coordinator, submission, 1).unwrap();
    assert!(coordinator
        .state
        .jobs
        .get("leased")
        .unwrap()
        .attempt
        .is_none());
    let mut request = Request::new("wait");
    request.id = Some("leased".into());
    request.lease = Some("secret".into());
    request.after = 7;
    coordinator.store.line(None);
    let revision = coordinator.revision;
    let (client, server) = UnixStream::pair().unwrap();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        serde_json::from_str::<crate::Response>(&line).unwrap()
    });
    crate::service::respond_parsed(
        &mut coordinator,
        &|_, _| anyhow::bail!("no attempt"),
        server,
        &request,
        &|_| {},
    );
    let reply = reader.join().unwrap();
    assert_eq!(reply.cursor, 7);
    assert_eq!(coordinator.revision, revision);
    assert!(coordinator.store.line(None).starts_with("saves=0 "));
}

#[test]
fn socket_wait_uses_client_cursor_after_lease_renewals() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut submission = crate::fixtures::container_submission("leased").unwrap();
    submission.lease = Some("secret".into());
    crate::fixtures::submit(&mut coordinator, submission, 1).unwrap();
    let job = coordinator.state.jobs.get_mut("leased").unwrap();
    job.attempt = Some(crate::AttemptStatus {
        timeout_ms: None,
        level_series: vec![],
        level_sequence: 0,
        facts: None,
        host: "local".into(),
        started_ms: 0,
        ended_ms: None,
        memory_limit: 0,
        usage: wrq_runner::ResourceUse::default(),
        last_output_at: None,
        steps: vec![],
        diagnostics: vec![],
        series: vec![],
        cpu_history: crate::model::CpuHistory::default(),
        frozen: false,
        overload_freeze: None,
        runner_instance: None,
        pause_requested: false,
        oom_reason: None,
        scratch_dir: None,
        log_lines: None,
    });
    coordinator.store.line(None);
    let revision = coordinator.revision;
    let mut request = Request::new("wait");
    request.id = Some("leased".into());
    request.lease = Some("secret".into());
    for now in 2..102 {
        coordinator.handle(&request, now).unwrap();
    }
    request.after = 7;
    let (client, server) = UnixStream::pair().unwrap();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        serde_json::from_str::<crate::Response>(&line).unwrap()
    });
    crate::service::respond_parsed(
        &mut coordinator,
        &|_, after| {
            assert_eq!(after, 7);
            Ok(wrq_runner::LogPage {
                lines: vec![wrq_runner::LogLine {
                    sequence: 8,
                    newline: true,
                    timestamp_ms: 0,
                    service: "job".into(),
                    stream: wrq_runner::Stream::Stdout,
                    text: "second".into(),
                }],
                cursor: 8,
            })
        },
        server,
        &request,
        &|_| {},
    );
    let reply = reader.join().unwrap();
    assert_eq!(reply.cursor, 8);
    assert_eq!(reply.logs[0].text, "second");
    assert_eq!(coordinator.revision, revision);
    assert!(coordinator.store.line(None).starts_with("saves=0 "));
}

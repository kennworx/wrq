#[test]
fn socket_ls_active_excludes_history_without_changing_ls() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let queued = coordinator.state.jobs.get("job-1").unwrap().clone();
    assert_eq!(queued.phase, Phase::Queued);
    for (id, phase) in [
        ("running", Phase::Running),
        ("stopping", Phase::Stopping),
        ("paused", Phase::Paused),
        ("ended", Phase::Ended),
    ] {
        let mut job = queued.clone();
        job.id = id.into();
        job.phase = phase;
        coordinator.state.jobs.insert(job.id.clone(), job);
    }
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let path = dir.path().join("active.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let _acceptor = crate::service::SocketAcceptor::with_snapshots(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
    );
    for (verb, expected) in [
        ("ls-active", &["job-1", "running", "stopping"][..]),
        ("ls", &["ended", "job-1", "paused", "running", "stopping"]),
    ] {
        let request = Request::new(verb);
        let mut socket = UnixStream::connect(&path).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        writeln!(
            socket,
            "{verb}\n{}",
            serde_json::to_string(&request).unwrap()
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).unwrap();
        let reply: crate::Response = serde_json::from_str(&line).unwrap();
        for response in [reply, coordinator.handle(&request, 100).unwrap()] {
            assert_eq!(response.code, 0, "{:?}", response.error);
            assert_eq!(
                response
                    .jobs
                    .iter()
                    .map(|job| job.id.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
}

#[test]
fn socket_ls_snapshot_marks_waiting_host_and_byte_limits() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"; 9]));
    let mut second = coordinator.state.jobs["job-1"].clone();
    second.id = "job-2".into();
    second.submitted_ms += 1;
    coordinator.state.jobs.insert(second.id.clone(), second);
    let mut snapshot =
        crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "fixture");
    let reason = format!(
        "tests pool: actual room 4 of 16; {}; lent pool: actual room 2 of 12",
        "x".repeat(65_000)
    );
    let records: Vec<_> = (0..8)
        .map(|host| crate::ClientWaiting {
            host: host.to_string(),
            short: "needs 8".into(),
            full: reason.clone(),
            numbers: None,
            truncated: false,
        })
        .collect();
    for id in ["job-1", "job-2"] {
        snapshot.waiting.insert(id.into(), records.clone());
    }
    let response = crate::manager::snapshot_ls(&snapshot, &Request::new("ls")).unwrap();
    assert_eq!(response.jobs.len(), 2);
    assert_eq!(response.jobs[0].id, "job-1");
    let included = response.jobs[0].waiting.as_ref().unwrap();
    assert_eq!(included.len(), 8);
    assert!(included
        .iter()
        .all(|entry| entry.full == reason && !entry.truncated));
    assert!(
        response.jobs[0].waiting_truncated,
        "the ninth host was omitted"
    );
    assert!(
        response.jobs[1].waiting.is_none(),
        "the second record set exceeds the byte limit"
    );
    assert!(response.jobs[1].waiting_truncated);
    assert!(serde_json::to_vec(&response).unwrap().len() < 1_000_000);
}

#[test]
fn socket_ls_snapshot_matches_loop_mixed_scope_and_pool() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::time::Duration;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut second = coordinator.state.jobs.get("job-1").unwrap().clone();
    second.id = "job-2".into();
    second.name = "other".into();
    second.source.worktree = "/other".into();
    second.submitted_ms = 20;
    second.host = Some("0".into());
    second.references.push(crate::JobReference {
        source: crate::Source {
            worktree: "/a".into(),
            ..second.source.clone()
        },
        name: "reference".into(),
        submitted_ms: Some(50),
    });
    coordinator.state.jobs.insert(second.id.clone(), second);
    coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
    coordinator.state.set_queue_hold(Some(wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis(9),
        reason: "held".into(),
    }));
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let snapshot = snapshots.lock().unwrap().snapshot.load_full().unwrap();
    let path = dir.path().join("ls.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::with_snapshots(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
    );
    for scope in [None, Some("/a"), Some("/other"), Some("/missing")] {
        for id in [None, Some("job-1"), Some("job-2"), Some("missing")] {
            let mut request = Request::new("ls");
            request.worktree = scope.map(str::to_owned);
            request.id = id.map(str::to_owned);
            let expected = coordinator.handle(&request, 100).unwrap();
            if scope == Some("/a") && id == Some("job-2") {
                assert_eq!(expected.jobs[0].name, "reference");
                assert_eq!(expected.jobs[0].source.worktree, "/a");
                assert_eq!(expected.jobs[0].host_state.as_deref(), Some("up"));
            }
            let mut actual = crate::manager::snapshot_ls(&snapshot, &request).unwrap();
            assert!(actual.snapshot_age_ms.take().is_some());
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(&expected).unwrap(),
                "{scope:?} {id:?}"
            );
            let mut socket = UnixStream::connect(&path).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            writeln!(socket, "ls\n{}", serde_json::to_string(&request).unwrap()).unwrap();
            let mut line = String::new();
            BufReader::new(socket).read_line(&mut line).unwrap();
            let mut actual: crate::Response = serde_json::from_str(&line).unwrap();
            assert!(actual.snapshot_age_ms.take().is_some());
            assert_eq!(
                serde_json::to_value(actual).unwrap(),
                serde_json::to_value(expected).unwrap(),
                "socket {scope:?} {id:?}"
            );
            acceptor.receive.try_recv().unwrap_err();
        }
    }
    let mut invalid = Request::new("ls");
    invalid.version = 0;
    let expected_error = coordinator.handle(&invalid, 100).unwrap_err().to_string();
    let mut socket = UnixStream::connect(&path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    writeln!(socket, "ls\n{}", serde_json::to_string(&invalid).unwrap()).unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    let actual: crate::Response = serde_json::from_str(&line).unwrap();
    assert_eq!(actual.error.as_deref(), Some(expected_error.as_str()));
    assert_eq!(actual.code, 64);
    acceptor
        .stop(|_, _| panic!("unexpected forwarded request"))
        .unwrap();
}

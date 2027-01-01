#[test]
fn poll_fault_logging_is_rate_limited_per_path_and_resets() {
    let mut faults = crate::runner_service::PollFaults::default();
    let now = Instant::now();
    let a = std::path::Path::new("/a");
    let b = std::path::Path::new("/b");
    assert!(faults.observe(a, true, now));
    assert!(!faults.observe(a, true, now + Duration::from_secs(1)));
    assert!(!faults.observe(a, true, now + Duration::from_secs(59)));
    assert!(faults.observe(b, true, now + Duration::from_secs(59)));
    assert!(faults.observe(a, true, now + Duration::from_secs(60)));
    assert!(!faults.observe(a, false, now + Duration::from_secs(61)));
    assert!(faults.observe(a, true, now + Duration::from_secs(62)));
}

pub(crate) fn insert_corrupt_attempt(root: &std::path::Path, id: &str) {
    let attempts = root.join("attempts");
    wrq_runner::SqliteAttemptDb::open(&attempts).unwrap();
    let db = rusqlite::Connection::open(attempts.join("attempts.sqlite")).unwrap();
    db.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms)
         VALUES (?1, 'invalid', 0, 0, 0, 1)",
        [id],
    )
    .unwrap();
}

#[test]
fn standalone_poll_records_corrupt_state_fault() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Arc::new(
        wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap(),
    );
    let path = runner.directory("broken");
    fs::create_dir(&path).unwrap();
    insert_corrupt_attempt(root.path(), "broken");
    let locks = Arc::new(AttemptLocks::default());
    let maintenance = Arc::new(std::sync::RwLock::new(()));
    let faults = Arc::new(std::sync::Mutex::new(
        crate::runner_service::PollFaults::default(),
    ));
    let mut polls = std::collections::BTreeMap::new();
    crate::runner_service::poll_attempts(
        root.path(),
        &runner,
        &locks,
        &maintenance,
        &mut polls,
        &faults,
    )
    .unwrap();
    for (_, task) in polls {
        task.join().unwrap();
    }
    assert!(!faults.lock().unwrap().observe(&path, true, Instant::now()));
}

#[test]
fn recover_reply_names_quarantined_failure_and_falls_back() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap();
    insert_corrupt_attempt(root.path(), "broken");
    runner.maintain().unwrap();
    let path = root
        .path()
        .join("attempts/attempts.sqlite")
        .canonicalize()
        .unwrap();
    let call = || {
        let (mut client, server) = UnixStream::pair().unwrap();
        writeln!(client, "runner-recover").unwrap();
        writeln!(
            client,
            "{}",
            serde_json::to_string(&RunnerRequest::new("runner-recover", "broken")).unwrap()
        )
        .unwrap();
        crate::runner_service::respond(
            root.path(),
            &runner,
            &AttemptLocks::default(),
            &RwLock::new(()),
            server,
            ArchiveLimits::default(),
        );
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        serde_json::from_slice::<crate::runner_transport::RunnerReply>(&bytes).unwrap()
    };
    let reply = call();
    assert!(reply.safe_to_release);
    let error = reply.error.unwrap();
    assert!(
        error.contains(&path.display().to_string()) && error.contains("invalid attempt phase"),
        "{error}"
    );
    let latest = runner.directory("broken.unreadable.1");
    fs::create_dir(&latest).unwrap();
    let latest_sidecar = latest.join("unreadable-error.sqlite");
    let missing = call();
    assert!(missing.safe_to_release && !missing.error.unwrap().contains("invalid attempt phase"));
    fs::write(&latest_sidecar, "not a database").unwrap();
    let reply = call();
    assert!(reply.safe_to_release && !reply.error.unwrap().contains("invalid attempt phase"));
}

#[test]
fn standalone_runner_answers_while_configured_image_recording_is_blocked() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    fake.image("wrq-job:current", &root);
    let hook_root = root.clone();
    let delayed = Arc::new(AtomicBool::new(false));
    fake.on_call(move |_, op| {
        if op == "list_images" && !delayed.swap(true, Ordering::SeqCst) {
            let _ = fs::write(hook_root.join("inventory"), "");
            for _ in 0..200 {
                if hook_root.join("release").exists() {
                    break;
                }
                wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
            }
            return Some(Err(std::io::Error::other("simulated inspect failure")));
        }
        None
    });
    let stop = Arc::new(AtomicBool::new(false));
    let service_stop = Arc::clone(&stop);
    let service_root = root.clone();
    let task = std::thread::spawn(move || {
        crate::runner_service::serve_inner(
            &service_root,
            wrq_runner::RunnerConfig {
                image_names: vec!["wrq-job:current".into()],
                ..Default::default()
            },
            ArchiveLimits::default(),
            &service_stop,
            Duration::from_secs(60),
        )
        .unwrap();
    });
    wait_for("recording to reach Docker", || {
        root.join("inventory")
            .exists()
            .then_some(())
            .ok_or_else(|| "no Docker call".into())
    });
    let mut reply = Vec::new();
    let verb = crate::runner_transport::CPU_LOAD;
    let result = crate::proxy(
        &root,
        verb,
        Cursor::new(serde_json::to_vec(&RunnerRequest::new(verb, "")).unwrap()),
        &mut reply,
    );
    fs::write(root.join("release"), "").unwrap();
    wait_for("the recording to finish", || {
        crate::Startup::read(&root)
            .and_then(|report| report.image_recording)
            .filter(|status| status.contains("failed after"))
            .ok_or_else(|| "recording is still running".into())
    });
    stop.store(true, Ordering::Relaxed);
    task.join().unwrap();
    assert_eq!(fake.docker(&["image", "rm", "wrq-job:current"]).code, 0);
    result.unwrap();
    assert!(
        serde_json::from_slice::<crate::runner_transport::RunnerReply>(&reply)
            .unwrap()
            .error
            .is_none()
    );
}

#[test]
fn standalone_runner_wait_tracks_upkeep_stalls_and_unsignalled_shutdown() {
    use crate::runner_service::runner_wait;
    let later = Duration::from_secs(180);
    let stall = Duration::from_secs(15);
    let soon = Duration::from_millis(25);
    assert_eq!(runner_wait(later, stall, false), stall);
    assert_eq!(runner_wait(soon, stall, false), soon);
    assert_eq!(runner_wait(later, Duration::ZERO, false), Duration::ZERO);
    // A stalled engine needs recovery probes, not a spin on the elapsed deadline.
    assert_eq!(
        runner_wait(later, Duration::ZERO, true),
        Duration::from_millis(500)
    );
    assert_eq!(runner_wait(soon, stall, true), soon);
}

#[test]
fn standalone_start_between_poll_and_wait_wakes_runner_but_status_reads_do_not() {
    use crate::runner_service::{respond_with_wake, wait_for_runner_wake};
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };

    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner =
        wrq_runner::Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default())
            .unwrap();
    let locks = AttemptLocks::default();
    let maintenance = RwLock::new(());
    let restart = AtomicBool::new(false);
    let (send, receive) = std::sync::mpsc::channel();
    let call = |request: &RunnerRequest| {
        let (mut client, server) = UnixStream::pair().unwrap();
        writeln!(client, "{}", request.verb).unwrap();
        writeln!(client, "{}", serde_json::to_string(request).unwrap()).unwrap();
        respond_with_wake(
            &root,
            &runner,
            &locks,
            &maintenance,
            server,
            ArchiveLimits::default(),
            Some((&restart, &send)),
        );
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply.error, None);
    };
    call(&RunnerRequest::new("runner-info", ""));
    call(&RunnerRequest::new(crate::runner_transport::CPU_LOAD, ""));
    assert!(!wait_for_runner_wake(&receive, Duration::ZERO));

    let start = confirmation_start(&root, &runner);
    assert_eq!(runner.poll_ids().unwrap(), Vec::<String>::new());
    call(&start);
    assert!(wait_for_runner_wake(&receive, Duration::ZERO));
    assert!(runner.poll_ids().unwrap().contains(&start.id));
    call(&RunnerRequest::new("runner-poll", &start.id));
    assert!(!wait_for_runner_wake(&receive, Duration::ZERO));
}

#[test]
fn exit_wake_drain_is_bounded_and_handles_empty_queue() {
    use crate::runner_service::wait_for_runner_wake;
    let (send, receive) = std::sync::mpsc::channel();
    assert!(!wait_for_runner_wake(&receive, Duration::ZERO));
    send.send(()).unwrap();
    assert!(wait_for_runner_wake(&receive, Duration::ZERO));
    assert!(receive.try_recv().is_err());
    for _ in 0..33 {
        send.send(()).unwrap();
    }
    assert!(wait_for_runner_wake(&receive, Duration::ZERO));
    receive.try_recv().unwrap();
    assert!(receive.try_recv().is_err());
}

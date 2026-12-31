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

fn insert_corrupt_attempt(root: &std::path::Path, id: &str) {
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
    let quarantine = runner.directory("broken.unreadable");
    fs::create_dir(&quarantine).unwrap();
    let path = runner
        .directory("broken")
        .parent()
        .unwrap()
        .join("attempts.sqlite");
    let sidecar = quarantine.join("unreadable-error.json");
    fs::write(
        &sidecar,
        serde_json::to_vec(&serde_json::json!({"path":path,"error":"bad state","observed_at":1}))
            .unwrap(),
    )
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
        error.contains(&path.display().to_string()) && error.contains("bad state"),
        "{error}"
    );
    let latest = runner.directory("broken.unreadable.1");
    fs::create_dir(&latest).unwrap();
    let latest_sidecar = latest.join("unreadable-error.json");
    let missing = call();
    assert!(missing.safe_to_release && !missing.error.unwrap().contains("bad state"));
    fs::write(&latest_sidecar, "bad json").unwrap();
    let reply = call();
    assert!(reply.safe_to_release && !reply.error.unwrap().contains("bad state"));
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
fn exit_wake_drain_is_bounded_and_handles_empty_queue() {
    let (send, receive) = std::sync::mpsc::channel();
    crate::runner_service::wait_for_exit_wake(&receive);
    send.send(()).unwrap();
    crate::runner_service::wait_for_exit_wake(&receive);
    assert!(receive.try_recv().is_err());
    for _ in 0..33 {
        send.send(()).unwrap();
    }
    crate::runner_service::wait_for_exit_wake(&receive);
    receive.try_recv().unwrap();
    assert!(receive.try_recv().is_err());
}

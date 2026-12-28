#[test]
fn startup_maintenance_waits_out_a_docker_fault_and_stops_when_told_to() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap();
    // A stop requested before the first attempt ends the wait without asking Docker anything.
    let mut retry = crate::docker_retry::DockerRetry::default();
    crate::runner_service::maintain_until_ready(&runner, &mut retry, &AtomicBool::new(true))
        .unwrap();
    // The first Docker call fails once; the wait goes on after the back-off and then succeeds.
    let marker = root.path().join("failed-once");
    let hook_marker = marker.clone();
    fake.on_call(move |_engine, _op| {
        if !hook_marker.exists() {
            let _ = fs::write(&hook_marker, "");
            return Some(Err(std::io::Error::other("daemon unavailable")));
        }
        None
    });
    crate::runner_service::maintain_until_ready(&runner, &mut retry, &AtomicBool::new(false))
        .unwrap();
    assert!(
        marker.exists(),
        "the first Docker call failed and was retried"
    );
}

#[test]
fn stopping_the_service_waits_for_its_threads_and_only_logs_a_docker_fault() {
    use std::thread;
    let docker_fault = || -> anyhow::Result<bool> {
        Err(wrq_runner::Error::Docker("daemon unavailable".into()).into())
    };
    let join = |upkeep| crate::runner_service::join_service(Default::default(), upkeep);
    join(None).unwrap();
    join(Some(thread::spawn(|| Ok(true)))).unwrap();
    join(Some(thread::spawn(docker_fault))).unwrap();
    let other = join(Some(thread::spawn(|| {
        Err(anyhow::anyhow!("state is corrupt"))
    })));
    assert!(format!("{:#}", other.unwrap_err()).contains("state is corrupt"));
    let panicked = join(Some(thread::spawn(|| -> anyhow::Result<bool> {
        panic!("maintenance fell over")
    })));
    assert!(format!("{:#}", panicked.unwrap_err()).contains("maintenance panicked"));
}

#[test]
fn runner_info_keeps_host_telemetry_when_volume_inventory_fails() {
    let fake = wrq_runner::MockEngine::install();
    fake.on_call(|_engine, op| {
        if op == "list_volumes" {
            return Some(Err(std::io::Error::other("/volumes timed out")));
        }
        None
    });
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = wrq_runner::RunnerConfig::default();
    config.host = "pve2".into();
    let runner = wrq_runner::Runner::open(root.path().join("attempts"), config).unwrap();
    let request = crate::runner_transport::RunnerRequest::new("runner-info", "");
    let mut reply = crate::runner_transport::RunnerReply::default();
    crate::runner_service::answer_runner_info(&runner, &request, &mut reply).unwrap();
    assert!(reply.volumes.is_empty());
    assert!(reply
        .volumes_error
        .as_deref()
        .unwrap_or("")
        .contains("/volumes timed out"));
    assert_eq!(reply.host.as_deref(), Some("pve2"));
    assert!(reply.disk.iter().any(|space| space.total_bytes > 0));
    assert!(reply.retention_policy.is_some());
    assert!(reply.model_dispatch_fence);
}

#[test]
fn runner_socket_accepts_concurrent_burst_without_tick_delay() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner_root = root.path().to_path_buf();
    let config = wrq_runner::RunnerConfig {
        host: "pve1".into(),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_root = runner_root.clone();
    let task = std::thread::spawn(move || {
        crate::runner_service::serve_inner(
            &thread_root,
            config,
            ArchiveLimits::default(),
            &thread_stop,
            Duration::from_secs(3600),
        )
        .unwrap();
    });
    wait_for("the runner service up", || {
        let ready =
            crate::Startup::read(&runner_root).is_some_and(|status| status.step == "service up");
        if ready && runner_root.join("runner.sock").exists() {
            Ok(())
        } else {
            Err("runner not ready".to_owned())
        }
    });
    let burst = 20_usize;
    let barrier = Arc::new(std::sync::Barrier::new(burst));
    let started = std::time::Instant::now();
    let handles: Vec<_> = (0..burst)
        .map(|_| {
            let root = runner_root.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let request = RunnerRequest::new(crate::runner_transport::CPU_LOAD, "");
                let body = serde_json::to_vec(&request).unwrap();
                barrier.wait();
                let mut out = Vec::new();
                crate::proxy(&root, &request.verb, Cursor::new(body), &mut out).unwrap();
                let reply =
                    serde_json::from_slice::<crate::runner_transport::RunnerReply>(&out).unwrap();
                assert_eq!(reply.host.as_deref(), Some("pve1"));
                assert!(reply.error.is_none(), "{:?}", reply.error);
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let elapsed = started.elapsed();
    // 20 concurrent requests would take >= 2 s at 1 accept per 100 ms tick.
    assert!(
        elapsed < Duration::from_secs(1),
        "burst of {burst} requests took {elapsed:?}"
    );
    stop.store(true, Ordering::Relaxed);
    task.join().unwrap();
}

#[test]
fn runner_info_records_coordinator_sweep_build_keys() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_runner::RunnerConfig {
        host: "pve2".into(),
        ..Default::default()
    };
    let runner = wrq_runner::Runner::open(root.path().join("attempts"), config).unwrap();
    let mut request = RunnerRequest::new("runner-info", "");
    request.sweep_build_keys = Some(["build-key-1".into()].into());
    let mut reply = crate::runner_transport::RunnerReply::default();
    crate::runner_service::answer_runner_info(&runner, &request, &mut reply).unwrap();
    let recorded = runner
        .remote_sweep_keys(Duration::from_secs(60))
        .lock()
        .unwrap()
        .clone();
    assert_eq!(recorded, Some(["build-key-1".into()].into()));

    // Legacy wire payload omitting `sweep_build_keys` deserializes to None and clears keys.
    let wire = serde_json::to_value(RunnerRequest::new("runner-info", "")).unwrap();
    assert!(!wire.as_object().unwrap().contains_key("sweep_build_keys"));
    let legacy: RunnerRequest = serde_json::from_value(wire).unwrap();
    assert_eq!(legacy.sweep_build_keys, None);
    let mut legacy_reply = crate::runner_transport::RunnerReply::default();
    crate::runner_service::answer_runner_info(&runner, &legacy, &mut legacy_reply).unwrap();
    assert_eq!(
        *runner
            .remote_sweep_keys(Duration::from_secs(60))
            .lock()
            .unwrap(),
        None
    );
}

#[test]
fn runner_cancel_with_missing_record_cleans_up_orphaned_containers_and_proves_safe_to_release() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap();
    let id = "orphaned-cancel-job";
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "orphaned-sidecar",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={}", runner.instance()),
            "--label",
            &format!("wrq.host={}", runner.config().host),
            "--label",
            &format!("wrq.job={id}"),
            "alpine:3.20",
        ])
        .code,
        0
    );

    // Read-only poll must NOT remove the container and must NOT report safe_to_release.
    let poll = respond_to(root.path(), &runner, &RunnerRequest::new("runner-poll", id));
    assert!(poll.error.is_some());
    assert!(!poll.safe_to_release);
    assert_eq!(fake.docker(&["inspect", "orphaned-sidecar"]).code, 0);

    // runner-cancel with missing attempt record tears down the orphaned container and sets
    // safe_to_release = true so the manager can settle the job instead of livelocking.
    let cancel = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-cancel", id),
    );
    assert!(cancel.error.is_some());
    assert!(cancel.safe_to_release);
    assert_ne!(fake.docker(&["inspect", "orphaned-sidecar"]).code, 0);

    // Corrupt attempt record (non-NotFound) fails closed and never triggers recordless teardown.
    let corrupt_id = "corrupt-cancel-job";
    let _ = wrq_runner::SqliteAttemptDb::open(&root.path().join("attempts")).unwrap();
    let conn = rusqlite::Connection::open(root.path().join("attempts/attempts.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES (?1, 'Running', 0, 0, 0, 1, '{not-json')",
        [corrupt_id],
    )
    .unwrap();
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "corrupt-sidecar",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={}", runner.instance()),
            "--label",
            &format!("wrq.host={}", runner.config().host),
            "--label",
            &format!("wrq.job={corrupt_id}"),
            "alpine:3.20",
        ])
        .code,
        0
    );
    let corrupt_cancel = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-cancel", corrupt_id),
    );
    assert!(corrupt_cancel.error.is_some());
    assert!(!corrupt_cancel.safe_to_release);
    assert_eq!(fake.docker(&["inspect", "corrupt-sidecar"]).code, 0);

    // Corrupt DB record with zero containers still fails closed on runner-cancel.
    let dir_corrupt_id = "dir-corrupt-cancel-job";
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, record) VALUES (?1, 'Running', 0, 0, 0, 1, '{not-json')",
        [dir_corrupt_id],
    )
    .unwrap();
    let dir_corrupt = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-cancel", dir_corrupt_id),
    );
    assert!(dir_corrupt.error.is_some());
    assert!(!dir_corrupt.safe_to_release);

    // Transient teardown error on missing-record cancel keeps safe_to_release = false until retry.
    let retry_id = "retry-cancel-job";
    assert_eq!(
        fake.docker(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={}", runner.instance()),
            "--label",
            &format!("wrq.host={}", runner.config().host),
            "--label",
            &format!("wrq.job={retry_id}"),
            "retry-busy-vol",
        ])
        .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op.starts_with("remove_volume retry-busy-vol") {
            return Some(Err(std::io::Error::other(
                "Error response from daemon: remove retry-busy-vol: volume is in use - [c1]",
            )));
        }
        None
    });
    let deferred = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-cancel", retry_id),
    );
    assert!(deferred.error.is_some());
    assert!(!deferred.safe_to_release);
    fake.clear_hook();
    let settled = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-cancel", retry_id),
    );
    assert!(settled.error.is_some());
    assert!(settled.safe_to_release);
}

#[test]
fn inventory_operation_reads_the_runner_engine() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-inventory:latest", root.path());
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();
    let request = RunnerRequest::new("runner-images-inventory", "");
    writeln!(client, "runner-images-inventory").unwrap();
    writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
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
    let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
    let inventory = reply.image_inventory.unwrap();
    assert!(inventory.render(0, false).contains("wrq-inventory:latest"));
    assert_eq!(
        fake.docker(&["image", "rm", "wrq-inventory:latest"]).code,
        0
    );
}

#[test]
fn the_operation_takes_the_admission_lock_and_reports_removed_skipped_failed() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-remove:latest", root.path());
    fake.image("other:latest", root.path());
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let locks = AttemptLocks::default();
    let maintenance = RwLock::new(());
    let held = maintenance.read().unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();
    let mut request = RunnerRequest::new("runner-adopt-unlabelled-host", "images");
    request.expected_host = Some(runner.config().host.clone());
    request.image_ids = vec![
        "wrq-remove:latest".into(),
        "other:latest".into(),
        "missing".into(),
    ];
    request.min_age_s = 0;
    writeln!(client, "runner-adopt-unlabelled-host").unwrap();
    writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            crate::runner_service::respond(
                root.path(),
                &runner,
                &locks,
                &maintenance,
                server,
                ArchiveLimits::default(),
            );
        });
        wrq_runner::clock::sleep_blocking(Duration::from_millis(30));
        assert!(!task.is_finished());
        drop(held);
        task.join().unwrap();
    });
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).unwrap();
    let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
    let report = reply.adopt_report.unwrap();
    assert_eq!(report.removed.len(), 1);
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.failed.len(), 1);
    assert_eq!(fake.docker(&["image", "rm", "other:latest"]).code, 0);
}

#[test]
fn an_older_runner_answers_unsupported() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let locks = AttemptLocks::default();
    let request = RunnerRequest::new("runner-adopt-unlabelled-host", "");
    // Replay the previous runner's validation and dispatch on the serialized request.
    let wire = serde_json::to_vec(&request).unwrap();
    let request: RunnerRequest = serde_json::from_slice(&wire).unwrap();
    crate::manager::valid_id(&request.id).unwrap();
    let older_error = crate::runner_service::operation_other(
        root.path(),
        &runner,
        &request,
        ArchiveLimits::default(),
        &locks,
    )
    .unwrap_err();
    let reply = crate::runner_transport::RunnerReply {
        error: Some(older_error.to_string()),
        ..Default::default()
    };
    let error = crate::runner_transport::runner_result(&request.verb, reply).unwrap_err();
    assert!(error.to_string().contains("unsupported"), "{error}");
}

#[test]
fn guarded_adoption_refuses_a_remapped_runner_before_docker() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-target:latest", root.path());
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let request = RunnerRequest::new("runner-adopt-unlabelled-host", "images");
    let mut wire = serde_json::to_value(request).unwrap();
    wire["expected_host"] = "different-host".into();
    wire["image_ids"] = serde_json::json!(["wrq-target:latest"]);
    let (mut client, server) = UnixStream::pair().unwrap();
    writeln!(client, "runner-adopt-unlabelled-host").unwrap();
    writeln!(client, "{wire}").unwrap();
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
    let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
    assert!(reply.error.unwrap().contains("host mismatch"));
    assert!(!fake.calls().iter().any(|call| call.contains("image rm")));
    assert_eq!(fake.docker(&["image", "rm", "wrq-target:latest"]).code, 0);
}

#[test]
fn adoption_rejects_a_missing_sentinel() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let mut request = RunnerRequest::new("runner-adopt-unlabelled", "");
    request.id.clear();
    let (mut client, server) = UnixStream::pair().unwrap();
    writeln!(client, "runner-adopt-unlabelled").unwrap();
    writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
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
    let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
    assert!(reply.error.unwrap().contains("sentinel"));
    assert!(fake.calls().iter().all(|call| !call.contains("image rm")));
}

#[test]
fn runner_request_defaults_to_current_protocol() {
    let request = RunnerRequest::new("runner-info", "");
    assert_eq!(request.version, wrq_core::PROTOCOL_VERSION);
    assert!(request.archive.is_none());
}

#[test]
fn docker_runner_refuses_a_coordinator_owned_state_directory() {
    use fs2::FileExt;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let owner = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.path().join("coordinator.lock"))
        .unwrap();
    owner.try_lock_exclusive().unwrap();
    let result = crate::serve_runner(
        root.path(),
        wrq_runner::RunnerConfig::default(),
        ArchiveLimits::default(),
        &AtomicBool::new(true),
    );
    assert!(result.unwrap_err().to_string().contains("state directory"));
    assert!(!root.path().join("runner.sock").exists());
}

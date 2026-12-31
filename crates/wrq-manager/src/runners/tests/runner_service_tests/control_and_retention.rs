#[test]
fn accepted_attempt_protection_accumulates_across_starts() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir_all(root.path().join("attempts")).unwrap();
    crate::runner_service::protect_attempt(root.path(), "attempt-1").unwrap();
    crate::runner_service::protect_attempt(root.path(), "attempt-2").unwrap();
    assert_eq!(
        serde_json::from_slice::<std::collections::BTreeSet<String>>(
            &fs::read(root.path().join("attempts/accepted-attempts.json")).unwrap()
        )
        .unwrap(),
        std::collections::BTreeSet::from(["attempt-1".into(), "attempt-2".into()])
    );
}

#[test]
fn the_prune_never_runs_while_the_same_image_is_being_admitted() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_runner::RunnerConfig {
        image_names: vec!["wrq-job:current".into()],
        ..Default::default()
    };
    let runner = Arc::new(wrq_runner::Runner::new(root.path().join("attempts"), config).unwrap());
    let maintenance = Arc::new(std::sync::RwLock::new(()));
    let admission = maintenance.read().unwrap();
    let before = fake.calls();
    let task = crate::runner_service::maintain(
        root.path().to_path_buf(),
        runner,
        Arc::clone(&maintenance),
        true,
    );
    let started = Instant::now();
    let mut retry = crate::docker_retry::DockerRetry::default();
    let fault = || Err(wrq_runner::Error::Docker("database unavailable".into()).into());
    assert!(!retry.finish("test maintenance", fault(), started).unwrap());
    assert!(!crate::runner_service::finish_maintenance(&mut retry, task).unwrap());
    assert!(retry.due(started + Duration::from_secs(1)));
    let error = retry
        .finish(
            "test maintenance",
            fault(),
            started + Duration::from_mins(10),
        )
        .unwrap_err();
    assert!(format!("{error:#}").contains("2 failures"));
    assert_eq!(fake.calls(), before);
    assert!(!root.path().join("versions/image-prune-schedule").exists());
    drop(admission);
}

// r[verify jobs.cancel-during-build]
#[test]
fn docker_runner_cancel_does_not_wait_for_an_unrelated_start_guard() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let maintenance = RwLock::new(());
    let locks = AttemptLocks::default();
    let build = maintenance.read().unwrap();
    let archive_lock = crate::runner_service::attempt_lock(&locks, "@archives").unwrap();
    let publication = archive_lock.lock().unwrap();
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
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
        let request = RunnerRequest::new("runner-cancel", "absent");
        writeln!(client, "runner-cancel").unwrap();
        writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        let mut bytes = Vec::new();
        let result = client.read_to_end(&mut bytes);
        drop(publication);
        drop(build);
        task.join().unwrap();
        result.expect("cancellation must respond while another start owns publication guards");
        let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
        assert!(
            reply.error.is_some(),
            "unknown attempt is reported promptly"
        );
    });
}

#[test]
fn docker_runner_reply_holds_only_facts_after_the_acknowledgement() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let records: Vec<_> = (1..=4)
        .map(|depth| crate::level_facts_tests::record("level", depth))
        .collect();
    let saved = crate::level_facts_tests::attempt_after("job-1", 0, &records);
    wrq_runner::save_attempt_to_db(&root.path().join("attempts"), &saved).unwrap();
    let maintenance = RwLock::new(());
    let locks = AttemptLocks::default();
    for (acknowledged, sequences) in [(0, vec![1, 2, 3, 4]), (3, vec![4]), (4, vec![])] {
        let (mut client, server) = UnixStream::pair().unwrap();
        let mut request = RunnerRequest::new("runner-poll", "job-1");
        request.acknowledged = acknowledged;
        writeln!(client, "runner-poll").unwrap();
        writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        let mut bytes = Vec::new();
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
            client.read_to_end(&mut bytes).unwrap();
            task.join().unwrap();
        });
        let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
        let sent: Vec<u64> = reply
            .attempt
            .unwrap()
            .level_facts
            .iter()
            .map(|wrq_runner::RunnerFact::Level { sequence, .. }| *sequence)
            .collect();
        assert_eq!(sent, sequences, "acknowledged {acknowledged}");
    }
}

#[test]
fn runner_load_freeze_reports_elapsed_duration_not_its_wall_clock() {
    use wrq_core::UnixMillis;

    let mut clock = wrq_runner::FreezeTime::default();
    crate::runner_service::report_frozen_duration(&mut clock, UnixMillis::from_millis(480_000));
    assert_eq!(clock.observed_elapsed_ms, None);
    clock.since_ms = Some(480_000);
    clock.total_ms = 10_000;
    crate::runner_service::report_frozen_duration(&mut clock, UnixMillis::from_millis(590_000));
    assert_eq!(clock.observed_elapsed_ms, Some(120_000));
    crate::runner_service::report_frozen_duration(&mut clock, UnixMillis::from_millis(470_000));
    assert_eq!(clock.observed_elapsed_ms, Some(10_000));
}

#[test]
fn docker_runner_freeze_unfreeze_and_pause_are_runner_verbs_that_name_a_missing_attempt() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let (maintenance, locks) = (RwLock::new(()), AttemptLocks::default());
    for verb in [
        "runner-freeze",
        "runner-unfreeze",
        "runner-pause",
        crate::runner_transport::LOAD_FREEZE,
        crate::runner_transport::LOAD_THAW,
    ] {
        let (mut client, server) = UnixStream::pair().unwrap();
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
            let mut request = RunnerRequest::new(verb, "absent");
            request.expected_host = Some(runner.config().host.clone());
            request.freeze_revision = Some(0);
            writeln!(client, "{verb}").unwrap();
            writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
            let mut bytes = Vec::new();
            client.read_to_end(&mut bytes).unwrap();
            task.join().unwrap();
            let reply: crate::runner_transport::RunnerReply =
                serde_json::from_slice(&bytes).unwrap();
            let error = reply.error.unwrap();
            assert!(!error.contains("unknown runner verb"), "{verb}: {error}");
        });
    }
}

// r[verify storage.checkpoint-retirement]
#[test]
fn docker_runner_pruning_drops_the_checkpoint_of_an_ended_attempt_the_coordinator_released() {
    let _docker = wrq_runner::MockEngine::install();
    let directory = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(directory.path()).unwrap();
    let config = wrq_runner::RunnerConfig {
        host: format!("ended-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.cleaned = true;
    attempt.outcome = Some(wrq_runner::Outcome::Error("engine fault".into()));
    attempt.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: attempt.id.clone(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    attempt.tree = root.join("archives/input");
    fs::create_dir_all(runner.directory(&attempt.id)).unwrap();
    wrq_runner::save_attempt_to_db(&root.join("attempts"), &attempt).unwrap();
    let snapshot = root.join("attempts/checkpoints").join(&attempt.id);
    fs::create_dir_all(&snapshot).unwrap();
    // Before the coordinator ever named references, the attempt's own record keeps it.
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(snapshot.is_dir());
    // The coordinator names none: the job ended, so nobody keeps this checkpoint on purpose.
    crate::runner_service::save_checkpoint_references(&root, &std::collections::BTreeSet::new())
        .unwrap();
    crate::runner_service::retire_attempts(
        &root,
        &std::collections::BTreeSet::from([attempt.id.clone()]),
    )
    .unwrap();
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(!snapshot.exists(), "an ended job's checkpoint is removed");
    assert!(
        runner.has_attempt(&attempt.id).unwrap(),
        "its outcome record stays within retention"
    );
}

/// Send one request to the runner service over a socket pair and read its reply.
pub(crate) fn respond_to(
    root: &std::path::Path,
    runner: &wrq_runner::Runner,
    request: &RunnerRequest,
) -> crate::runner_transport::RunnerReply {
    respond_json(
        root,
        runner,
        &AttemptLocks::default(),
        &serde_json::to_value(request).unwrap(),
    )
}

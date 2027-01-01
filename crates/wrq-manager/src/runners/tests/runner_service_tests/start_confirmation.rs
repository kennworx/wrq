fn respond_json(
    root: &std::path::Path,
    runner: &wrq_runner::Runner,
    locks: &AttemptLocks,
    request: &serde_json::Value,
) -> crate::runner_transport::RunnerReply {
    use std::io::{Read, Write};
    let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
    writeln!(client, "{}", request["verb"].as_str().unwrap()).unwrap();
    writeln!(client, "{}", request.to_string()).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            crate::runner_service::respond(
                root,
                runner,
                locks,
                &std::sync::RwLock::new(()),
                server,
                ArchiveLimits::default(),
            );
        });
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    })
}

#[test]
fn pool_start_preparation_timeout_survives_a_lost_reply() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open =
        || wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let runner = open();
    let error = "docker volume create wrq-job: still running after 600s";
    for (id, verb) in [
        ("plain", "runner-start"),
        ("claimed", crate::runner_transport::CLAIMED_START),
        ("fenced", crate::runner_transport::FENCED_CLAIMED_START),
    ] {
        let start = RunnerRequest::new(verb, id);
        // The original start fault arrives after the caller stops reading its reply.
        let timeout =
            wrq_runner::Error::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, error));
        let _lost =
            crate::runner_service::start_reply(
                root.path(),
                &runner,
                &start,
                || Err(timeout.into()),
            )
            .unwrap();
    }
    // The ordinary start records acceptance before preparation. Both records
    // survive restart even though no attempt state was ever written.
    for id in ["plain", "accepted-only"] {
        runner.retention_store().unwrap().number_start(id).unwrap();
    }
    drop(runner);

    let runner = open();
    for id in ["plain", "claimed", "fenced"] {
        for verb in ["runner-recover", "runner-poll", "runner-start"] {
            let reply = respond_to(root.path(), &runner, &RunnerRequest::new(verb, id));
            assert_eq!(reply.error.as_deref(), Some(error));
            assert!(reply.safe_to_release && reply.lent_create_settled);
        }
    }
    let close = |id: &str| {
        let mut request = RunnerRequest::new(crate::runner_transport::CLOSE_START, id);
        request.expected_host = Some(runner.config().host.clone());
        request.start_confirmation_instance = Some(runner.instance().into());
        respond_to(root.path(), &runner, &request)
    };
    let poll = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-poll", "accepted-only"),
    );
    assert!(!poll.lent_create_settled);
    let uncertain = close("accepted-only");
    assert!(uncertain.closed_start.is_none() && !uncertain.safe_to_release);
    let pending = root.path().join("attempts/lent-create-plain");
    fs::write(&pending, "prior-boot").unwrap();
    let unsettled = close("plain");
    assert!(unsettled.closed_start.is_none() && !unsettled.safe_to_release);
    fs::remove_file(pending).unwrap();
    let closed = close("plain");
    assert!(closed.error.is_none(), "{:?}", closed.error);
    assert!(matches!(
        closed.closed_start,
        Some(crate::runner_transport::ClosedStart::NotStarted)
    ));
    let late = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-start", "plain"),
    );
    assert!(late.error.unwrap().contains("fenced against start"));
    assert!(!fake
        .calls()
        .iter()
        .any(|call| call.contains("volume create")));
}

#[test]
fn corrupt_start_fences_cannot_prove_a_non_start() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let mut close = RunnerRequest::new(crate::runner_transport::CLOSE_START, "missing");
    close.expected_host = Some(runner.config().host.clone());
    close.start_confirmation_instance = Some(runner.instance().into());
    fs::write(root.path().join("start-fences.sqlite"), b"truncated").unwrap();
    let reply = respond_to(root.path(), &runner, &close);
    assert!(reply.error.is_some());
    assert!(reply.closed_start.is_none() && !reply.safe_to_release);
    let poll = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new("runner-poll", "missing"),
    );
    assert!(!poll.safe_to_release && !poll.lent_create_settled);
}

#[test]
fn pool_start_preparation_timeout_recovery_cannot_settle_an_in_flight_start() {
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let locks = AttemptLocks::default();
    let id = "preparing";
    let lock = crate::runner_service::attempt_lock(&locks, id).unwrap();
    let _starting = lock.lock().unwrap();
    for verb in ["runner-recover", "runner-poll"] {
        let request = serde_json::to_value(RunnerRequest::new(verb, id)).unwrap();
        let reply = respond_json(root.path(), &runner, &locks, &request);
        assert!(
            !reply.safe_to_release,
            "an in-flight start has no terminal result yet"
        );
    }
}

// r[verify jobs.start-replay]
#[test]
fn start_confirmation_fence_survives_restart_and_refuses_late_starts() {
    let docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let open = || {
        wrq_runner::Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default())
            .unwrap()
    };
    let runner = open();
    let mut start = confirmation_start(&root, &runner);
    let mut close = RunnerRequest::new("runner-close-start", &start.id);
    close.expected_host.clone_from(&start.expected_host);
    close.start_confirmation_instance = Some(runner.instance().into());
    let info = respond_to(&root, &runner, &RunnerRequest::new("runner-info", ""));
    assert_eq!(
        serde_json::to_value(info).unwrap()["start_confirmation_fence"],
        true
    );
    let mut close_wire = serde_json::to_value(&close).unwrap();
    close_wire["start_confirmation_instance"] = "replaced-instance".into();
    let wrong = respond_json(&root, &runner, &AttemptLocks::default(), &close_wire);
    assert!(wrong.error.unwrap().contains("instance mismatch"));
    assert!(wrong.closed_start.is_none() && !wrong.safe_to_release);
    assert!(!crate::runner_service::start_closed(&root, &start.id).unwrap());
    let locks = AttemptLocks::default();
    let lock = crate::runner_service::attempt_lock(&locks, &start.id).unwrap();
    let starting = lock.lock().unwrap();
    let busy = respond_json(
        &root,
        &runner,
        &locks,
        &serde_json::to_value(&close).unwrap(),
    );
    assert!(busy.error.unwrap().contains("attempt lock busy"));
    assert!(busy.closed_start.is_none() && !busy.safe_to_release);
    drop(starting);
    assert_close_state(&root, &runner, &close, "not_started");
    drop(runner);

    let runner = open();
    for verb in ["runner-start", "runner-claimed-start", "runner-model-start"] {
        start.verb = verb.into();
        start.model_dispatch_instance =
            (verb == "runner-model-start").then(|| runner.instance().into());
        let reply = respond_to(&root, &runner, &start);
        assert!(reply.error.unwrap().contains("fenced against start"));
    }
    assert_close_state(&root, &runner, &close, "not_started");

    let job = start.job.as_mut().unwrap();
    job.attempt_number += 1;
    start.id = job.attempt_id();
    start.verb = "runner-start".into();
    start.model_dispatch_instance = None;
    let mut wire = serde_json::to_value(&start).unwrap();
    wire["start_confirmation_instance"] = runner.instance().into();
    wire["start_confirm_window"] = "0s".into();
    let mut not_a_start = wire.clone();
    not_a_start["verb"] = "runner-poll".into();
    let refused = respond_json(&root, &runner, &locks, &not_a_start);
    assert!(refused
        .error
        .unwrap()
        .contains("requires a start or placement prepare"));
    let reply = respond_json(&root, &runner, &locks, &wire);
    assert!(reply.error.unwrap().contains("start confirmation window"));
    close.id = start.id.clone();

    // A newer request cannot extend a receipt whose preparation budget has expired.
    runner
        .stage_start_confirmation(&start.id, Instant::now(), 0)
        .unwrap();
    wire["start_confirm_window"] = "1m".into();
    let reply = respond_json(&root, &runner, &locks, &wire);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    let attempt = reply.attempt.unwrap();
    assert!(
        matches!(&attempt.outcome, Some(wrq_runner::Outcome::Error(error)) if error.contains("start confirmation window")),
        "{:?}",
        attempt.outcome
    );
    assert!(!docker
        .calls()
        .iter()
        .any(|call| call.contains(" start job")));
    assert_close_state(&root, &runner, &close, "finished_and_cleaned_up");
}

// r[verify jobs.start-replay]
#[test]
fn start_confirmation_close_recovers_a_lost_start_reply_without_launching_again() {
    let docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner =
        wrq_runner::Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default())
            .unwrap();
    let mut start = confirmation_start(&root, &runner);
    let job = start.job.as_mut().unwrap();
    job.attempt_number += 1;
    start.id = job.attempt_id();
    let mut wire = serde_json::to_value(&start).unwrap();
    wire["start_confirmation_instance"] = runner.instance().into();
    wire["start_confirm_deadline"] = wire_time(1).into(); // Wall time is not launch authority.
    wire["start_confirm_window"] = "1m".into();
    let lost = respond_json(&root, &runner, &AttemptLocks::default(), &wire);
    assert!(lost.error.is_none(), "{:?}", lost.error);
    let attempt = lost.attempt.unwrap();
    assert_eq!(attempt.id, start.id);
    assert_eq!(
        attempt.phase,
        wrq_runner::Phase::Running,
        "{:?}",
        attempt.outcome
    );

    drop(runner);
    let runner =
        wrq_runner::Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default())
            .unwrap();
    let stale = respond_json(&root, &runner, &AttemptLocks::default(), &wire);
    assert!(stale.error.unwrap().contains("receipt lost on restart"));
    assert!(stale.attempt.is_none() && !stale.safe_to_release);
    let mut close = RunnerRequest::new("runner-close-start", &start.id);
    close.expected_host.clone_from(&start.expected_host);
    close.start_confirmation_instance = Some(runner.instance().into());
    let launches = || {
        docker
            .calls()
            .iter()
            .filter(|call| call.contains(" start job"))
            .count()
    };
    let initial = launches();
    assert_eq!(initial, 1);
    let live = assert_close_state(&root, &runner, &close, "running");
    assert_eq!(live.attempt.unwrap().phase, wrq_runner::Phase::Running);
    let repeat = respond_json(&root, &runner, &AttemptLocks::default(), &wire);
    assert!(repeat.error.unwrap().contains("fenced against start"));
    assert_eq!(launches(), initial);
    let main = attempt.main_container_id.unwrap();
    docker.mark_exited(&main);
    let stale = respond_to(&root, &runner, &close);
    assert!(stale.closed_start.is_none() && !stale.safe_to_release);
    runner.poll(&start.id).unwrap();
    assert_close_state(&root, &runner, &close, "finished_and_cleaned_up");
}

fn assert_close_state(
    root: &std::path::Path,
    runner: &wrq_runner::Runner,
    request: &RunnerRequest,
    state: &str,
) -> crate::runner_transport::RunnerReply {
    let reply = respond_to(root, runner, request);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    assert_eq!(serde_json::to_value(&reply).unwrap()["closed_start"], state);
    reply
}

fn confirmation_start(root: &std::path::Path, runner: &wrq_runner::Runner) -> RunnerRequest {
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::pool_config_tests::pool(&["linux/amd64"]).hosts["0"]
            .ledger
            .config()
            .clone(),
        0,
    )
    .unwrap();
    let mut submission = crate::manager_tests::submission();
    submission.archive = sleeping_archive();
    let mut job = coordinator.submit(&submission, 0).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    job.cpu_ids = admission.cpus.clone();
    let mut start = RunnerRequest::new("runner-start", &job.attempt_id());
    start.expected_host = Some(runner.config().host.clone());
    start.job = Some(job);
    start.admission = Some(admission);
    start.archive = Some(submission.archive);
    start
}

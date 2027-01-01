#[test]
fn runner_model_non_start_is_durable_and_refuses_delayed_start() {
    let docker = wrq_runner::MockEngine::install();
    let _ = docker.tla_image(Some(std::path::Path::new("/bin/true")));
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open =
        || wrq_runner::Runner::open(root.path().join("attempts"), Default::default()).unwrap();
    let runner = open();
    let coordinator_root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&coordinator_root.path().join("state.sqlite")).unwrap(),
        coordinator_root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]).hosts["0"]
            .ledger
            .config()
            .clone(),
        120_000,
    )
    .unwrap();
    let submission = crate::manager_tests::tla_submission();
    let job = coordinator.submit(&submission, 0).unwrap();
    let size = coordinator
        .state
        .ledger
        .config()
        .size(job.size.unwrap())
        .clone();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let id = job.attempt_id();
    let mut close = RunnerRequest::new("runner-recover", &id);
    close.expected_host = Some(runner.config().host.clone());
    close.model_dispatch_instance = Some("replacement".into());
    let wrong = respond_to(root.path(), &runner, &close);
    assert!(wrong.error.unwrap().contains("instance mismatch"));
    assert!(wrong.model_never_started.is_none());
    close.model_dispatch_instance = Some(runner.instance().into());
    let proof = respond_to(root.path(), &runner, &close);
    assert_eq!(proof.model_never_started.as_deref(), Some(id.as_str()));
    assert_eq!(proof.error, None);
    drop(runner);

    let runner = open();
    let mut start = close.clone();
    start.verb = crate::runner_transport::MODEL_START.into();
    start.job = Some(job.clone());
    let mut legacy = start.clone();
    legacy.verb = "runner-start".into();
    legacy.model_dispatch_instance = None;
    for request in [&start, &legacy] {
        let delayed = respond_to(root.path(), &runner, request);
        assert!(delayed.error.unwrap().contains("fenced against start"));
    }
    assert_eq!(
        respond_to(root.path(), &runner, &close).model_never_started,
        Some(id)
    );

    // A start reached Compose. Lose its facts without retiring its acceptance record.
    let mut next = job;
    next.attempt_number += 1;
    next.cpu_ids = admission.cpus.clone();
    start.id = next.attempt_id();
    start.job = Some(next);
    start.size = Some(size);
    start.admission = Some(admission);
    start.archive = Some(submission.archive);
    let accepted = respond_to(root.path(), &runner, &start);
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    let starts = rusqlite::Connection::open(root.path().join("start-fences.sqlite")).unwrap();
    assert!(starts
        .query_row(
            "SELECT accepted FROM model_dispatch WHERE attempt=?1",
            [&start.id],
            |row| row.get::<_, bool>(0),
        )
        .unwrap());
    runner.cancel(&start.id).unwrap();
    let db = wrq_runner::SqliteAttemptDb::open(&root.path().join("attempts")).unwrap();
    wrq_runner::AttemptStore::delete_attempt(&db, &start.id).unwrap();
    wrq_runner::AttemptLogStore::delete_logs(&db, &start.id).unwrap();
    drop(runner);
    let runner = open();
    close.id = start.id.clone();
    let recovered = respond_to(root.path(), &runner, &close);
    assert!(recovered.error.is_some());
    assert!(recovered.model_never_started.is_none());
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = start.id.clone();
    attempt.host = runner.config().host.clone();
    attempt.phase = wrq_runner::Phase::Running;
    wrq_runner::save_attempt_to_db(&root.path().join("attempts"), &attempt).unwrap();
    for request in [&close, &start] {
        let reply = respond_to(root.path(), &runner, request);
        assert!(reply.model_never_started.is_none());
        assert_eq!(reply.attempt.unwrap().phase, wrq_runner::Phase::Running);
    }
    // An observed attempt is proof even if the dispatch record is lost.
    starts
        .execute("DELETE FROM model_dispatch WHERE attempt=?1", [&start.id])
        .unwrap();
    let observed = respond_to(root.path(), &runner, &close);
    assert!(observed.model_never_started.is_none());
    assert_eq!(observed.attempt.unwrap().phase, wrq_runner::Phase::Running);
}

#[test]
fn runner_cpu_load_answers_without_inventory_or_a_job_id() {
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let before = fake.calls();
    let reply = respond_to(
        root.path(),
        &runner,
        &RunnerRequest::new(crate::runner_transport::CPU_LOAD, ""),
    );
    assert_eq!(reply.error, None);
    assert_eq!(reply.host.as_deref(), Some(runner.config().host.as_str()));
    assert_eq!(reply.cpu_loads, wrq_core::CpuLoads::new());
    assert_eq!(fake.calls(), before);
}

#[test]
fn a_retain_reply_names_the_instance_and_highest_start_number_and_keeps_the_snapshots_coverage() {
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let store = runner.retention_store().unwrap();
    for id in ["first", "second", "first"] {
        store.number_start(id).unwrap();
    }
    let mut retain = RunnerRequest::new("runner-retain", "");
    let reply = respond_to(root.path(), &runner, &retain);
    assert_eq!(
        reply.coverage,
        Some(wrq_runner::Coverage {
            instance: runner.instance().into(),
            number: 2,
        })
    );
    assert_eq!(store.retention_state().unwrap().coverage, None);
    retain.coverage = reply.coverage;
    respond_to(root.path(), &runner, &retain);
    assert_eq!(store.retention_state().unwrap().coverage, retain.coverage);
    retain.coverage = None;
    respond_to(root.path(), &runner, &retain);
    assert_eq!(store.retention_state().unwrap().coverage, None);
}

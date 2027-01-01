#[test]
fn docker_wait_preserves_outcome_after_age_eviction() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (mut config, _created) = ended_job(&root, true);
    config.retention_age = Duration::ZERO;
    let mut request = Request::new("wait");
    request.id = Some("job-1".into());
    let response = query_service(&root, config.clone(), &request);
    assert_eq!(response.error, None);
    assert_eq!(
        response.jobs[0].outcome,
        Some(wrq_runner::Outcome::Failed(23))
    );
    assert!(response.logs.iter().any(
        |line| line.stream == wrq_runner::Stream::Marker && line.text.contains("logs expired")
    ));
    assert!(!root.join("attempts/job-1").exists());
    let response = query_service(&root, config.clone(), &request);
    assert_eq!(
        response.jobs[0].outcome,
        Some(wrq_runner::Outcome::Failed(23))
    );
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    assert!(wrq_runner::expired::contains(&root.join("attempts"), "job-1").unwrap());
    assert!(runner
        .recover_attempt("job-1")
        .unwrap()
        .log_lines()
        .is_empty());
    let declaration = crate::manager_tests::submission().job_file;
    let file = wrq_core::JobFile::parse(&declaration).unwrap();
    let error = runner
        .start(wrq_runner::RunRequest {
            id: "job-1",
            tree: &root,
            job: file.job("gate").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap_err();
    assert!(error.to_string().contains("expired attempt"));
}

#[test]
fn docker_unexpected_log_file_loss_remains_a_host_fault() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (config, _created) = ended_job(&root, true);
    let db = wrq_runner::SqliteAttemptDb::open(&root.join("attempts")).unwrap();
    wrq_runner::AttemptStore::delete_attempt(&db, "job-1").unwrap();
    wrq_runner::AttemptLogStore::delete_logs(&db, "job-1").unwrap();
    let mut request = Request::new("wait");
    request.id = Some("job-1".into());
    let response = query_service(&root, config, &request);
    assert_eq!(response.code, 70);
    response.error.unwrap();
}

#[test]
fn docker_resumed_wait_warns_once_for_each_new_retention_gap() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (config, _created) = ended_job(&root, true);
    let attempts = root.join("attempts");
    let mut state: serde_json::Value = serde_json::to_value(
        wrq_runner::read_attempt_readonly(&attempts, "job-1")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let line = if state["log"].as_array().is_some_and(|a| !a.is_empty()) {
        state["log"][0].clone()
    } else {
        serde_json::json!({
            "sequence": 1,
            "newline": true,
            "timestamp": "1970-01-01T00:00:00.000Z",
            "service": "job",
            "stream": "Stdout",
            "text": "line"
        })
    };
    let mut retained = Vec::new();
    for sequence in [1, 3] {
        let mut line = line.clone();
        line["sequence"] = sequence.into();
        retained.push(line);
    }
    state["log"] = retained.into();
    state["omitted"] = 1.into();
    state["next_log_sequence"] = 3.into();
    let updated: wrq_runner::Attempt = serde_json::from_value(state).unwrap();
    wrq_runner::save_attempt_to_db(&attempts, &updated).unwrap();
    let mut request = Request::new("wait");
    request.id = Some("job-1".into());
    request.after = 1;
    let response = query_service(&root, config.clone(), &request);
    assert_eq!(
        response
            .logs
            .iter()
            .filter(|line| line.stream == wrq_runner::Stream::Marker)
            .count(),
        1
    );
    assert_eq!(
        response
            .logs
            .iter()
            .filter(|line| line.stream == wrq_runner::Stream::Stdout)
            .map(|line| line.sequence)
            .collect::<Vec<_>>(),
        [3]
    );
    request.after = response.cursor;
    assert_eq!(query_service(&root, config, &request).logs.len(), 0);
}

#[test]
fn low_disk_before_coordinator_observation_does_not_prune_the_attempt() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (mut config, _created) = ended_job(&root, false);
    config.disk_floor = u64::MAX;
    let mut request = Request::new("wait");
    request.id = Some("job-1".into());
    let response = query_service(&root, config, &request);
    assert_eq!(response.error, None);
    assert_eq!(
        response.jobs[0].outcome,
        Some(wrq_runner::Outcome::Failed(23))
    );
}

#[test]
fn recovery_clears_cached_lines_after_confirmed_eviction() {
    use crate::Store as _;
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (mut config, _created) = ended_job(&root, false);
    config.retention_age = Duration::ZERO;
    let runner = Arc::new(wrq_runner::Runner::open(root.join("attempts"), config).unwrap());
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let attempt = runner.recover_attempt("job-1").unwrap();
    let output_records = attempt.replay_line_count().unwrap();
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    // Seed the known output count that a resumed job would carry alongside its retained-log count.
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.attempt_lines = Some(output_records);
    assert!(job.attempt.as_ref().unwrap().log_lines.unwrap() > 0);
    let ended_ms = job.ended_ms;
    coordinator.local_runner = Some(Arc::clone(&runner));
    coordinator.retain_archives().unwrap();
    assert!(crate::http_logs::open(&root, "job-1")
        .unwrap_err()
        .is::<crate::http_logs::Expired>());
    let mut recovery = finished_recovery(Vec::new());
    crate::service::settle_recovery(&mut recovery, &mut coordinator, &runner).unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    let job = &saved.jobs["job-1"];
    assert_eq!(job.attempt.as_ref().unwrap().log_lines, None);
    assert_eq!(job.attempt_lines, Some(output_records));
    assert_eq!(job.outcome, Some(wrq_runner::Outcome::Failed(23)));
    assert_eq!(job.ended_ms, ended_ms);
}

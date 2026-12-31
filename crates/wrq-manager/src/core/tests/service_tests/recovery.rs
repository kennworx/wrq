#[test]
fn startup_reconcile_reports_the_coordinator_counts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut since = None;
    let mut previous = None;
    for (checked, total, expected) in [
        (Some(0), Some(3), 0),
        (Some(2), Some(3), 2),
        (None, None, 2),
    ] {
        crate::service::report_reconcile(dir.path(), previous, checked, total);
        previous = checked;
        let step = crate::Startup::read(dir.path()).unwrap();
        assert_eq!(step.step, "reconcile");
        assert_eq!(step.count, Some(expected));
        assert_eq!(
            step.to_string(),
            format!(
                "reconcile ({expected} completed), since {}",
                step.since.to_utc_text().unwrap()
            )
        );
        assert_eq!(step.since, *since.get_or_insert(step.since));
    }
}

#[test]
fn dropping_recovery_waits_for_its_attempt_writer() {
    let (send, results) = std::sync::mpsc::sync_channel(1);
    let result = || ("job-1".into(), Err(anyhow::anyhow!("test result")));
    send.send(result()).unwrap();
    let (finished, completion) = std::sync::mpsc::channel();
    let task = std::thread::spawn(move || {
        send.send(result()).unwrap_err();
        finished.send(()).unwrap();
        Ok(())
    });
    drop(crate::service::Recovery {
        checked: Arc::default(),
        docker_calls: Arc::default(),
        reported_calls: 0,
        results: Some(results),
        task: Some(task),
        docker_error: None,
        stop: Arc::default(),
    });
    completion.try_recv().unwrap();
}

#[test]
fn startup_recovery_does_not_apply_a_report_past_the_start_confirmation_deadline() {
    let mut report = crate::pool_service_tests::ended_attempt();
    report.cleaned = true;
    report.level_facts.push(wrq_runner::RunnerFact::Level {
        sequence: 1,
        record: crate::level_facts_tests::record("state", 1),
    });
    assert_startup_requeues_expired_grant(Ok(report));
}

#[test]
fn startup_recovery_does_not_end_an_expired_grant_when_the_attempt_is_absent() {
    assert_startup_requeues_expired_grant(Err(anyhow::anyhow!("attempt missing")));
}

fn assert_startup_requeues_expired_grant(report: anyhow::Result<wrq_runner::Attempt>) {
    use wrq_runner::Phase;
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut config = coordinator.state.ledger.config().clone();
    config.admit_by_load.start_confirm_secs = 120;
    coordinator.state.ledger.reload(config.clone());
    let deadline = crate::service::now();
    let grant = deadline - 120_000;
    let admission = coordinator
        .state
        .ledger
        .admit_if(|_| true, |_| true, || (None, grant))
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Running;
    job.record_admission(&admission, None, None);
    job.start_confirmation_instance = Some("original-local-runner".into());
    coordinator.save_now(grant, "test").unwrap();
    drop(coordinator);

    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    // Startup drains recovery reports before the first expiry scan.
    let mut recovery = finished_recovery(vec![("job-1".into(), report)]);
    crate::service::settle_recovery(&mut recovery, &mut coordinator, &runner).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Running);
    assert_eq!(
        crate::Store::levels(&coordinator.store, "job-1").unwrap(),
        []
    );
    assert_eq!(coordinator.state.ledger.running(), [admission]);
    assert_eq!(
        coordinator
            .requeue_closed_starts(deadline, &[wrq_core::JobId::new("job-1")].into())
            .unwrap(),
        ["job-1"]
    );
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Queued);
    assert_eq!(coordinator.state.jobs["job-1"].attempt_number, 1);
}

#[test]
fn settlement_archive_error_names_path_and_step() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let path = dir.path().join("archives");
    fs::remove_dir_all(&path).unwrap();
    fs::write(&path, "not a directory").unwrap();
    let mut task = finished_recovery(Vec::new());
    let error = crate::service::settle_recovery(&mut task, &mut coordinator, &runner)
        .unwrap_err()
        .to_string();
    assert!(error.contains("list archives"), "{error}");
    assert!(error.contains(&path.display().to_string()), "{error}");
}

#[test]
fn settlement_write_error_names_attempt_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let mut active = crate::pool_service_tests::ended_attempt();
    active.id = "job-1".into();
    active.phase = wrq_runner::Phase::Running;
    wrq_runner::save_attempt_to_db(&dir.path().join("attempts"), &active).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_recovery BEFORE INSERT ON ledger_job BEGIN SELECT RAISE(ABORT,'write refused'); END;").unwrap();
    let mut task = finished_recovery(vec![(
        "job-1".into(),
        Err(anyhow::anyhow!("recovery fault")),
    )]);
    let error = crate::service::settle_recovery(&mut task, &mut coordinator, &runner)
        .unwrap_err()
        .to_string();
    assert!(error.contains("settle recovery"), "{error}");
    assert!(error.contains("write refused"), "{error}");
}

#[test]
fn docker_failed_absence_check_keeps_the_reservation() {
    let fake = wrq_runner::MockEngine::install();
    fake.on_call(|_, _| {
        Some(Err(std::io::Error::other(
            "database temporarily inaccessible",
        )))
    });
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    let runner =
        wrq_runner::Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default())
            .unwrap();
    assert_eq!(coordinator.state.ledger.admit_all().len(), 1);
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Running;
    let missing = || Err(anyhow::anyhow!("attempt missing"));
    let mut recovery = finished_recovery(vec![("job-1".into(), missing())]);
    let error =
        crate::service::settle_recovery(&mut recovery, &mut coordinator, &runner).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("database temporarily inaccessible"),
        "{error}"
    );
    crate::service::observe_running(&mut coordinator, &runner, "job-1", missing()).unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
}

#[test]
fn quarantined_attempt_reason_reaches_settled_outcome() {
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let quarantine = runner.directory("job-1.unreadable");
    fs::create_dir(&quarantine).unwrap();
    let path = runner
        .directory("job-1")
        .parent()
        .unwrap()
        .join("attempts.sqlite");
    fs::write(
        quarantine.join("unreadable-error.json"),
        serde_json::to_vec(
            &serde_json::json!({"path": path, "error":"permission denied", "observed_at":123}),
        )
        .unwrap(),
    )
    .unwrap();
    let mut task = finished_recovery(vec![(
        "job-1".into(),
        Err(anyhow::anyhow!("attempt missing")),
    )]);
    crate::service::settle_recovery(&mut task, &mut coordinator, &runner).unwrap();
    let outcome = format!("{:?}", coordinator.state.jobs["job-1"].outcome);
    assert!(
        outcome.contains(&path.display().to_string()) && outcome.contains("permission denied"),
        "{outcome}"
    );
}

#[test]
fn settlement_ignores_older_quarantine_when_latest_evidence_is_broken() {
    let _fake = wrq_runner::MockEngine::install();
    for corrupt in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
        let runner = wrq_runner::Runner::open(
            dir.path().join("attempts"),
            wrq_runner::RunnerConfig::default(),
        )
        .unwrap();
        let old = runner.directory("job-1.unreadable");
        let latest = runner.directory("job-1.unreadable.1");
        fs::create_dir(&old).unwrap();
        fs::create_dir(&latest).unwrap();
        fs::write(
            old.join("unreadable-error.json"),
            serde_json::to_vec(&serde_json::json!({"path":runner.directory("job-1").parent().unwrap().join("attempts.sqlite"),"error":"old failure","observed_at":1})).unwrap(),
        )
        .unwrap();
        if corrupt {
            fs::write(latest.join("unreadable-error.json"), "broken").unwrap();
        }
        let mut task = finished_recovery(vec![(
            "job-1".into(),
            Err(anyhow::anyhow!("attempt missing")),
        )]);
        crate::service::settle_recovery(&mut task, &mut coordinator, &runner).unwrap();
        let outcome = format!("{:?}", coordinator.state.jobs["job-1"].outcome);
        assert!(
            outcome.contains("attempt missing") && !outcome.contains("old failure"),
            "{outcome}"
        );
    }
}

#[test]
fn quarantine_reason_falls_back_for_missing_or_corrupt_sidecar() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let quarantine = runner.directory("job-1.unreadable");
    fs::create_dir(&quarantine).unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1").is_none());
    fs::write(quarantine.join("unreadable-error.json"), "not json").unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1").is_none());
    fs::write(
        quarantine.join("unreadable-error.json"),
        r#"{"path":"/wrong","error":"old","observed_at":1}"#,
    )
    .unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1").is_none());
    let numbered = runner.directory("job-1.unreadable.1");
    fs::create_dir(&numbered).unwrap();
    let path = runner
        .directory("job-1")
        .parent()
        .unwrap()
        .join("attempts.sqlite");
    fs::write(
        numbered.join("unreadable-error.json"),
        serde_json::to_vec(&serde_json::json!({"path":path,"error":"new","observed_at":2}))
            .unwrap(),
    )
    .unwrap();
    fs::create_dir(runner.directory("job-1.unreadable.invalid")).unwrap();
    fs::write(runner.directory("job-1.unreadable.bad"), "not a directory").unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1")
        .unwrap()
        .contains("new"));
    fs::write(runner.directory("job-1.unreadable.2"), "not a directory").unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1").is_none());
    fs::create_dir(runner.directory("job-1")).unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1").is_none());
}

#[test]
fn targeted_submit_and_cancel_update_in_memory_lease() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut submit = Request::new("submit");
    let mut job = submission();
    job.id = "leased-new".into();
    submit.submission = Some(job);
    coordinator.handle(&submit, 10).unwrap();
    assert_eq!(
        coordinator.lease_deadlines.deadline("leased-new", "secret"),
        Some(wrq_core::UnixMillis::from_millis(120_010))
    );
    let mut cancel = Request::new("cancel");
    cancel.id = Some("leased-new".into());
    coordinator.handle(&cancel, 11).unwrap();
    assert_eq!(
        coordinator.lease_deadlines.deadline("leased-new", "secret"),
        None
    );
}

#[test]
fn submit_avoids_full_state_checkpoint() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut request = Request::new("submit");
    let mut job = submission();
    job.id = "another-job".into();
    request.submission = Some(job);
    crate::manager::TEST_CLONES.set(0);
    crate::manager::TEST_STATE_SERIALIZATIONS.set(0);
    coordinator.handle(&request, 1).unwrap();
    assert_eq!(crate::manager::TEST_CLONES.get(), 0);
    assert_eq!(crate::manager::TEST_STATE_SERIALIZATIONS.get(), 0);
}

#[test]
fn targeted_submit_and_cancel_restore_after_save_failure() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_save BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT, 'fault'); END;",
    )
    .unwrap();
    let before = serde_json::to_value(&coordinator.state).unwrap();
    let mut request = Request::new("submit");
    let mut job = submission();
    job.id = "new-job".into();
    request.submission = Some(job);
    coordinator.handle(&request, 1).unwrap_err();
    assert_eq!(serde_json::to_value(&coordinator.state).unwrap(), before);
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    coordinator.handle(&cancel, 2).unwrap_err();
    assert_eq!(serde_json::to_value(&coordinator.state).unwrap(), before);
    db.execute_batch("DROP TRIGGER fail_save").unwrap();
    coordinator.handle(&request, 3).unwrap();
    coordinator.handle(&cancel, 4).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
}

#[test]
fn targeted_decision_failure_restores_ledger_job_and_dirty_set() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator
        .state
        .ledger
        .observe_disk(vec![wrq_core::DiskSpace {
            filesystem: "disk".into(),
            free_bytes: 123,
            total_bytes: 456,
        }]);
    let ledger = coordinator.state.ledger.clone();
    let job = serde_json::to_value(&coordinator.state.jobs["job-1"]).unwrap();
    let dirty = coordinator.state.jobs.take_dirty();
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    cancel.lease = Some("wrong".into());
    coordinator.handle(&cancel, 1).unwrap_err();
    assert_eq!(coordinator.state.ledger, ledger);
    assert_eq!(
        serde_json::to_value(&coordinator.state.jobs["job-1"]).unwrap(),
        job
    );
    assert!(coordinator.state.jobs.take_dirty().is_empty());
    assert!(!dirty.is_empty());
    cancel.lease = None;
    coordinator.handle(&cancel, 2).unwrap();
}

#[test]
fn targeted_pool_save_failure_restores_queue_and_retries() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let mut coordinator = Manager::open_pool(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    coordinator.handle(&request, 1).unwrap();
    let before = serde_json::to_value(&coordinator.state).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_save BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT, 'fault'); END;",
    )
    .unwrap();
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    coordinator.handle(&cancel, 2).unwrap_err();
    assert_eq!(serde_json::to_value(&coordinator.state).unwrap(), before);
    db.execute_batch("DROP TRIGGER fail_save").unwrap();
    coordinator.handle(&cancel, 3).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
}

#[test]
fn targeted_noop_submit_and_cancel_do_not_save() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    coordinator.handle(&cancel, 1).unwrap();
    let mut submit = Request::new("submit");
    let mut job = submission();
    job.id = "duplicate".into();
    submit.submission = Some(job);
    coordinator.handle(&submit, 1).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_save BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT, 'fault'); END;",
    )
    .unwrap();
    crate::manager::TEST_STATE_SERIALIZATIONS.set(0);
    coordinator.handle(&cancel, 2).unwrap();
    coordinator.handle(&submit, 2).unwrap();
    assert_eq!(crate::manager::TEST_STATE_SERIALIZATIONS.get(), 0);
}

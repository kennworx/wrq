fn timed_attempt(number: u32, start: u64, end: u64) -> wrq_runner::Attempt {
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.started_ms = start;
    attempt.ended_ms = Some(end);
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(wrq_runner::Outcome::Passed);
    attempt.end = Some(wrq_runner::AttemptEnd {
        attempt: number,
        exit_code: Some(0),
        signal: wrq_runner::Signal::None,
        oom_killed: false,
        error: None,
        reason: wrq_runner::EndReason::Exited,
        ran_s: (end - start) / 1000,
        started_at: None,
        ended_at: None,
        waited_s: None,
    });
    attempt
}

#[test]
fn an_attempt_row_records_start_and_end_times() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator
        .observed("job-1", Ok(timed_attempt(0, 1000, 11000)), false)
        .unwrap();
    let row = serde_json::to_value(&coordinator.state.jobs["job-1"].attempts[0]).unwrap();
    assert_eq!(row["started_at"], "1970-01-01T00:00:01.000Z");
    assert_eq!(row["ended_at"], "1970-01-01T00:00:11.000Z");
}

#[test]
fn an_old_attempt_row_without_times_reads_as_null() {
    let row = serde_json::json!({"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10});
    let end: wrq_runner::AttemptEnd = serde_json::from_value(row).unwrap();
    let row = serde_json::to_value(end).unwrap();
    assert!(row
        .get("started_at")
        .is_some_and(serde_json::Value::is_null));
    assert!(row.get("ended_at").is_some_and(serde_json::Value::is_null));
    assert!(row.get("waited_s").is_some_and(serde_json::Value::is_null));
}

#[test]
fn waited_s_is_the_gap_to_the_next_attempt_start() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator
        .observed("job-1", Ok(timed_attempt(0, 1000, 11000)), false)
        .unwrap();
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt_number = 1;
    let mut next = timed_attempt(1, 21000, 31000);
    next.phase = wrq_runner::Phase::Running;
    next.end = None;
    next.ended_ms = None;
    coordinator
        .observed("job-1", Ok(next.clone()), false)
        .unwrap();
    coordinator.observed("job-1", Ok(next), false).unwrap();
    coordinator.save_when_due(true, 1).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let coordinator = crate::Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let rows = serde_json::to_value(&coordinator.state.jobs["job-1"].attempts).unwrap();
    assert_eq!(rows[0]["waited_s"], 10);
}

// r[verify storage.relational-ledger]
#[test]
fn ended_job_contains_its_attempt_rows() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    let job = value.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Ended;
    job.attempts.push(wrq_runner::AttemptEnd {
        started_at: Some(wrq_core::UnixMillis::from_millis(1000)),
        ended_at: Some(wrq_core::UnixMillis::from_millis(11000)),
        waited_s: None,
        attempt: 0,
        exit_code: Some(0),
        signal: wrq_runner::Signal::None,
        oom_killed: false,
        error: None,
        reason: wrq_runner::EndReason::Exited,
        ran_s: 10,
    });
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&value).unwrap();
    drop(store);
    let store = SqliteStore::open(&path).unwrap();
    let keyed = store.job_by_id("job-1", None).unwrap().unwrap();
    assert_eq!(keyed.attempts, value.jobs["job-1"].attempts);
    assert_eq!(
        store.load().unwrap().unwrap().jobs["job-1"].attempts,
        keyed.attempts
    );

    let db = rusqlite::Connection::open(&path).unwrap();
    let times: (i64, i64) = db
        .query_row(
            "SELECT value__started_at, value__ended_at
             FROM ledger_job__value__attempts WHERE record_id='job-1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(times, (1000, 11000));
}

// r[verify storage.attempt-history]
#[test]
fn attempt_end_rows_are_ordered_idempotent_and_survive_coordinator_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    for number in [2, 0, 1, 1] {
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.phase = wrq_runner::Phase::Ended;
        attempt.cleaned = true;
        attempt.outcome = Some(wrq_runner::Outcome::Passed);
        attempt.end = Some(wrq_runner::AttemptEnd {
            attempt: number,
            exit_code: Some(0),
            signal: wrq_runner::Signal::None,
            oom_killed: false,
            error: None,
            reason: wrq_runner::EndReason::Exited,
            ran_s: 10,
            started_at: None,
            ended_at: None,
            waited_s: None,
        });
        coordinator.observed("job-1", Ok(attempt), false).unwrap();
    }
    coordinator.save_when_due(true, 1).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let mut coordinator = crate::Manager::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let job = serde_json::to_value(&coordinator.state.jobs["job-1"]).unwrap();
    let rows = job["attempts"].as_array().expect("attempt rows");
    assert_eq!(
        rows.iter()
            .map(|row| row["attempt"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(rows[1]["exit_code"], 0);
    assert_eq!(rows[1]["signal"], "None");
    assert_eq!(rows[1]["reason"], "Exited");
    assert_eq!(rows[1]["oom_killed"], false);
    assert_eq!(rows[1]["ran_s"], 10);
    let view = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["job-1"],
        "local",
        true,
    )
    .unwrap();
    assert_eq!(view["attempts"], job["attempts"]);
    coordinator.state.jobs.remove("job-1");
    coordinator.save_when_due(true, 2).unwrap();
    drop(coordinator);
    let store = SqliteStore::open(&path).unwrap();
    assert!(!store.load().unwrap().unwrap().jobs.contains_key("job-1"));
    assert!(store.job_by_id("job-1", None).unwrap().is_none());
    let db = rusqlite::Connection::open(&path).unwrap();
    let rows: i64 = db
        .query_row(
            "SELECT count(*) FROM ledger_job__value__attempts WHERE record_id='job-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0);
}

// r[verify jobs.cleanup-hold]
#[test]
fn uncleaned_attempt_end_is_saved_before_cleanup_and_survives_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.admit_all();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.phase = wrq_runner::Phase::Running;
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = false;
    attempt.outcome = Some(wrq_runner::Outcome::Passed);
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    attempt.end = Some(wrq_runner::AttemptEnd {
        attempt: 0,
        exit_code: Some(0),
        signal: wrq_runner::Signal::None,
        oom_killed: false,
        error: None,
        reason: wrq_runner::EndReason::Exited,
        ran_s: 10,
        started_at: None,
        ended_at: None,
        waited_s: None,
    });
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let mut coordinator = crate::Manager::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let mut expected = attempt.end.clone().unwrap();
    expected.started_at = Some(wrq_core::UnixMillis::from_millis(attempt.started_ms));
    expected.ended_at = attempt.ended_ms.map(wrq_core::UnixMillis::from_millis);
    assert_eq!(coordinator.state.jobs["job-1"].attempts, vec![expected]);
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    attempt.cleaned = true;
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 0);
    assert_eq!(coordinator.state.jobs["job-1"].attempts.len(), 1);
}

#[test]
fn coordinator_reopen_does_not_rewrite_unchanged_ended_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Ended;
    job.attempt.as_mut().unwrap().log_lines = Some(1);
    coordinator.save_when_due(true, 1).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER no_rewrite BEFORE DELETE ON ledger_job
         WHEN OLD.record_id = 'job-1' BEGIN SELECT RAISE(ABORT,'rewritten'); END;",
    )
    .unwrap();
    let mut coordinator = crate::Manager::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    coordinator.save_when_due(true, 2).unwrap();
}

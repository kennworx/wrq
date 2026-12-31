#[test]
fn fixture_builder_contains_jobs_and_long_log() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::preview(root.path()).unwrap();
    let jobs = &coordinator.state.jobs;
    assert!(jobs
        .values()
        .any(|job| job.phase == wrq_runner::Phase::Ended));
    assert!(jobs
        .values()
        .any(|job| job.phase == wrq_runner::Phase::Running));
    assert!(jobs
        .values()
        .any(|job| job.phase == wrq_runner::Phase::Queued));
    assert!(jobs.values().any(|job| job.tla.is_some()));
    let attempts = root.path().join("attempts");
    assert_eq!(
        wrq_runner::attempt_version_readonly(&attempts, "job-1").map(|(_, count)| count),
        Some(500_000)
    );
}

#[test]
fn fixture_builder_reports_missing_store_directory() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(crate::fixtures::basic(&root.path().join("missing")).is_err());
}

#[test]
fn fixture_builder_reports_invalid_saved_state() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    drop(crate::SqliteStore::open(&path).unwrap());
    rusqlite::Connection::open(path)
        .unwrap()
        .execute("INSERT INTO ledger_state (record_id) VALUES ('1')", [])
        .unwrap();
    let error = crate::fixtures::basic(root.path())
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("load the ledger"), "{error}");
}

#[test]
fn fixture_builder_runs_a_quint_job_with_the_same_series_as_the_tla_job() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::preview(root.path()).unwrap();
    let series = |kind: &str| {
        let job = coordinator
            .state
            .jobs
            .values()
            .find(|job| job.tla.is_some() && job.job_file.contains(kind))
            .unwrap();
        assert_eq!(job.phase, wrq_runner::Phase::Running);
        job.attempt.as_ref().unwrap().level_series.clone()
    };
    assert_eq!(series("kind='quint'"), series("kind='tla'"));
    assert_eq!(series("kind='quint'").len(), 200);
}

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
    // The last record of the file, not a parse of all of it: reading half a million records into a
    // `Value` took 15 s in a debug build. `http_windows_and_search_half_a_million_lines` counts them.
    let log = std::fs::read_to_string(root.path().join("attempts/job-1/state.json")).unwrap();
    assert!(log.ends_with("\"sequence\":500000,\"newline\":true,\"timestamp_ms\":500999,\"service\":\"job\",\"stream\":\"Stderr\",\"text\":\"line 499999\"}]}"));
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
        .execute("INSERT INTO state(id, json) VALUES(1, 'invalid')", [])
        .unwrap();
    assert!(crate::fixtures::basic(root.path()).is_err());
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

// r[verify api.submit-retry]
#[test]
fn version_scope_idempotence_lease_and_queued_cancel() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    submit.submission = Some(submission());
    let reply = coordinator.handle(&submit, 100).unwrap();
    assert_eq!(reply.jobs.len(), 1);
    assert!(!serde_json::to_string(&reply).unwrap().contains("secret"));
    assert_eq!(coordinator.handle(&submit, 200).unwrap().jobs.len(), 1);
    let mut list = Request::new("ls");
    list.worktree = Some("/b".into());
    assert!(coordinator.handle(&list, 200).unwrap().jobs.is_empty());
    list.worktree = None;
    assert_eq!(coordinator.handle(&list, 200).unwrap().jobs.len(), 1);
    let mut wait = Request::new("wait");
    wait.id = Some("job-1".into());
    wait.lease = Some("wrong".into());
    coordinator.handle(&wait, 300).unwrap_err();
    wait.lease = Some("secret".into());
    coordinator.handle(&wait, 300).unwrap();
    assert_eq!(coordinator.expired(120_299), [] as [std::string::String; 0]);
    assert_eq!(coordinator.expired(120_300), ["job-1"]);
    let mut cancel = Request::new("cancel");
    cancel.worktree = Some("/a".into());
    let reply = coordinator.handle(&cancel, 400).unwrap();
    assert_eq!(reply.jobs[0].outcome, Some(Outcome::Cancelled));
    assert_eq!(reply.jobs[0].phase, Phase::Ended);
    assert_eq!(
        coordinator.expired(u64::MAX),
        [] as [std::string::String; 0]
    );
    let mut old = Request::new("ls");
    old.version = 99;
    assert!(coordinator
        .handle(&old, 0)
        .unwrap_err()
        .to_string()
        .contains("update the coordinator"));
    old.version = 0;
    assert!(coordinator
        .handle(&old, 0)
        .unwrap_err()
        .to_string()
        .contains("update the client"));
    coordinator.handle(&Request::new("unknown"), 0).unwrap_err();
}

#[test]
fn observation_fault_retains_reservation_until_missing_attempt_is_known() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    coordinator.handle(&request, 0).unwrap();
    coordinator.state.ledger.admit_all();
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = Phase::Running;
    let attempts = dir.path().join("attempts");
    wrq_runner::save_attempt_to_db(&attempts, &crate::pool_service_tests::ended_attempt()).unwrap();
    coordinator
        .observed("job-1", Err(anyhow::anyhow!("Docker unavailable")), false)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Running);
    wrq_runner::delete_attempt_from_db(&attempts, "job-1").unwrap();
    coordinator
        .observed("job-1", Err(anyhow::anyhow!("attempt missing")), true)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 0);
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
}

#[test]
fn input_retention_keeps_shared_queued_sources() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    coordinator.retain_archives().unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    coordinator.handle(&request, 0).unwrap();
    request.submission.as_mut().unwrap().id = "job-2".into();
    coordinator.handle(&request, 1).unwrap();
    let tree = coordinator.state.jobs["job-1"].tree.clone();
    crate::input_retention_tests::age_archive(&tree);
    coordinator.cancel("job-1", 2).unwrap();
    coordinator.retain_archives().unwrap();
    assert!(tree.exists());
    coordinator.cancel("job-2", 3).unwrap();
    coordinator.retain_archives().unwrap();
    assert!(!tree.exists());
    assert!(!tree.with_extension("tar.gz").exists());
}

#[test]
fn rejected_submit_and_failed_commit_leave_queue_unchanged() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut coordinator = Manager::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(submission());
    request.submission.as_mut().unwrap().archive = "invalid".into();
    coordinator.handle(&request, 0).unwrap_err();
    assert_eq!(coordinator.state.ledger.waiting_ids(), []);
    request.submission = Some(submission());
    coordinator.handle(&request, 0).unwrap();
    rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE TRIGGER refuse_update BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT,'test fault'); END;").unwrap();
    request.submission.as_mut().unwrap().id = "job-2".into();
    coordinator.handle(&request, 1).unwrap_err();
    assert_eq!(coordinator.state.jobs.len(), 1);
    assert_eq!(coordinator.state.ledger.waiting_ids().len(), 1);
}

/// The job requests 8 CPUs and 8 GiB. Each of its two sidecars is capped at 2 CPUs and 3 GiB.
const SIDECAR_CAPS_JOB: &str = "[jobs.test]\nkind='container'\ncpus=8\nmemory='8g'\ntimeout='5m'\ncompose='compose.yml'\nservice='job'\n[jobs.test.sidecars.db]\ncpus=2\nmemory='3g'\n[jobs.test.sidecars.ch]\ncpus=2\nmemory='3g'\n";

#[test]
fn a_job_with_sidecar_caps_reserves_its_own_quota_once() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3,4,5,6,7,8,9,10,11]\n[memory]\ntotal='32GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let mut submission = submission();
    submission.name = "test".into();
    submission.job_file = SIDECAR_CAPS_JOB.into();
    submission.archive = crate::archive_tests::archive_files(&[(
        "compose.yml",
        "services: {job: {depends_on: [db, ch]}, db: {}, ch: {}}",
    )]);
    let mut request = Request::new("submit");
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
    let admitted = coordinator.state.ledger.admit_all();
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].tests_pool.as_ref().unwrap().cpus, 8);
    assert_eq!(admitted[0].memory_mib, 8192);
}

/// The ledger holds the newest `ENDED_KEPT` ended container jobs and drops the rest at a save, but
/// never an ended model check (its id is its content, its result the cache), a running job or a
/// paused one. A start with a longer ledger drops them and saves.
#[test]
fn the_ledger_keeps_the_newest_ended_container_jobs_and_every_model_check() {
    use crate::model::ENDED_KEPT;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let template = coordinator.state.jobs["job-1"].clone();
    let put = |coordinator: &mut Manager<SqliteStore>, id: String, phase, ended: u64| {
        let mut job = template.clone();
        job.id.clone_from(&id);
        job.phase = phase;
        job.ended_ms = Some(ended);
        coordinator.state.jobs.insert(id, job);
    };
    for number in 0..ENDED_KEPT as u64 + 10 {
        put(
            &mut coordinator,
            format!("c-{number}"),
            wrq_runner::Phase::Ended,
            number + 1,
        );
    }
    put(
        &mut coordinator,
        "paused".into(),
        wrq_runner::Phase::Paused,
        0,
    );
    put(
        &mut coordinator,
        "model".into(),
        wrq_runner::Phase::Ended,
        0,
    );
    coordinator.state.jobs.get_mut("model").unwrap().tla = Some(wrq_core::TlaInput {
        configuration: "M.cfg".into(),
        size: None,
        identity: "tlc".into(),
    });
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);
    // A start drops the surplus and says it has something to save.
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let ended_count = coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.phase == wrq_runner::Phase::Ended)
        .count();
    assert_eq!(ended_count, crate::store::MAX_IN_MEMORY_ENDED);
    for stays in ["paused", "job-1"] {
        assert!(coordinator.state.jobs.contains_key(stays), "{stays}");
    }
    // Older ended jobs remain queryable from SQLite even when evicted from RAM.
    assert!(coordinator.job_by_id("c-0").unwrap().is_some());
    // Saving a new ended job evicts the oldest from RAM without deleting it from SQLite.
    put_ended(&mut coordinator, "late", 99_999);
    coordinator.save_when_due(true, 1).unwrap();
    let ended_after = coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.phase == wrq_runner::Phase::Ended)
        .count();
    assert_eq!(ended_after, crate::store::MAX_IN_MEMORY_ENDED);
    assert!(coordinator.state.jobs.contains_key("late"));
    assert!(coordinator.job_by_id("c-0").unwrap().is_some());
}

fn put_ended(coordinator: &mut Manager<SqliteStore>, id: &str, ended: u64) {
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.id = id.into();
    job.phase = wrq_runner::Phase::Ended;
    job.ended_ms = Some(ended);
    coordinator.state.jobs.insert(id.into(), job);
}

#[test]
fn removing_a_settled_lease_tolerates_missing_and_unleased_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.remove_settled_lease("missing");
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Ended;
    job.lease = None;
    coordinator.remove_settled_lease("job-1");
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = Phase::Running;
    coordinator.remove_settled_lease("job-1");
}

#[test]
fn in_memory_lease_deadlines_are_keyed_and_removable() {
    let mut deadlines = crate::manager::LeaseDeadlines::default();
    assert_eq!(deadlines.deadline("one", "secret"), None);
    let first = wrq_core::UnixMillis::from_millis(30);
    let other = wrq_core::UnixMillis::from_millis(35);
    deadlines.renew_until("one", "secret", first);
    deadlines.renew_until("one", "other", other);
    assert_eq!(deadlines.deadline("one", "secret"), Some(first));
    assert_eq!(deadlines.deadline("one", "other"), Some(other));
    deadlines.remove("one", "secret");
    assert_eq!(deadlines.deadline("one", "secret"), None);
    assert_eq!(deadlines.deadline("one", "other"), Some(other));
}

#[test]
fn foreground_renewal_saturates_at_the_last_millisecond() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut wait = Request::new("wait");
    wait.id = Some("job-1".into());
    wait.lease = Some("secret".into());
    coordinator.state.jobs.get_mut("job-1").unwrap().lease = wait.lease.clone();
    let reply = coordinator.handle(&wait, u64::MAX - 1).unwrap();
    assert_eq!(reply.jobs[0].lease_until, u64::MAX);
    assert!(coordinator.expired(u64::MAX - 1).is_empty());
    assert_eq!(coordinator.expired(u64::MAX), ["job-1"]);
}

#[test]
fn renewals_do_not_save_and_restart_refreshes_lease() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Manager::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config.clone(),
        120_000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    submit.submission = Some(submission());
    let id = submit.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&submit, 1).unwrap();
    assert!(coordinator.store.line(None).starts_with("saves=1 "));
    let revision = coordinator.revision;
    let mut wait = Request::new("wait");
    wait.id = Some(id.clone());
    wait.lease = Some("secret".into());
    for now in 2..102 {
        let reply = coordinator.handle(&wait, now).unwrap();
        assert_eq!(reply.jobs[0].lease_until, now + 120_000);
    }
    assert_eq!(coordinator.revision, revision);
    assert_eq!(
        coordinator
            .snapshot_with_leases()
            .jobs
            .get(&id)
            .unwrap()
            .lease_until,
        120_101
    );
    assert!(coordinator.store.line(None).starts_with("saves=0 "));
    assert_eq!(coordinator.expired(120_001), Vec::<String>::new());
    assert_eq!(coordinator.expired(120_101), vec![id.clone()]);
    let saved = SqliteStore::open(&path).unwrap().load().unwrap().unwrap();
    assert_eq!(saved.jobs.get(&id).unwrap().lease_until, 120_001);
    drop(coordinator);
    let mut reopened = Manager::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let deadline = reopened.lease_deadlines.deadline(&id, "secret").unwrap().as_millis();
    assert_eq!(
        reopened
            .snapshot_with_leases()
            .jobs
            .get(&id)
            .unwrap()
            .lease_until,
        deadline
    );
    assert!(deadline >= crate::service::now() + 119_000);
    reopened.cancel_expired(deadline - 1).unwrap();
    assert!(reopened.store.line(None).starts_with("saves=0 "));
    assert_ne!(reopened.state.jobs.get(&id).unwrap().phase, Phase::Ended);
    reopened.cancel_expired(deadline).unwrap();
    assert!(reopened.store.line(None).starts_with("saves=1 "));
    assert_eq!(
        reopened.state.jobs.get(&id).unwrap().outcome,
        Some(Outcome::Cancelled)
    );
    assert_eq!(
        reopened
            .store
            .load()
            .unwrap()
            .unwrap()
            .jobs
            .get(&id)
            .unwrap()
            .outcome,
        Some(Outcome::Cancelled)
    );
    let mut renew = Request::new("wait");
    renew.id = Some(id.clone());
    renew.lease = Some("secret".into());
    let revision = reopened.revision;
    reopened.handle(&renew, deadline + 1).unwrap();
    assert_eq!(reopened.lease_deadlines.deadline(&id, "secret"), None);
    renew.lease = Some("wrong".into());
    reopened.handle(&renew, deadline + 1).unwrap_err();
    renew.lease = Some("secret".into());
    renew.id = Some("missing".into());
    reopened.handle(&renew, deadline + 1).unwrap_err();
    assert_eq!(reopened.revision, revision);
    assert!(reopened.store.line(None).starts_with("saves=0 "));
}

// r[verify api.lease-window]
#[test]
fn submit_bounds_client_lease_windows_and_requires_a_lease() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut job = submission();
    job.id = "new-lease".into();
    let mut submit = Request::new("submit");
    for (lease, window, reason) in [
        (Some("secret"), 3_601_000, "longer than 3600 seconds"),
        (Some("secret"), u64::MAX, "longer than 3600 seconds"),
        (None, 1_440_000, "requires a foreground lease"),
    ] {
        job.lease = lease.map(str::to_owned);
        job.lease_window_ms = Some(window);
        submit.submission = Some(job.clone());
        let error = coordinator.handle(&submit, 1).unwrap_err();
        assert!(error.to_string().contains(reason), "{error:#}");
        assert!(!coordinator.state.jobs.contains_key(&job.id));
    }
    job.lease = Some("secret".into());
    job.lease_window_ms = Some(3_600_000);
    submit.submission = Some(job);
    let reply = coordinator.handle(&submit, 1).unwrap();
    assert_eq!(reply.jobs[0].lease_until, 3_600_001);
}

// r[verify api.lease-window]
#[test]
fn longer_foreground_window_survives_restart_and_is_renewed() {
    const SERVER: u64 = 120_000;
    const WINDOW: u64 = 1_320_500;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let config = crate::store_tests::state().ledger.config().clone();
    let open = || {
        Manager::open(
            SqliteStore::open(&path).unwrap(),
            dir.path().into(),
            config.clone(),
            SERVER,
        )
        .unwrap()
    };
    let mut coordinator = open();
    let mut job = submission();
    job.lease_window_ms = Some(WINDOW);
    let mut submit = Request::new("submit");
    submit.submission = Some(job);
    coordinator.handle(&submit, 1).unwrap();
    assert!(coordinator.expired(1 + SERVER).is_empty());
    drop(coordinator);

    let restart = crate::service::now();
    let mut reopened = open();
    let reconnect_at = restart + WINDOW - 1;
    reopened.cancel_expired(reconnect_at).unwrap();
    let mut renew = Request::new("wait");
    renew.id = Some("job-1".into());
    renew.worktree = Some("/a".into());
    renew.lease = Some("secret".into());
    let job = &reopened.handle(&renew, reconnect_at).unwrap().jobs[0];
    assert_eq!(job.phase, Phase::Queued);
    assert_eq!(job.lease_until, reconnect_at + WINDOW);
    assert!(reopened.expired(reconnect_at + WINDOW - 1).is_empty());
    reopened.cancel_expired(reconnect_at + WINDOW).unwrap();
    let saved = reopened.store.load().unwrap().unwrap();
    assert_eq!(saved.jobs["job-1"].outcome, Some(Outcome::Cancelled));
    assert!(saved.jobs["job-1"].lease_expired);
}

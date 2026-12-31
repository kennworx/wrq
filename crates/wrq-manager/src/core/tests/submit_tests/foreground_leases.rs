// r[verify api.duration]
#[test]
fn foreground_lease_window_uses_explicit_duration_text() {
    let mut submission = crate::manager_tests::submission();
    submission.lease_window_ms = Some(1500);
    let mut wire = serde_json::to_value(&submission).unwrap();
    assert_eq!(wire["lease_window"], "1500ms");
    assert_eq!(serde_json::from_value::<crate::Submission>(wire.clone()).unwrap().lease_window_ms, Some(1500));
    for invalid in [serde_json::json!(1500), serde_json::json!("1501us")] {
        wire["lease_window"] = invalid;
        assert!(serde_json::from_value::<crate::Submission>(wire.clone()).is_err());
    }
    let fields = wire.as_object_mut().unwrap();
    fields.remove("lease_window");
    fields.insert("lease_window_ms".into(), serde_json::json!(1500));
    assert!(serde_json::from_value::<crate::Submission>(wire).is_err());
}

#[test]
fn new_submission_validates_the_window_and_uses_the_larger_of_window_and_grace() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    let mut submission = crate::manager_tests::submission();
    let max_window = 3_600_000;
    submission.lease = None;
    submission.lease_window_ms = Some(max_window);
    assert_eq!(
        coordinator
            .submit(&submission, 700)
            .unwrap_err()
            .to_string(),
        "a lease window requires a foreground lease"
    );
    submission.lease = Some("foreground".into());
    submission.lease_window_ms = Some(max_window + 1);
    assert_eq!(
        coordinator
            .submit(&submission, 700)
            .unwrap_err()
            .to_string(),
        "client lease window longer than 3600 seconds"
    );

    for (id, window, received, deadline) in [
        ("short", Some(99), 700, 800),
        ("max", Some(max_window), 700, 3_600_700),
        ("saturated", Some(101), u64::MAX - 100, u64::MAX),
    ] {
        submission.id = id.into();
        submission.lease_window_ms = window;
        let job = coordinator.submit(&submission, received).unwrap();
        assert_eq!(job.submitted_ms, received);
        assert_eq!(job.lease_window_ms, window);
        assert_eq!(job.lease_until, deadline);
    }
}

#[test]
fn live_model_resubmission_keeps_its_longest_window_and_updates_the_reference_time() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open_in(&dir);
    let mut config = config();
    config.tla.refuse_run = false;
    coordinator.state.ledger.reload(config);
    let mut submission = tla_submission();
    submission.lease = Some("foreground".into());
    let job = coordinator.submit(&submission, 700).unwrap();
    assert_eq!(job.lease_until, 800);

    for (requested, received, expected_window, deadline, expected_change) in [
        (None, 700, None, 800, false),
        (Some(0), 700, Some(0), 800, true),
        (Some(101), 701, Some(101), 802, true),
        (Some(99), 700, Some(101), 801, true),
        (None, u64::MAX - 100, Some(101), u64::MAX, true),
    ] {
        submission.lease_window_ms = requested;
        let (job, changed) = coordinator.submit_changed(&submission, received).unwrap();
        assert_eq!(changed, expected_change);
        assert_eq!(job.submitted_ms, 700);
        assert_eq!(job.references[0].submitted_ms, Some(received));
        assert_eq!(job.lease_window_ms, expected_window);
        assert_eq!(job.lease_until, deadline);
    }
}

// r[verify jobs.lease-scope]
#[test]
fn another_worktree_cannot_acquire_a_live_models_foreground_lease() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = config();
    config.tla.refuse_run = false;
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    let owner = request.submission.as_ref().unwrap().source.worktree.clone();
    coordinator.handle(&request, 0).unwrap();
    let submission = request.submission.as_mut().unwrap();
    submission.source.worktree = "/other".into();
    submission.lease = Some("lease".into());
    let error = coordinator.handle(&request, 1).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("job {id} belongs to worktree {owner}")
    );
    assert_eq!(
        crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION).code,
        64
    );
    assert!(coordinator.state.jobs[&id].lease.is_none());
    assert_eq!(coordinator.state.jobs[&id].references.len(), 1);
    request.submission.as_mut().unwrap().lease = None;
    coordinator.handle(&request, 2).unwrap();
    request.submission.as_mut().unwrap().lease = Some("lease".into());
    coordinator.handle(&request, 3).unwrap();
    assert_eq!(coordinator.state.jobs[&id].lease.as_deref(), Some("lease"));
    request.submission.as_mut().unwrap().source.worktree = owner;
    coordinator.handle(&request, 4).unwrap();
}

// r[verify jobs.lease-scope]
#[test]
fn optional_foreground_model_checking_owns_a_coalesced_job() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut config = config();
    config.tla.refuse_run = false;
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    request.submission.as_mut().unwrap().lease = Some("one".into());
    coordinator.handle(&request, 1).unwrap();
    assert_eq!(coordinator.state.jobs[&id].lease.as_deref(), Some("one"));
    assert_eq!(coordinator.expired(101), [id.as_str()]);
    coordinator.handle(&request, 2).unwrap();
    request.submission.as_mut().unwrap().lease = Some("two".into());
    coordinator.handle(&request, 3).unwrap_err();
    coordinator.cancel(&id, 3).unwrap();
    coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(Outcome::Passed);
    let reply = coordinator.handle(&request, 4).unwrap();
    assert_eq!(reply.jobs[0].outcome, Some(Outcome::Passed));
    let mut wait = Request::new("wait");
    wait.id = Some(id);
    assert_eq!(
        coordinator.handle(&wait, 5).unwrap().jobs[0].outcome,
        Some(Outcome::Passed)
    );
}

#[test]
fn cached_ended_model_persists_new_reference() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut coordinator = Manager::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config(),
        100,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    coordinator.cancel(&id, 1).unwrap();
    coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(Outcome::Passed);
    coordinator.save_when_due(true, 2).unwrap();
    request.submission.as_mut().unwrap().source.worktree = "/other".into();
    coordinator.handle(&request, 3).unwrap();
    drop(coordinator);
    let restored = SqliteStore::open(&path).unwrap().load().unwrap().unwrap();
    assert!(restored.jobs[&id]
        .references
        .iter()
        .any(|r| r.source.worktree == "/other"));
}

#[test]
fn shared_tla_content_preserves_each_scopes_latest_submission() {
    for repeat in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let path = dir.path().join("state.sqlite");
        let mut coordinator = Manager::open(
            SqliteStore::open(&path).unwrap(),
            dir.path().into(),
            config(),
            100,
        )
        .unwrap();
        let mut model = Request::new("submit");
        let mut first = tla_submission();
        let owner = repeat.then_some("alice");
        first.source.owner = owner.map(str::to_owned);
        model.submission = Some(first);
        let id = model.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&model, 0).unwrap();
        let mut container = Request::new("submit");
        container.submission = Some(crate::manager_tests::submission());
        container.submission.as_mut().unwrap().source.worktree = "/b".into();
        coordinator.handle(&container, 10).unwrap();
        let order = coordinator.state.ledger.waiting_ids();
        let source = &mut model.submission.as_mut().unwrap().source;
        source.worktree = "/b".into();
        source.owner = Some("bob".into());
        coordinator.handle(&model, 20).unwrap();
        let mut status = Request::new("status");
        status.id = Some(id.clone());
        status.worktree = Some("/b".into());
        let jobs = coordinator.handle(&status, 21).unwrap().jobs;
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, id);
        assert_eq!(jobs[0].source.worktree, "/b");
        assert_eq!(jobs[0].source.owner.as_deref(), owner);
        assert_eq!(coordinator.state.ledger.waiting_ids(), order);
        assert_eq!(coordinator.state.jobs[&id].submitted_ms, 0);
        container.submission.as_mut().unwrap().id = "job-a".into();
        container.submission.as_mut().unwrap().source.worktree = "/a".into();
        coordinator.handle(&container, 25).unwrap();
        if repeat {
            container.submission.as_mut().unwrap().id = "job-2".into();
            container.submission.as_mut().unwrap().source.worktree = "/b".into();
            coordinator.handle(&container, 30).unwrap();
            let order = coordinator.state.ledger.waiting_ids();
            coordinator.handle(&model, 40).unwrap();
            assert_eq!(coordinator.state.ledger.waiting_ids(), order);
        }
        // Submission order survives restart, including updates to an existing reference.
        drop(coordinator);
        let mut coordinator = Manager::open(
            SqliteStore::open(&path).unwrap(),
            dir.path().into(),
            config(),
            100,
        )
        .unwrap();
        let mut list = Request::new("ls");
        list.worktree = Some("/b".into());
        let jobs = coordinator.handle(&list, 50).unwrap().jobs;
        assert_eq!(jobs.last().unwrap().id, id);
        assert_eq!(coordinator.state.jobs[&id].references.len(), 2);
        assert_eq!(coordinator.state.jobs[&id].submitted_ms, 0);
        list.worktree = None;
        assert_eq!(
            coordinator
                .handle(&list, 50)
                .unwrap()
                .jobs
                .last()
                .unwrap()
                .id,
            if repeat { id.as_str() } else { "job-a" }
        );
        let mut cancel = Request::new("cancel");
        cancel.worktree = Some("/a".into());
        assert_eq!(coordinator.handle(&cancel, 50).unwrap().jobs[0].id, "job-a");
        cancel.worktree = Some("/b".into());
        assert_eq!(coordinator.handle(&cancel, 60).unwrap().jobs[0].id, id);
        assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Queued);
        if repeat {
            assert_eq!(coordinator.state.jobs["job-2"].phase, Phase::Queued);
        }
    }
}

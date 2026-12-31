// r[verify jobs.model-identity]
#[test]
fn quint_submission_is_checked_and_admitted_with_its_expected_invariant() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='30s'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let submission = quint_submission();
    let submitted = coordinator.submit(&submission, 1).unwrap();
    assert_eq!(
        submitted.expectation,
        Some(wrq_core::Expectation::Fail("q_inv_Safe".into()))
    );
    let mut invalid = submission.clone();
    invalid.tla.as_mut().unwrap().identity = "wrong".into();
    assert!(coordinator
        .submit(&invalid, 2)
        .unwrap_err()
        .to_string()
        .contains("identity"));
    invalid = submission.clone();
    invalid.id = "different".into();
    assert!(coordinator
        .submit(&invalid, 2)
        .unwrap_err()
        .to_string()
        .contains("content id"));
    invalid = submission.clone();
    invalid.tla.as_mut().unwrap().configuration = "other.qnt".into();
    assert!(coordinator
        .submit(&invalid, 2)
        .unwrap_err()
        .to_string()
        .contains("model path"));
    invalid = submission.clone();
    invalid.args.push("extra".into());
    assert!(coordinator
        .submit(&invalid, 2)
        .unwrap_err()
        .to_string()
        .contains("arguments"));
    invalid = submission.clone();
    invalid.lease = Some("foreground".into());
    assert!(coordinator
        .submit(&invalid, 2)
        .unwrap_err()
        .to_string()
        .contains("submit and wait"));
}

// r[verify jobs.lease-scope]
#[test]
fn lease_wait_checks_worktree_but_plain_wait_is_open() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut job = crate::fixtures::container_submission("owned").unwrap();
    job.source.worktree = "/owner".into();
    job.lease = Some("lease".into());
    crate::fixtures::submit(&mut coordinator, job, 1).unwrap();
    let mut wait = Request::new("wait");
    wait.id = Some("owned".into());
    wait.worktree = Some("/other".into());
    wait.lease = Some("lease".into());
    let before = coordinator.lease_deadlines.deadline("owned", "lease");
    let error = coordinator.handle(&wait, 10).unwrap_err();
    assert_eq!(error.to_string(), "job owned belongs to worktree /owner");
    assert_eq!(
        crate::service::error_response(&error, wrq_core::PROTOCOL_VERSION).code,
        64
    );
    assert_eq!(
        coordinator.lease_deadlines.deadline("owned", "lease"),
        before
    );
    wait.lease = None;
    coordinator.handle(&wait, 10).unwrap();
    assert_eq!(
        coordinator.lease_deadlines.deadline("owned", "lease"),
        before
    );
    wait.lease = Some("lease".into());
    wait.worktree = Some("/owner".into());
    coordinator.handle(&wait, 20).unwrap();
    assert!(coordinator.lease_deadlines.deadline("owned", "lease") > before);
    wait.worktree = None;
    let prior = coordinator.lease_deadlines.deadline("owned", "lease");
    coordinator.handle(&wait, 30).unwrap();
    assert!(coordinator.lease_deadlines.deadline("owned", "lease") > prior);
}

#[test]
fn a_numeric_protocol_client_is_refused_and_told_to_update() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    for version in [3, 4, 5] {
        let mut wait = Request::new("wait");
        wait.version = version;
        assert_eq!(
            coordinator.handle(&wait, 0).unwrap_err().to_string(),
            format!(
                "protocol mismatch: client {version}, coordinator {}; update the client to protocol {}",
                wrq_core::PROTOCOL_VERSION, wrq_core::PROTOCOL_VERSION
            )
        );
    }
}

#[test]
fn paused_unexpected_and_oom_outcomes_reach_a_current_client() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Ended;
    coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(Outcome::Unexpected);
    let mut wait = Request::new("wait");
    wait.id = Some(id.clone());
    let reply = coordinator.handle(&wait, 0).unwrap();
    assert_eq!(reply.version, wrq_core::PROTOCOL_VERSION);
    assert_eq!(reply.jobs[0].outcome, Some(Outcome::Unexpected));
    let capped = Outcome::Paused(wrq_runner::Pause::new(
        wrq_runner::PauseKind::Cap,
        "at its 300s cap",
    ));
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Paused;
    coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(capped.clone());
    let reply = coordinator.handle(&wait, 0).unwrap();
    assert_eq!(reply.jobs[0].phase, Phase::Paused);
    assert_eq!(reply.jobs[0].outcome, Some(capped));
    coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(Outcome::Oom);
    let reply = coordinator.handle(&wait, 0).unwrap();
    assert_eq!(reply.jobs[0].phase, Phase::Paused);
    assert_eq!(reply.jobs[0].outcome, Some(Outcome::Oom));
}

// r[verify jobs.model-identity]
// r[verify jobs.model-cache]
#[test]
fn tla_submission_uses_size_identity_and_only_terminal_cache_results() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    let reply = coordinator.handle(&request, 0).unwrap();
    assert_eq!(reply.jobs[0].phase, Phase::Queued);
    assert_eq!(
        reply.jobs[0].expectation,
        Some(wrq_core::Expectation::Fail("Safety".into()))
    );
    let mut wait = Request::new("wait");
    wait.id = Some(id.clone());
    // Nothing blocks it: it waits only for the next admission.
    assert_eq!(
        coordinator.handle(&wait, 0).unwrap().progress,
        "queued, position 1; waiting for admission"
    );
    assert_eq!(
        coordinator.state.ledger.admit_next().unwrap().cpus,
        [0, 1, 2, 3]
    );
    coordinator.state.ledger.finish(&wrq_core::JobId::new(&id));
    for outcome in [Outcome::Passed, Outcome::Unexpected, Outcome::Failed(1)] {
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = Phase::Ended;
        job.outcome = Some(outcome.clone());
        if outcome == Outcome::Passed {
            coordinator.store.save(&coordinator.state).unwrap();
            coordinator.state.jobs.remove(&id).unwrap();
        }
        request.submission.as_mut().unwrap().source.worktree = "/another".into();
        assert_eq!(
            coordinator.handle(&request, 1).unwrap().jobs[0].outcome,
            Some(outcome)
        );
        assert_eq!(coordinator.state.ledger.waiting_ids(), []);
        let mut list = Request::new("ls");
        list.worktree = Some("/another".into());
        let reply = coordinator.handle(&list, 1).unwrap();
        assert_eq!(reply.jobs.len(), 1);
        assert_eq!(reply.jobs[0].source.worktree, "/another");
    }
    for (index, outcome) in [
        Outcome::Timeout,
        Outcome::Cancelled,
        Outcome::Oom,
        Outcome::Error("host".into()),
    ]
    .into_iter()
    .enumerate()
    {
        coordinator.state.jobs.get_mut(&id).unwrap().outcome = Some(outcome);
        let reply = coordinator.handle(&request, 2).unwrap();
        assert_eq!(reply.jobs[0].phase, Phase::Queued);
        assert_eq!(reply.jobs[0].outcome, None);
        assert_eq!(
            reply.jobs[0].attempt_number,
            u64::try_from(index).unwrap() + 1
        );
        coordinator.cancel(&id, 2).unwrap();
    }
    request
        .submission
        .as_mut()
        .unwrap()
        .tla
        .as_mut()
        .unwrap()
        .identity = "tlx wrong".into();
    assert!(coordinator
        .handle(&request, 3)
        .unwrap_err()
        .to_string()
        .contains("identity"));
    request
        .submission
        .as_mut()
        .unwrap()
        .tla
        .as_mut()
        .unwrap()
        .identity = "tlx abc".into();
    request.submission.as_mut().unwrap().id = "wrong".into();
    assert!(coordinator
        .handle(&request, 3)
        .unwrap_err()
        .to_string()
        .contains("content id"));
}

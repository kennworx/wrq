#[test]
fn pool_intake_save_failure_waits_for_release_proof() {
    let mut rig = Rig::new(&["linux/amd64"]);
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", rig.root.path());
    let release = Arc::new(AtomicBool::new(false));
    let allowed = release.clone();
    let remote = rig.remotes["0"].clone();
    rig.remotes.insert(
        "0".into(),
        Arc::new(Scripted(Box::new(move |request| {
            let answer = remote.call(request)?;
            anyhow::ensure!(
                request.verb != crate::runner_image_fence::RELEASE_KNOWN
                    || allowed.load(Ordering::SeqCst),
                "release not proved"
            );
            Ok(answer)
        }))),
    );
    rig.coordinator.runners.clone_from(&rig.remotes);
    let db = rusqlite::Connection::open(rig.root.path().join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER fail_save BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT, 'failed enqueue'); END;").unwrap();
    let mut submit = crate::Request::new("submit");
    submit.submission = Some(container("rollback"));
    let http = &mut crate::http::HttpServer::bind("127.0.0.1:0", rig.root.path(), "0").unwrap();
    let reply = http.enqueue_test_operation(Some(submit));
    http.poll(&mut rig.coordinator).unwrap();
    let now = crate::service::now();
    let start = std::time::Instant::now();
    while !rig.called("0 runner-images-release-known") {
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        rig.step(now);
    }
    assert!(matches!(
        reply.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    assert!(!rig.coordinator.state.jobs.contains_key("rollback"));
    db.execute_batch("DROP TRIGGER fail_save").unwrap();
    release.store(true, Ordering::SeqCst);
    rig.step(now + 1_000);
    rig.step(now + 1_001);
    let Err(error) = reply.try_recv().unwrap() else {
        panic!("accepted rolled-back job")
    };
    assert!(error.is::<rusqlite::Error>());
}

#[test]
fn pool_fence_placement_skips_unreserved_hosts_before_pinning() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    rig.submit(container("job-1"));
    fs::write(
        rig.coordinator.root.join("pool-image-intake.json"),
        r#"{"job-1":{"epochs":{"1":"epoch"}}}"#,
    )
    .unwrap();
    rig.coordinator.pool_fence =
        crate::pool_image_fence::PoolFence::load(&rig.coordinator.root).unwrap();
    rig.step(0);
    assert_eq!(rig.job("job-1").host.as_deref(), Some("1"));
    assert!(rig.called("1 runner-fenced-start"));
    assert!(!rig.called("0 runner-fenced-start"));
    assert!(!rig.called("0 runner-fenced-image-check"));
}

#[test]
fn pool_retries_an_orphaned_reservation_until_the_runner_confirms_release() {
    let mut rig = Rig::new(&["linux/amd64", "linux/amd64"]);
    let load = crate::pool_image_fence::PoolFence::load;
    fs::write(
        rig.coordinator.root.join("pool-image-intake.json"),
        r#"{"orphan":{"epochs":{"0":"epoch","1":"other-epoch"}}}"#,
    )
    .unwrap();
    rig.coordinator.pool_fence = load(&rig.coordinator.root).unwrap();
    rig.silence("0");
    rig.step(1);
    assert!(rig.called("0 runner-images-release-known"));
    rig.step(600_001);
    let partial = load(&rig.coordinator.root).unwrap();
    assert_eq!(partial.token("orphan", "0"), Some("epoch"));
    assert_eq!(
        partial.token("orphan", "1"),
        None,
        "silent host cannot starve release on another host"
    );
    rig.coordinator.pool_fence = partial; // restart from the durable journal alone
    rig.answer("0");
    rig.step(605_001);
    assert_eq!(
        load(&rig.coordinator.root).unwrap().token("orphan", "0"),
        None
    );
}

#[test]
fn pool_restart_does_not_dispatch_an_unconfirmed_binding() {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("unknown"));
    fs::write(
        rig.coordinator.root.join("pool-image-intake.json"),
        r#"{"unknown":{"epochs":{"0":"epoch"},"unconfirmed":true}}"#,
    )
    .unwrap();
    rig.coordinator.pool_fence =
        crate::pool_image_fence::PoolFence::load(&rig.coordinator.root).unwrap();
    rig.step(0);
    assert_eq!(rig.job("unknown").phase, Phase::Queued);
    assert!(!rig.called("0 runner-fenced-start"));
}

// r[verify cluster.host-grace]
#[test]
fn a_running_job_on_a_silent_host_is_lost_contact_then_host_lost_after_the_grace() {
    let mut rig = Rig::new(&["linux/amd64"]);
    fs::write(
        rig.coordinator.root.join("pool-image-intake.json"),
        r#"{"job-1":{"epochs":{"0":"epoch"}}}"#,
    )
    .unwrap();
    rig.coordinator.pool_fence =
        crate::pool_image_fence::PoolFence::load(&rig.coordinator.root).unwrap();
    rig.submit(container("job-1"));
    rig.step(0);
    assert_eq!(rig.job("job-1").phase, Phase::Running);
    assert_eq!(rig.job("job-1").contact, JobContact::Running);
    let tree = rig.job("job-1").tree.clone();
    assert!(tree.is_dir(), "a running job keeps its input");
    rig.silence("0");
    rig.step(31_000);
    assert_eq!(
        rig.job("job-1").contact,
        JobContact::LostContact { since_ms: 30_000 }
    );
    assert_eq!(rig.job("job-1").grace_left_secs, Some(599));
    assert_eq!(
        rig.job("job-1").phase,
        Phase::Running,
        "the job is kept, not killed"
    );
    rig.coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt
        .as_mut()
        .unwrap()
        .scratch_dir = Some("/srv/ci/scratch/instance/project/job".into());
    assert!(rig
        .job("job-1")
        .attempt
        .as_ref()
        .unwrap()
        .scratch_dir
        .is_some());
    rig.step(330_000);
    assert_eq!(rig.job("job-1").grace_left_secs, Some(300));
    assert_eq!(rig.job("job-1").phase, Phase::Running);
    rig.step(630_000);
    let job = rig.job("job-1");
    assert_eq!(job.phase, Phase::Ended);
    assert_eq!(job.contact, JobContact::HostLost);
    assert!(job.attempt.as_ref().unwrap().scratch_dir.is_none());
    assert!(serde_json::to_value(job).unwrap()["attempt"]
        .get("scratch_dir")
        .is_none());
    assert_eq!(job.ended_ms, Some(630_000));
    assert_eq!(
        rig.coordinator.pool_fence.token("job-1", "0"),
        Some("epoch")
    );
    assert_eq!(job.grace_left_secs, None);
    assert!(
        tree.exists(),
        "recent input survives even when a lost job ends"
    );
    let Some(Outcome::Error(message)) = &job.outcome else {
        panic!("expected error: host lost, got {:?}", job.outcome);
    };
    assert!(message.contains("host lost") && message.contains("resubmit"));
    assert_eq!(
        rig.pool().hosts["0"].ledger.running()[0].id,
        JobId::new("job-1")
    );
    // The host's late answer cannot bring the job back, and wrq never starts it again.
    rig.answer("0");
    let late = rig.remotes["0"].call(&RunnerRequest::new("runner-poll", "job-1"));
    assert_eq!(
        late.as_ref().unwrap().attempt.as_ref().unwrap().phase,
        Phase::Running
    );
    crate::pool_service::settle_task(&mut rig.coordinator, "job-1", late, 640_000).unwrap();
    rig.step(640_000);
    assert_eq!(rig.job("job-1").phase, Phase::Ended);
    assert!(matches!(rig.job("job-1").outcome, Some(Outcome::Error(_))));
    assert!(!rig.called("0 runner-cancel"));
    rig.coordinator.state.jobs.remove("job-1");
    rig.coordinator.save_when_due(true, 640_001).unwrap();
    let pool = rig.pool().clone();
    let root = rig.coordinator.root.clone();
    let reopened = Manager::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root,
        pool,
        120_000,
    )
    .unwrap();
    assert!(!reopened.state.jobs.contains_key("job-1"));
    assert_eq!(reopened.pool_fence.token("job-1", "0"), Some("epoch"));
    assert_eq!(reopened.pool_fence.token("job-1", "1"), None);
    assert_eq!(
        rig.verbs
            .lock()
            .unwrap()
            .iter()
            .filter(|call| *call == "0 runner-fenced-start")
            .count(),
        1
    );
}

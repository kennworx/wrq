fn interrupted_model_admission(instance: &str) -> (Rig, crate::Submission) {
    let mut rig = Rig::lending(None);
    let submission = crate::manager_tests::tla_submission();
    let id = submission.id.clone();
    rig.submit(submission.clone());
    // Retain can make contact first, but only info says whether starts can be fenced.
    crate::pool_service::settle_task(&mut rig.coordinator, "$0", reply_of("0"), 1).unwrap();
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 1).unwrap();
    assert_eq!(rig.job(&id).phase, Phase::Queued);
    let mut info = reply_of("0").unwrap();
    info.instance = Some(instance.into());
    info.model_dispatch_fence = true;
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", Ok(info), 1).unwrap();
    // Fail after the admission is saved but before any start RPC is sent.
    fs::remove_file(rig.job(&id).tree.with_extension("tar.gz")).unwrap();
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 1).unwrap_err();
    assert!(!rig.tasks.contains_key(&id));
    let root = rig.root.path();
    rig.coordinator = Manager::open_pool(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        rig.pool().clone(),
        120_000,
    )
    .unwrap();
    rig.coordinator.start_contact_clocks(1);
    (rig, submission)
}

// r[verify jobs.admission-record]
#[test]
fn predecessor_cannot_open_ledger_with_bound_model_admission() {
    let (rig, submission) = interrupted_model_admission("owner");
    assert_eq!(
        rig.job(&submission.id).model_dispatch_instance.as_deref(),
        Some("owner")
    );
    let path = rig.root.path().join("state.sqlite");
    let connection =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let schema: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    // Schema 7 is the latest mainline predecessor: its open rejects a newer user_version.
    assert!(
        schema > 7,
        "a schema-7 reader could open the bound admission ledger"
    );
}

// r[verify cluster.host-cpu-hold]
#[test]
fn model_non_start_clears_hold_after_admission_save_and_restart() {
    let (mut rig, submission) = interrupted_model_admission("owner");
    let id = submission.id.clone();
    rig.coordinator.contact_tick(631_000).unwrap();
    assert!(rig.job(&id).host_lost_cpu_hold);
    assert_eq!(rig.job(&id).host.as_deref(), Some("0"));

    let proof = |host: &str, instance: &str, attempt: Option<&str>| RunnerReply {
        host: Some(host.into()),
        instance: Some(instance.into()),
        model_never_started: attempt.map(str::to_owned),
        safe_to_release: true,
        ..RunnerReply::default()
    };
    for reply in [
        proof("0", "owner", None),
        proof("1", "owner", Some(id.as_str())),
        proof("0", "replacement", Some(id.as_str())),
        proof("0", "owner", Some("previous-attempt")),
    ] {
        crate::pool_service::settle_task(&mut rig.coordinator, &id, Ok(reply), 631_001).unwrap();
        assert!(rig.job(&id).host_lost_cpu_hold);
    }
    // A running observation keeps the hold and explains why.
    let mut running = rig.remotes["0"]
        .call(&RunnerRequest::new("runner-poll", &id))
        .unwrap();
    running.instance = Some("owner".into());
    crate::pool_service::settle_task(&mut rig.coordinator, &id, Ok(running), 631_002).unwrap();
    assert!(rig.job(&id).host_lost_cpu_hold);
    assert!(rig
        .job(&id)
        .fault
        .as_deref()
        .unwrap()
        .contains("still running"));

    let recover =
        crate::pool_service::observing(&rig.coordinator, "runner-recover", rig.job(&id)).unwrap();
    assert_eq!(recover.model_dispatch_instance.as_deref(), Some("owner"));
    assert_eq!(recover.expected_host.as_deref(), Some("0"));
    let report = proof("0", "owner", Some(&recover.id));
    crate::pool_service::settle_task(&mut rig.coordinator, &id, Ok(report), 631_003).unwrap();
    assert!(!rig.job(&id).host_lost_cpu_hold);
    assert_eq!(rig.job(&id).ended_ms, Some(631_000));
    rig.coordinator.submit(&submission, 631_004).unwrap();
    rig.step(631_005);
    assert_eq!(rig.job(&id).phase, Phase::Running);
}

#[test]
fn active_model_recovery_cannot_release_on_absence_before_start_arrives() {
    let (mut rig, submission) = interrupted_model_admission("owner");
    let id = submission.id;
    for instance in ["owner", "replacement"] {
        let error = crate::runner_transport::RunnerFault {
            host: Some("0".into()),
            instance: Some(instance.into()),
            safe_to_release: true,
            start_refused: false,
            message: "ordinary absence".into(),
            engine_stalled_secs: None,
        };
        crate::pool_service::settle_task(&mut rig.coordinator, &id, Err(error.into()), 2).unwrap();
        assert_eq!(rig.job(&id).phase, Phase::Running);
    }
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id.clone_from(&id);
    attempt.host = "0".into();
    attempt.cleaned = true;
    let replacement = RunnerReply {
        host: Some("0".into()),
        instance: Some("replacement".into()),
        attempt: Some(attempt),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut rig.coordinator, &id, Ok(replacement), 2).unwrap();
    assert_eq!(rig.job(&id).phase, Phase::Running);

    let owner = Scripted(Box::new(|request| {
        assert_eq!(request.verb, "runner-recover");
        assert_eq!(request.model_dispatch_instance.as_deref(), Some("owner"));
        Ok(RunnerReply {
            host: Some("0".into()),
            instance: Some("owner".into()),
            model_never_started: Some(request.id.clone()),
            ..Default::default()
        })
    }));
    rig.remotes.insert("0".into(), Arc::new(owner));
    rig.tasks = crate::pool_service::recover_admissions(&rig.coordinator, &rig.remotes).unwrap();
    rig.settle(3);
    assert_eq!(rig.job(&id).phase, Phase::Ended);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
}

#[test]
fn pool_start_preparation_timeout_settles_only_on_the_bound_model_runner() {
    let (mut rig, submission) = interrupted_model_admission("owner");
    let id = submission.id;
    let message = "docker volume create wrq-job: still running after 600s";
    for instance in ["replacement", "owner"] {
        let reply = RunnerReply {
            host: Some("0".into()),
            instance: Some(instance.into()),
            error: Some(message.into()),
            safe_to_release: true,
            lent_create_settled: true,
            ..RunnerReply::default()
        };
        let result = crate::runner_transport::runner_result("runner-recover", reply);
        crate::pool_service::settle_task(&mut rig.coordinator, &id, result, 2).unwrap();
        if instance == "replacement" {
            assert_eq!(rig.job(&id).phase, Phase::Running);
        }
    }
    assert_eq!(
        rig.job(&id).outcome,
        Some(wrq_runner::Outcome::Error(message.into()))
    );
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
}

#[test]
fn bound_model_releases_reservation_after_prelaunch_rejection() {
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open = || {
        wrq_runner::Runner::open(
            root.path().join("attempts"),
            wrq_runner::RunnerConfig {
                host: "0".into(),
                ..Default::default()
            },
        )
        .unwrap()
    };
    let runner = open();
    let (mut rig, submission) = interrupted_model_admission(runner.instance());
    let id = submission.id;
    let recover =
        crate::pool_service::observing(&rig.coordinator, "runner-recover", rig.job(&id)).unwrap();
    let mut start = recover.clone();
    start.verb = crate::runner_transport::MODEL_START.into();
    start.job = Some(rig.job(&id).clone());
    let reply = crate::runner_service_tests::respond_to(root.path(), &runner, &start);
    assert!(reply.error.as_deref().unwrap().contains("requires archive"));
    let result = crate::runner_transport::runner_result(&start.verb, reply);
    crate::pool_service::settle_task(&mut rig.coordinator, &id, result, 2).unwrap();
    assert_eq!(
        rig.job(&id).phase,
        Phase::Running,
        "no release on generic absence"
    );
    drop(runner);
    let runner = open();
    let reply = crate::runner_service_tests::respond_to(root.path(), &runner, &recover);
    let result = crate::runner_transport::runner_result(&recover.verb, reply);
    crate::pool_service::settle_task(&mut rig.coordinator, &id, result, 3).unwrap();
    assert_eq!(rig.job(&id).phase, Phase::Ended);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
    let late = crate::runner_service_tests::respond_to(root.path(), &runner, &start);
    assert!(late.error.unwrap().contains("fenced against start"));
}

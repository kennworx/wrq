// r[verify cluster.host-cpu-hold]
#[test]
fn pool_lent_cpus_stay_reserved_after_host_loss_until_runner_proof() {
    let mut rig = Rig::lending(None);
    let pool = rig.coordinator.state.pool.as_mut().unwrap();
    // Make host 0 the only eligible host for containers, not for models.
    pool.hosts
        .get_mut("1")
        .unwrap()
        .kinds
        .retain(|kind| *kind != wrq_core::JobKind::Container);
    rig.submit(container("fill"));
    rig.step(1);
    rig.submit(container("borrower"));
    rig.step(2);
    assert_eq!(rig.job("borrower").phase, Phase::Running);
    assert_eq!(rig.job("borrower").host.as_deref(), Some("0"));
    let borrower = JobId::new("borrower");
    let on_loan = |rig: &Rig| {
        rig.pool().hosts["0"].ledger.running().iter().any(|job| {
            job.id == borrower && job.tests_pool.as_ref().is_some_and(|share| share.lent)
        })
    };
    let reserved = |rig: &Rig| {
        rig.pool().hosts["0"]
            .ledger
            .running()
            .iter()
            .any(|job| job.id == borrower && job.cpus == [0] && job.tests_pool.is_none())
    };
    assert!(on_loan(&rig));
    rig.silence("0");
    rig.step(31_000);
    assert!(on_loan(&rig), "silence is not cleanup proof");
    rig.step(631_000);
    assert_eq!(rig.job("borrower").contact, JobContact::HostLost);
    assert_eq!(rig.job("borrower").phase, Phase::Ended);
    assert!(reserved(&rig), "grace expiry is not cleanup proof");
    assert_eq!(
        rig.job("borrower").fault.as_deref(),
        Some("host lost: waiting for the runner's cleanup proof")
    );
    assert_eq!(
        rig.coordinator.state.forget_ended_beyond(0, None),
        0,
        "both jobs still hold capacity"
    );
    let outcome = rig.job("borrower").outcome.clone();

    let root = rig.root.path();
    let path = root.join("state.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    let schema: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert!(
        schema > 5,
        "schema-5 readers cannot preserve the hold identity"
    );
    rig.coordinator = Manager::open_pool(
        SqliteStore::open(&path).unwrap(),
        root.into(),
        rig.pool().clone(),
        120_000,
    )
    .unwrap();
    rig.coordinator.start_contact_clocks(631_001);
    assert!(reserved(&rig));
    assert!(crate::pool_service::runner_live_attempts(&rig.coordinator, "0").contains("borrower"));
    assert!(!crate::pool_service::retired_attempts(&rig.coordinator, "0").contains("borrower"));
    assert!(
        crate::pool_service::runner_checkpoint_refs(&rig.coordinator, "0").contains("borrower")
    );

    rig.answer("0");
    rig.step(632_000);
    assert!(reserved(&rig));
    assert!(rig
        .job("borrower")
        .fault
        .as_deref()
        .unwrap()
        .contains("still running"));
    assert!(rig.called("0 runner-recover"));
    assert!(!rig.called("0 runner-move-cpuset"));
    reject_unproven_host_loss_replies(&mut rig);
    assert!(reserved(&rig));

    // The same CPU number on host 1 is usable, but on host 0 it still cannot be lent.
    let model = crate::manager_tests::tla_submission();
    let model_id = model.id.clone();
    rig.submit(model);
    rig.submit(container("replacement-fill"));
    rig.step(633_000);
    assert_eq!(rig.job(&model_id).host.as_deref(), Some("1"));
    assert_eq!(rig.job(&model_id).cpu_ids, [0]);
    assert_eq!(rig.job("replacement-fill").phase, Phase::Queued);
    assert!(!rig.pool().hosts["0"].available);
    rig.ended.lock().unwrap().insert("fill".into());
    rig.step(633_500);
    rig.submit(container("replacement-borrower"));
    rig.step(634_000);
    assert_eq!(rig.job("replacement-fill").host.as_deref(), Some("0"));
    assert_eq!(rig.job("replacement-borrower").phase, Phase::Queued);

    rig.ended.lock().unwrap().insert("borrower".into());
    rig.step(635_000);
    assert!(!reserved(&rig));
    assert_eq!(rig.job("borrower").phase, Phase::Ended);
    assert_eq!(rig.job("borrower").outcome, outcome);
    assert_eq!(rig.job("borrower").ended_ms, Some(631_000));
    assert!(rig.job("borrower").fault.is_none());
    rig.step(636_000);
    assert_eq!(rig.job("replacement-borrower").phase, Phase::Running);
    assert_eq!(rig.job("replacement-borrower").host.as_deref(), Some("0"));
}

fn reject_unproven_host_loss_replies(rig: &mut Rig) {
    let proof = |host: &str, id: &str, cleaned, settled| {
        let mut attempt = crate::pool_service_tests::ended_attempt();
        attempt.host = "0".into();
        attempt.id = id.into();
        attempt.cleaned = cleaned;
        RunnerReply {
            host: Some(host.into()),
            attempt: Some(attempt),
            lent_create_settled: settled,
            ..Default::default()
        }
    };
    for reply in [
        RunnerReply {
            host: Some("0".into()),
            ..Default::default()
        },
        proof("1", "borrower", true, true),
        proof("0", "other", true, true),
        proof("0", "borrower", false, true),
        proof("0", "borrower", true, false),
    ] {
        crate::pool_service::settle_task(&mut rig.coordinator, "borrower", Ok(reply), 632_001)
            .unwrap();
        assert!(rig.job("borrower").host_lost_cpu_hold);
    }
}

#[test]
fn foreign_tools_pre_launch_refusal_after_host_loss_releases_only_the_hold() {
    let mut rig = Rig::lending(None);
    rig.submit(container("foreign-tools"));
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", reply_of("0"), 1).unwrap();
    let id = "foreign-tools";
    let admitted = rig
        .coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_selected_on(|_, host| host == "0", |_, _| true)
        .unwrap();
    assert!(admitted
        .admission
        .tests_pool
        .is_some_and(|share| !share.lent));
    let job = rig.coordinator.state.jobs.get_mut(id).unwrap();
    job.host = Some(admitted.host);
    job.phase = Phase::Running;
    job.job_file
        .push_str("\nimage='minimal'\ntools=true\n[images.minimal]\ndockerfile='Dockerfile'\n");
    assert!(job.checks_launch_settlement());

    rig.coordinator.contact_tick(631_000).unwrap();
    assert!(rig.job(id).host_lost_cpu_hold);
    assert!(!rig.pool().hosts["0"].ledger.running().is_empty());
    assert_eq!(rig.job(id).contact, JobContact::HostLost);
    let outcome = rig.job(id).outcome.clone();
    let ended = rig.job(id).ended_ms;
    for (host, start_refused) in [("0", false), ("1", true), ("0", true)] {
        let verb = if start_refused {
            "runner-start"
        } else {
            "runner-poll"
        };
        let reply = RunnerReply {
            host: Some(host.into()),
            error: Some("no attempt".into()),
            safe_to_release: true,
            lent_create_settled: start_refused,
            ..Default::default()
        };
        let result = crate::runner_transport::runner_result(verb, reply);
        crate::pool_service::settle_task(&mut rig.coordinator, id, result, 631_001).unwrap();
        let held = host != "0" || !start_refused;
        assert_eq!(rig.job(id).host_lost_cpu_hold, held);
        assert_eq!(rig.pool().hosts["0"].ledger.running().is_empty(), !held);
        assert_eq!(rig.job(id).outcome, outcome);
        assert_eq!(rig.job(id).ended_ms, ended);
    }
}

// r[verify cluster.host-cpu-hold]
#[test]
fn pool_host_loss_holds_a_model_cpu_until_cleaned() {
    let mut rig = Rig::new(&["linux/amd64"]);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let ledger = &mut rig
        .coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger;
    ledger.reload(config);
    let submission = crate::manager_tests::tla_submission();
    let id = submission.id.clone();
    rig.submit(submission.clone());
    rig.step(1);
    assert_eq!(rig.job(&id).cpu_ids, [0]);
    // The runner has not confirmed the requested pause when contact is lost.
    assert!(rig.coordinator.state.freeze(&JobId::new(&id), true));
    rig.silence("0");
    rig.step(631_000);
    assert!(rig.job(&id).host_lost_cpu_hold);
    assert_eq!(rig.pool().hosts["0"].ledger.running()[0].cpus, [0]);
    assert!(rig
        .coordinator
        .submit(&submission, 631_001)
        .unwrap_err()
        .to_string()
        .contains("cleanup proof"));

    rig.answer("0");
    rig.ended.lock().unwrap().insert(id.clone());
    rig.step(632_000);
    assert!(!rig.job(&id).host_lost_cpu_hold);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
    assert_eq!(rig.job(&id).contact, JobContact::HostLost);
}

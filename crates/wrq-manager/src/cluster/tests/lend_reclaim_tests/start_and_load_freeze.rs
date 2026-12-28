#[test]
fn start_confirmation_deadline_keeps_a_timely_lent_receipt_until_growth_settles() {
    use wrq_runner::Phase;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut config = wrq_core::HostConfig::parse(CONFIG).unwrap();
    coordinator.state.ledger.reload(config.clone());
    let submit = |coordinator: &mut Manager<SqliteStore>, id| {
        crate::fixtures::submit(
            coordinator,
            crate::fixtures::container_submission(id).unwrap(),
            2_000,
        )
        .unwrap();
    };
    submit(&mut coordinator, "job-2");
    assert_eq!(coordinator.state.ledger.admit_all().len(), 2);
    config.admit_by_load.start_confirm_secs = 120;
    coordinator.state.ledger.reload(config);
    submit(&mut coordinator, "borrower");

    let receipt = crate::service::now();
    let deadline = receipt + 1_000;
    let admission = coordinator
        .state
        .ledger
        .admit_if(|_| true, |_| true, || (None, deadline - 120_000))
        .unwrap();
    let id = admission.id.clone();
    assert!(coordinator.state.ledger.starts_on_lent_cpus(&id));
    let job = coordinator.state.jobs.get_mut("borrower").unwrap();
    job.phase = Phase::Running;
    job.record_admission(&admission, None, None);
    job.start_confirmation_instance = Some("local-runner".into());
    let mut report = crate::pool_service_tests::ended_attempt();
    report.id = "borrower".into();
    report.phase = Phase::Running;
    report.outcome = None;
    report.ended_ms = None;
    coordinator
        .receive_observation("borrower", Ok(report), false)
        .unwrap();
    assert!(coordinator.state.jobs["borrower"].attempt.is_some());

    // The scan finds nothing to requeue even if the cpuset move takes past the deadline.
    assert_eq!(
        coordinator
            .requeue_closed_starts(deadline, &[id.clone()].into())
            .unwrap(),
        Vec::<String>::new()
    );
    let ledger = &mut coordinator.state.ledger;
    assert!(
        ledger.starts_on_lent_cpus(&id),
        "receipt did not settle the cpuset"
    );
    // The ledger step that growth uses once the cpuset move succeeds.
    assert!(ledger.confirm_pool_start(&id, deadline));
    assert!(!ledger.starts_on_lent_cpus(&id));
    assert_eq!(coordinator.state.jobs["borrower"].attempt_number, 0);
}

#[test]
fn a_model_job_arriving_while_every_tla_id_is_lent_starts_after_the_borrowers_moved() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), false);
    assert!(coordinator.state.ledger.clone().admit_next().is_none());
    let calls = RefCell::new(Vec::new());
    let admission = lend_reclaim::reclaim(&mut coordinator, &mut |job, set| {
        calls.borrow_mut().push((job.id.clone(), set.to_owned()));
        Ok(())
    })
    .unwrap();
    assert_eq!(admission.id, model);
    assert_eq!(admission.cpus.len(), 2);
    assert_eq!(*calls.borrow(), [("job-3".to_owned(), "0,1".to_owned())]);
    assert_eq!(coordinator.state.ledger.reclaims(), 1);
    let share = coordinator
        .state
        .ledger
        .running()
        .iter()
        .find(|a| a.id == JobId::new("job-3"))
        .and_then(|a| a.tests_pool.clone())
        .unwrap();
    assert_eq!((share.ids, share.lent), (vec![0, 1], false));
    let admitted = coordinator.state.jobs["job-3"].admitted.as_ref().unwrap();
    assert_eq!(admitted.pool_size, Some(2));
    let moved = coordinator.state.jobs["job-3"].lent_move.as_ref().unwrap();
    assert!(moved.at_ms > 0);
    assert_eq!(moved.cpu_ids, [0, 1]);
    let encoded = serde_json::to_value(&coordinator.state.jobs["job-3"]).unwrap();
    let restored: crate::Job = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(restored.lent_move.unwrap().cpu_ids, [0, 1]);
    let mut old = encoded;
    old.as_object_mut().unwrap().remove("lent_move");
    let restored: crate::Job = serde_json::from_value(old).unwrap();
    assert!(restored.lent_move.is_none());
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut unused).is_none());
}

#[test]
fn load_freeze_relieve_saturation_after_ci_reclaim() {
    use crate::controls::Step;
    use crate::overload_freeze::refresh;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut c, model) = legacy_lent_ci(dir.path());
    let borrower = JobId::new("job-3");
    c.state.jobs.get_mut("job-3").unwrap().phase = wrq_runner::Phase::Running;
    let mut config = c.state.ledger.config().clone();
    config.admit_by_load.enabled = true;
    config.forges.insert(
        "forgejo".into(),
        wrq_core::ForgeConfig::Forgejo(crate::overload_freeze_tests::forgejo_config()),
    );

    c.state.ledger.reload(config);
    c.state.jobs.get_mut("job-3").unwrap().ci_freeze_ready = true;
    let grant = lend_reclaim::reclaim(&mut c, &mut |job, cpus| {
        assert_eq!(job.id, "job-3");
        assert_eq!(cpus, "0,1");
        Ok(())
    })
    .unwrap();
    assert_eq!(grant.id, model);
    assert_eq!(grant.cpus, [8, 9]);
    assert!(!c.state.jobs["job-3"].frozen);

    // The confirmed reclaim keeps its eligibility across a coordinator restart.
    let saved = serde_json::to_value(&c.state.ledger).unwrap();
    c.state.ledger = serde_json::from_value(saved).unwrap();
    let base = Instant::now();
    let hot = |ledger: &mut wrq_core::Ledger, at| {
        ledger.note_load_sample_end(Some(base + Duration::from_millis(at)));
        ledger.observe_cpu_loads([(0, [95.0, 60.0]), (1, [95.0, 60.0])].into(), at);
    };
    hot(&mut c.state.ledger, 1000);
    assert!(refresh(&mut c, 1000));
    assert_eq!(c.state.jobs["job-3"].next_step(), Step::Freeze(true));

    let mut attempt = crate::level_facts_tests::attempt_after("job-3", 0, &[]);
    attempt.frozen = true;
    attempt.overload_freeze.since_ms = Some(1000);
    c.observed("job-3", Ok(attempt.clone()), false).unwrap();
    assert!(refresh(&mut c, 1001));
    hot(&mut c.state.ledger, 120_999);
    assert!(!refresh(&mut c, 120_999));
    assert!(refresh(&mut c, 121_000));
    assert_eq!(c.state.jobs["job-3"].next_step(), Step::Freeze(false));

    attempt.frozen = false;
    attempt.overload_freeze.since_ms = None;
    attempt.overload_freeze.total_ms = 120_000;
    c.observed("job-3", Ok(attempt), false).unwrap();
    assert!(refresh(&mut c, 121_001));
    hot(&mut c.state.ledger, 122_000);
    assert!(!refresh(&mut c, 122_000));
    assert!(!c.state.ledger.is_frozen(&borrower));
    assert!(c.state.ledger.running().contains(&grant));
}

#[test]
fn load_freeze_recovers_pre_upgrade_reclaims() {
    for staged in [false, true] {
        check_pre_upgrade_reclaim(staged);
    }
}

fn check_pre_upgrade_reclaim(staged: bool) {
    use crate::controls::Step;
    use crate::overload_freeze::refresh;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut c, model) = legacy_lent_ci(dir.path());
    let borrower = JobId::new("job-3");
    let mut config = c.state.ledger.config().clone();
    config.admit_by_load.enabled = true;
    config.forges.insert(
        "forgejo".into(),
        wrq_core::ForgeConfig::Forgejo(crate::overload_freeze_tests::forgejo_config()),
    );

    c.state.ledger.reload(config.clone());
    if staged {
        stage(&mut c);
    }
    let job = c.state.jobs.get_mut("job-3").unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.ci_freeze_ready = true;
    if !staged {
        // An individual move can be recorded before the whole reclaim is committed.
        job.lent_move = Some(crate::model::LentMove {
            at_ms: 1,
            cpu_ids: vec![0, 1],
        });
        assert!(!c.state.restore_pool_allocations());
        let saved = serde_json::to_value(&c.state.ledger).unwrap();
        assert!(saved["load_freeze_order"].get("job-3").is_none());
    }
    let grant = lend_reclaim::reclaim(&mut c, &mut |_, _| {
        assert!(!staged, "the staged borrower is already on tests CPUs");
        Ok(())
    })
    .unwrap();
    assert_eq!(grant.id, model);
    started(&mut c, &grant.id.to_string(), &grant);
    let mut saved = serde_json::to_value(&c.state.ledger).unwrap();
    let fields = saved.as_object_mut().unwrap();
    fields.remove("load_freeze_order");
    fields.remove("tests_entry_order");
    c.state.ledger = serde_json::from_value(saved).unwrap();
    c.save_when_due(true, 10).unwrap();
    drop(c);

    let mut c = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    assert!(
        !c.state.restore_pool_allocations(),
        "recovery is idempotent"
    );
    assert_eq!(
        c.state
            .ledger
            .load_freeze_candidate(|id| c.state.jobs[&id.to_string()].freeze_ready()),
        Some(&borrower)
    );
    c.state.ledger.note_load_sample_end(Some(Instant::now()));
    c.state
        .ledger
        .observe_cpu_loads([(0, [95.0, 60.0]), (1, [95.0, 60.0])].into(), 1000);
    assert!(refresh(&mut c, 1000));
    assert_eq!(c.state.jobs["job-3"].next_step(), Step::Freeze(true));
    assert!(c.state.ledger.running().contains(&grant));
}

#[test]
fn load_freeze_recovers_mixed_tests_entry_order() {
    for (move_at, expected) in [(1000, "job-4"), (40_000, "job-3"), (0, "job-4")] {
        check_mixed_tests_entry_order(move_at, expected);
    }
}

fn check_mixed_tests_entry_order(move_at: u64, expected: &str) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut c, _) = legacy_lent_ci(dir.path());
    let mut config = c.state.ledger.config().clone();
    config.admit_by_load.enabled = true;
    config.admit_by_load.ramp_max_secs = 1;
    config.admit_by_load.warmup_secs = 0;
    c.state.ledger.reload(config.clone());
    c.state.jobs.get_mut("job-3").unwrap().phase = wrq_runner::Phase::Running;
    assert!(lend_reclaim::reclaim(&mut c, &mut |_, _| Ok(())).is_some());
    let job = c.state.jobs.get_mut("job-3").unwrap();
    job.lent_move.as_mut().unwrap().at_ms = move_at;

    let ledger = &mut c.state.ledger;
    assert!(ledger.finish(&JobId::new("job-2")));
    for (name, measured) in [("job-1", 50), ("job-3", 500)] {
        let id = JobId::new(name);
        assert!(ledger.confirm_tests_start(&id, 1000));
        ledger.observe_load_profile(id, name.into(), Some(1000), None, Some(measured));
    }
    // Leave room for the next start even before both live readings enter the pool windows.
    ledger.observe_cpu_loads([(0, [5.0; 2]), (1, [5.0; 2])].into(), 31_000);
    let direct = JobId::new("job-4");
    crate::fixtures::submit(
        &mut c,
        crate::fixtures::container_submission("job-4").unwrap(),
        30_000,
    )
    .unwrap();
    let ledger = &mut c.state.ledger;
    ledger.mark_ci(&direct); // Keep this start in tests to exercise its entry order.
    ledger.observe_load_demand(
        ["job-1", "job-3", "job-4"]
            .into_iter()
            .map(|name| (JobId::new(name), (500, 500)))
            .collect(),
    );
    let admission = ledger.admit_next().unwrap();
    assert_eq!(admission.id, direct);
    assert!(!admission.tests_pool.as_ref().unwrap().lent);
    assert!(ledger.confirm_tests_start(&direct, 30_000));
    started(&mut c, "job-4", &admission);
    c.state.jobs.get_mut("job-4").unwrap().phase = wrq_runner::Phase::Running;

    let mut saved = serde_json::to_value(&c.state.ledger).unwrap();
    saved.as_object_mut().unwrap().remove("tests_entry_order");
    let order = saved["load_freeze_order"].as_object_mut().unwrap();
    assert!(order.remove("job-3").is_some());
    assert!(order.contains_key("job-4"));
    c.state.ledger = serde_json::from_value(saved).unwrap();
    c.save_when_due(true, 50_000).unwrap();
    drop(c);

    let c = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    assert_eq!(
        c.state.ledger.load_freeze_candidate(|_| true),
        Some(&JobId::new(expected))
    );
}

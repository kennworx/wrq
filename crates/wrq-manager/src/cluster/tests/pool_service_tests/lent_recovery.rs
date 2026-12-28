#[test]
fn pool_lent_enable_on_restart_waits_for_a_saved_freeze_to_be_confirmed() {
    use crate::runner_transport::RunnerReply;
    use wrq_core::{HostConfig, JobId};

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let mut config = HostConfig::parse("[cpus]\ntla=[8,9]\ngeneral=[0]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    pool.hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .reload(config.clone());
    let open = |pool| {
        crate::Manager::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            pool,
            120_000,
        )
        .unwrap()
    };
    let mut coordinator = open(pool.clone());
    let model = crate::manager_tests::tla_submission();
    let id = model.id.clone();
    crate::fixtures::submit(&mut coordinator, model, 1).unwrap();
    for name in ["fill", "candidate"] {
        crate::fixtures::submit(
            &mut coordinator,
            crate::fixtures::container_submission(name).unwrap(),
            1,
        )
        .unwrap();
    }
    for _ in 0..2 {
        let placed = coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .admit_selected_on(|_, host| host == "0", |_, _| true)
            .unwrap();
        confirm_fake_start(&mut coordinator, &placed, 1, 1);
    }
    assert!(coordinator.state.freeze(&JobId::new(&id), true));
    coordinator.state.jobs.get_mut(&id).unwrap().frozen = true;
    coordinator.save_when_due(true, 2).unwrap();
    drop(coordinator);

    config.lend_tla_as_pool = true;
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    let mut coordinator = open(pool);
    coordinator.start_contact_clocks(3);
    crate::pool_service::settle_task(
        &mut coordinator,
        "@0",
        Ok(RunnerReply {
            host: Some("0".into()),
            ..Default::default()
        }),
        4,
    )
    .unwrap();
    let admit = |coordinator: &mut crate::Manager<crate::SqliteStore>| {
        coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .admit_selected_on(|_, host| host == "0", |_, _| true)
    };
    assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"].available);
    assert!(
        admit(&mut coordinator).is_none(),
        "runner contact is not pause confirmation"
    );
    let mut attempt = ended_attempt();
    attempt.id.clone_from(&id);
    attempt.host = "0".into();
    attempt.phase = wrq_runner::Phase::Running;
    attempt.outcome = None;
    attempt.frozen = true;
    crate::pool_service::settle_task(
        &mut coordinator,
        &id,
        Ok(RunnerReply {
            attempt: Some(attempt),
            ..Default::default()
        }),
        5,
    )
    .unwrap();
    let share = admit(&mut coordinator)
        .unwrap()
        .admission
        .tests_pool
        .unwrap();
    assert!(share.lent);
    assert_eq!(share.ids, [8, 9]);
}

#[test]
fn pool_lent_launch_and_growth_use_the_placed_host_after_restart() {
    pool_lent_recovery(false);
}

#[test]
fn pool_lent_reopen_protects_the_reclaim_target() {
    pool_lent_recovery(true);
}

fn pool_lent_recovery(change_tests_cpus: bool) {
    use crate::runner_transport::{RunnerClient, RunnerReply, RunnerRequest, MOVE_CPUSET};
    use std::sync::{Arc, Mutex};
    use wrq_core::{HostConfig, JobId};

    #[derive(Default)]
    struct Runner(Mutex<Vec<RunnerRequest>>);
    impl RunnerClient for Runner {
        fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
            self.0.lock().unwrap().push(request.clone());
            Ok(RunnerReply {
                host: request.expected_host.clone(),
                lent_create_settled: true,
                attempt: (request.verb != MOVE_CPUSET).then(|| {
                    let mut attempt = crate::pool_service_tests::ended_attempt();
                    attempt.id = request.id.clone();
                    attempt.host = "0".into();
                    attempt.phase = wrq_runner::Phase::Running;
                    attempt.outcome = None;
                    attempt
                }),
                ..Default::default()
            })
        }
    }

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    let config = HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9,10,11]\ngeneral=[0]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n").unwrap();
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    let open_config = |pool| {
        crate::Manager::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            pool,
            120_000,
        )
    };
    let open = || open_config(pool.clone()).unwrap();
    let mut coordinator = open();
    let model = crate::manager_tests::tla_submission();
    let model_id = model.id.clone();
    crate::fixtures::submit(&mut coordinator, model, 1).unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("fill").unwrap(),
        1,
    )
    .unwrap();
    for _ in 0..2 {
        let placed = coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .admit_selected_on(|_, host| host == "0", |_, _| true)
            .unwrap();
        confirm_fake_start(&mut coordinator, &placed, 1, 1);
    }
    let fake = Arc::new(Runner::default());
    let other = Arc::new(Runner::default());
    let remotes = [
        ("0".into(), fake.clone() as Arc<dyn RunnerClient>),
        ("1".into(), other.clone()),
    ]
    .into();
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("1")
        .unwrap()
        .available = false;
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("lend").unwrap(),
        2,
    )
    .unwrap();
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 3).unwrap();
    crate::pool_service::join(tasks.remove("lend").unwrap()).unwrap();
    {
        let calls = fake.0.lock().unwrap();
        let launch = calls.iter().find(|r| r.verb == "runner-start").unwrap();
        let job = launch.job.as_ref().unwrap();
        assert_eq!(job.direct_lent_launch_cpus.as_deref(), Some(&[10, 11][..]));
        assert_eq!(
            launch
                .admission
                .as_ref()
                .unwrap()
                .tests_pool
                .as_ref()
                .unwrap()
                .ids,
            [10, 11]
        );
    }
    drop(coordinator);
    if change_tests_cpus {
        let mut changed = pool.clone();
        let config = HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9,10,11]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n").unwrap();
        changed.hosts.get_mut("0").unwrap().ledger.reload(config);
        let refusal = open_config(changed)
            .err()
            .expect("cannot replace a possible in-flight reclaim target");
        assert!(format!("{refusal:#}").contains("reclaim target"));
        return;
    }
    let mut coordinator = open();
    let id = JobId::new("lend");
    assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"]
        .ledger
        .starts_on_lent_cpus(&id));
    assert!(coordinator.state.pool.as_ref().unwrap().hosts["1"]
        .ledger
        .running()
        .is_empty());
    crate::pool_service::settle_task(&mut coordinator, "lend", Ok(RunnerReply::default()), 4)
        .unwrap();
    assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"]
        .ledger
        .starts_on_lent_cpus(&id));
    let mut recovery = crate::pool_service::recover_admissions(&coordinator, &remotes).unwrap();
    let reply = crate::pool_service::join(recovery.remove("lend").unwrap());
    crate::pool_service::settle_task(&mut coordinator, "lend", reply, 4).unwrap();
    assert!(!coordinator.state.pool.as_ref().unwrap().hosts["0"]
        .ledger
        .starts_on_lent_cpus(&id));
    let ledger = &mut coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger;
    let mut off = ledger.config().clone();
    off.lend_tla_as_pool = false;
    ledger.reload(off);
    assert!(coordinator.state.freeze(&JobId::new(&model_id), true));
    coordinator.state.jobs.get_mut(&model_id).unwrap().frozen = true;
    coordinator.coverage.insert(
        "0".into(),
        wrq_runner::Coverage {
            instance: "runner-a".into(),
            number: 3,
        },
    );
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 5).unwrap();
    assert!(
        coordinator.state.jobs["lend"].lent_growth_pending.is_none(),
        "pause is not yet confirmed"
    );
    let pause = crate::pool_service::join(tasks.remove(&model_id).unwrap()).unwrap();
    let mut paused = pause.attempt.unwrap();
    assert!(
        !paused.frozen,
        "fake runner withheld the pause acknowledgment"
    );
    crate::pool_service::settle_task(
        &mut coordinator,
        &model_id,
        Ok(RunnerReply {
            attempt: Some(paused.clone()),
            ..Default::default()
        }),
        5,
    )
    .unwrap();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 5).unwrap();
    assert!(coordinator.state.jobs["lend"].lent_growth_pending.is_none());
    for (key, task) in std::mem::take(&mut tasks) {
        let reply = crate::pool_service::join(task);
        if key != model_id {
            crate::pool_service::settle_task(&mut coordinator, &key, reply, 5).unwrap();
        }
    }
    paused.frozen = true;
    crate::pool_service::settle_task(
        &mut coordinator,
        &model_id,
        Ok(RunnerReply {
            attempt: Some(paused),
            ..Default::default()
        }),
        6,
    )
    .unwrap();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 6).unwrap();
    crate::pool_service::settle_task(
        &mut coordinator,
        "^4:lend",
        Err(anyhow::anyhow!("move reply lost")),
        6,
    )
    .unwrap();
    assert!(coordinator.state.jobs["lend"].lent_growth_pending.is_some());
    crate::pool_service::settle_task(
        &mut coordinator,
        "^2:lend",
        Ok(RunnerReply {
            host: Some("0".into()),
            ..Default::default()
        }),
        6,
    )
    .unwrap();
    assert!(coordinator.state.jobs["lend"].lent_move.is_none());
    for (key, task) in tasks {
        let reply = crate::pool_service::join(task);
        crate::pool_service::settle_task(&mut coordinator, &key, reply, 7).unwrap();
    }
    assert_eq!(
        coordinator.state.jobs["lend"]
            .lent_move
            .as_ref()
            .unwrap()
            .cpu_ids,
        [8, 9, 10, 11]
    );
    assert!(other.0.lock().unwrap().is_empty());
}

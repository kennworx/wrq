// Simulate an older CI attempt without confirmed socket placement.
fn legacy_lent_ci(dir: &std::path::Path) -> (Manager<SqliteStore>, JobId) {
    let (mut coordinator, model) = lent(dir, false);
    let config = crate::forgejo_ci_tests::host("http://unused", "/t", "/cfg");
    let ci = crate::forgejo_job::ci_job_request(
        "handle",
        "owner/repo",
        crate::forgejo_job::CiProfile::DEFAULT,
        config.only_forgejo().unwrap(),
    );
    let job = coordinator.state.jobs.get_mut("job-3").unwrap();
    job.ci = Some(ci.unwrap());
    job.forgejo_job_named = true;
    (coordinator, model)
}

// r[verify sched.lending-disable]
#[test]
fn reclaim_moves_admitted_ci_even_after_ci_lending_is_disabled() {
    use crate::forgejo_ci::FORGET_AFTER_MS;
    use crate::forgejo_ci_tests::{host, waiting};
    use crate::forgejo_job::ci_job_id;

    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut config =
        wrq_core::HostConfig::parse(&format!("lend_ci_as_pool=true\n{CONFIG}")).unwrap();
    config.forges = host("http://unused", "/t", "/cfg").forges;
    coordinator.state.ledger.reload(config.clone());
    assert!(coordinator.state.ledger.admit_next().is_some());
    coordinator
        .place_ci_jobs(&waiting(&["borrower"]), 5, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("borrower");
    let borrower = coordinator.state.ledger.admit_next().unwrap();
    assert_eq!(borrower.id, JobId::new(&id));
    assert!(borrower.tests_pool.as_ref().unwrap().lent);
    let mut launch = borrower.clone();
    lend_reclaim::stage_start(&mut coordinator, &mut launch);
    started(&mut coordinator, &id, &borrower);
    assert!(
        coordinator.state.jobs[&id]
            .admitted
            .as_ref()
            .unwrap()
            .pool_lent
    );
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.admitted.as_mut().unwrap().pool_lent = false; // record saved by an older runner
    assert!(coordinator.state.restore_pool_allocations());
    assert!(
        coordinator.state.jobs[&id]
            .admitted
            .as_ref()
            .unwrap()
            .pool_lent
    );
    let placement = |coordinator: &Manager<SqliteStore>| {
        let job = &coordinator.state.jobs[&id];
        crate::http_views::job(&coordinator.state, job, "fixture", true).unwrap()["lent_placement"]
            .clone()
    };
    assert_eq!(placement(&coordinator), "pending");
    let engine_path = dir.path().join("engine.sock");
    let engine = wrq_runner::test_http::Server::http_unix(&engine_path).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("runner"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let attempt_id = coordinator.state.jobs[&id].attempt_id();
    let launch_ids = &launch.tests_pool.as_ref().unwrap().ids;
    assert_eq!(launch_ids, &[0, 1]);
    runner
        .start_container_api_proxy(&attempt_id, &engine_path, launch_ids)
        .unwrap();
    // Simulate a task created by the filtering socket, with no Forgejo discovery labels.
    let owner = format!("wrq.ci.task-owner={}/{attempt_id}", runner.instance());
    let task = fake.docker(&["create", "--label", &owner, "alpine:3.20", "sleep", "600"]);
    assert_eq!(task.code, 0);
    let task = task.text();
    let task = task.trim();
    fake.set_restart_policy(
        task,
        serde_json::json!({"Name":"no", "MaximumRetryCount":0}),
    );
    assert_eq!(
        fake.docker(&["update", "--cpuset-cpus", "0,1", task]).code,
        0
    );
    let task_cpuset = || {
        let reply = fake.docker(&["inspect", task]);
        assert_eq!(reply.code, 0);
        let value: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
        value[0]["HostConfig"]["CpusetCpus"]
            .as_str()
            .unwrap()
            .to_owned()
    };

    assert_eq!(task_cpuset(), "0,1");
    std::thread::scope(|scope| {
        scope.spawn(|| apply_ci_engine_update(&engine, &fake, task));
        grow(&mut coordinator, &mut |job, set| {
            lend_reclaim::move_job(&runner, job, set, true)
        });
    });
    assert_eq!(task_cpuset(), "8,9,10,11");
    assert_eq!(placement(&coordinator), "lent");
    let mut legacy = coordinator.state.jobs[&id].clone();
    legacy.lent_move = None;
    assert_eq!(
        legacy.lent_placement(&coordinator.state.ledger),
        Some("unknown")
    );

    coordinator
        .place_ci_jobs(&waiting(&["next"]), 6, FORGET_AFTER_MS)
        .unwrap();
    let next = JobId::new(ci_job_id("next"));
    config.lend_ci_as_pool = false;
    coordinator.state.ledger.reload(config);
    let mut without_borrower = coordinator.state.ledger.clone();
    assert!(without_borrower.finish(&borrower.id));
    assert!(without_borrower.admit_matching(|id| id == &next).is_none());

    let model = crate::manager_tests::tla_submission();
    let model_id = JobId::new(&model.id);
    crate::fixtures::submit(&mut coordinator, model, 7).unwrap();
    assert!(coordinator
        .state
        .ledger
        .clone()
        .admit_matching(|id| id == &model_id)
        .is_none());
    coordinator.save_when_due(true, 7).unwrap();
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut |_, _| {
        anyhow::bail!("CI move deferred")
    })
    .is_none());
    assert_eq!(task_cpuset(), "8,9,10,11");
    assert_eq!(placement(&coordinator), "unknown");
    let published = coordinator.state.jobs[&id].clone();
    let ledger = coordinator.state.ledger.clone();
    let mut recovered = None;
    let admission = std::thread::scope(|scope| {
        scope.spawn(|| apply_ci_engine_update(&engine, &fake, task));
        lend_reclaim::reclaim(&mut coordinator, &mut |job, set| {
            assert_eq!(job.id, id);
            assert_eq!(published.lent_placement(&ledger), Some("unknown"));
            lend_reclaim::move_job(&runner, job, set, false)?;
            // The engine has moved the task, but the saved job still holds the loan
            // and its last confirmed move names TLA CPUs.
            assert_eq!(task_cpuset(), "0,1");
            let restarted = Manager::open(
                SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
                dir.path().into(),
                ledger.config().clone(),
                120_000,
            )
            .unwrap();
            assert!(
                restarted.state.jobs[&id]
                    .admitted
                    .as_ref()
                    .unwrap()
                    .pool_lent
            );
            assert_eq!(
                restarted.state.jobs[&id]
                    .lent_move
                    .as_ref()
                    .unwrap()
                    .cpu_ids,
                [8, 9, 10, 11]
            );
            assert_eq!(placement(&restarted), "unknown");
            recovered = Some(restarted);
            Ok(())
        })
    });
    assert_eq!(admission.unwrap().id, model_id);
    let job = &coordinator.state.jobs[&id];
    assert!(!job.admitted.as_ref().unwrap().pool_lent);
    let view = crate::http_views::job(&coordinator.state, job, "fixture", true).unwrap();
    assert!(view.get("pool_lent").is_none());
    assert_eq!(view["lent_move"]["cpu_ids"], serde_json::json!([0, 1]));
    assert!(view["lent_move"]["at_ms"].as_u64().unwrap() > 0);
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut unused).is_none());
    assert!(!grow(&mut coordinator, &mut unused));
    // Exercise the restart path separately, without the in-memory reclaim result.
    drop(coordinator);
    let mut recovered = recovered.unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| apply_ci_engine_update(&engine, &fake, task));
        grow(&mut recovered, &mut |job, set| {
            lend_reclaim::move_job(&runner, job, set, true)
        });
    });
    assert_eq!(task_cpuset(), "8,9,10,11");
    assert_eq!(placement(&recovered), "lent");
    assert_eq!(fake.docker(&["rm", "--force", task]).code, 0);
}

// Apply the real socket request to Fake Docker's inspectable container state.
fn apply_ci_engine_update(
    engine: &wrq_runner::test_http::Server,
    fake: &wrq_runner::MockEngine,
    task: &str,
) {
    let mut request = engine
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap()
        .expect("runner did not send the task cpuset update");
    assert_eq!(request.method(), &wrq_runner::test_http::Method::Post);
    assert_eq!(request.url(), format!("/containers/{task}/update"));
    let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
    let cpuset = body["CpusetCpus"].as_str().unwrap();
    assert_eq!(
        fake.docker(&["update", "--cpuset-cpus", cpuset, task]).code,
        0
    );
    request
        .respond(wrq_runner::test_http::Response::from_string("{}"))
        .unwrap();
}

#[test]
fn reclaim_does_not_move_a_legacy_ci_job_off_its_reserved_ids() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = legacy_lent_ci(dir.path());
    let runner = wrq_runner::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    assert!(lend_reclaim::reclaim(&mut coordinator, &mut |job, set| {
        lend_reclaim::move_job(&runner, job, set, false)
    })
    .is_none());
    let reason = coordinator.state.ledger.waiting_reason(&model).unwrap();
    assert!(reason.contains("legacy CI admission"), "{reason}");
    assert!(fake.calls().is_empty());
}

#[test]
fn reclaim_still_applies_after_the_switch_is_turned_off() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = lent(dir.path(), false);
    let mut config = coordinator.state.ledger.config().clone();
    config.lend_tla_as_pool = false;
    coordinator.state.ledger.reload(config);
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(host["lent_pool"]["jobs"][0]["id"], "job-3");
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-4").unwrap(),
        3000,
    )
    .unwrap();
    // No new borrower goes onto TLA ids, but the running one still moves for the model job.
    assert!(coordinator.state.ledger.clone().admit_next().is_none());
    let admission = lend_reclaim::reclaim(&mut coordinator, &mut |_, _| Ok(())).unwrap();
    assert_eq!(admission.id, model);
}

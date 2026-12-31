#[test]
fn replacement_contact_invalidates_model_capability_until_fresh_info() {
    let mut rig = Rig::lending(None);
    let submission = crate::manager_tests::tla_submission();
    let id = submission.id.clone();
    rig.submit(submission);
    let reply = |instance: &str, model_dispatch_fence| RunnerReply {
        host: Some("0".into()),
        instance: Some(instance.into()),
        model_dispatch_fence,
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", Ok(reply("old", true)), 1)
        .unwrap();
    rig.coordinator.contact_tick(151_000).unwrap();
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "$0",
        Ok(reply("replacement", false)),
        151_001,
    )
    .unwrap();
    // The old info can finish after the replacement's retain, even on the same tick.
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", Ok(reply("old", false)), 151_001)
        .unwrap();
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 151_001).unwrap();
    assert_eq!(rig.job(&id).phase, Phase::Queued);
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "@0",
        Ok(reply("replacement", true)),
        151_002,
    )
    .unwrap();
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 151_002).unwrap();
    assert_eq!(
        rig.job(&id).model_dispatch_instance.as_deref(),
        Some("replacement")
    );
    rig.settle(151_003);
}

#[test]
fn replacement_refusal_releases_only_the_live_model_dispatch() {
    replacement_refusal(false, None);
}

#[test]
fn legacy_replacement_refusal_releases_hold_without_changing_host_lost_outcome() {
    replacement_refusal(true, Some("legacy"));
}

#[test]
fn same_instance_legacy_refusal_releases_live_model_dispatch() {
    replacement_refusal(false, Some("old"));
}

fn replacement_refusal(expire: bool, legacy_instance: Option<&str>) {
    let legacy_instance = legacy_instance.map(str::to_owned);
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::open(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig {
            host: "0".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let mut rig = Rig::lending(None);
    let submission = crate::manager_tests::tla_submission();
    let id = submission.id.clone();
    rig.submit(submission);
    let info = RunnerReply {
        host: Some("0".into()),
        instance: Some("old".into()),
        model_dispatch_fence: true,
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut rig.coordinator, "@0", Ok(info), 1).unwrap();
    let replacement = Scripted(Box::new(move |request| {
        assert_eq!(request.verb, crate::runner_transport::MODEL_START);
        let reply = if let Some(instance) = &legacy_instance {
            RunnerReply {
                host: Some("0".into()),
                instance: Some(instance.clone()),
                error: Some("unknown runner verb runner-model-start".into()),
                ..Default::default()
            }
        } else {
            crate::runner_service_tests::respond_to(root.path(), &runner, request)
        };
        crate::runner_transport::runner_result(&request.verb, reply)
    }));
    rig.remotes.insert("0".into(), Arc::new(replacement));
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 2).unwrap();
    assert!(rig.tasks.contains_key(&id));
    if expire {
        rig.coordinator.contact_tick(631_001).unwrap();
        assert!(rig.job(&id).host_lost_cpu_hold);
        rig.settle(631_002);
        assert_eq!(rig.job(&id).contact, JobContact::HostLost);
        assert_eq!(rig.job(&id).ended_ms, Some(631_001));
    } else {
        rig.settle(3);
    }
    assert_eq!(rig.job(&id).phase, Phase::Ended);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
}

#[test]
fn pool_host_loss_blocks_exclusive_tla_reuse_on_reconnect() {
    let mut rig = Rig::new(&["linux/amd64"]);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[container]\nmay_borrow_tla=true\nborrow_tla_max_cpus=1").unwrap();
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .reload(config);
    rig.submit(container("fill"));
    rig.step(1);
    rig.submit(container("borrower"));
    rig.step(2);
    assert_eq!(rig.job("borrower").cpu_ids, [0]);
    rig.silence("0");
    rig.step(631_000);
    rig.answer("0");
    rig.ended.lock().unwrap().insert("fill".into());
    rig.step(631_500);
    rig.submit(container("replacement-fill"));
    rig.step(632_000);
    let replacement = rig.job("replacement-fill");
    assert_eq!(replacement.phase, Phase::Running);
    assert_eq!(replacement.admitted.as_ref().unwrap().pool_size, Some(1));
    rig.submit(container("replacement-borrower"));
    rig.step(633_000);
    assert_eq!(rig.job("replacement-borrower").phase, Phase::Queued);
    prove_fenced_non_start(&mut rig);
    rig.step(637_000);
    assert_eq!(rig.job("replacement-borrower").cpu_ids, [0]);
}

fn prove_fenced_non_start(rig: &mut Rig) {
    // Inject a journaled binding and the replies to its release, independently of the fake's
    // observation stream. The runner-side test exercises how the epoch produces this proof.
    let root = rig.root.path();
    crate::image_fence::record(
        &root.join("pool-image-intake.json"),
        &serde_json::json!({
            "borrower": {"epochs": {"0": "epoch"}}
        }),
    )
    .unwrap();
    let fence = &mut rig.coordinator.pool_fence;
    *fence = crate::pool_image_fence::PoolFence::load(root).unwrap();
    let key = crate::pool_image_fence::RELEASE_TASK;
    let start = wrq_runner::clock::std_instant();
    for (index, (host, not_accepted)) in [("1", true), ("0", false), ("0", true)]
        .into_iter()
        .enumerate()
    {
        let now = 634_000 + 1_000 * index as u64;
        rig.coordinator.pool_fence.release(
            &rig.coordinator.state.jobs,
            &rig.remotes,
            &mut rig.tasks,
            start + std::time::Duration::from_secs(index as u64),
        );
        let _ = rig.tasks.remove(key).unwrap().join().unwrap();
        let reply = RunnerReply {
            host: Some(host.into()),
            not_accepted,
            ..Default::default()
        };
        crate::pool_service::settle_task(&mut rig.coordinator, key, Ok(reply), now).unwrap();
        assert_eq!(rig.job("borrower").host_lost_cpu_hold, index < 2);
        assert_eq!(
            rig.coordinator.pool_fence.token("borrower", "0").is_some(),
            index < 2
        );
    }
}

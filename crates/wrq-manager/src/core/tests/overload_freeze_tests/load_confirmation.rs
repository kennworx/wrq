// r[verify sched.freeze-opt-in]
#[test]
fn load_freeze_requires_opt_in() {
    for ready in [None, Some("older"), Some("job-1")] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut c = make_pool(dir.path(), 8, &[("job-1", 1), ("older", 8), ("newest", 1)]);
        if let Some(id) = ready {
            c.state.jobs.get_mut(id).unwrap().job_file += "\nfreeze=true\n";
        }
        fixtures::submit(
            &mut c,
            fixtures::container_submission("waiting").unwrap(),
            6000,
        )
        .unwrap();
        set_load(&mut c.state.ledger, 95.0, 6000);
        assert_eq!(refresh(&mut c, 6000), ready.is_some());
        for id in ["job-1", "older", "newest"] {
            let job = &c.state.jobs[id];
            assert_eq!(job.frozen, ready == Some(id), "{id}");
            let view = crate::http_views::job(&c.state, job, "local", true).unwrap();
            assert_eq!(
                view["freeze_ready"].as_bool(),
                (ready == Some(id)).then_some(true)
            );
        }
        if ready.is_none() {
            let reason = c
                .state
                .ledger
                .waiting_reason(&JobId::new("waiting"))
                .unwrap();
            assert!(
                reason.contains("pool saturated, no freeze-ready job"),
                "{reason}"
            );
            let numbers = c
                .state
                .ledger
                .waiting_numbers(&JobId::new("waiting"), &[])
                .unwrap();
            let why = wrq_core::waiting_sentence(&numbers);
            assert!(why.contains("pool saturated, no freeze-ready job"), "{why}");
            assert!(c.state.ledger.admit_next().is_none());
            set_load(&mut c.state.ledger, 5.0, 7000);
            refresh(&mut c, 7000);
            assert!(!c
                .state
                .ledger
                .waiting_reason(&JobId::new("waiting"))
                .unwrap_or_default()
                .contains("no freeze-ready job"));
        }
    }
}

// r[verify sched.load-confirm]
#[test]
fn load_freeze_waits_for_a_new_sample_and_resumes_at_threshold() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let c = running_pool(dir.path());
    let config = c.state.ledger.config().clone();
    check_thresholds(c, config);
}

// r[verify sched.load-confirm]
#[test]
fn load_freeze_uses_the_owning_pool_host_and_waits_for_confirmation() {
    use crate::pool_service::{poll_request, settle_task};
    use crate::runner_transport::{RunnerReply, LOAD_FREEZE, LOAD_THAW};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = running_pool(dir.path());
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    pool.hosts.get_mut("1").unwrap().ledger = c.state.ledger.clone();
    let peer = pool.hosts.get_mut("0").unwrap();
    peer.ledger = c.state.ledger.clone();
    set_load(&mut peer.ledger, 5.0, 6000);
    // The peer has the same job shapes and CPU IDs, but independent jobs and load.
    for id in ["job-1", "older", "newest"] {
        peer.ledger.finish(&JobId::new(id));
        set_runner(c.state.jobs.get_mut(id).unwrap(), "1");
    }
    c.state.pool = Some(pool);
    let prior = Instant::now();
    let load = |pct, age| RunnerReply {
        host: Some("1".into()),
        cpu_loads: (0..8).map(|id| (id, [pct, pct])).collect(),
        cpu_load_age: Some(Duration::from_millis(age)),
        cpu_load_requested: Some(prior),
        ..Default::default()
    };
    settle_task(&mut c, "%load:1", Ok(load(95.0, 6_000)), 6000).unwrap();
    assert!(
        !refresh(&mut c, 6000),
        "expired load cannot trigger a freeze"
    );
    settle_task(&mut c, "%load:1", Ok(load(95.0, 5)), 6100).unwrap();
    assert!(refresh(&mut c, 6100));
    let request = poll_request(&c, &c.state.jobs["newest"]).unwrap();
    assert_eq!(request.verb, LOAD_FREEZE);
    assert_eq!(request.expected_host.as_deref(), Some("1"));
    assert_eq!(request.freeze_revision, Some(0));
    settle_task(&mut c, "newest", Err(anyhow::anyhow!("reply lost")), 6200).unwrap();
    settle_task(&mut c, "%load:1", Ok(load(96.0, 0)), 6300).unwrap();
    assert!(!refresh(&mut c, 6300));
    assert_eq!(
        c.state.pool.as_ref().unwrap().hosts["1"].ledger.freezes(),
        0
    );
    assert!(!c.state.jobs["older"].frozen);

    let reply = |frozen, revision| {
        let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
        attempt.host = "1".into();
        attempt.frozen = frozen;
        attempt.overload_freeze.control_revision = Some(revision);
        RunnerReply {
            host: Some("1".into()),
            instance: Some("owner".into()),
            attempt: Some(attempt),
            ..Default::default()
        }
    };
    let wrong_host = RunnerReply {
        host: Some("0".into()),
        ..reply(true, 1)
    };
    settle_task(&mut c, "newest", Ok(wrong_host), 6350).unwrap();
    assert!(!refresh(&mut c, 6350));
    settle_task(&mut c, "newest", Ok(reply(true, 1)), 6400).unwrap();
    assert!(refresh(&mut c, 6400));
    // Delivered after the acknowledgement, but sampled before it.
    settle_task(&mut c, "%load:1", Ok(load(25.0, 0)), 6500).unwrap();
    assert!(!refresh(&mut c, 6500));
    assert!(c.state.jobs["newest"].frozen);
    let fresh = RunnerReply {
        cpu_load_requested: Some(Instant::now()),
        ..load(25.0, 0)
    };
    settle_task(&mut c, "%load:1", Ok(fresh), 7000).unwrap();
    assert!(refresh(&mut c, 7000));
    let request = poll_request(&c, &c.state.jobs["newest"]).unwrap();
    assert_eq!(request.verb, LOAD_THAW);
    assert_eq!(request.freeze_revision, Some(1));
    let id = JobId::new("newest");
    assert!(c.state.pool.as_ref().unwrap().hosts["1"]
        .ledger
        .is_frozen(&id));
    settle_task(&mut c, "newest", Ok(reply(false, 2)), 7200).unwrap();
    assert!(refresh(&mut c, 7200));
    let pool = c.state.pool.as_ref().unwrap();
    assert!(!pool.hosts["1"].ledger.is_frozen(&id));
    assert_eq!(pool.hosts["1"].ledger.freezes(), 1);
    assert_eq!(pool.hosts["0"].ledger.freezes(), 0);
}

#[test]
fn pool_load_freeze_withdrawal_requires_an_explicit_ack() {
    use crate::pool_service::{poll_request, settle_task};
    use crate::runner_transport::{RunnerReply, LOAD_THAW};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = running_pool(dir.path());
    let id = JobId::new("newest");
    c.state
        .ledger
        .freeze_by_load(&id, 95.0, Some("owner".into()), 1_000);
    let mut config = c.state.ledger.config().clone();
    config.admit_by_load.enabled = false;
    c.state.ledger.reload(config);
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    pool.hosts.get_mut("0").unwrap().ledger = c.state.ledger.clone();
    for job in c.state.jobs.values_mut() {
        job.host = Some("0".into());
    }
    c.state.pool = Some(pool);
    assert!(refresh(&mut c, 6000));
    let request = poll_request(&c, &c.state.jobs["newest"]).unwrap();
    assert_eq!(request.verb, LOAD_THAW);
    let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
    attempt.host = "0".into();
    for ack in [false, true] {
        let reply = RunnerReply {
            host: Some("0".into()),
            instance: Some("owner".into()),
            attempt: Some(attempt.clone()),
            unfreeze_ack: ack,
            ..Default::default()
        };
        // unfreeze_ack travels with the reply, not the persisted attempt snapshot.
        let wire = serde_json::to_vec(&reply).unwrap();
        settle_task(
            &mut c,
            "newest",
            Ok(serde_json::from_slice(&wire).unwrap()),
            6100,
        )
        .unwrap();
        assert_eq!(
            c.state.pool.as_ref().unwrap().hosts["0"]
                .ledger
                .is_frozen(&id),
            !ack
        );
    }
}

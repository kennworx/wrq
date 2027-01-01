// r[verify cluster.placement-report]
#[test]
fn sealed_pool_attempt_reports_cleanup_without_settling() {
    use crate::runner_service_tests::placement_wire_call;

    let _fake = wrq_runner::MockEngine::install();
    let mut rig = Rig::new(&["linux/amd64"]);
    let runner = wrq_runner::Runner::open(
        rig.root.path().join("attempts"),
        wrq_runner::RunnerConfig {
            host: "0".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let now = crate::service::now();
    let peer = Arc::new(Peer(Mutex::new(PeerState {
        instance: Some(runner.instance().into()),
        ready: true,
        timeout_ms: 300_000,
        journal: Some(rig.root.path().join("state.sqlite")),
        stop_ms: Some(now),
        ..Default::default()
    })));
    rig.remotes.insert("0".into(), peer);
    rig.submit(container("job"));
    rig.step(now);
    let grant = rig
        .job("job")
        .placement_lease
        .as_ref()
        .unwrap()
        .grant
        .clone();
    // Pretend the execution acknowledgement was lost: the display must not recreate it.
    rig.coordinator
        .state
        .jobs
        .get_mut("job")
        .unwrap()
        .placement_lease
        .as_mut()
        .unwrap()
        .acknowledged = 0;
    let expiry = rig.root.path().join("placement-expiry");
    std::fs::create_dir(&expiry).unwrap();
    let lease = wrq_runner::Runner::write_placement_lease_fixture(
        &expiry,
        "job",
        "0",
        runner.instance(),
        "/engine",
        grant.deadline_ms,
    )
    .unwrap();
    rusqlite::Connection::open(lease)
        .unwrap()
        .execute(
            "UPDATE placement_lease SET sealed=1, settlement_stop_ms=?1",
            [now.cast_signed()],
        )
        .unwrap();
    let mut ended = crate::pool_service_tests::ended_attempt();
    ended.id = "job".into();
    ended.host = "0".into();
    ended.cleaned = false;
    crate::pool_service::cache(rig.root.path(), &ended, false).unwrap();
    let wire = |verb| {
        placement_wire_call(
            rig.root.path(),
            &runner,
            verb,
            serde_json::json!({"id":"job"}),
        )
    };
    let reply = wire("runner-poll");
    assert!(reply["error"].is_null(), "{reply}");
    assert!(reply["attempt"].is_null(), "{reply}");
    assert_eq!(reply["safe_to_release"], false);
    for (field, value) in [
        ("instance", "other".into()),
        ("placement_cleaning_up", "other-attempt".into()),
        (
            "placement_stopped_at",
            serde_json::json!(wrq_core::UnixMillis::from_millis(grant.deadline_ms)
                .to_utc_text()
                .unwrap()),
        ),
    ] {
        let mut wrong = reply.clone();
        wrong[field] = value;
        crate::pool_service::settle_task(
            &mut rig.coordinator,
            "job",
            Ok(serde_json::from_value(wrong).unwrap()),
            now + 1,
        )
        .unwrap();
        assert!(!rig.job("job").cleaning_up, "accepted wrong {field}");
    }
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "job",
        Ok(serde_json::from_value(reply).unwrap()),
        now + 1,
    )
    .unwrap();
    let job = rig.job("job");
    assert_eq!(job.reported_phase(), Phase::Stopping);
    assert!(job.cleaning_up);
    assert!(job.outcome.is_none());
    assert_eq!(job.placement_lease.as_ref().unwrap().acknowledged, 0);
    assert_eq!(rig.pool().hosts["0"].ledger.running().len(), 1);
    ended.cleaned = true;
    crate::pool_service::cache(rig.root.path(), &ended, false).unwrap();
    let reply = placement_wire_call(
        rig.root.path(),
        &runner,
        "runner-poll",
        serde_json::json!({"id":"job"}),
    );
    crate::pool_service::settle_task(
        &mut rig.coordinator,
        "job",
        Ok(serde_json::from_value(reply).unwrap()),
        now + 2,
    )
    .unwrap();
    assert_eq!(rig.job("job").phase, Phase::Ended);
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
}

// r[verify cluster.placement-report]
#[test]
fn expired_or_mismatched_placement_reports_do_not_settle() {
    let (mut rig, peer) = rig(Some("runner"), true);
    rig.step(0);
    {
        let mut peer = peer.0.lock().unwrap();
        peer.instance = Some("other".into());
        peer.ended = true;
    }
    let wrong = peer.call(&RunnerRequest::new("runner-poll", "job"));
    crate::pool_service::settle_task(&mut rig.coordinator, "job", wrong, 1).unwrap();
    assert_eq!(rig.job("job").phase, Phase::Running);
    {
        let mut state = peer.0.lock().unwrap();
        state.instance = Some("runner".into());
        state.deadline = Some(60_001);
    }
    rig.step(2);
    assert_eq!(rig.job("job").phase, Phase::Running);
    {
        let mut peer = peer.0.lock().unwrap();
        peer.deadline = Some(60_000);
        peer.stop_ms = None;
    }
    rig.step(3);
    assert_eq!(rig.job("job").phase, Phase::Running, "no verified stop");
    peer.0.lock().unwrap().stop_ms = Some(60_000);
    rig.step(60_000);
    assert_eq!(
        rig.job("job").phase,
        Phase::Running,
        "stop not proven before expiry"
    );
    peer.0.lock().unwrap().stop_ms = Some(1_000);
    rig.step(71_000);
    assert_eq!(
        rig.job("job").phase,
        Phase::Running,
        "settlement report outside skew fence"
    );
    rig.step(76_001);
    assert_eq!(rig.job("job").phase, Phase::Running, "settlement expired");
    peer.0.lock().unwrap().ended = false;
    rig.step(150_000);
    assert_eq!(rig.job("job").contact, JobContact::HostLost);
    assert!(
        !rig.pool().hosts["0"].available,
        "shared capacity still held"
    );
}

#[test]
fn settled_placement_relays_logs_and_refreshes_retention_after_grant_expiry() {
    let (mut rig, peer) = rig(Some("runner"), true);
    rig.step(0);
    peer.0.lock().unwrap().ended = true;
    rig.step(1);
    assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
    peer.logs_checked(rig.job("job"), 0).unwrap();
    peer.0.lock().unwrap().history_expired = true;
    rig.step(60_001);
    assert!(wrq_runner::expired::contains(&rig.root.path().join("attempts"), "job").unwrap());
    assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
    let peer = peer.0.lock().unwrap();
    for verb in ["runner-logs", "runner-recover"] {
        assert!(peer
            .calls
            .iter()
            .any(|request| request.verb == verb && request.settled_history));
    }
}

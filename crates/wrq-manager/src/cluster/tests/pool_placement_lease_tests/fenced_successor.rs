struct InventoryOnly;
impl RunnerClient for InventoryOnly {
    fn call(&self, request: &RunnerRequest) -> Result<RunnerReply> {
        assert!(matches!(
            request.verb.as_str(),
            "runner-info" | "runner-retain"
        ));
        Ok(RunnerReply {
            host: Some("1".into()),
            instance: Some("upgraded".into()),
            placement_lease: true,
            placement_settlement: true,
            placement_prepare_launch: true,
            placement_successors: true,
            ..Default::default()
        })
    }
}

// r[verify cluster.placement-successor]
// r[verify cluster.placement-successor-runner]
#[test]
fn opted_in_fenced_loss_requeues_with_a_new_attempt_identity() {
    let mut submission = container("job");
    submission.rerun_on_loss = true;
    let (mut rig, peer) = lease_rig(Some("runner"), true, submission);
    rig.step(0);
    let before = rig.job("job").attempt_id();
    let old_report = peer
        .call(&RunnerRequest::new("runner-poll", &before))
        .unwrap();
    peer.0.lock().unwrap().silent = true;
    rig.step(149_999);
    assert_eq!(rig.job("job").phase, Phase::Running);
    rig.step(150_000);
    assert_eq!(rig.job("job").phase, Phase::Queued);
    assert_ne!(rig.job("job").attempt_id(), before);
    let successor = rig.job("job").attempt_id();
    rig.step(150_001);
    assert_eq!(rig.job("job").attempt_id(), successor);
    restart(&mut rig, 150_002);
    assert_eq!(rig.job("job").attempt_id(), successor);
    assert!(rig.pool().has_retired_placement("0"));

    // This runner can fence initial attempts, but predates successor support.
    {
        let mut state = peer.0.lock().unwrap();
        state.silent = false;
        state.ended = true;
        state.missing_successors = true;
    }
    rig.step(150_003);
    assert!(!rig.pool().has_retired_placement("0"));
    assert!(rig.pool().hosts["0"].available);
    assert_eq!(rig.job("job").phase, Phase::Queued);
    let waiting = rig.coordinator.client_waiting(150_003);
    let reason = "waiting for a runner that supports fenced successors";
    assert_eq!(waiting["job"][0].full, reason);
    assert_eq!(waiting["job"][0].short, reason);
    assert!(waiting["job"][0].numbers.is_none());
    assert_eq!(
        rig.coordinator
            .state
            .queued_reason(rig.job("job"))
            .as_deref(),
        Some(reason)
    );
    assert!(peer
        .0
        .lock()
        .unwrap()
        .calls
        .iter()
        .all(|call| call.id != successor));

    // A second runner advertises successor support but its host refuses this job.
    let mut host = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"])
        .hosts
        .remove("1")
        .unwrap();
    host.accept = Some(wrq_core::PoolAccept {
        jobs: Some(vec!["other-job".into()]),
        ..Default::default()
    });
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .insert("1".into(), host);
    rig.remotes.insert("1".into(), Arc::new(InventoryOnly));
    rig.step(150_004);
    assert!(rig.pool().hosts["1"].available);
    assert!(rig.coordinator.lease_runners["1"].1);
    let id = wrq_core::JobId::new("job");
    assert_eq!(
        rig.pool().waiting_reason("1", &id).as_deref(),
        Some("not accepted by accept.jobs")
    );
    assert_eq!(
        rig.coordinator.client_waiting(150_004)["job"][0].full,
        reason
    );

    peer.0.lock().unwrap().missing_successors = false;
    rig.step(150_005);
    assert_eq!(rig.job("job").phase, Phase::Running);
    assert!(!rig.coordinator.client_waiting(150_005).contains_key("job"));
    assert!(rig.job("job").attempt.is_some());
    crate::pool_service::settle_task(&mut rig.coordinator, "job", Ok(old_report), 150_006).unwrap();
    assert_eq!(rig.job("job").attempt_id(), successor);
    assert!(rig.job("job").fault.is_none());
    assert!(rig.job("job").outcome.is_none());
}

// r[verify cluster.placement-loss-limit]
#[test]
fn opted_in_fenced_placement_stops_on_its_third_loss() {
    let mut submission = container("job");
    submission.rerun_on_loss = true;
    let (mut rig, peer) = lease_rig(Some("runner"), true, submission);
    rig.step(0);
    for (number, expires) in [(0, 150_000), (1, 300_001), (2, 450_002)] {
        assert_eq!(rig.job("job").attempt_number, number);
        let attempt = rig.job("job").attempt_id();
        // Seal a settlement but lose contact before the cleaned report reaches the coordinator.
        {
            let mut state = peer.0.lock().unwrap();
            state.ended = true;
            state.stop_ms = Some(expires - 91_000);
        }
        let old_report = peer
            .call(&RunnerRequest::new("runner-poll", &attempt))
            .unwrap();
        assert!(old_report.placement_stop_ms.is_some());
        peer.0.lock().unwrap().silent = true;
        rig.step(expires);
        if number == 2 {
            assert_eq!(rig.job("job").phase, Phase::Ended);
            assert!(
                matches!(&rig.job("job").outcome, Some(Outcome::Error(reason)) if reason.contains("lost 3 times"))
            );
        } else {
            assert_eq!(rig.job("job").phase, Phase::Queued);
            let mut state = peer.0.lock().unwrap();
            state.silent = false;
            state.ended = true;
            drop(state);
            rig.step(expires + 1);
        }
        crate::pool_service::settle_task(&mut rig.coordinator, "job", Ok(old_report), expires + 1)
            .unwrap();
        assert_eq!(rig.job("job").attempt_number, (number + 1).min(2));
    }
}

// r[verify cluster.placement-lease]
// r[verify cluster.placement-successor]
#[test]
fn opted_in_abandoned_preparation_requeues_without_authorizing_the_old_attempt() {
    let mut submission = container("job");
    submission.rerun_on_loss = true;
    let (mut rig, peer) = lease_rig(Some("runner"), true, submission);
    peer.0.lock().unwrap().drop_prepare_reply = true;
    rig.step(0);
    peer.0.lock().unwrap().silent = true;
    rig.step(1_205_000);
    assert_eq!(rig.job("job").phase, Phase::Queued);
    peer.0.lock().unwrap().silent = false;
    rig.step(1_205_001);
    let calls = &peer.0.lock().unwrap().calls;
    assert!(calls
        .iter()
        .any(|call| call.id == "job-1" && call.verb == PLACEMENT_PREPARE));
    assert!(calls
        .iter()
        .all(|call| call.id != "job" || call.verb != PLACEMENT_LAUNCH));
}

// r[verify cluster.placement-lease]
// r[verify cluster.placement-cleanup]
// r[verify cluster.placement-renewal]
#[test]
fn expired_placement_uses_last_issued_grant_and_holds_cpus_until_cleanup() {
    let (mut rig, peer) = rig(Some("runner"), true);
    rig.step(0);
    peer.0.lock().unwrap().drop_renewal = true;
    rig.step(15_000);
    peer.0.lock().unwrap().silent = true;
    for now in [150_000, 164_999] {
        rig.step(now);
        assert_eq!(rig.job("job").phase, Phase::Running);
    }
    rig.step(165_000);
    assert_eq!(rig.job("job").contact, JobContact::HostLost);
    assert!(rig.job("job").host_lost_cpu_hold);
    peer.0.lock().unwrap().silent = false;
    rig.step(165_001);
    assert!(rig.job("job").host_lost_cpu_hold);
    peer.0.lock().unwrap().ended = true;
    rig.step(165_002);
    assert!(!rig.job("job").host_lost_cpu_hold);
    assert!(
        matches!(&rig.job("job").outcome, Some(Outcome::Error(reason)) if reason.starts_with("host lost"))
    );
}

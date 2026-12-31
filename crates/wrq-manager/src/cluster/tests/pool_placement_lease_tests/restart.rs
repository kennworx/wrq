#[test]
fn placement_cancel_after_undelivered_launch_keeps_cancellation() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().drop_launch_request = true;
    rig.step(1);
    assert!(rig.job("job").placement_lease.is_some());
    assert!(peer.0.lock().unwrap().deadline.is_none());
    assert!(rig.coordinator.cancel("job", 2).unwrap());
    peer.0.lock().unwrap().instance = Some("replacement".into());
    rig.step(2);
    assert_eq!(
        rig.job("job").phase,
        Phase::Stopping,
        "wrong runner cannot settle"
    );
    peer.0.lock().unwrap().instance = Some("runner".into());
    rig.step(3);
    assert_eq!(rig.job("job").outcome, Some(Outcome::Cancelled));
    assert!(rig.pool().hosts["0"].ledger.running().is_empty());
    assert!(peer
        .0
        .lock()
        .unwrap()
        .calls
        .iter()
        .all(|call| call.verb != PLACEMENT_LAUNCH));
}

// r[verify cluster.placement-launch]
#[test]
fn placement_restart_recovers_the_issued_but_undelivered_grant() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().drop_launch_request = true;
    rig.step(1);
    let deadline = rig
        .job("job")
        .placement_lease
        .as_ref()
        .unwrap()
        .grant
        .deadline_ms;
    assert_eq!(deadline, 60_001);
    assert!(peer.0.lock().unwrap().deadline.is_none());
    restart(&mut rig, 35_000);
    assert_eq!(
        rig.job("job")
            .placement_lease
            .as_ref()
            .unwrap()
            .grant
            .deadline_ms,
        deadline
    );
    rig.step(35_000);
    let peer = peer.0.lock().unwrap();
    assert_eq!(peer.deadline, Some(deadline));
    assert_eq!(
        peer.calls
            .iter()
            .filter(|call| call.verb == PLACEMENT_PREPARE)
            .count(),
        1
    );
}

// r[verify cluster.placement-abandon]
// r[verify cluster.placement-cleanup]
#[test]
fn placement_abandoned_prepare_keeps_its_hold_until_cleanup() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().drop_prepare_reply = true;
    rig.step(0);
    peer.0.lock().unwrap().silent = true;
    rig.step(1_205_000);
    assert_eq!(rig.job("job").contact, JobContact::HostLost);
    assert!(rig.job("job").host_lost_cpu_hold);
    peer.0.lock().unwrap().silent = false;
    rig.step(1_205_001);
    assert_eq!(rig.job("job").contact, JobContact::HostLost);
    assert!(!rig.job("job").host_lost_cpu_hold);
    let peer = peer.0.lock().unwrap();
    assert!(!peer.prepared);
    assert!(peer.calls.iter().all(|call| call.placement_grant.is_none()));
}

fn restart(rig: &mut Rig, now: u64) {
    rig.coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&rig.root.path().join("state.sqlite")).unwrap(),
        rig.root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    rig.coordinator.start_contact_clocks(now);
    rig.tasks = crate::pool_service::recover_admissions(&rig.coordinator, &rig.remotes).unwrap();
    rig.settle(now);
}

// r[verify cluster.placement-launch]
#[test]
fn placement_recovers_a_lost_prepare_reply_and_a_lost_launch_reply() {
    let (mut rig, peer) = rig(Some("runner"), true);
    {
        let mut peer = peer.0.lock().unwrap();
        peer.drop_prepare_reply = true;
        peer.drop_launch_reply = true;
    }
    rig.step(0);
    assert!(rig.job("job").placement_lease.is_none());
    restart(&mut rig, 35_000);
    rig.step(35_000);
    assert!(rig.job("job").attempt.is_none(), "launch reply was lost");
    {
        let mut peer = peer.0.lock().unwrap();
        assert_eq!(peer.deadline, Some(95_000));
        peer.ended = true;
        peer.stop_ms = Some(36_000);
    }
    rig.step(36_000);
    assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
    let peer = peer.0.lock().unwrap();
    assert_eq!(
        peer.calls
            .iter()
            .filter(|call| call.verb == PLACEMENT_PREPARE)
            .count(),
        1
    );
    assert!(!peer.calls.iter().any(|call| call.verb == "runner-start"));
}

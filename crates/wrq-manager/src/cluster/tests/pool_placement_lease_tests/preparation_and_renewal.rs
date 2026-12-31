#[test]
fn placement_grants_stop_at_the_last_encodable_utc_millisecond() {
    use crate::pool_placement_lease::{authorization, Preparation};

    let (mut rig, _) = rig(Some("runner"), true);
    rig.step(0);
    let job = rig.coordinator.state.jobs.get_mut("job").unwrap();
    let mut attempt = job.attempt.take().unwrap();
    job.placement_lease = None;
    let instance = String::from("runner");
    let policy = wrq_core::PlacementLeasePolicy::default();
    let last = wrq_core::UnixMillis::from_utc_text("9999-12-31T23:59:59.999Z")
        .unwrap()
        .as_millis();
    let now = last - policy.lease_secs * 1_000;
    job.placement_preparation = Some(Preparation {
        instance: instance.clone(),
        until_ms: last,
        ready: true,
    });
    let launch = |at| authorization(job, Some(&instance), policy, at);
    assert_eq!(launch(now).unwrap().1.grant.deadline_ms, last);
    assert!(launch(now + 1).is_none());
    let (_, mut issued) = launch(now - policy.renew_secs * 1_000).unwrap();
    issued.acknowledged = issued.grant.deadline_ms;
    attempt.timeout_ms = Some(u64::MAX);
    job.attempt = Some(attempt);
    let renew = |at| issued.renewal_deadline(job, Some(&instance), policy, at);
    assert_eq!(renew(now), Some(last));
    assert_eq!(renew(now + 1), None);
}

// r[verify cluster.placement-prepare]
#[test]
fn placement_cold_preparation_does_not_spend_the_execution_lease() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().cold = true;
    crate::pool_service::refresh(&mut rig.coordinator, &rig.remotes, &mut rig.tasks).unwrap();
    rig.settle(0);
    crate::pool_service::tick(&mut rig.coordinator, &rig.remotes, &mut rig.tasks, 0).unwrap();
    assert!(rig.job("job").placement_lease.is_none());
    // The prepare call is observed after a healthy image pull and create lasting 70 seconds.
    rig.settle(70_000);
    for now in [70_000, 70_100] {
        rig.step(now);
    }
    let peer = peer.0.lock().unwrap();
    assert!(peer
        .calls
        .iter()
        .any(|call| call.verb == "runner-placement-prepare"));
    assert!(!peer.calls.iter().any(|call| call.verb == "runner-start"));
    let launch = peer
        .calls
        .iter()
        .find(|call| call.verb == "runner-placement-launch")
        .unwrap();
    assert_eq!(
        launch.placement_grant.as_ref().unwrap().deadline_ms,
        130_000
    );
    assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
}

// r[verify cluster.placement-eligibility]
#[test]
fn placement_dispatch_requires_settlement_even_on_a_lease_ready_runner() {
    for (instance, ready) in [
        (Some("runner"), true),
        (Some("runner"), false),
        (None, false),
    ] {
        let (mut rig, peer) = lease_rig(instance, ready, container("job"));
        peer.0.lock().unwrap().old = true;
        rig.step(0);
        peer.0.lock().unwrap().silent = true;
        rig.step(150_000);
        assert_eq!(rig.job("job").phase, Phase::Running);
        let peer = peer.0.lock().unwrap();
        assert!(peer.calls.iter().any(|call| call.verb == "runner-start"));
        assert!(peer.calls.iter().all(|call| call.placement_grant.is_none()));
    }
}

// r[verify cluster.placement-eligibility]
#[test]
fn placement_dispatch_requires_the_prepare_and_launch_capability() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().missing_handoff = true;
    rig.step(0);
    let peer = peer.0.lock().unwrap();
    assert!(peer.calls.iter().any(|call| call.verb == "runner-start"));
    assert!(peer.calls.iter().all(|call| call.verb != PLACEMENT_PREPARE));
}

// r[verify cluster.placement-eligibility]
#[test]
fn placement_with_declared_outputs_uses_legacy_start() {
    for copied_at in [70_000, 600_000] {
        let mut submission = container("job");
        submission.job_file.push_str("\noutputs=['state']\n");
        let (mut rig, peer) = lease_rig(Some("runner"), true, submission);
        rig.step(0);
        peer.0.lock().unwrap().ended = true;
        rig.step(copied_at);
        assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
        let peer = peer.0.lock().unwrap();
        assert!(peer.calls.iter().any(|call| call.verb == "runner-start"));
        assert!(peer.calls.iter().all(|call| call.placement_grant.is_none()));
    }
}

// r[verify cluster.placement-renewal]
#[test]
fn renews_a_placement_lease_every_fifteen_seconds() {
    let (mut rig, peer) = rig(Some("runner"), true);
    for now in [0, 14_999, 15_000, 29_999, 30_000] {
        rig.step(now);
    }
    let peer = peer.0.lock().unwrap();
    let grants: Vec<_> = peer
        .calls
        .iter()
        .filter_map(|call| {
            call.placement_grant
                .as_ref()
                .map(|grant| (call.verb.as_str(), grant.deadline_ms))
        })
        .collect();
    assert_eq!(
        grants,
        [
            (PLACEMENT_LAUNCH, 60_000),
            (PLACEMENT_RENEW, 75_000),
            (PLACEMENT_RENEW, 90_000)
        ]
    );
}

// r[verify cluster.placement-renewal]
#[test]
fn renewal_cannot_extend_past_timeout_even_if_runner_still_reports_running() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().timeout_ms = 82_000;
    for now in [0, 15_000, 30_000, 45_000, 60_000, 75_000, 82_000, 100_000] {
        rig.step(now);
    }
    let peer = peer.0.lock().unwrap();
    let deadlines: Vec<_> = peer
        .calls
        .iter()
        .filter(|call| call.verb == PLACEMENT_RENEW)
        .map(|call| call.placement_grant.as_ref().unwrap().deadline_ms)
        .collect();
    assert_eq!(deadlines, [75_000, 90_000, 105_000, 112_000]);
    assert_eq!(rig.job("job").phase, Phase::Running);
}

#[test]
fn healthy_placement_settles_timeout_after_stop_and_log_capture() {
    let (mut rig, peer) = rig(Some("runner"), true);
    peer.0.lock().unwrap().timeout_ms = 82_000;
    for now in [0, 15_000, 30_000, 45_000, 60_000, 75_000, 82_000] {
        rig.step(now);
    }
    {
        let mut state = peer.0.lock().unwrap();
        state.ended = true;
        state.timed_out_at = Some(122_000);
        state.stop_ms = Some(92_000);
        state.cleanup_pending = true;
    }
    // No partition: 82 s timeout, 10 s stop and 30 s log capture. The last
    // execution deadline is 112 s, so an execution report cannot settle this.
    assert_eq!(peer.0.lock().unwrap().deadline, Some(112_000));
    rig.step(122_000);
    assert_eq!(rig.job("job").phase, Phase::Running, "cleanup is pending");
    peer.0.lock().unwrap().cleanup_pending = false;
    rig.step(123_000);
    assert_eq!(rig.job("job").phase, Phase::Ended);
    assert_eq!(rig.job("job").outcome, Some(Outcome::Timeout));
    assert_eq!(rig.job("job").ended_ms, Some(122_000));
}

#[test]
fn freeze_ready_placement_thaws_past_its_wall_clock_timeout() {
    let mut submission = container("job");
    submission.job_file.push_str("\nfreeze=true\n");
    let (mut rig, peer) = lease_rig(Some("runner"), true, submission);
    peer.0.lock().unwrap().timeout_ms = 82_000;
    rig.step(0);
    peer.0.lock().unwrap().frozen = true;
    rig.step(30_000);
    assert!(rig.job("job").attempt.as_ref().unwrap().frozen);
    peer.0.lock().unwrap().frozen = false;
    rig.step(95_000);
    assert!(!rig.job("job").attempt.as_ref().unwrap().frozen);
    assert_eq!(rig.job("job").phase, Phase::Running);
    peer.0.lock().unwrap().ended = true;
    rig.step(100_000);
    assert_eq!(rig.job("job").outcome, Some(Outcome::Passed));
    let peer = peer.0.lock().unwrap();
    assert!(peer.calls.iter().any(|call| call.verb == "runner-start"));
    assert!(peer.calls.iter().any(|call| call.verb == "runner-unfreeze"));
    assert!(peer.calls.iter().all(|call| call.placement_grant.is_none()));
}

// r[verify cluster.host-load-hold]
#[test]
fn take_back_releases_a_load_freeze_only_on_owning_runner_cleanup() {
    let (mut rig, peer) = rig(Some("runner"), true);
    rig.step(0);
    let id = wrq_core::JobId::new("job");
    rig.coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger
        .freeze_by_load(&id, 90.0, Some("runner".into()), 1);
    peer.0.lock().unwrap().silent = true;
    rig.step(150_000);
    assert!(rig.coordinator.state.retains_lost_load_hold(rig.job("job")));
    {
        let mut peer = peer.0.lock().unwrap();
        peer.silent = false;
        peer.ended = true;
        peer.instance = Some("replacement".into());
    }
    rig.step(150_001);
    assert!(rig.coordinator.state.retains_lost_load_hold(rig.job("job")));
    peer.0.lock().unwrap().instance = Some("runner".into());
    rig.step(150_002);
    assert!(!rig.coordinator.state.retains_lost_load_hold(rig.job("job")));
    assert_eq!(rig.job("job").contact, JobContact::HostLost);
    assert!(peer
        .0
        .lock()
        .unwrap()
        .calls
        .iter()
        .any(|call| call.placement_cleanup.is_some()));
}

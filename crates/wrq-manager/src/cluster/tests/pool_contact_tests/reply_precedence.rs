#[test]
fn a_final_observation_of_a_returning_host_leaves_no_lost_contact() {
    let (mut rig, _, _) = grace_race();
    reply_after_silence(&mut rig, 200_000, true);
    rig.coordinator.contact_tick(200_000).unwrap();
    assert_eq!(rig.job("job-1").contact, JobContact::Running);
    assert_eq!(rig.job("job-1").outcome, Some(Outcome::Passed));
}

// r[verify cluster.host-contact]
#[test]
fn expiry_precedence_preserves_a_terminal_reply_processed_first() {
    for delay in [0, 1] {
        let (mut rig, _, deadline) = grace_race();
        let at = deadline + delay;
        reply_after_silence(&mut rig, at, true);
        rig.coordinator.contact_tick(at).unwrap();
        assert_eq!(rig.job("job-1").contact, JobContact::Running);
        assert_eq!(rig.job("job-1").outcome, Some(Outcome::Passed));
    }
}

// r[verify cluster.host-contact]
#[test]
fn expiry_precedence_preserves_host_lost_when_the_tick_is_processed_first() {
    let (mut rig, _, deadline) = grace_race();
    rig.coordinator.contact_tick(deadline).unwrap();
    let lost = rig.job("job-1").outcome.clone();
    assert!(matches!(&lost, Some(Outcome::Error(message)) if message.starts_with("host lost:")));
    reply_after_silence(&mut rig, deadline, true);
    assert!(rig.pool().host_state("0").unwrap().is_up());
    assert!(!rig.job("job-1").host_lost_cpu_hold);
    assert!(rig.pool().hosts["0"].available);
    assert_eq!(rig.job("job-1").contact, JobContact::HostLost);
    assert_eq!(rig.job("job-1").outcome, lost);
    assert_eq!(rig.job("job-1").ended_ms, Some(deadline));
}

// r[verify cluster.host-contact]
#[test]
fn expiry_precedence_tick_first_keeps_host_unavailable_for_an_uncleaned_reply() {
    let (mut rig, _, deadline) = grace_race();
    rig.coordinator.contact_tick(deadline).unwrap();
    rig.answer("0");
    rig.ended.lock().unwrap().insert("job-1".into());
    let mut reply = rig.remotes["0"]
        .call(&RunnerRequest::new("runner-poll", "job-1"))
        .unwrap();
    reply.attempt.as_mut().unwrap().cleaned = false;

    crate::pool_service::settle_task(&mut rig.coordinator, "job-1", Ok(reply), deadline).unwrap();

    assert!(rig.pool().host_state("0").unwrap().is_up());
    assert!(!rig.pool().hosts["0"].available);
    assert!(rig.job("job-1").host_lost_cpu_hold);
}

#[test]
fn expiry_precedence_tick_first_keeps_a_live_attempts_capacity() {
    let (mut rig, _, deadline) = grace_race();
    rig.coordinator.contact_tick(deadline).unwrap();
    reply_after_silence(&mut rig, deadline, false);
    rig.submit(container("replacement"));
    rig.step(deadline);
    assert_eq!(rig.job("replacement").phase, Phase::Queued);
    assert_eq!(rig.pool().hosts["0"].ledger.held_memory_mib(), 128);
    assert_eq!(rig.job("job-1").contact, JobContact::HostLost);
    assert_eq!(rig.job("job-1").ended_ms, Some(deadline));

    reply_after_silence(&mut rig, deadline + 1, true);
    rig.step(deadline + 1);
    assert_eq!(rig.job("replacement").phase, Phase::Running);
    assert_eq!(rig.job("job-1").contact, JobContact::HostLost);
    assert_eq!(rig.job("job-1").ended_ms, Some(deadline));
}

#[test]
fn expiry_precedence_keeps_a_live_reservation_after_a_late_reply() {
    let (mut rig, policy, deadline) = grace_race();
    let late = deadline + 1;
    reply_after_silence(&mut rig, late, false);
    rig.submit(container("replacement"));
    rig.step(late);
    assert_eq!(rig.job("job-1").contact, JobContact::Running);
    assert_eq!(rig.job("job-1").grace_left_secs, None);
    assert_eq!(rig.job("job-1").phase, Phase::Running);
    assert_eq!(rig.job("replacement").phase, Phase::Queued);

    // The returning answer reset the silence clock; a new outage gets its own grace.
    rig.coordinator
        .contact_tick(late + policy.silent_after.as_secs() * 1000)
        .unwrap();
    assert_eq!(
        rig.job("job-1").grace_left_secs,
        Some(policy.lost_grace.as_secs())
    );
}

fn grace_race() -> (Rig, wrq_core::ContactPolicy, u64) {
    let mut rig = Rig::new(&["linux/amd64"]);
    rig.submit(container("job-1"));
    rig.step(0);
    let policy = rig.pool().hosts["0"].ledger.config().contact;
    let since = policy.silent_after.as_secs() * 1000;
    rig.silence("0");
    rig.coordinator
        .contact_tick(since + policy.down_after.as_secs() * 1000)
        .unwrap();
    assert_eq!(
        rig.job("job-1").contact,
        JobContact::LostContact { since_ms: since }
    );
    (rig, policy, since + policy.lost_grace.as_secs() * 1000)
}

fn reply_after_silence(rig: &mut Rig, at: u64, ended: bool) {
    rig.answer("0");
    if ended {
        rig.ended.lock().unwrap().insert("job-1".into());
    }
    let poll = rig.remotes["0"].call(&RunnerRequest::new("runner-poll", "job-1"));
    crate::pool_service::settle_task(&mut rig.coordinator, "job-1", poll, at).unwrap();
}

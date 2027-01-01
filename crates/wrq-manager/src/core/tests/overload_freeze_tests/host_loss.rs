#[test]
fn pool_load_freeze_hold_outlives_host_loss_until_cleanup() {
    check_lost_load_hold(false);
}

#[test]
fn pool_load_freeze_hold_accepts_snapshotless_recovery_proof() {
    check_lost_load_hold(true);
}

fn check_lost_load_hold(snapshotless: bool) {
    use crate::{
        pool_service::settle_task,
        runner_transport::{RunnerFault, RunnerReply},
    };
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = remote_pool(dir.path());
    let id = JobId::new("newest");
    c.host_answered("0", 0);
    set_load(owner_ledger(&mut c), 95.0, 6000);
    assert!(refresh(&mut c, 6000));
    c.contact_tick(31_000).unwrap();
    c.contact_tick(631_000).unwrap();
    assert!(c.ended_host_lost("newest"));
    assert!(owner_ledger(&mut c).is_frozen(&id));
    let pool = c.state.pool.clone().unwrap();
    drop(c);
    let mut c = crate::Manager::open_pool(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    assert!(crate::pool_service::retention_targets(&c).contains(&"newest".into()));
    c.state.forget_ended_beyond(0, None);
    assert!(c.ended_host_lost("newest"));
    let inventory = RunnerReply {
        host: Some("0".into()),
        ..Default::default()
    };
    settle_task(&mut c, "@0", Ok(inventory), 632_000).unwrap();
    assert!(!c.state.pool.as_ref().unwrap().hosts["0"].available);
    fixtures::submit(
        &mut c,
        fixtures::container_submission("waiting").unwrap(),
        632_000,
    )
    .unwrap();
    set_load(owner_ledger(&mut c), 5.0, 632_000);
    assert!(c
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .is_none());
    let mut attempt = crate::level_facts_tests::attempt_after("newest", 0, &[]);
    attempt.host = "0".into();
    crate::pool_service::cache(dir.path(), &attempt, false).unwrap();
    let missing = RunnerReply {
        host: Some("0".into()),
        instance: Some("owner".into()),
        missing_attempt: Some("newest".into()),
        ..Default::default()
    };
    settle_task(&mut c, "~newest", Ok(missing), 632_001).unwrap();
    assert!(owner_ledger(&mut c).is_frozen(&id));
    assert!(crate::pool_service::retention_targets(&c).contains(&"newest".into()));
    assert!(c.cached_attempts.is_empty());
    for (host, phase, cleaned, release) in [
        ("0", Phase::Running, false, false),
        ("0", Phase::Ended, false, false),
        ("1", Phase::Ended, true, false),
        ("0", Phase::Ended, !snapshotless, !snapshotless),
    ] {
        attempt.phase = phase;
        attempt.cleaned = cleaned;
        let reply = RunnerReply {
            host: Some(host.into()),
            instance: Some("owner".into()),
            attempt: Some(attempt.clone()),
            // Even an explicit control acknowledgement is not evidence of cleanup.
            unfreeze_ack: true,
            ..Default::default()
        };
        settle_task(&mut c, "~newest", Ok(reply), 632_001).unwrap();
        assert_eq!(owner_ledger(&mut c).is_frozen(&id), !release);
        assert!(c.ended_host_lost("newest"));
    }
    if snapshotless {
        for (key, host, instance, safe_to_release, release) in [
            ("~newest", "0", Some("owner"), false, false),
            ("~newest", "1", Some("owner"), true, false),
            ("newest", "0", Some("owner"), true, false),
            ("~newest", "0", None, true, false),
            ("~newest", "0", Some("replacement"), true, false),
            ("~newest", "0", Some("owner"), true, true),
        ] {
            let fault = RunnerFault {
                message: "attempt state unavailable".into(),
                host: Some(host.into()),
                instance: instance.map(str::to_owned),
                safe_to_release,
                start_refused: false,
                engine_stalled_secs: None,
            };
            settle_task(&mut c, key, Err(fault.into()), 632_002).unwrap();
            assert_eq!(
                owner_ledger(&mut c).is_frozen(&id),
                !release,
                "{key} from {host}, safe={safe_to_release}"
            );
            assert!(c.ended_host_lost("newest"));
        }
    }
    // The two other expired pool members also need exact cleanup proof.
    for id in ["job-1", "older"] {
        let mut attempt = crate::level_facts_tests::attempt_after(id, 0, &[]);
        attempt.host = "0".into();
        attempt.phase = Phase::Ended;
        attempt.cleaned = true;
        let reply = RunnerReply {
            host: Some("0".into()),
            attempt: Some(attempt),
            ..Default::default()
        };
        settle_task(&mut c, id, Ok(reply), 632_003).unwrap();
    }
    c.host_answered("0", 632_004);
    let placed = c.state.pool.as_mut().unwrap().admit_next(|_| true).unwrap();
    assert_eq!(placed.admission.id, JobId::new("waiting"));
}

#[test]
fn last_lost_load_hold_restores_availability_on_the_recovery_reply() {
    use crate::{pool_service::settle_task, runner_transport::RunnerReply};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = remote_pool(dir.path());
    c.host_answered("0", 0);
    set_load(owner_ledger(&mut c), 95.0, 6000);
    assert!(refresh(&mut c, 6000));
    c.contact_tick(31_000).unwrap();
    c.contact_tick(631_000).unwrap();
    assert!(owner_ledger(&mut c).is_frozen(&JobId::new("newest")));

    for key in ["job-1", "older", "~newest"] {
        let id = key.trim_start_matches('~');
        let mut attempt = crate::level_facts_tests::attempt_after(id, 0, &[]);
        attempt.host = "0".into();
        attempt.phase = Phase::Ended;
        attempt.cleaned = true;
        let reply = RunnerReply {
            host: Some("0".into()),
            instance: Some("owner".into()),
            attempt: Some(attempt),
            ..Default::default()
        };
        settle_task(&mut c, key, Ok(reply), 632_000).unwrap();
        assert!(c.ended_host_lost(id));
        assert_eq!(
            c.state.pool.as_ref().unwrap().hosts["0"].available,
            id == "newest"
        );
    }
}

#[test]
fn pool_load_age_does_not_rewind_brake_accounting() {
    use crate::{pool_service::settle_task, runner_transport::RunnerReply};
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = remote_pool(dir.path());
    set_load(owner_ledger(&mut c), 95.0, 9_900);
    let before = owner_ledger(&mut c).brake_totals().0;
    let reply = RunnerReply {
        host: Some("0".into()),
        cpu_loads: (0..8).map(|id| (id, [95.0; 2])).collect(),
        cpu_load_age: Some(Duration::from_millis(900)),
        cpu_load_requested: Some(Instant::now()),
        ..Default::default()
    };
    settle_task(&mut c, "%load:0", Ok(reply), 10_000).unwrap();
    let ledger = owner_ledger(&mut c);
    ledger.update_load_brake(10_000);
    assert_eq!(ledger.brake_totals().0 - before, 100);
    assert!(ledger.cpu_loads.as_ref().unwrap().0 <= wrq_core::UnixMillis::from_millis(9_100));
}

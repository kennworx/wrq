// Queue holds and disk tests; included in the original test module.

fn queue_hold(reason: &str) -> QueueHold {
    QueueHold {
        since: crate::UnixMillis::from_millis(5),
        reason: reason.into(),
    }
}

#[test]
fn a_held_queue_admits_nothing_keeps_order_and_leaves_running_jobs_alone() {
    let mut state = ledger();
    let running = start(&mut state, container("running", 2, 1));
    submit(&mut state, container("first", 2, 1));
    state.hold_queue(queue_hold("deploy"));
    submit(&mut state, with_priority(container("urgent", 2, 1), 500));
    submit(&mut state, container("last", 2, 1));
    assert!(state.admit_next().is_none());
    assert_eq!(state.admit_all(), []);
    assert_eq!(
        state.waiting_ids(),
        ids(&["urgent", "first", "last"]),
        "a job submitted while held is queued in its place"
    );
    assert_eq!(state.running(), [running]);
    assert_eq!(state.queue_hold(), Some(&queue_hold("deploy")));
    let mut saved = serde_json::to_value(&state).unwrap();
    assert_eq!(
        saved["queue_hold"],
        serde_json::json!({"since_ms": 5, "reason": "deploy"})
    );
    saved["deploy_hold"] = serde_json::json!({"since_ms": 7, "reason": "upgrade"});
    let mut stored: Ledger = serde_json::from_value(saved).unwrap();
    assert_eq!(stored.release_queue().unwrap().since.as_millis(), 7);
    assert_eq!(stored.queue_hold(), Some(&queue_hold("deploy")));

    assert_eq!(state.release_queue(), Some(queue_hold("deploy")));
    assert_eq!(state.release_queue(), None, "a second release is harmless");
    assert_eq!(admitted_ids(&mut state), ids(&["urgent", "first", "last"]));
}

#[test]
fn a_held_queue_is_the_first_thing_a_waiting_job_waits_for() {
    let mut state = ledger();
    start(&mut state, container("running", 2, 60));
    // This one also lacks memory, and "queue held" must not be hidden by it.
    submit(&mut state, container("huge", 2, 60));
    submit(&mut state, container("small", 5, 1));
    assert!(state
        .waiting_reason(&id("huge"))
        .unwrap()
        .starts_with("memory"));
    state.hold_queue(queue_hold("deploy"));
    for name in ["huge", "small"] {
        assert_eq!(
            state.waiting_reason(&id(name)).as_deref(),
            Some("queue held")
        );
    }
    assert_eq!(state.waiting_reason(&id("running")), None);
    state.release_queue();
    assert_ne!(
        state.waiting_reason(&id("small")).as_deref(),
        Some("queue held")
    );
}

#[test]
fn a_held_queue_still_lets_a_frozen_job_run_again() {
    let mut state = ledger();
    let frozen = start(&mut state, container("frozen", 2, 1));
    state.freeze(&frozen.id);
    state.hold_queue(queue_hold(""));
    state.unfreeze(&frozen.id);
    assert_eq!(state.thaw_ready(), ids(&["frozen"]));
    assert_eq!(state.running().len(), 1);
}

#[test]
fn a_held_tla_job_does_not_stop_a_container_using_general_cpus() {
    let mut state = ledger();
    submit(&mut state, tla("held", Size::Small));
    state.hold(&id("held"));
    let job = start(&mut state, container("wide", 8, 1));
    assert_eq!(job.tests_pool.unwrap().ids, (0..8).collect::<Vec<_>>());
}

#[test]
fn freezing_again_cancels_an_unfreeze_that_is_waiting_for_cpus() {
    let mut state = ledger();
    start(&mut state, container("frozen", 8, 1));
    state.freeze(&id("frozen"));
    let squatter = start(&mut state, container("squatter", 8, 1));
    state.unfreeze(&id("frozen"));
    assert!(state.freeze(&id("frozen")), "the last word is freeze");
    state.finish(&squatter.id);
    assert_eq!(state.thaw_ready(), Vec::<JobId>::new());
    assert!(state.is_frozen(&id("frozen")));
}

/// A fake filesystem of 100 GiB with `free_gib` free; the default floor there is 50 GiB.
fn filesystem(free_gib: u64) -> crate::DiskSpace {
    crate::DiskSpace {
        filesystem: "fake".into(),
        free_bytes: free_gib << 30,
        total_bytes: 100 << 30,
    }
}

// r[verify sched.disk-floor]
#[test]
fn a_short_filesystem_admits_nothing_and_a_freed_one_admits_again() {
    let mut state = ledger();
    state.submit(container("first", 1, 1)).unwrap();
    state.observe_disk(vec![filesystem(80), filesystem(49)]);
    assert_eq!(
        state.disk_short().map(|space| space.free_bytes),
        Some(49 << 30)
    );
    assert_eq!(state.admit_next(), None);
    assert_eq!(
        state.waiting_reason(&id("first")).as_deref(),
        Some("disk space")
    );
    state.observe_disk(vec![filesystem(50)]);
    assert!(state.disk_short().is_none());
    assert_eq!(state.admit_next().map(|a| a.id), Some(id("first")));
}

#[test]
fn a_filesystem_that_was_never_measured_does_not_stop_admission() {
    let mut state = ledger();
    state.submit(container("first", 1, 1)).unwrap();
    assert_eq!(state.disk().len(), 0);
    assert!(state.admit_next().is_some());
}

// r[verify sched.disk-floor]
#[test]
fn a_short_filesystem_leaves_the_running_jobs_alone() {
    let mut state = ledger();
    start(&mut state, container("running", 1, 1));
    state.observe_disk(vec![filesystem(1)]);
    assert_eq!(state.running().len(), 1);
    assert!(state.finish(&id("running")));
}

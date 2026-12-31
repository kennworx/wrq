// Controls tests; included in the original test module.

#[test]
fn a_held_pool_job_is_skipped_until_released_and_a_frozen_one_frees_its_cpus() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(job("held", 2)).unwrap();
    pool.submit(job("next", 2)).unwrap();
    assert!(pool.hold(&JobId::new("held")));
    assert!(!pool.hold(&JobId::new("unknown")));
    assert_eq!(
        pool.waiting_reason("a", &JobId::new("held")),
        Some("hold".into())
    );
    let placed = pool.admit_next(|_| true).unwrap();
    assert_eq!(placed.admission.id, JobId::new("next"));
    assert!(pool.admit_next(|_| true).is_none(), "the held job stays");
    assert_eq!(pool.waiting_ids(), [JobId::new("held")]);
    assert!(pool.release(&JobId::new("held")));
    assert!(!pool.release(&JobId::new("unknown")));
    // Frozen, `next` frees its CPUs, and the released job takes them.
    assert!(pool.freeze(&JobId::new("next")));
    assert!(pool.is_frozen(&JobId::new("next")));
    let taken = pool.admit_next(|_| true).unwrap();
    assert_eq!(taken.admission.cpus, placed.admission.cpus);
    // `next` cannot thaw while `held` has its CPUs, and does once they are free.
    assert!(pool.unfreeze(&JobId::new("next")));
    assert_eq!(pool.thaw_ready(), Vec::<JobId>::new());
    pool.finish(&JobId::new("held"));
    assert_eq!(pool.thaw_ready(), [JobId::new("next")]);
    assert!(!pool.is_frozen(&JobId::new("next")));
    pool.hold(&JobId::new("none"));
    assert!(!pool.withdraw(&JobId::new("none")));
}

#[test]
fn a_held_tla_job_does_not_block_general_cpus_in_a_pool() {
    // A container job uses only general CPUs whether the model is held or not.
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(tla("model", None)).unwrap();
    pool.submit(job("wide", 2)).unwrap();
    assert!(pool
        .admit_next(|_| true)
        .is_some_and(|placed| placed.admission.id == JobId::new("wide")));
    assert!(pool
        .admit_next(|_| true)
        .is_some_and(|placed| placed.admission.id == JobId::new("model")));
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(tla("model", None)).unwrap();
    pool.submit(job("wide", 2)).unwrap();
    pool.hold(&JobId::new("model"));
    assert_eq!(pool.waiting_reason("a", &JobId::new("wide")), None);
    let placed = pool.admit_next(|_| true).unwrap();
    assert_eq!(placed.admission.id, JobId::new("wide"));
    assert_eq!(placed.admission.tests_pool.unwrap().ids, [2, 3]);
}

#[test]
fn freezing_again_cancels_a_pending_unfreeze_and_a_frozen_id_is_a_duplicate_in_a_pool() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(job("first", 2)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.freeze(&JobId::new("first"));
    assert!(pool
        .submit(job("first", 1))
        .unwrap_err()
        .to_string()
        .contains("already in the pool"));
    pool.submit(job("squatter", 2)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.unfreeze(&JobId::new("first"));
    pool.freeze(&JobId::new("first"));
    pool.finish(&JobId::new("squatter"));
    assert_eq!(pool.thaw_ready(), Vec::<JobId>::new());
}

#[test]
fn a_held_queue_is_the_reason_every_waiting_job_has_on_every_host() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), host("b", "linux/amd64")], 0).unwrap();
    pool.submit(job("first", 1)).unwrap();
    assert_eq!(pool.waiting_reason("a", &JobId::new("first")), None);
    pool.hold_queue(QueueHold {
        since: crate::UnixMillis::from_millis(7),
        reason: String::new(),
    });
    for name in ["a", "b"] {
        assert_eq!(
            pool.waiting_reason(name, &JobId::new("first")),
            Some("queue held".into())
        );
    }
    assert_eq!(pool.waiting_reason("a", &JobId::new("unknown")), None);
    pool.release_queue();
    assert_eq!(pool.waiting_reason("a", &JobId::new("first")), None);
}

// r[verify sched.disk-floor]
#[test]
fn a_host_short_of_disk_takes_no_placement_and_a_job_goes_to_the_other() {
    let space = |free_gib: u64| crate::DiskSpace {
        filesystem: "fake".into(),
        free_bytes: free_gib << 30,
        total_bytes: 100 << 30,
    };
    let (mut a, b) = (host("a", "linux/amd64"), host("b", "linux/amd64"));
    a.ledger.observe_disk(vec![space(10)]);
    let mut pool = Pool::new(vec![a, b], 0).unwrap();
    pool.submit(job("first", 1)).unwrap();
    assert_eq!(
        pool.waiting_reason("a", &JobId::new("first")),
        Some("disk space".into())
    );
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
    pool.submit(job("second", 1)).unwrap();
    pool.hosts
        .get_mut("b")
        .unwrap()
        .ledger
        .observe_disk(vec![space(10)]);
    assert!(pool.admit_next(|_| true).is_none());
    pool.hosts
        .get_mut("a")
        .unwrap()
        .ledger
        .observe_disk(vec![space(60)]);
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "a");
}

#[test]
fn a_held_queue_places_nothing_on_any_host_and_keeps_the_order() {
    let mut pool = Pool::new(
        vec![host("a", "linux/amd64"), host("b", "linux/amd64")],
        100,
    )
    .unwrap();
    pool.submit(job("running", 1)).unwrap();
    assert!(pool.admit_next(|_| true).is_some());
    pool.submit(job("first", 1)).unwrap();
    pool.hold_queue(QueueHold {
        since: crate::UnixMillis::from_millis(7),
        reason: "deploy".into(),
    });
    pool.submit(job("second", 1)).unwrap();
    assert!(pool.admit_next(|_| true).is_none());
    assert_eq!(
        pool.waiting_ids(),
        [JobId::new("first"), JobId::new("second")]
    );
    assert_eq!(pool.queue_hold().map(|hold| hold.since.as_millis()), Some(7));
    // A host that comes back, or joins, does not open the queue.
    pool.hosts.get_mut("a").unwrap().available = false;
    pool.hosts.get_mut("a").unwrap().available = true;
    assert!(pool.admit_next(|_| true).is_none());

    assert!(pool.release_queue().is_some());
    for name in ["first", "second"] {
        assert_eq!(
            pool.admit_next(|_| true).unwrap().admission.id,
            JobId::new(name)
        );
    }
}

// r[verify sched.critical-order]
#[test]
fn critical_job_in_pool_bypasses_priority_and_blocks_skip_ahead() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 100).unwrap();
    pool.submit(job("running", 1)).unwrap();
    assert_eq!(
        pool.admit_next(|_| true).unwrap().admission.id,
        JobId::new("running")
    );

    let mut high = job("high", 1);
    high.request.priority = Some(9999);
    pool.submit(high).unwrap();
    let mut crit = job("crit", 2);
    crit.request.priority = Some(1);
    pool.submit(crit).unwrap();
    pool.mark_critical(&JobId::new("crit"));

    // While `crit` (2 CPUs) waits for `running` (1 CPU), `high` (1 CPU, prio 9999) cannot skip ahead.
    assert!(pool.admit_next(|_| true).is_none());
    assert!(pool.finish(&JobId::new("running")));
    assert_eq!(
        pool.admit_next(|_| true).unwrap().admission.id,
        JobId::new("crit")
    );
    assert!(pool.finish(&JobId::new("crit")));
}

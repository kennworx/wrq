// Counted cpu tests; included in the original test module.

fn loads(avg10: f64, avg60: f64) -> crate::CpuLoads {
    (0..32).map(|cpu| (cpu, [avg10, avg60])).collect()
}

// r[verify sched.counted-cpu]
#[test]
fn measured_pool_cpu_counts_live_use_and_can_be_switched_off() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_history.cpu = true;
    state.reload(config.clone());
    start(&mut state, container("first", 4, 1));
    submit(&mut state, container("second", 6, 1));
    assert!(
        state.admit_next().is_none(),
        "no history counts declared CPUs"
    );
    state.observe_counted_cpu(&id("first"), 3000);
    state.observe_counted_cpu(&id("second"), 4000);
    assert!(state.admit_next().is_some());
    submit(&mut state, container("third", 2, 1));
    state.observe_counted_cpu(&id("first"), 5000); // a live burst exceeds its declaration
    assert_eq!(
        state.waiting_reason(&id("third")).unwrap(),
        "the tests pool (8.0 of 8 CPUs counted)" // 4 declared + 4 measured
    );
    assert!(state.admit_next().is_none());
    config.admit_by_history.cpu = false;
    state.reload(config.clone());
    assert!(state.admit_next().is_none(), "off counts declarations");
    config.admit_by_history.cpu = true;
    state.reload(config);
    state.observe_counted_cpu(&id("first"), 2000);
    assert!(state.admit_next().is_some());
    assert!(state.finish(&id("first")));
    assert!(state.finish(&id("second")));
    assert!(state.finish(&id("third")));
    start(&mut state, container("other", 1, 1));
    submit(&mut state, container("first", 8, 1));
    assert!(
        state.admit_next().is_none(),
        "finished observations must not survive reuse"
    );
}

fn two_eight_cpu_jobs(cpu_profile: bool) -> Ledger {
    let cpus = "[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]";
    let mut state = Ledger::new(host_with(
        cpus,
        "[]",
        100,
        &format!("[admit_by_history]\ncpu = true\ncpu_profile = {cpu_profile}\n"),
    ));
    start(&mut state, container("running", 8, 1));
    submit(&mut state, container("waiting", 8, 1));
    state
}

// r[verify sched.counted-cpu]
#[test]
fn pool_admission_caps_stored_counted_cpu_at_declaration() {
    let mut state = two_eight_cpu_jobs(false);
    state.observe_counted_cpu(&id("running"), 8300);
    state.observe_counted_cpu(&id("waiting"), 8300);
    let counted = state.waiting_numbers(&id("waiting"), &[]).unwrap();
    let counted = counted.counted_cpus.unwrap();
    assert_eq!(counted.held_milli_cpus, 8000);
    assert_eq!(counted.needs_milli_cpus, 8000);
    assert_eq!(admitted_ids(&mut state), ids(&["waiting"]));
}

#[test]
fn profile_admission_caps_live_peak_at_declaration() {
    let mut state = two_eight_cpu_jobs(true);
    state.observe_cpu_profile(&id("running"), Some(vec![Some(7000)]), 0, 8300);
    assert_eq!(admitted_ids(&mut state), ids(&["waiting"]));
}

// r[verify sched.profile-fit]
#[test]
fn profile_admission_checks_phases_and_switching() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_history.cpu = true;
    config.admit_by_history.cpu_profile = true;
    config.admit_by_history.cpu_profile_horizon = std::time::Duration::from_secs(20);
    state.reload(config.clone());
    start(&mut state, container("running", 6, 1));
    submit(&mut state, container("waiting", 6, 1));
    state.observe_cpu_profile(&id("running"), Some(vec![Some(6000), Some(1000)]), 0, 0);
    state.observe_cpu_profile(&id("waiting"), Some(vec![Some(6000), Some(1000)]), 0, 0);
    assert!(state.admit_next().is_none(), "bursts collide");
    state.observe_cpu_profile(&id("running"), Some(vec![Some(6000), Some(1000)]), 10, 0);
    let mut live = state.clone();
    live.observe_cpu_profile(&id("running"), Some(vec![Some(6000), Some(1000)]), 10, 3000);
    assert!(live.admit_next().is_none(), "live peak counts at step zero");
    let mut missing = state.clone();
    missing.observe_cpu_profile(&id("running"), None, 10, 0);
    assert!(
        missing.admit_next().is_none(),
        "missing history counts declared"
    );
    let mut off = config.clone();
    off.admit_by_history.cpu_profile = false;
    state.reload(off);
    assert!(
        state.admit_next().is_none(),
        "off retains single figure admission"
    );
    state.reload(config);
    assert!(
        state.admit_next().is_some(),
        "past the burst the profiles fit"
    );
}

#[test]
fn waiting_pool_job_says_what_was_counted() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_history.cpu = true;
    state.reload(config.clone());
    start(&mut state, container("first", 6, 1));
    state.observe_counted_cpu(&id("first"), 6500);
    submit(&mut state, container("waiting", 4, 1));
    let sentence = |state: &Ledger| {
        crate::waiting_sentence(&state.waiting_numbers(&id("waiting"), &[]).unwrap())
    };
    assert_eq!(
        sentence(&state),
        "#1 of 1, behind 0 jobs of higher priority; needs 4 CPUs declared; 2.0 free of 8 in pool; 0 of 0 TLA CPUs lent; 6.0 counted CPUs held by 1 job"
    );
    assert_eq!(
        state.waiting_reason(&id("waiting")).unwrap(),
        "the tests pool (6.0 of 8 CPUs counted)"
    );
    state.observe_counted_cpu(&id("waiting"), 2050);
    assert_eq!(
        sentence(&state),
        "#1 of 1, behind 0 jobs of higher priority; needs 2.1 CPUs measured (4 declared); 2.0 free of 8 in pool; 0 of 0 TLA CPUs lent; 6.0 counted CPUs held by 1 job"
    );
    config.admit_by_history.cpu = false;
    state.reload(config);
    assert_eq!(
        sentence(&state),
        "#1 of 1, behind 0 jobs of higher priority; needs 4 CPUs; 2 free of 8 general; 0 of 0 TLA CPUs lent; 6 general CPUs held by 1 job"
    );
    assert_eq!(
        state.waiting_reason(&id("waiting")).unwrap(),
        "the tests pool (6 of 8 CPUs admitted)"
    );
}

#[test]
fn waiting_pool_job_shows_counted_cpus_when_memory_or_a_hold_keeps_it_waiting() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_history.cpu = true;
    state.reload(config);
    start(&mut state, container("first", 1, 99));
    submit(&mut state, container("waiting", 4, 2));
    state.observe_counted_cpu(&id("waiting"), 1850);
    let sentence = |state: &Ledger| {
        crate::waiting_sentence(&state.waiting_numbers(&id("waiting"), &[]).unwrap())
    };
    assert_eq!(
        sentence(&state),
        "#1 of 1, behind 0 jobs of higher priority; needs 1.9 CPUs measured (4 declared); 7.0 free of 8 in pool; needs 2.0 GiB; 1.0 GiB free of 100.0 GiB; memory held by 1 job"
    );
    state.hold_queue(QueueHold {
        since: crate::UnixMillis::from_millis(0),
        reason: "deploy".into(),
    });
    assert_eq!(
        sentence(&state),
        "queue held since 00:00:00 (deploy); needs 1.9 CPUs measured (4 declared); 7.0 free of 8 in pool"
    );
}

#[test]
fn failed_removals_keep_counted_cpu_observations() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_history.cpu = true;
    state.reload(config);
    start(&mut state, container("running", 6, 1));
    state.observe_counted_cpu(&id("running"), 2000);
    submit(&mut state, container("waiting", 6, 1));
    state.observe_counted_cpu(&id("waiting"), 2000);
    assert!(!state.withdraw(&id("running")));
    assert!(!state.finish(&id("waiting")));
    assert_eq!(admitted_ids(&mut state), ids(&["waiting"]));
}

#[test]
fn thaw_uses_counted_cpu_when_enabled() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_history.cpu = true;
    state.reload(config.clone());
    start(&mut state, container("first", 6, 1));
    state.observe_counted_cpu(&id("first"), 3000);
    assert!(state.freeze(&id("first")));
    start(&mut state, container("second", 6, 1));
    state.observe_counted_cpu(&id("second"), 3000);
    assert!(state.unfreeze(&id("first")));
    config.admit_by_history.cpu = false;
    state.reload(config.clone());
    assert!(state.thaw_ready().is_empty());
    config.admit_by_history.cpu = true;
    state.reload(config);
    assert_eq!(state.thaw_ready(), [id("first")]);
}

#[test]
fn a_test_asking_for_more_than_the_pool_is_refused_though_tla_cpus_are_idle() {
    let mut state = pooled("shares");
    assert!(matches!(
        state.submit(container("huge", 9, 1)),
        Err(SubmitError::NeverFits {
            field: "cpus",
            available: 8,
            ..
        })
    ));
    state.submit(container("fits", 8, 1)).unwrap();
}

#[test]
fn a_pool_lends_nothing_and_borrows_nothing() {
    // The TLA side has 4 CPUs: a medium (4) fits, a big (8) would need pool CPUs, which it may not
    // take though it may borrow without a pool.
    let mut state = pooled("shares");
    let medium = start(&mut state, tla("model", Size::Medium));
    assert_eq!(medium.cpus, [8, 9, 10, 11]);
    assert!(state.submit(tla("huge", Size::Big)).is_err());
    ledger().submit(tla("huge", Size::Big)).unwrap();
    // The test in the pool runs beside it, and never on a TLA id.
    let test = start(&mut state, container("test", 8, 1));
    assert_eq!(test.cpus, Vec::<CpuId>::new());
    // With the TLA CPUs busy and the pool idle, a second TLA job waits rather than take pool CPUs.
    let mut state = pooled("shares");
    start(&mut state, tla("one", Size::Medium));
    submit(&mut state, tla("two", Size::Small));
    assert_eq!(admitted_ids(&mut state), ids(&[]));
}

#[test]
fn a_thawed_test_takes_its_pool_share_again_only_when_it_fits() {
    let mut state = pooled("shares");
    start(&mut state, container("a", 6, 1));
    assert!(state.freeze(&id("a")));
    start(&mut state, container("b", 4, 1));
    assert!(state.unfreeze(&id("a")));
    assert!(state.thaw_ready().is_empty(), "6 and 4 CPUs do not fit 8");
    state.finish(&id("b"));
    assert_eq!(state.thaw_ready(), [id("a")]);
}

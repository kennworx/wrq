// Memory aging and order tests; included in the original test module.

const MINUTE_MS: u64 = 60_000;

fn aging_ledger(cpus_held: u32, policy: &str) -> Ledger {
    let mut ledger = Ledger::new(host_with("[0,1,2,3,4,5,6,7,8]", "[]", 120, policy));
    start(&mut ledger, container("running", cpus_held, 68));
    submit(&mut ledger, container("big", 8, 70));
    submit(&mut ledger, container("new", 1, 8));
    ledger
}

// r[verify sched.memory-reservation]
#[test]
fn aging_reservation_holds_until_big_job_starts() {
    let mut ledger = aging_ledger(1, "[admission]\n");
    assert!(ledger.refresh_reservations(31 * MINUTE_MS, |_| Some(0)));
    assert_eq!(
        ledger.waiting_reason(&id("new")).as_deref(),
        Some("held for big: needs 70 GiB, 52 free")
    );
    assert!(ledger.admit_next().is_none());
    assert!(ledger.finish(&id("running")));
    assert_eq!(admitted_ids(&mut ledger), ids(&["big", "new"]));
}

// r[verify sched.memory-expiry]
#[test]
fn aging_reservation_expiry_is_from_activation_and_does_not_renew() {
    let mut ledger = aging_ledger(1, "[admission]\n");
    assert!(!ledger.refresh_reservations(30 * MINUTE_MS, |_| Some(0)));
    assert!(ledger.refresh_reservations(31 * MINUTE_MS, |_| Some(0)));
    assert!(!ledger.refresh_reservations(150 * MINUTE_MS, |_| Some(0)));
    assert!(ledger.admit_next().is_none());
    assert!(!ledger.refresh_reservations(151 * MINUTE_MS, |_| Some(0)));
    assert!(!ledger.refresh_reservations(152 * MINUTE_MS, |_| Some(0)));
    assert_eq!(admitted_ids(&mut ledger), ids(&["new"]));
}

#[test]
fn aging_reservation_saturates_and_restores_its_numeric_deadline() {
    let mut ledger = aging_ledger(1, "[admission]\nreserve_after='1s'\nreserve_max='1s'\n");
    let now = u64::MAX - 1;
    assert!(!ledger.refresh_reservations(now, |_| Some(u64::MAX)));
    assert!(!ledger.refresh_reservations(now, |_| Some(now - 1_000)));
    assert!(ledger.refresh_reservations(now, |_| Some(now - 1_001)));
    let saved = serde_json::to_value(&ledger).unwrap();
    assert_eq!(saved["memory_holds"]["big"], u64::MAX);
    assert!(saved.get("reservation_now").is_none());

    let mut restored: Ledger = serde_json::from_value(saved).unwrap();
    assert!(restored.admit_next().is_none());
    assert!(!restored.refresh_reservations(now, |_| Some(0)));
    assert!(restored.admit_next().is_none());
    assert!(!restored.refresh_reservations(u64::MAX, |_| Some(0)));
    assert!(restored.memory_reservation_active(&id("big")));
    assert_eq!(admitted_ids(&mut restored), ids(&["new"]));
}

#[test]
fn aging_reservation_can_activate_when_cpus_first_fit_late() {
    let mut ledger = aging_ledger(2, "[admission]\n");
    assert!(!ledger.refresh_reservations(31 * MINUTE_MS, |_| Some(0)));
    assert_eq!(admitted_ids(&mut ledger), ids(&["new"]));
    assert!(ledger.finish(&id("running")));
    assert!(ledger.finish(&id("new")));
    start(
        &mut ledger,
        with_priority(container("replacement", 1, 68), 900),
    );
    submit(&mut ledger, container("later", 1, 8));
    assert!(ledger.refresh_reservations(130 * MINUTE_MS, |_| Some(0)));
    assert!(ledger.admit_next().is_none());
}

// r[verify sched.memory-reservation]
#[test]
fn aging_reservation_protects_needed_memory_across_classes() {
    let mut ledger = Ledger::new(host_with(
        "[0,1,2]",
        "[8,9,10,11,12,13,14,15]",
        120,
        "[admission]\n",
    ));
    start(&mut ledger, container("running", 1, 68));
    let mut big = tla("big", Size::Big);
    big.memory_mib = Some(70 * 1024);
    submit(&mut ledger, big);
    submit(&mut ledger, container("new", 1, 8));
    assert!(ledger.refresh_reservations(31 * MINUTE_MS, |_| Some(0)));
    assert!(ledger.admit_next().is_none());
    assert!(ledger.finish(&id("running")));
    // The other class can start once there is enough memory for both.
    assert_eq!(admitted_ids(&mut ledger), ids(&["new", "big"]));
}

#[test]
fn aging_reservation_counts_pool_memory_and_overrun_margin() {
    let mut ledger = Ledger::new(host_with(
        "[0,1,2,3,4,5,6,7,8,9]",
        "[10,11]",
        120,
        "[admit_by_history]\nmemory=true\n[admission]\nreserve_after='1s'\nreserve_max='1m'\n",
    ));
    start(&mut ledger, container("running", 1, 80));
    ledger.observe_counted_memory(&id("running"), 68 * 1024);
    submit(&mut ledger, container("big", 8, 70));
    ledger.observe_counted_memory(&id("big"), 40 * 1024);
    submit(&mut ledger, tla("new", Size::Small));
    assert!(ledger.refresh_reservations(1001, |_| Some(0)));
    assert_eq!(
        ledger.waiting_reason(&id("new")).as_deref(),
        Some("held for big: needs 70 GiB, 52 free")
    );
    assert!(ledger.admit_next().is_none());
}

#[test]
fn aging_reservation_explains_a_held_reclaim() {
    let mut ledger = Ledger::new(host_with_prefix(
        "[0,1]",
        "[8,9]",
        120,
        "lend_tla_as_pool=true\n",
        "[admission]\n",
    ));
    start(&mut ledger, container("fill", 2, 1));
    let borrower = start(&mut ledger, container("borrower", 2, 68));
    assert!(borrower.tests_pool.unwrap().lent);
    assert!(ledger.finish(&id("fill")));
    submit(&mut ledger, container("big", 2, 70));
    let mut model = tla("model", Size::Small);
    model.cpus = Some(1);
    model.memory_mib = Some(8 * 1024);
    submit(&mut ledger, model);
    assert!(ledger.reclaim_plan(&id("model")).is_some());
    assert!(ledger.refresh_reservations(31 * MINUTE_MS, |job| (job == &id("big")).then_some(0)));
    assert!(ledger.reclaim_plan(&id("model")).is_none());
    assert_eq!(
        ledger.waiting_reason(&id("model")).as_deref(),
        Some("held for big: needs 70 GiB, 52 free")
    );
}

// r[verify sched.memory-reservation]
#[test]
fn aging_reservation_is_opt_in() {
    let mut ledger = aging_ledger(1, "");
    assert!(!ledger.refresh_reservations(31 * MINUTE_MS, |_| Some(0)));
    assert_eq!(admitted_ids(&mut ledger), ids(&["new"]));
}
#[test]
fn a_smaller_job_skips_a_blocked_bigger_one() {
    let mut ledger = ledger();
    start(&mut ledger, tla("running-medium", Size::Medium)); // holds 4 of the 8 TLA CPUs
    submit(&mut ledger, tla("big", Size::Big)); // 8 CPUs, may not borrow: blocked
    submit(&mut ledger, tla("small", Size::Small)); // 2 CPUs, behind it
    assert_eq!(admitted_ids(&mut ledger), ids(&["small"]));
    assert_eq!(ledger.waiting_ids(), ids(&["big"]));
}

// r[verify sched.skip-ahead]
#[test]
fn a_smaller_job_skips_a_blocked_bigger_one_of_higher_priority() {
    let mut ledger = ledger();
    start(&mut ledger, tla("running-medium", Size::Medium));
    submit(&mut ledger, with_priority(tla("big", Size::Big), 900));
    submit(&mut ledger, tla("small", Size::Small));
    assert_eq!(admitted_ids(&mut ledger), ids(&["small"]));
}

#[test]
fn a_bigger_job_never_skips_a_smaller_blocked_one() {
    // 20 GiB usable memory. A running job holds 18 of it, so the 1-CPU job below (4 GiB) is blocked
    // on memory while CPUs are plentiful, and the 2-CPU job behind it (1 GiB) would fit but must wait.
    let mut ledger = Ledger::new(host("[0,1,2,3]", "[]", 20));
    start(&mut ledger, container("running", 1, 18));
    submit(&mut ledger, container("small-blocked", 1, 4));
    submit(&mut ledger, container("bigger-behind", 2, 1));
    assert_eq!(ledger.admit_all(), []);
    assert_eq!(
        ledger.waiting_ids(),
        ids(&["small-blocked", "bigger-behind"])
    );
}

#[test]
fn a_job_of_equal_size_never_skips_a_blocked_one() {
    let mut ledger = Ledger::new(host("[0,1,2,3]", "[]", 20));
    start(&mut ledger, container("running", 1, 18));
    submit(&mut ledger, container("blocked", 2, 4));
    submit(&mut ledger, container("same-size", 2, 1));
    assert_eq!(ledger.admit_all(), []);
}

// r[verify sched.skip-ahead]
#[test]
fn a_job_must_be_smaller_than_every_blocked_job_ahead_of_it() {
    // blocked-big (3 CPUs, 4 GiB) and blocked-small (1 CPU, 4 GiB) both wait on memory; the 2-CPU job
    // is smaller than the first but bigger than the second, so it may not pass.
    let mut ledger = Ledger::new(host("[0,1,2,3,4,5]", "[]", 20));
    start(&mut ledger, container("running", 1, 18));
    submit(&mut ledger, container("blocked-big", 3, 4));
    submit(&mut ledger, container("blocked-small", 1, 4));
    submit(&mut ledger, container("middle", 2, 1));
    assert_eq!(ledger.admit_all(), []);
}

// r[verify sched.skip-ahead]
#[test]
fn skip_ahead_is_within_a_class_only() {
    // A blocked TLA job does not hold back a bigger test job: they are different classes.
    let mut ledger = ledger();
    start(&mut ledger, tla("running-medium", Size::Medium));
    submit(&mut ledger, tla("big", Size::Big)); // blocked, waiting
    submit(&mut ledger, container("test", 8, 1)); // 8 CPUs, bigger than nothing in its own class
    assert_eq!(admitted_ids(&mut ledger), ids(&["test"]));
}

// ---- home CPUs and lending -----------------------------------------------------------------

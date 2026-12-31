// Actual room and warmup tests; included in the original test module.

#[test]
fn settling_rounds_up_and_stops_at_the_saturated_deadline() {
    let mut ledger = Ledger::new(host_with(
        "[0,1,2,3]",
        "[]",
        100,
        "[admit_by_load]\nenabled=true\nsettle='30s'\nwarmup='0s'\n",
    ));
    let load = |pct| (0..4).map(|cpu| (cpu, [pct, pct])).collect();
    let started = u64::MAX - 1_001;
    ledger.observe_cpu_loads(load(0.0), started);
    submit(&mut ledger, container("first", 4, 1));
    let first = ledger.admit_next().unwrap();
    assert!(ledger.confirm_pool_start(&first.id, started));
    submit(&mut ledger, container("next", 1, 1));

    for (now, seconds) in [(started - 1, 2), (started, 2), (u64::MAX - 1, 1)] {
        ledger.observe_cpu_loads(load(0.0), now);
        assert_eq!(
            ledger
                .waiting_numbers(&id("next"), &[])
                .unwrap()
                .settle_secs,
            Some(seconds)
        );
        assert_eq!(
            ledger.waiting_reason(&id("next")).unwrap(),
            format!("settling ({seconds} s)")
        );
        assert!(ledger.admit_next().is_none());
    }
    ledger.observe_cpu_loads(load(0.0), u64::MAX);
    assert_eq!(ledger.admit_next().unwrap().id, id("next"));
}

// r[verify sched.load-room]
#[test]
fn target_load_pct_gates_admissions_directly() {
    let config = HostConfig::parse(
        "
[cpus]
general = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
tla = []
[memory]
total = \"128GiB\"
reserve = \"4GiB\"
[admit_by_load]
enabled = true
target_load_pct = 85
hold_pressure_pct = 98
resume_pressure_pct = 75
settle = '30s'
warmup = '0s'
",
    )
    .unwrap();
    let mut ledger = Ledger::new(config);
    let loads = |pct: f64| -> crate::CpuLoads { (0..16).map(|cpu| (cpu, [pct, pct])).collect() };

    // 1. First 8-CPU job starts at 0% load.
    ledger.observe_cpu_loads(loads(0.0), 0);
    ledger.submit(container("j1", 8, 4)).unwrap();
    assert_eq!(ledger.admit_next().unwrap().id, id("j1"));
    ledger.confirm_pool_start(&id("j1"), 0);

    // 2. Second 8-CPU job fits by declaration (8+8=16) immediately even at 50% load.
    ledger.observe_cpu_loads(loads(50.0), 1_000);
    ledger.submit(container("j2", 8, 4)).unwrap();
    assert_eq!(ledger.admit_next().unwrap().id, id("j2"));

    // 2b. Overbooking must wait while j2 (even though non-overbooked) is unconfirmed or within settle_secs.
    ledger.observe_cpu_loads(loads(20.0), 2_000);
    ledger.submit(container("j3", 8, 4)).unwrap();
    assert!(
        ledger.admit_next().is_none(),
        "must not overbook before j2 start is confirmed"
    );
    assert!(ledger
        .waiting_reason(&id("j3"))
        .unwrap()
        .contains("waiting for j2 start confirmation"));
    ledger.confirm_pool_start(&id("j2"), 2_000);
    ledger.observe_cpu_loads(loads(20.0), 10_000);
    assert!(
        ledger.admit_next().is_none(),
        "must not overbook while j2 is still within settle_secs"
    );
    assert!(ledger.expected_start(&id("j3"), &[]).is_some());

    // 3. After j2 settles (32s), at 72.5% load (11.6 busy + 8 = 19.6 > 16): blocked!
    ledger.observe_cpu_loads(loads(72.5), 35_000);
    assert!(
        ledger.admit_next().is_none(),
        "must not overbook when actual_busy + incoming > pool_size"
    );

    // 4. When actual load drops to 37.5% (6.0 busy + 8 = 14.0 <= 16), j3 overbooks cleanly.
    ledger.observe_cpu_loads(loads(37.5), 36_000);
    assert_eq!(ledger.admit_next().unwrap().id, id("j3"));
    ledger.confirm_pool_start(&id("j3"), 36_000);

    // 5. Next overbooked job waits for settle_secs, then admits when actual_busy + incoming <= 16.
    ledger.observe_cpu_loads(loads(50.0), 40_000);
    ledger.submit(container("j4", 4, 4)).unwrap();
    assert!(ledger.admit_next().is_none(), "must wait for settle_secs");
    assert!(ledger.expected_start(&id("j4"), &[]).is_some());
    ledger.observe_cpu_loads(loads(50.0), 70_000);
    assert_eq!(ledger.admit_next().unwrap().id, id("j4"));
    ledger.confirm_pool_start(&id("j4"), 70_000);

    // 6. Once load >= target_load_pct (85%), overbooking is strictly blocked (counted as declared).
    ledger.observe_cpu_loads(loads(85.0), 110_000);
    ledger.submit(container("j5", 1, 4)).unwrap();
    assert!(ledger.admit_next().is_none());
    let wait = ledger.waiting_reason(&id("j5")).unwrap();
    assert!(
        wait.contains("pool load 85.0% (admitting below 85%)"),
        "{wait}"
    );
    assert!(ledger.note_borrower_may_be_on_tests(&id("unknown")));
    assert!(!ledger.note_borrower_may_be_on_tests(&id("unknown")));
}

#[test]
fn warmup_secs_counts_warming_jobs_at_declared_cpus_until_elapsed() {
    let config = HostConfig::parse(
        "
[cpus]
general = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
tla = []
[memory]
total = \"128GiB\"
reserve = \"4GiB\"
[admit_by_load]
enabled = true
target_load_pct = 95
hold_pressure_pct = 98
resume_pressure_pct = 75
settle = '30s'
",
    )
    .unwrap();
    assert_eq!(config.admit_by_load.warmup_secs, 60);
    let mut ledger = Ledger::new(config);
    let pool = |pct: f64| -> crate::CpuLoads { (0..16).map(|cpu| (cpu, [pct, pct])).collect() };

    // Two 8-CPU jobs start on a 16-CPU pool at t=0 and t=1s (fit by declaration).
    ledger.observe_cpu_loads(pool(0.0), 0);
    ledger.submit(container("dtest", 8, 4)).unwrap();
    assert_eq!(ledger.admit_next().unwrap().id, id("dtest"));
    ledger.confirm_pool_start(&id("dtest"), 0);

    ledger.observe_cpu_loads(pool(5.0), 1_000);
    ledger.submit(container("quint", 8, 4)).unwrap();
    assert_eq!(ledger.admit_next().unwrap().id, id("quint"));
    ledger.confirm_pool_start(&id("quint"), 1_000);

    // At t=18s, 40s, and 59.999s, pool load is still low (10% = 1.6 CPUs), even past settle_secs (31s),
    // but both jobs are still in their 60s warm-up window so they count at 8 + 8 = 16 declared CPUs.
    ledger.submit(container("soundness", 4, 4)).unwrap();
    for t in [18_000, 40_000, 59_999] {
        ledger.observe_cpu_loads(pool(10.0), t);
        assert!(
            ledger.admit_next().is_none(),
            "must not overbook during warmup at t={t}ms"
        );
    }
    let reason = ledger.waiting_reason(&id("soundness")).unwrap();
    assert!(reason.contains("ramp"), "expected ramp in reason: {reason}");

    // At t=60.999s, dtest (started 0s) is settled (1.6 CPUs actual) while quint (started 1s) is still
    // warming up (8 CPUs declared): 1.6 + 8 = 9.6 CPUs used -> an 8-CPU job still waits (9.6 + 8 > 16).
    assert!(ledger.withdraw(&id("soundness")));
    ledger.submit(container("gate", 8, 4)).unwrap();
    ledger.observe_cpu_loads(pool(10.0), 60_999);
    assert!(
        ledger.admit_next().is_none(),
        "must still count quint at declared 8 CPUs at t=60999ms"
    );

    // At t=61s, both dtest (0s) and quint (1s) have passed warmup_secs=60.
    // Now actual load (25% = 4.0 CPUs) governs: 4.0 + 8 = 12.0 <= 16 -> admitted.
    ledger.observe_cpu_loads(pool(25.0), 61_000);
    assert_eq!(ledger.admit_next().unwrap().id, id("gate"));
}

// r[verify sched.warmup]
#[test]
fn warmup_secs_mixes_settled_actual_use_with_warming_declared_cpus_and_is_configurable() {
    let config = HostConfig::parse(
        "
[cpus]
general = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
tla = []
[memory]
total = \"128GiB\"
reserve = \"4GiB\"
[admit_by_load]
enabled = true
target_load_pct = 95
hold_pressure_pct = 98
resume_pressure_pct = 75
settle = '10s'
warmup = '120s'
",
    )
    .unwrap();
    let mut ledger = Ledger::new(config);
    let pool = |pct: f64| -> crate::CpuLoads { (0..16).map(|cpu| (cpu, [pct, pct])).collect() };

    // Settled 8-CPU job started at t=0.
    ledger.observe_cpu_loads(pool(0.0), 0);
    ledger.submit(container("settled", 8, 4)).unwrap();
    assert_eq!(ledger.admit_next().unwrap().id, id("settled"));
    ledger.confirm_pool_start(&id("settled"), 0);

    // Warming 4-CPU job started at t=150s (fits by declaration: 8 + 4 = 12 <= 16).
    ledger.observe_cpu_loads(pool(25.0), 150_000);
    ledger.submit(container("warming", 4, 4)).unwrap();
    assert_eq!(ledger.admit_next().unwrap().id, id("warming"));
    ledger.confirm_pool_start(&id("warming"), 150_000);

    // At t=170s (past settle_secs=10, inside warmup_secs=120 for `warming`):
    // Pool actual busy is 4.5 CPUs (4.0 settled + 0.5 warming). `warming` has measured 0.5 CPUs,
    // so ramp adds (4.0 - 0.5) = 3.5 CPUs -> effective busy = 8.0 CPUs, leaving 8.0 CPUs room.
    ledger.observe_load_profile(
        id("warming"),
        "warming".into(),
        Some(150_000),
        None,
        Some(500),
    );
    ledger.observe_cpu_loads(pool(4.5 / 16.0 * 100.0), 170_000);

    // 10-CPU job needs 10 > 8.0 room -> blocked.
    ledger.submit(container("too-big", 10, 4)).unwrap();
    assert!(ledger.admit_next().is_none());
    assert!(ledger.withdraw(&id("too-big")));

    // 8-CPU job needs 8 <= 8.0 room -> admitted.
    ledger.submit(container("fits-room", 8, 4)).unwrap();
    assert_eq!(ledger.admit_next().unwrap().id, id("fits-room"));
    ledger.confirm_pool_start(&id("fits-room"), 170_000);

    // Custom warmup_secs=120 still protects `warming` at t=269s (119s elapsed) and `fits-room` at t=289s.
    ledger.submit(container("later", 8, 4)).unwrap();
    ledger.observe_cpu_loads(pool(10.0), 269_000);
    assert!(ledger.admit_next().is_none());

    // After both `warming` (270s) and `fits-room` (290s) finish their 120s warm-up, low load admits `later`.
    ledger.observe_cpu_loads(pool(10.0), 290_000);
    assert_eq!(ledger.admit_next().unwrap().id, id("later"));
}

// r[verify sched.warmup]
#[test]
fn warmup_secs_handles_unconfirmed_starts_declared_floor_and_reclaim_age() {
    let config = HostConfig::parse(
        "
lend_tla_as_pool = true
[cpus]
general = [0, 1, 2, 3, 4, 5, 6, 7]
tla = [8, 9, 10, 11]
[memory]
total = \"128GiB\"
reserve = \"4GiB\"
[admit_by_load]
enabled = true
target_load_pct = 95
hold_pressure_pct = 98
resume_pressure_pct = 75
settle = '0s'
warmup = '60s'
",
    )
    .unwrap();
    let mut ledger = Ledger::new(config);
    let pool = |pct: f64| -> crate::CpuLoads { (0..12).map(|cpu| (cpu, [pct, pct])).collect() };

    // 1. Unconfirmed start counts as warming up even if actual_busy < measured.
    ledger.observe_cpu_loads(pool(0.0), 0);
    ledger.submit(container("j1", 8, 4)).unwrap();
    assert_eq!(ledger.admit_next().unwrap().id, id("j1"));
    // Fill lent pool with j2 (4 CPUs) so tests pool overbooking must be checked for j3.
    ledger.submit(container("j2", 4, 4)).unwrap();
    let j2 = ledger.admit_next().unwrap();
    assert_eq!(j2.id, id("j2"));
    assert!(j2.tests_pool.as_ref().unwrap().lent);
    ledger.confirm_pool_start(&id("j2"), 100_000);

    // While j1 is still unconfirmed (pool_starts[j1] == (None, false)), even with
    // measured=6.0 > actual_busy=0.8 (10% of 8), j1 counts at its declared 8 CPUs and blocks j3.
    ledger.observe_load_profile(id("j1"), "j1".into(), Some(0), None, Some(6_000));
    ledger.observe_cpu_loads(pool(10.0), 100_000);
    ledger.submit(container("j3", 4, 4)).unwrap();
    assert!(
        ledger.admit_next().is_none(),
        "unconfirmed j1 must block j3 during warmup"
    );

    // 2. Confirm j1 at t=100s; with measured=6.0 > actual_busy=0.8 (10% of 8), declared floor (8.0) still holds.
    ledger.confirm_pool_start(&id("j1"), 100_000);
    ledger.observe_cpu_loads(pool(10.0), 120_000);
    assert!(
        ledger.admit_next().is_none(),
        "declared floor must hold when actual_busy < measured during warmup"
    );

    // 3. Reclaim j2 onto the tests pool at t=200s after both j1 and j2 passed warmup (started 100s).
    // apply_reclaim records j2's original start (100s) in ramp_starts_before_reclaim
    // so confirming j2 on tests at t=200s does NOT restart a 60s warmup.
    assert!(ledger.withdraw(&id("j3")));
    ledger.observe_cpu_loads(pool(10.0), 200_000);
    ledger.submit(tla("model", Size::Small)).unwrap();
    let plan = ledger.next_reclaim().unwrap();
    assert!(ledger.apply_reclaim(&plan));
    assert_eq!(ledger.admit_next().unwrap().id, id("model"));
    assert!(ledger.confirm_pool_start(&id("j2"), 200_000));
    // Now j1 (8 CPUs, started 100s) and j2 (4 CPUs, original start 100s) are both on tests pool
    // and past warmup_secs=60; at 10% load (0.8 busy), j3 (4 CPUs) fits (0.8 + 4.0 <= 8.0).
    ledger.submit(container("j3", 4, 4)).unwrap();
    assert_eq!(ledger.admit_next().unwrap().id, id("j3"));
}

// r[verify sched.reserved-pool]
#[test]
fn cpu_reservation_non_fitting_head_and_critical_lent_block() {
    // 1. Non-fitting aged head on both pools exercises cpu_reservation_reason + permits.
    let mut state = cpu_reservation_fixture("");
    let mut config = state.config().clone();
    config.lend_tla_as_pool = true;
    state.reload(config);
    for job in ["small-1", "small-2", "small-3"] {
        assert!(state.withdraw(&id(job)));
    }
    // Occupy both pools beyond declaration so head (8 CPUs) cannot fit either at 80% load.
    submit(&mut state, container("tests-occ", 1, 1));
    assert!(
        !state
            .admit_matching(|j| j == &id("tests-occ"))
            .unwrap()
            .tests_pool
            .unwrap()
            .lent
    );
    state.confirm_pool_start(&id("tests-occ"), 500);
    refresh_cpu_reservation(&mut state, 1_000, 90.0, 0.0);
    submit(&mut state, container("lent-occ", 8, 1));
    assert!(
        state
            .admit_matching(|j| j == &id("lent-occ"))
            .unwrap()
            .tests_pool
            .unwrap()
            .lent
    );
    state.confirm_pool_start(&id("lent-occ"), 1_000);
    submit(&mut state, container("small", 5, 1));
    refresh_cpu_reservation(&mut state, 660_001, 70.0, 70.0);
    refresh_cpu_reservation(&mut state, 660_002, 80.0, 80.0);
    let head_reason = state.waiting_reason(&id("head")).unwrap();
    assert!(head_reason.starts_with("reserving:"), "{head_reason}");
    let small_reason = state.waiting_reason(&id("small")).unwrap();
    assert!(small_reason.contains("held for head"), "{small_reason}");

    // 1b. FittingRoute::still_fits(self.lent = true) and ReservedCpuRoom::permits shared-memory check.
    let mut lent_route = cpu_reservation_fixture("");
    let mut cfg = lent_route.config().clone();
    cfg.lend_tla_as_pool = true;
    lent_route.reload(cfg);
    for job in ["small-1", "small-2", "small-3"] {
        assert!(lent_route.withdraw(&id(job)));
    }
    submit(&mut lent_route, container("t-extra", 2, 1));
    lent_route.admit_matching(|j| j == &id("t-extra")).unwrap();
    lent_route.confirm_pool_start(&id("t-extra"), 0);
    // big-mem fits tests CPUs (2), but takes too much host memory for head (8 GiB) to still fit.
    let usable_gib = lent_route.config().usable_memory_mib() / 1024;
    let remaining_gib = usable_gib.saturating_sub(2);
    submit(
        &mut lent_route,
        container("big-mem", 2, remaining_gib.max(1)),
    );
    submit(&mut lent_route, container("small-t", 2, 1));
    // At 70% tests (10/16 declared, 4.8 free < 8) and 0% lent (0/12 declared):
    // head (8) fits lent; big-mem is blocked by !leaves_shared_room, while small-t fits tests.
    refresh_cpu_reservation(&mut lent_route, 660_001, 70.0, 0.0);
    assert!(lent_route.admit_matching(|j| j == &id("big-mem")).is_none());
    let small_t = lent_route
        .admit_matching(|j| j == &id("small-t"))
        .expect("small-t can use tests while head fits lent");
    assert!(!small_t.tests_pool.unwrap().lent);
    // A pinned TLA job (tests_pool: None) is always permitted by ReservedCpuRoom::permits.
    submit(&mut lent_route, tla("tla-pinned", Size::Small));
    let pinned = lent_route
        .admit_matching(|j| j == &id("tla-pinned"))
        .expect("pinned TLA job bypasses pool CPU reservation");
    assert!(pinned.tests_pool.is_none());

    // 2. Blocked critical job prevents a smaller non-critical job from skipping ahead on lent,
    // while another critical job is still allowed on lent.
    let mut crit = load_aware_lending();
    start(&mut crit, container("t-fill", 4, 1));
    start(&mut crit, container("l-fill", 4, 1));
    crit.confirm_pool_start(&id("t-fill"), 0);
    crit.confirm_pool_start(&id("l-fill"), 0);
    // Tests pool is braked (90%), lent pool has 4/8 declared at 60% load (3.2 free):
    // crit-big (8 CPUs) is blocked on lent, so plain-small (1 CPU) must NOT skip ahead on lent,
    // whereas crit-small (1 CPU, critical) IS allowed on lent.
    crit.observe_cpu_loads(pool_readings(90.0, 60.0), 40_000);
    crit.submit(container("crit-big", 8, 1)).unwrap();
    crit.mark_critical(&id("crit-big"));
    crit.submit(container("plain-small", 1, 1)).unwrap();
    assert!(crit.admit_next().is_none());
    crit.submit(container("crit-small", 1, 1)).unwrap();
    crit.mark_critical(&id("crit-small"));
    let admitted = crit.admit_next().expect("critical job may use lent");
    assert_eq!(admitted.id, id("crit-small"));
}

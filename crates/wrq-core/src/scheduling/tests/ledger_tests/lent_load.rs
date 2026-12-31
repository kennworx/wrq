// Lent load tests; included in the original test module.

fn load_aware_lending() -> Ledger {
    let mut config = host_with(
        "[0,1,2,3]",
        "[4,5,6,7,8,9,10,11]",
        100,
        "[admit_by_load]\nenabled=true\nwarmup='0s'\n",
    );
    config.lend_tla_as_pool = true;
    let mut ledger = Ledger::new(config);
    ledger.observe_cpu_loads(pool_readings(0.0, 0.0), 0);
    ledger
}

fn start_lent_resident(state: &mut Ledger) {
    let mut config = state.config().clone();
    config.admit_by_load.enabled = false;
    state.reload(config.clone());
    assert!(
        start(state, container("lent", 8, 1))
            .tests_pool
            .unwrap()
            .lent
    );
    config.admit_by_load.enabled = true;
    state.reload(config);
    flat_load_profile(state, "lent", 1_000);
}

fn pool_readings(tests: f64, lent: f64) -> crate::CpuLoads {
    (0..12)
        .map(|id| (id, [if id < 4 { tests } else { lent }; 2]))
        .collect()
}

// r[verify sched.load-routing]
#[test]
fn lent_load_admission_uses_its_own_load() {
    let mut state = load_aware_lending();
    start(&mut state, container("tests", 4, 1));
    start_lent_resident(&mut state);
    submit(&mut state, container("over", 1, 1));
    state.observe_cpu_loads(pool_readings(86.0, 85.0), 40_000);
    assert!(state.admit_next().is_none());
    assert!(state
        .waiting_reason(&id("over"))
        .unwrap()
        .contains("pool load 85.0%"));
    state.observe_cpu_loads(pool_readings(86.0, 84.0), 42_000);
    assert!(state.admit_next().unwrap().tests_pool.unwrap().lent);
}

// r[verify sched.ci-lending]
#[test]
fn ci_lending_uses_the_tests_pool_first_and_obeys_lent_load() {
    let mut state = load_aware_lending();
    let mut config = state.config().clone();
    config.lend_ci_as_pool = true;
    state.reload(config);
    state
        .submit_ci(container("ci-tests", 4, 1), Some("ci"))
        .unwrap();
    assert!(!state.admit_next().unwrap().tests_pool.unwrap().lent);
    start_lent_resident(&mut state);
    state
        .submit_ci(container("ci-lent", 1, 1), Some("ci"))
        .unwrap();
    state.observe_cpu_loads(pool_readings(86.0, 85.0), 40_000);
    assert!(state.admit_next().is_none());
    assert!(state
        .waiting_reason(&id("ci-lent"))
        .unwrap()
        .contains("pool load 85.0%"));
    state.observe_cpu_loads(pool_readings(86.0, 84.0), 42_000);
    let borrower = state.admit_next().unwrap();
    assert_eq!(borrower.id, id("ci-lent"));
    assert!(borrower.tests_pool.unwrap().lent);
}

// r[verify sched.lend-reclaim]
#[test]
fn lent_load_reclaim_ignores_lent_brake_and_leaves_no_capacity_when_all_ids_return() {
    let mut state = load_aware_lending();
    start(&mut state, container("tests", 4, 1));
    start_lent_resident(&mut state);
    state.observe_cpu_loads(pool_readings(86.0, 10.0), 40_000);
    start(&mut state, container("over", 1, 1));
    state.observe_cpu_loads(pool_readings(86.0, 95.0), 41_000);
    let mut shrunk = state.clone();
    submit(&mut shrunk, tla("half", Size::Medium));
    let plan = shrunk.next_reclaim().unwrap();
    assert_eq!(plan.lent_cpus.len(), 4);
    assert!(shrunk.apply_reclaim(&plan));
    assert_eq!(shrunk.admit_next().unwrap().id, id("half"));
    assert_eq!(shrunk.lent_pool_ids(), plan.lent_cpus);
    submit(&mut state, tla("model", Size::Big));
    let plan = state.next_reclaim().unwrap();
    assert_eq!(plan.borrowers, vec![id("lent"), id("over")]);
    assert!(state.apply_reclaim(&plan));
    assert_eq!(state.admit_next().unwrap().id, id("model"));
    assert!(state.lent_pool_ids().is_empty());
    assert_eq!(state.pool_load(&state.lent_pool_ids(), 41_000), None);
    submit(&mut state, container("waiting", 1, 1));
    assert!(state.admit_next().is_none());
}

// r[verify sched.load-brake]
#[test]
fn lent_load_brake_holds_declared_capacity_until_both_windows_allow_release() {
    let mut state = load_aware_lending();
    let mut config = state.config().clone();
    config.admit_by_load.hold_pressure_pct = 50;
    config.admit_by_load.resume_pressure_pct = 25;
    state.reload(config);
    start(&mut state, container("tests", 4, 1));
    submit(&mut state, container("waiting", 1, 1));
    for (at, reading) in [
        (40_000, [50.0, 30.0]),
        (41_000, [26.0, 30.0]),
        (42_000, [25.0, 50.0]),
    ] {
        let mut loads = pool_readings(75.0, 0.0);
        for cpu in 4..12 {
            loads.insert(cpu, reading);
        }
        state.observe_cpu_loads(loads, at);
        assert!(state.admit_next().is_none());
        assert!(state
            .waiting_reason(&id("waiting"))
            .unwrap()
            .contains("admission brake holding"));
    }
    let numbers = state.waiting_numbers(&id("waiting"), &[]).unwrap();
    assert!(crate::waiting_sentence(&numbers).contains("lent pool: admission brake holding"));
    state.observe_cpu_loads(pool_readings(25.0, 25.0), 43_000);
    assert!(state.admit_next().unwrap().tests_pool.unwrap().lent);
}

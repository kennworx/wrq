// Load brake tests; included in the original test module.

#[test]
fn load_brake_holds_admissions_and_releases_with_hysteresis() {
    let cpus = "[0,1,2,3,4,5,6,7]";
    let mut state = Ledger::new(host_with(
        cpus,
        "[]",
        100,
        "[admit_by_history]\ncpu=true\n[admit_by_load]\nenabled=true\nhold_pressure_pct=10\nresume_pressure_pct=5\nwarmup_secs=0\n",
    ));
    state.observe_cpu_loads(loads(0.0, 0.0), 0);
    submit(&mut state, container("running", 6, 1));
    flat_load_profile(&mut state, "running", 1000);
    let running = state.admit_next().unwrap();
    assert!(state.confirm_pool_start(&running.id, 0));
    submit(&mut state, container("over", 3, 1));
    submit(&mut state, container("fits", 2, 1));
    flat_load_profile(&mut state, "over", 2_000);
    state.observe_counted_cpu(&id("running"), 1000);
    state.observe_cpu_loads(loads(14.0, 2.0), 41_000);
    assert!(state.admit_next().is_none());
    assert_eq!(state.running().first(), Some(&running));
    assert_eq!(
        state.waiting_reason(&id("over")).as_deref(),
        Some("pool load 14.0% (holding at 10%, releasing at 5%)")
    );
    let numbers = state.waiting_numbers(&id("over"), &[]).unwrap();
    assert_eq!(numbers.brake_reason, state.waiting_reason(&id("over")));
    assert!(crate::waiting_sentence(&numbers).contains("pool load 14.0%"));
    let mut missing = state.clone();
    missing.observe_cpu_loads(Default::default(), 41_500);
    assert!(missing.admit_next().is_none());
    let mut off = state.clone();
    let mut config = off.config().clone();
    config.admit_by_load.enabled = false;
    off.reload(config);
    off.observe_cpu_loads(loads(99.0, 99.0), 41_500);
    assert_eq!(off.admit_next().unwrap().id, id("over"));
    for (now, fast, slow) in [(42_000, 10.0, 2.0), (43_000, 7.0, 2.0), (44_000, 5.0, 10.0)] {
        state.observe_cpu_loads(loads(fast, slow), now);
        assert!(state.admit_next().is_none());
    }
    state.observe_cpu_loads(loads(5.0, 9.0), 45_000);
    assert_eq!(state.admit_next().unwrap().id, id("over"));
    assert_eq!(state.brake_totals(), (4000, 2));
}

#[test]
fn load_brake_does_not_count_an_admission_blocked_by_the_load_gate() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_load.enabled = true;
    config.admit_by_load.hold_pressure_pct = 90;
    config.admit_by_load.resume_pressure_pct = 75;
    state.reload(config);
    start(&mut state, container("first", 8, 1));
    submit(&mut state, container("over", 1, 1));
    state.observe_cpu_loads(loads(95.0, 80.0), 40_000);
    assert!(state.admit_next().is_none());
    assert_eq!(state.brake_totals().1, 0);
    assert!(state
        .waiting_numbers(&id("over"), &[])
        .unwrap()
        .brake_reason
        .is_none());
}

#[test]
fn load_brake_checks_host_declarations_for_lent_and_exclusive_ids() {
    for lent in [true, false] {
        let mut config = host_with(
            "[0,1,2,3]",
            "[4,5,6,7]",
            100,
            "[admit_by_history]\ncpu=true\n[admit_by_load]\nenabled=true\nhold_pressure_pct=10\nresume_pressure_pct=5\ntarget_load_pct=100\nwarmup_secs=0\n",
        );
        config.lend_tla_as_pool = lent;
        let mut state = Ledger::new(config);
        start(&mut state, container("first", 4, 1));
        flat_load_profile(&mut state, "first", 250);
        state.observe_cpu_loads(loads(0.0, 0.0), 40_000);
        submit(&mut state, container("second", 4, 1));
        state.mark_ci(&id("second")); // Keep the overbooking in tests, not a lent fit.
        state.observe_load_demand([(id("second"), (1_000, 1_000))].into());
        assert!(state.admit_next().is_some());
        assert!(state.confirm_pool_start(&id("second"), 40_000));
        if lent {
            submit(&mut state, container("waiting", 1, 1));
        } else {
            submit(&mut state, tla("waiting", Size::Small));
        }
        state.observe_cpu_loads(pool_readings(10.0, 0.0), 41_000);
        if !lent {
            assert!(state.admit_next().is_none());
            assert!(state
                .waiting_numbers(&id("waiting"), &[])
                .unwrap()
                .brake_reason
                .is_some());
            state.finish(&id("second"));
        }
        let admission = state.admit_next().unwrap();
        assert_eq!(admission.tests_pool.as_ref().is_some_and(|s| s.lent), lent);
    }
}

#[test]
fn load_brake_rechecks_last_reading_on_reload() {
    for enabled in [false, true] {
        let mut state = pooled("limit");
        let mut config = state.config().clone();
        config.admit_by_history.cpu = true;
        config.admit_by_load.enabled = enabled;
        config.admit_by_load.hold_pressure_pct = 20;
        config.admit_by_load.resume_pressure_pct = 5;
        state.reload(config.clone());
        start(&mut state, container("running", 8, 1));
        state.observe_counted_cpu(&id("running"), 1000);
        state.observe_cpu_loads(loads(14.0, 2.0), 1000);
        submit(&mut state, container("over", 3, 1));
        config.admit_by_load.enabled = true;
        config.admit_by_load.hold_pressure_pct = 10;
        state.reload(config);
        assert!(state.admit_next().is_none());
    }
}

#[test]
fn load_brake_does_not_mask_a_blocked_skip_ahead() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_load.enabled = true;
    config.admit_by_load.hold_pressure_pct = 10;
    config.admit_by_load.resume_pressure_pct = 5;
    config.admit_by_load.warmup_secs = 0;
    state.reload(config);
    start(&mut state, container("running", 8, 99));
    flat_load_profile(&mut state, "running", 1000);
    state.observe_counted_cpu(&id("running"), 1000);
    submit(&mut state, container("earlier", 2, 2));
    submit(&mut state, container("later", 3, 1));
    state.observe_load_demand([(id("later"), (1_500, 1_500))].into());
    state.observe_cpu_loads(loads(14.0, 2.0), 40_000);
    assert!(state.admit_next().is_none());
    assert_eq!(
        state.waiting_reason(&id("later")).as_deref(),
        Some("earlier queued job")
    );
    assert!(state
        .waiting_numbers(&id("later"), &[])
        .unwrap()
        .brake_reason
        .is_none());
    assert_eq!(state.brake_totals(), (0, 0));
}

#[test]
fn load_brake_holds_reclaim_without_moving_borrowers() {
    let mut state = lent_with_waiting_model();
    let mut config = state.config().clone();
    config.admit_by_load.enabled = true;
    config.admit_by_load.hold_pressure_pct = 10;
    config.admit_by_load.resume_pressure_pct = 5;
    state.reload(config);
    assert!(state.withdraw(&id("model")));
    submit(&mut state, tla("model", Size::Medium));
    let plan = state.next_reclaim().unwrap();
    let running = state.running().to_vec();
    state.observe_cpu_loads(loads(14.0, 2.0), 1000);
    assert!(state.select_reclaim().is_none());
    assert!(state.select_reclaim().is_none());
    assert_eq!(state.brake_totals(), (0, 1));
    assert!(!state.apply_reclaim(&plan));
    assert_eq!(state.running(), running);
    let numbers = state.waiting_numbers(&id("model"), &[]).unwrap();
    assert!(numbers.brake_reason.unwrap().contains("pool load 14.0%"));
    state.observe_cpu_loads(loads(5.0, 2.0), 2000);
    assert_eq!(state.next_reclaim(), Some(plan));
}

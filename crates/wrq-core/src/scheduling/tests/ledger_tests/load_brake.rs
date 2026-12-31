// Load brake tests; included in the original test module.

// r[verify sched.load-readings]
#[test]
fn pool_load_keeps_the_exact_freshness_boundary_and_clamps_future_samples() {
    let mut state = pooled("limit");
    state.observe_cpu_loads_at(loads(14.0, 2.0), 10_000, 11_000);

    let reading = state.pool_load(&[0], 10_000).unwrap();
    assert_eq!(state.pool_load(&[0], 9_999), Some(reading));
    assert_eq!(state.pool_load(&[0], 15_000), Some(reading));
    assert_eq!(state.pool_load(&[0], 15_001), None);
}

#[test]
fn load_accounting_restores_numeric_totals_and_adds_only_forward_brake_time() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_load.enabled = true;
    state.reload(config);
    let mut saved = serde_json::to_value(state).unwrap();
    saved["brake_held_ms"] = serde_json::json!(251);
    saved["overbooked_ms"] = serde_json::json!(673);
    let mut restored: Ledger = serde_json::from_value(saved).unwrap();
    restored.observe_cpu_loads(loads(100.0, 100.0), 10_000);
    restored.update_load_brake(9_000);
    assert_eq!(restored.brake_totals(), (251, 0));
    restored.update_load_brake(9_125);
    assert_eq!(restored.brake_totals(), (376, 0));
    assert_eq!(restored.overbooking_totals(), (673, 0));
    let saved = serde_json::to_value(restored).unwrap();
    assert_eq!(saved["brake_held_ms"], 376);
    assert_eq!(saved["overbooked_ms"], 673);
}

#[test]
fn load_accounting_caps_totals_at_the_numeric_snapshot_limit() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_load.enabled = true;
    state.reload(config);
    let mut saved = serde_json::to_value(state).unwrap();
    saved["brake_held_ms"] = serde_json::json!(u64::MAX - 1);
    let mut restored: Ledger = serde_json::from_value(saved).unwrap();
    restored.observe_cpu_loads(loads(100.0, 100.0), 0);
    restored.update_load_brake(2);
    assert_eq!(restored.brake_totals(), (u64::MAX, 0));
    assert_eq!(
        serde_json::to_value(restored).unwrap()["brake_held_ms"],
        u64::MAX
    );
}

#[test]
fn load_hold_reason_reports_only_completed_seconds() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_load.enabled = true;
    config.admit_by_load.resume_pressure_pct = 75;
    state.reload(config);
    state.observe_cpu_loads(loads(0.0, 0.0), 0);
    let job = id("frozen");
    start(&mut state, container("frozen", 2, 1));
    state.freeze_by_load(&job, 90.0, None, 1_000);

    for (now, age) in [(999, 0), (1_999, 0), (2_000, 1)] {
        assert_eq!(
            state.load_freeze_reason(&job, now),
            Some(format!(
                "tests pool: job frozen by load at avg10 90.0%; load hold {age} s; thaws at avg10 75%, now 0.0%"
            ))
        );
    }
    let stale = state.load_freeze_reason(&job, 5_001).unwrap();
    assert!(stale.ends_with("load hold 4 s; thaws at avg10 75%, waiting for a fresh reading"));
    state.note_load_thaw_requested(&job);
    let thaw = state.load_freeze_reason(&job, 5_001).unwrap();
    assert!(thaw.ends_with("load hold 4 s; awaiting runner thaw confirmation"));
}

// r[verify sched.load-brake]
#[test]
fn load_brake_holds_admissions_and_releases_with_hysteresis() {
    let cpus = "[0,1,2,3,4,5,6,7]";
    let mut state = Ledger::new(host_with(
        cpus,
        "[]",
        100,
        "[admit_by_history]\ncpu=true\n[admit_by_load]\nenabled=true\nhold_pressure_pct=10\nresume_pressure_pct=5\nwarmup='0s'\n",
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
            "[admit_by_history]\ncpu=true\n[admit_by_load]\nenabled=true\nhold_pressure_pct=10\nresume_pressure_pct=5\ntarget_load_pct=100\nwarmup='0s'\n",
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

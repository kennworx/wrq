// Load admission tests; included in the original test module.

// r[verify sched.load-entry]
#[test]
fn idle_tests_admit_with_observed_staged_borrowers_and_ramp() {
    let mut ledger = idle_tests_replay(50, 400_000);
    // 13.6 target - 1.76 busy - (5 - 1.3) ramp - 0.1 potentially inbound = 8.04.
    assert_eq!(ledger.clone().admit_next().unwrap().id, id("next"));

    // Committing the reclaim moves the borrowers into the tests ledger without
    // restarting their attempts or ramp reservations.
    submit(&mut ledger, tla("model", Size::Big));
    let reclaim = ledger.reclaim_plan(&id("model")).unwrap();
    assert!(ledger.apply_reclaim(&reclaim));
    assert_eq!(ledger.admit_next().unwrap().id, id("model"));
    for name in ["staged-a", "staged-b"] {
        ledger.confirm_pool_start(&id(name), 860_000);
    }
    ledger.observe_cpu_loads(burst_loads(11.0, 0.0), 900_000);
    let admitted = ledger.admit_next().unwrap();
    assert_eq!(admitted.id, id("next"));
    assert!(!admitted.tests_pool.unwrap().lent);
}

// r[verify sched.load-room]
#[test]
fn load_overbooking_checks_declared_cores_not_the_newcomers_profile() {
    let mut ledger = cover_pool(false);
    submit(&mut ledger, container("cover", 12, 1));
    // Observed demo/cover CPU shape; the earlier clean attempts are synthetic.
    ledger.observe_load_demand([(id("cover"), (2_068, 9_772))].into());
    assert!(
        ledger.clone().admit_next().is_none(),
        "only the clean median fits"
    );
    let mut profile = vec![Some(2_068); 84];
    profile[83] = Some(11_506);
    ledger.observe_load_profile(
        id("cover"),
        "demo/cover".into(),
        None,
        Some(profile.clone()),
        None,
    );
    assert!(
        ledger.clone().admit_next().is_none(),
        "a quiet startup does not reduce the declared demand"
    );
    profile[29] = Some(11_506);
    ledger.observe_load_profile(id("cover"), "demo/cover".into(), None, Some(profile), None);
    assert!(
        ledger.clone().admit_next().is_none(),
        "neither history profile changes declared demand"
    );
    ledger.observe_cpu_loads(loads(5.0, 5.0), 401_000);
    assert_eq!(ledger.admit_next().unwrap().id, id("cover"));
}

#[test]
fn large_borrower_uses_idle_lent_cpus_without_tests_headroom() {
    let mut ledger = cover_pool(true);
    start(&mut ledger, container("fill", 4, 1));
    submit(&mut ledger, container("gate", 8, 1));
    let readings = |tests, lent| {
        (0..28)
            .map(|cpu| (cpu, [if cpu < 16 { tests } else { lent }; 2]))
            .collect()
    };
    ledger.observe_cpu_loads(readings(74.0, 95.0), 401_000);
    assert!(ledger.admit_next().is_none());
    let reason = ledger.waiting_reason(&id("gate")).unwrap();
    assert!(
        reason.contains("admission brake holding at 95.0%"),
        "{reason}"
    );
    let sentence = crate::waiting_sentence(&ledger.waiting_numbers(&id("gate"), &[]).unwrap());
    assert!(sentence.contains("needs 8, best pool has"), "{sentence}");
    assert!(
        sentence.contains("admission brake holding at 95.0%"),
        "{sentence}"
    );
    for text in [&reason, &sentence] {
        assert_eq!(text.matches("needs 8").count(), 1, "{text}");
        assert!(!text.contains("free lent CPUs"), "{text}");
    }
    ledger.observe_cpu_loads(readings(74.0, 3.0), 402_000);
    let share = ledger.admit_next().unwrap().tests_pool.unwrap();
    assert!(share.lent);
    assert_eq!(share.ids, (16..28).collect::<Vec<_>>());
}

// r[verify sched.pool-wait]
#[test]
fn insufficient_lent_ids_still_show_both_pools_in_waiting_sentence() {
    let mut ledger = load_aware_lending();
    start(&mut ledger, container("fill", 4, 1));
    start(&mut ledger, tla("model", Size::Medium));
    submit(&mut ledger, container("gate", 5, 1));
    ledger.observe_cpu_loads(pool_readings(74.0, 3.0), 40_000);
    assert!(ledger.admit_next().is_none());
    let numbers = ledger.waiting_numbers(&id("gate"), &[]).unwrap();
    let sentence = crate::waiting_sentence(&numbers);
    assert!(
        sentence.contains("needs 5, no eligible pool has that many CPU IDs"),
        "{sentence}"
    );
    assert!(
        sentence.contains("lent pool: only 4 eligible CPU IDs"),
        "{sentence}"
    );
}

#[test]
fn large_opted_in_ci_borrower_starts_on_lent_cpus_despite_tests_brake() {
    let mut ledger = load_aware_lending();
    let mut config = ledger.config().clone();
    config.lend_ci_as_pool = true;
    ledger.reload(config);
    ledger.submit_ci(container("ci", 5, 1), Some("ci")).unwrap();
    ledger.observe_load_demand([(id("ci"), (1_000, 2_500))].into());
    ledger.observe_cpu_loads(pool_readings(95.0, 20.0), 401_000);
    let admission = ledger.admit_next().unwrap();
    assert!(admission.tests_pool.unwrap().lent);
    assert!(ledger.starts_on_lent_cpus(&id("ci")));
}

// r[verify sched.load-readings]
#[test]
fn idle_host_admits_without_waiting_for_initial_load_reading() {
    let mut config = host_with(
        "[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]",
        "[16,17,18,19,20,21,22,23,24,25,26,27]",
        100,
        "[admit_by_load]\nenabled=true\n",
    );
    config.lend_tla_as_pool = true;
    let mut ledger = Ledger::new(config);
    assert!(ledger.cpu_loads.is_none());
    submit(&mut ledger, container("first", 8, 1));
    assert!(ledger.admit_next().is_some());
}

// r[verify sched.load-readings]
#[test]
fn lent_start_that_fits_by_declaration_needs_a_load_reading() {
    let mut ledger = cover_pool(true);
    start(&mut ledger, container("fill", 4, 1));
    ledger.cpu_loads = None;
    submit(&mut ledger, container("cover", 12, 1));
    assert!(ledger.admit_next().is_none());
    assert!(ledger
        .waiting_reason(&id("cover"))
        .unwrap()
        .contains("needs 12, pool room unknown"));
    let mut config = ledger.config().clone();
    config.lend_tla_as_pool = false;
    ledger.reload(config);
    assert!(ledger
        .waiting_reason(&id("cover"))
        .unwrap()
        .contains("tests pool: actual room unknown of 16"));
}

// r[verify sched.load-routing]
#[test]
fn a_large_borrower_does_not_wait_for_a_tests_overbooked_start() {
    let mut ledger = cover_pool(true);
    start(&mut ledger, container("fill", 4, 1));
    let running_ids: Vec<_> = ledger.running().iter().map(|a| a.id.clone()).collect();
    for job_id in running_ids {
        ledger.confirm_pool_start(&job_id, 0);
    }
    ledger.observe_load_profile(id("fill"), "fill".into(), Some(0), None, Some(500));
    ledger.observe_cpu_loads((0..28).map(|cpu| (cpu, [35.0; 2])).collect(), 440_000);
    submit(&mut ledger, container("over", 1, 1));
    ledger.mark_ci(&id("over")); // This job can overbook tests but cannot join lent.
    assert!(!ledger.admit_next().unwrap().tests_pool.unwrap().lent);
    submit(&mut ledger, container("cover", 12, 1));
    ledger.observe_load_demand([(id("cover"), (2_068, 6_000))].into());
    ledger.observe_cpu_loads(
        (0..28)
            .map(|cpu| (cpu, [if cpu < 16 { 99.0 } else { 0.0 }; 2]))
            .collect(),
        441_000,
    );
    assert!(ledger.admit_next().unwrap().tests_pool.unwrap().lent);
    assert!(ledger.starts_on_lent_cpus(&id("cover")));
}

// r[verify sched.load-routing]
#[test]
fn a_direct_lent_start_rechecks_lent_load_before_admission() {
    let mut ledger = load_aware_lending();
    start(&mut ledger, container("tests", 1, 1));
    flat_load_profile(&mut ledger, "tests", 400);
    submit(&mut ledger, container("lent", 5, 1));
    ledger.observe_load_demand([(id("lent"), (1_000, 2_500))].into());
    ledger.observe_cpu_loads(pool_readings(10.0, 10.0), 400_000);
    let mut fresh = ledger.clone();
    assert!(fresh
        .admit_if(
            |_| true,
            |_| true,
            || (Some(pool_readings(10.0, 95.0)), 401_000)
        )
        .is_none());
    assert_eq!(fresh.running(), ledger.running());
    assert!(ledger.admit_next().unwrap().tests_pool.unwrap().lent);
}

// r[verify sched.load-settle]
#[test]
fn load_overbooking_ignores_a_late_burst_after_ramp_and_settling() {
    let mut ledger = cover_pool(false);
    submit(&mut ledger, container("over", 8, 1));
    let mut profile = vec![Some(1_000); 44];
    profile[43] = Some(7_500);
    ledger
        .observe_load_demand([(id("gate-b"), (2_000, 2_000)), (id("over"), (1_000, 4_000))].into());
    ledger.observe_load_profile(id("gate-b"), "gate-b".into(), Some(0), None, Some(2_000));
    ledger.observe_load_profile(id("over"), "over".into(), None, Some(profile.clone()), None);
    ledger.observe_cpu_loads((0..16).map(|cpu| (cpu, [20.0; 2])).collect(), 400_000);
    assert_eq!(ledger.admit_next().unwrap().id, id("over"));
    assert!(ledger.confirm_pool_start(&id("over"), 400_000));
    ledger.observe_load_profile(
        id("over"),
        "over".into(),
        Some(400_000),
        Some(profile),
        Some(1_000),
    );
    submit(&mut ledger, container("next", 2, 1));
    ledger.observe_cpu_loads((0..16).map(|cpu| (cpu, [40.0; 2])).collect(), 701_000);
    assert_eq!(ledger.admit_next().unwrap().id, id("next"));
}

#[test]
fn load_overbooking_counts_short_intervals_between_readings() {
    let mut ledger = Ledger::new(host_with(
        "[0,1]",
        "[]",
        100,
        "[admit_by_load]\nenabled=true\nhold_pressure_pct=10\nresume_pressure_pct=5\nwarmup='0s'\n",
    ));
    start(&mut ledger, container("first", 2, 1));
    flat_load_profile(&mut ledger, "first", 500);
    ledger.observe_cpu_loads(loads(1.0, 1.0), 40_000);
    submit(&mut ledger, container("over", 1, 1));
    ledger.observe_load_demand([(id("over"), (500, 500))].into());
    assert!(ledger
        .admit_if(|_| true, |_| true, || (Some(loads(1.0, 1.0)), 40_600))
        .is_some());
    ledger.finish(&id("over"));
    ledger.record_overbooking(40_800);
    ledger.record_overbooking(40_750);
    ledger.observe_cpu_loads(loads(1.0, 1.0), 41_000);
    ledger.record_overbooking(41_000);
    assert_eq!(ledger.overbooking_totals(), (200, 1));
}

// r[verify sched.load-settle]
#[test]
fn load_overbooking_settling_uses_the_clock_after_candidate_checks() {
    let mut ledger = Ledger::new(host_with(
        "[0,1,2,3]",
        "[]",
        100,
        "[admit_by_load]\nenabled=true\nhold_pressure_pct=10\nresume_pressure_pct=5\nwarmup='0s'\n",
    ));
    start(&mut ledger, container("first", 4, 1));
    flat_load_profile(&mut ledger, "first", 1000);
    flat_load_profile(&mut ledger, "over", 500);
    ledger.observe_cpu_loads(loads(1.0, 1.0), 40_000);
    let clock = std::cell::Cell::new(1000);
    submit(&mut ledger, container("over", 1, 1));
    for latest in [Some(loads(10.0, 1.0)), Some(Default::default())] {
        let mut delayed = ledger.clone();
        let reading = std::cell::Cell::new(Some(loads(1.0, 1.0)));
        assert!(delayed
            .admit_if(
                |_| true,
                |_| {
                    reading.set(latest.clone());
                    true
                },
                || { (reading.take(), 40_000) }
            )
            .is_none());
        assert_eq!(delayed.running(), ledger.running());
    }
    let admitted = ledger.admit_if(
        |_| true,
        |_| {
            clock.set(40_000);
            true
        },
        || (Some(loads(1.0, 1.0)), clock.get()),
    );
    assert_eq!(admitted.unwrap().id, id("over"));
    assert!(ledger.confirm_pool_start(&id("over"), 40_000));
    submit(&mut ledger, container("next", 1, 1));
    ledger.observe_load_demand([(id("next"), (400, 400))].into());
    ledger.observe_cpu_loads(loads(1.0, 1.0), 40_001);
    assert!(ledger.admit_next().is_none());
    ledger.observe_cpu_loads(loads(1.0, 1.0), 69_999);
    assert!(ledger.admit_next().is_none());
    ledger.observe_cpu_loads(loads(1.0, 1.0), 70_000);
    assert_eq!(ledger.admit_next().unwrap().id, id("next"));
}

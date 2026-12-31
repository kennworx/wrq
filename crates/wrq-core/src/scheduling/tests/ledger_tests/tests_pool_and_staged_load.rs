// Tests pool and staged load tests; included in the original test module.

/// 8 general CPUs (0-7) that are the tests pool in `mode`, 4 TLA-affined ones (8-11), 100 GiB.
fn pooled(mode: &str) -> Ledger {
    let config = host("[0,1,2,3,4,5,6,7]", "[8,9,10,11]", 100);
    Ledger::new(legacy_pool(config, Some(mode)))
}

// Exercise saved configurations that the current host config no longer produces.
pub(crate) fn legacy_pool(config: HostConfig, mode: Option<&str>) -> HostConfig {
    let mut saved = toml::Table::try_from(config).unwrap();
    if let Some(mode) = mode {
        saved["tests_pool"]
            .as_table_mut()
            .unwrap()
            .insert("mode".into(), mode.into());
    } else {
        saved.remove("tests_pool");
    }
    saved.try_into().unwrap()
}

// r[verify sched.pool-capacity]
#[test]
fn a_test_in_the_pool_holds_its_cpus_in_the_pool_and_no_ids() {
    let mut state = pooled("shares");
    let admission = start(&mut state, container("test", 4, 1));
    assert!(admission.cpus.is_empty() && admission.borrowed.is_empty());
    assert_eq!(admission.cpu_count(), 4);
    let share = admission.tests_pool.unwrap();
    assert_eq!(share.ids, (0..8).collect::<Vec<_>>());
    assert_eq!(share.cpus, 4);
    let saved = serde_json::to_value(&share).unwrap();
    assert_eq!(saved["mode"], "limit");
    for marker in [None, Some(serde_json::json!({"historical": true}))] {
        let mut saved = saved.clone();
        if let Some(marker) = marker {
            saved["mode"] = marker;
        } else {
            saved.as_object_mut().unwrap().remove("mode");
        }
        assert_eq!(
            serde_json::from_value::<crate::TestsShare>(saved).unwrap(),
            share
        );
    }
}

#[test]
fn a_legacy_snapshot_without_a_tests_pool_admits_new_jobs_to_the_pool() {
    let mut saved = serde_json::to_value(ledger()).unwrap();
    saved["config"]
        .as_object_mut()
        .unwrap()
        .remove("tests_pool");
    let mut restored: Ledger = serde_json::from_value(saved).unwrap();
    let admission = start(&mut restored, container("new", 4, 1));
    assert!(admission.cpus.is_empty() && admission.borrowed.is_empty());
    assert_eq!(
        admission.tests_pool.unwrap().ids,
        (0..8).collect::<Vec<_>>()
    );
    let saved = serde_json::to_value(&restored).unwrap();
    assert_eq!(saved["running"][0]["tests_pool"]["mode"], "limit");
}

// r[verify sched.pool-capacity]
#[test]
fn the_declared_cpus_of_the_tests_in_the_pool_stay_within_its_size() {
    for mode in ["shares", "limit"] {
        let mut state = pooled(mode);
        start(&mut state, container("a", 4, 1));
        start(&mut state, container("b", 4, 1));
        // Two 4-CPU tests fill the 8-CPU pool: the next CPU, or the next test, waits.
        submit(&mut state, container("c", 1, 1));
        submit(&mut state, container("d", 4, 1));
        assert_eq!(admitted_ids(&mut state), ids(&[]), "{mode}");
        assert_eq!(
            state.waiting_reason(&id("c")).unwrap(),
            "the tests pool (8 of 8 CPUs admitted)"
        );
        state.finish(&id("a"));
        assert_eq!(admitted_ids(&mut state), ids(&["c"]), "{mode}");
        assert_eq!(admitted_ids(&mut state), ids(&[]), "1 + 4 + 4 CPUs are 9");
        state.finish(&id("c"));
        assert_eq!(admitted_ids(&mut state), ids(&["d"]), "{mode}");
    }
}

#[test]
fn waiting_declared_cpus_distinguishes_sized_and_unknown_jobs() {
    let mut state = pooled("limit");
    submit(&mut state, container("container", 3, 1));
    submit(&mut state, tla("model", Size::Small));
    assert_eq!(state.waiting_declared_cpus(&id("container")), Some(3));
    assert_eq!(state.waiting_declared_cpus(&id("model")), None);
    assert_eq!(state.waiting_declared_cpus(&id("missing")), None);
}

#[test]
fn waiting_declared_memory_distinguishes_sized_and_unknown_jobs() {
    let mut state = pooled("limit");
    submit(&mut state, container("container", 3, 5));
    submit(&mut state, tla("model", Size::Small));
    assert_eq!(
        state.waiting_declared_memory_mib(&id("container")),
        Some(mib(5))
    );
    assert_eq!(state.waiting_declared_memory_mib(&id("model")), None);
    assert_eq!(state.waiting_declared_memory_mib(&id("missing")), None);
}

// r[verify sched.overbooking]
#[test]
fn high_tests_pool_load_blocks_overbooking_even_when_host_pressure_is_low() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_load.enabled = true;
    config.admit_by_load.hold_pressure_pct = 90;
    config.admit_by_load.resume_pressure_pct = 75;
    state.reload(config);
    start(&mut state, container("first", 8, 1));
    submit(&mut state, container("over", 1, 1));
    state.cpu_pressure = Some(crate::CpuPressure {
        avg10: 1.0,
        avg60: 1.0,
        load1_per_cpu: 0.0,
    });
    state.observe_cpu_loads(loads(20.0, 86.0), 40_000);
    assert!(state.admit_next().is_none());
    let numbers = state.waiting_numbers(&id("over"), &[]).unwrap();
    assert!(crate::waiting_sentence(&numbers).contains("pool load 86.0% (admitting below 85%)"));
}

fn flat_load_profile(ledger: &mut Ledger, job: &str, measured: u64) {
    ledger.observe_load_demand([(id(job), (measured, measured))].into());
    ledger.observe_load_profile(
        id(job),
        format!("wrq/{job}"),
        None,
        Some(vec![Some(measured); 4]),
        None,
    );
}

#[test]
fn load_freeze_saved_order_preserves_fallback_eligibility() {
    let mut ledger = Ledger::new(host_with(
        "[0,1,2,3,4,5,6,7]",
        "[]",
        100,
        "[admit_by_load]\nenabled=true\nwarmup='0s'\n",
    ));
    start(&mut ledger, container("first", 8, 1));
    ledger.observe_cpu_loads(loads(1.0, 1.0), 40_000);
    flat_load_profile(&mut ledger, "first", 1_000);
    submit(&mut ledger, container("over", 2, 1));
    flat_load_profile(&mut ledger, "over", 1_000);
    assert_eq!(ledger.admit_next().unwrap().id, id("over"));

    #[derive(serde::Deserialize)]
    struct FallbackRank {
        load_freeze_order: std::collections::BTreeMap<JobId, u64>,
    }
    let saved = serde_json::to_value(&ledger).unwrap();
    let fallback: FallbackRank = serde_json::from_value(saved.clone()).unwrap();
    // The old selector can only choose a ranked member. "over" is still starting,
    // so "first" must not be ranked in the legacy field.
    assert_eq!(
        fallback.load_freeze_order.into_keys().collect::<Vec<_>>(),
        [id("over")]
    );
    let restored: Ledger = serde_json::from_value(saved).unwrap();
    assert_eq!(
        restored.load_freeze_candidate(|job| job == &id("first")),
        Some(&id("first"))
    );
}

#[test]
fn load_overbooking_settling_does_not_hide_a_smaller_memory_wait() {
    let mut ledger = Ledger::new(host_with(
        "[0,1,2,3,4,5,6,7]",
        "[]",
        10,
        "[admit_by_load]\nenabled=true\nhold_pressure_pct=10\nresume_pressure_pct=5\nwarmup='0s'\n",
    ));
    start(&mut ledger, container("first", 8, 4));
    flat_load_profile(&mut ledger, "first", 1000);
    ledger.observe_cpu_loads(loads(1.0, 1.0), 40_000);
    start(&mut ledger, container("over", 2, 4));
    submit(&mut ledger, container("smaller", 1, 4));
    submit(&mut ledger, container("later", 2, 1));
    assert_eq!(
        ledger
            .waiting_numbers(&id("later"), &[])
            .unwrap()
            .settle_secs,
        None
    );
    ledger.observe_cpu_loads(loads(1.0, 1.0), 70_000);
    assert!(ledger.admit_next().is_none());
}

fn cover_pool(lend: bool) -> Ledger {
    let cpus: Vec<_> = (0..16).collect();
    let lent: Vec<_> = if lend { (16..28).collect() } else { vec![] };
    let mut config = host_with(
        &format!("{cpus:?}"),
        &format!("{lent:?}"),
        100,
        "[admit_by_load]\nenabled=true\n",
    );
    config.lend_tla_as_pool = lend;
    config.admit_by_load.enabled = false;
    let mut ledger = Ledger::new(config.clone());
    for (job, cpus) in [("gate-a", 8), ("gate-b", 4)] {
        start(&mut ledger, container(job, cpus, 1));
        ledger.observe_load_profile(id(job), job.into(), Some(0), None, Some(3_000));
    }
    config.admit_by_load.enabled = true;
    ledger.reload(config);
    ledger.observe_load_demand(
        [
            (id("gate-a"), (3_000, 3_000)),
            (id("gate-b"), (3_000, 3_000)),
        ]
        .into(),
    );
    ledger.observe_cpu_loads((0..28).map(|cpu| (cpu, [60.0; 2])).collect(), 400_000);
    ledger
}

fn burst_loads(tests: f64, lent: f64) -> crate::CpuLoads {
    (0..28)
        .map(|cpu| (cpu, [if cpu < 16 { tests } else { lent }; 2]))
        .collect()
}

fn idle_tests_replay(borrower_use: u64, first_grant: u64) -> Ledger {
    let mut ledger = cover_pool(true);
    ledger.observe_cpu_loads(burst_loads(0.0, 0.0), 400_000);
    start(&mut ledger, container("resident", 4, 1));
    for (name, cpus, grant) in [("staged-b", 5, 400_000), ("staged-a", 4, first_grant)] {
        ledger.observe_cpu_loads(burst_loads(0.0, 0.0), grant);
        assert!(
            start(&mut ledger, container(name, cpus, 1))
                .tests_pool
                .unwrap()
                .lent
        );
        ledger.observe_load_profile(id(name), name.into(), Some(grant), None, None);
    }
    ledger.observe_load_profile(id("resident"), "resident".into(), Some(400_000), None, None);
    ledger.observe_cpu_loads(burst_loads(0.0, 60.0), 800_000);
    assert!(
        !start(&mut ledger, container("ramp", 5, 1))
            .tests_pool
            .unwrap()
            .lent
    );
    ledger.observe_load_profile(id("ramp"), "ramp".into(), Some(800_000), None, Some(1_300));
    ledger.confirm_pool_start(&id("ramp"), 800_000);
    for name in ["staged-a", "staged-b"] {
        ledger.confirm_pool_start(&id(name), 0);
        assert!(ledger.note_borrower_may_be_on_tests(&id(name)));
        ledger.observe_load_profile(
            id(name),
            name.into(),
            None, // Pool coordinators use their confirmation clock, not the runner's.
            None,
            Some(borrower_use),
        );
    }
    let declared: u32 = ledger
        .running()
        .iter()
        .map(|a| a.tests_pool.as_ref().unwrap().cpus)
        .sum();
    assert_eq!(declared, 30);
    // The ordinary ramp is in both load windows; the staged borrowers may not be.
    let running_ids: Vec<_> = ledger.running().iter().map(|a| a.id.clone()).collect();
    for job_id in running_ids {
        ledger.confirm_pool_start(&job_id, 0);
    }
    ledger.observe_cpu_loads(burst_loads(11.0, 0.0), 860_000);
    submit(&mut ledger, container("next", 8, 1));
    ledger.mark_ci(&id("next"));
    ledger
}

// Cpu reservation tests; included in the original test module.

fn cpu_reservation_fixture(extra: &str) -> Ledger {
    let mut state = Ledger::new(host_with(
        "[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]",
        "[16,17,18,19,20,21,22,23,24,25,26,27]",
        100,
        &format!("[admit_by_load]\nenabled=true\n{extra}"),
    ));
    state.observe_cpu_loads(reservation_readings(0.0, 0.0), 0);
    start(&mut state, container("resident", 8, 1));
    submit(&mut state, container("head", 8, 1));
    for name in ["small-1", "small-2", "small-3"] {
        submit(&mut state, container(name, 4, 1));
    }
    state
}

fn reservation_readings(tests: f64, lent: f64) -> crate::CpuLoads {
    (0..28)
        .map(|cpu| (cpu, [if cpu < 16 { tests } else { lent }; 2]))
        .collect()
}

fn refresh_cpu_reservation(state: &mut Ledger, at: u64, tests: f64, lent: f64) {
    state.observe_cpu_loads(reservation_readings(tests, lent), at);
    state.refresh_reservations(at, |job| (job == &id("head")).then_some(1));
}

fn assert_reservation_reason(state: &Ledger, job: &str, snippets: &[&str]) {
    let reason = state.waiting_reason(&id(job)).unwrap();
    for snippet in snippets {
        assert!(reason.contains(snippet), "{reason} (expected {snippet})");
    }
}

// r[verify sched.cpu-reservation]
#[test]
fn cpu_reservation_picks_oldest_then_priority_then_submission() {
    for (head_since, head_priority, expected) in
        [(0, 1, "head"), (1, 1, "small-1"), (1, 100, "head")]
    {
        let mut state = cpu_reservation_fixture("");
        assert!(state.reprioritize(&id("head"), head_priority));
        state.observe_cpu_loads(reservation_readings(5.0, 0.0), 660_001);
        state.refresh_reservations(660_001, |job| match job.to_string().as_str() {
            "head" => Some(head_since),
            "small-1" => Some(1),
            _ => None,
        });
        assert_eq!(state.admit_next().unwrap().id, id(expected));
    }
}

// r[verify sched.cpu-reservation]
#[test]
fn cpu_reservation_requires_an_age_strictly_past_its_threshold() {
    let now = 660_001;
    let head = id("head");
    for (since, protects) in [
        (now + 1, false),
        (now - 600_000, false),
        (now - 600_001, true),
    ] {
        let mut state = cpu_reservation_fixture("");
        state.observe_cpu_loads(reservation_readings(35.0, 0.0), now);
        state.refresh_reservations(now, |id| (id == &head).then_some(since));
        assert_eq!(state.admit_matching(|id| id != &head).is_none(), protects);
    }
}

// r[verify sched.reserved-bypass]
#[test]
fn cpu_reservation_protects_a_fitting_head_on_its_first_deferred_selection() {
    let mut state = cpu_reservation_fixture("");
    refresh_cpu_reservation(&mut state, 660_001, 35.0, 0.0);
    let selected = std::cell::Cell::new(false);
    assert!(state
        .admit_if(
            |_| true,
            |job| {
                assert_eq!(job, &id("head"));
                selected.set(true);
                false
            },
            || (None, 660_001),
        )
        .is_none());
    assert!(selected.get());
    assert_eq!(state.admit_next().unwrap().id, id("head"));
}

// r[verify sched.reserved-bypass]
#[test]
fn cpu_reservation_can_use_lent_while_the_head_fits_tests() {
    let mut state = cpu_reservation_fixture("");
    let mut config = state.config().clone();
    config.lend_tla_as_pool = true;
    state.reload(config);
    for job in ["small-1", "small-2", "small-3"] {
        assert!(state.withdraw(&id(job)));
    }
    submit(&mut state, container("small", 5, 1));
    refresh_cpu_reservation(&mut state, 660_001, 50.0, 40.0);
    let _ = state.waiting_reason(&id("head"));
    let _ = state.waiting_reason(&id("small"));
    let small = state
        .admit_matching(|job| job != &id("head"))
        .expect("the smaller job can use lent and leave tests for the head");
    assert_eq!(small.id, id("small"));
    assert!(small.tests_pool.unwrap().lent);
    assert!(!state.admit_next().unwrap().tests_pool.unwrap().lent);
}

// r[verify sched.reserved-bypass]
#[test]
fn cpu_reservation_bypass_keeps_memory_and_log_room_for_the_head() {
    // At 34.375% the head fits tests (8.1 CPUs of room) and lent has
    // room for both declarations. At 49.375% only the lent route fits.
    for (tests_load, memory_gib, log_mib) in [
        (34.375, 99, 0),
        (34.375, 1, 1024),
        (49.375, 99, 0),
        (49.375, 1, 1024),
    ] {
        let mut state = cpu_reservation_fixture("");
        let mut config = state.config().clone();
        config.lend_tla_as_pool = true;
        state.reload(config);
        for job in ["head", "small-1", "small-2", "small-3"] {
            assert!(state.withdraw(&id(job)));
        }
        state
            .submit_with_log_reserve(container("head", 8, 1), "head", 0, 128)
            .unwrap();
        state
            .submit_inner(
                container("handbook", 2, memory_gib),
                crate::ledger::QueuePolicy {
                    log_reserve_mib: log_mib,
                    ..Default::default()
                },
                false,
            )
            .unwrap();
        refresh_cpu_reservation(&mut state, 660_001, tests_load, 0.0);
        assert!(
            state
                .admit_if(|_| true, |job| job != &id("head"), || (None, 660_001))
                .is_none(),
            "must preserve the head's shared budget: tests={tests_load}, memory={memory_gib}, logs={log_mib}"
        );
        assert_reservation_reason(&state, "handbook", &["held for head"]);
    }
}

#[test]
fn cpu_reservation_setting_round_trips_through_the_saved_interval() {
    let state = cpu_reservation_fixture("reserve_after='124s'\n");
    let saved = serde_json::to_value(&state).unwrap();
    assert_eq!(saved["config"]["saved_reserve_after_secs"], 124);
    assert!(saved["config"]["admit_by_load"]
        .get("reserve_after_secs")
        .is_none());
    let restored: Ledger = serde_json::from_value(saved).unwrap();
    assert_eq!(restored.config().admit_by_load.reserve_after_secs, 124);
}

// r[verify sched.idle-pool]
#[test]
fn idle_empty_pool_can_start_a_whole_pool_job() {
    let mut state = load_aware_lending();
    state.observe_cpu_loads(pool_readings(0.0, 0.0), 40_000);
    submit(&mut state, container("whole", 4, 1));
    assert!(!state.admit_next().unwrap().tests_pool.unwrap().lent);
    assert_eq!(state.overbooking_totals().1, 0);
}

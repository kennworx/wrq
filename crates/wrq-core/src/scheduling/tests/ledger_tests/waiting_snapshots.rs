// Waiting snapshots tests; included in the original test module.

#[test]
fn ledger_expected_start_uses_holder_history_and_respects_holds() {
    let mut state = ledger();
    start(&mut state, tla("running", Size::Big));
    state.submit(tla("waiting", Size::Small)).unwrap();
    let timings = [crate::EstimateTiming {
        id: id("running"),
        name: "gate".into(),
        elapsed_secs: 200,
        cap_secs: Some(2700),
        durations_secs: vec![580; 20],
    }];
    let holders = [crate::HolderInfo {
        id: id("running"),
        cap_secs: 2700,
        elapsed_secs: 200,
    }];
    let numbers = state
        .waiting_numbers_with_estimate(&id("waiting"), &holders, &timings)
        .unwrap();
    assert!(numbers.estimate.as_ref().unwrap().first_position_only);
    assert!(numbers.estimate.as_ref().unwrap().ignores_shares);
    assert_eq!(
        crate::waiting_sentence(&numbers),
        "#1 of 1, behind 0 jobs of higher priority; needs 2 TLA CPUs; 0 free of 8 TLA; 8 TLA CPUs held by 1 job; the first ends in about 41m40s (cap 45m, ran 3m20s); expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s); estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds"
    );
    let estimate = state.expected_start(&id("waiting"), &timings).unwrap();
    assert_eq!(
        crate::render_start_estimate(&estimate),
        "expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s); estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds"
    );
    state.hold_queue(QueueHold {
        since: crate::UnixMillis::from_millis(0),
        reason: String::new(),
    });
    assert_eq!(
        crate::render_start_estimate(&state.expected_start(&id("waiting"), &timings).unwrap()),
        "— queue held"
    );
    let numbers = state
        .waiting_numbers_with_estimate(&id("waiting"), &[], &timings)
        .unwrap();
    assert_eq!(
        crate::waiting_sentence(&numbers),
        "queue held since 00:00:00; — queue held"
    );
    state.release_queue();
    assert!(state.hold(&id("waiting")));
    assert_eq!(
        crate::render_start_estimate(&state.expected_start(&id("waiting"), &timings).unwrap()),
        "— job held"
    );
}

#[test]
fn ledger_expected_start_cap_unknown_overdue_and_capacity() {
    let mut state = ledger();
    start(&mut state, tla("running", Size::Big));
    state.submit(tla("waiting", Size::Small)).unwrap();
    let mut timing = crate::EstimateTiming {
        id: id("running"),
        name: "gate".into(),
        elapsed_secs: 200,
        cap_secs: Some(2700),
        durations_secs: vec![100, 200],
    };
    let view = |timing: &crate::EstimateTiming| {
        crate::render_start_estimate(
            &state
                .expected_start(&id("waiting"), std::slice::from_ref(timing))
                .unwrap(),
        )
    };
    assert_eq!(
        view(&timing),
        "expected start in about 41m40s (estimate from the cap: 45m); estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds"
    );
    timing.cap_secs = None;
    assert_eq!(view(&timing), "— no cap and fewer than three durations");
    timing.durations_secs = vec![580; 20];
    timing.elapsed_secs = 890;
    assert_eq!(
        view(&timing),
        "expected start in about 0s (estimate from the last 20 runs of gate: median 9m40s); the first is past its typical end by 5m10s; estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds"
    );
}

#[test]
fn ledger_expected_start_reports_missing_holder_timing() {
    let mut state = ledger();
    start(&mut state, tla("running", Size::Big));
    state.submit(tla("waiting", Size::Small)).unwrap();
    assert_eq!(
        crate::render_start_estimate(&state.expected_start(&id("waiting"), &[]).unwrap()),
        "— holder timing unavailable"
    );
}

#[test]
fn ledger_expected_start_withholds_for_tests_pool_shares() {
    let mut state = Ledger::new(host_with("[0,1]", "[8,9]", 100, ""));
    state.submit(container("waiting", 1, 1)).unwrap();
    assert_eq!(
        crate::render_start_estimate(&state.expected_start(&id("waiting"), &[]).unwrap()),
        "— expected start unavailable for shared CPU pools"
    );
}

#[test]
fn device_write_observation_uses_utc_text_on_the_wire() {
    let mut wire = serde_json::json!({"device":"sda", "sampled_at":"1970-01-02T00:00:00.000Z"});
    let reading: crate::DiskWriteReading = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(reading.sampled_at, Some(crate::UnixMillis::from_millis(86_400_000)));
    assert_eq!(serde_json::to_value(reading).unwrap()["sampled_at"], wire["sampled_at"]);
    wire["sampled_at"] = 86_400_000.into();
    assert!(serde_json::from_value::<crate::DiskWriteReading>(wire).is_err());
    assert!(serde_json::from_value::<crate::DiskWriteReading>(serde_json::json!({"device":"sda", "sampled_at_ms":86_400_000})).is_err());
}

#[test]
fn device_write_observation_expires_and_never_crosses_the_utc_day() {
    let mut ledger = ledger();
    let reading = crate::DiskWriteReading {
        device: "nvme0n1".into(),
        written_today_bytes: Some(1),
        written_24h_bytes: None,
        window: None,
        approximate: None,
        sampled_at: Some(crate::UnixMillis::from_millis(23 * 3_600_000 + 1_800_000)),
    };
    let hour = 3_600_000;
    ledger.observe_disk_writes(Some(reading.clone()), 23 * hour + hour / 2);
    assert_eq!(ledger.disk_writes(24 * hour - 1), Some(&reading));
    assert_eq!(ledger.disk_writes(24 * hour), None);
    ledger.observe_disk_writes(Some(reading.clone()), 24 * hour);
    assert_eq!(ledger.disk_writes(24 * hour), None);
    let mut earlier = reading.clone();
    earlier.sampled_at = Some(crate::UnixMillis::from_millis(10 * hour));
    ledger.observe_disk_writes(Some(earlier.clone()), 10 * hour);
    assert_eq!(ledger.disk_writes(12 * hour - 1), Some(&earlier));
    assert_eq!(ledger.disk_writes(12 * hour), None);
    assert_eq!(ledger.disk_writes(9 * hour), None);
    ledger.observe_disk_writes(Some(earlier.clone()), 12 * hour);
    assert_eq!(ledger.disk_writes(12 * hour), None);
    earlier.sampled_at = None;
    ledger.observe_disk_writes(Some(earlier), 12 * hour);
    assert_eq!(ledger.disk_writes(12 * hour), None);
    ledger.observe_disk_writes(None, 12 * hour);
    assert_eq!(ledger.disk_writes(12 * hour), None);
}

#[test]
fn ledger_expected_start_withholds_for_disk_floor() {
    let mut state = ledger();
    state.submit(container("waiting", 1, 1)).unwrap();
    state.observe_disk(vec![filesystem(1)]);
    assert_eq!(
        crate::render_start_estimate(&state.expected_start(&id("waiting"), &[]).unwrap()),
        "— disk space"
    );
}

#[test]
fn ledger_expected_start_reports_when_reloaded_host_cannot_fit() {
    let mut state = ledger();
    start(&mut state, tla("running", Size::Big));
    state.submit(tla("waiting", Size::Big)).unwrap();
    state.reload(host("[0,1,2,3,4,5,6,7]", "[8,9,10,11]", 100));
    let timings = [crate::EstimateTiming {
        id: id("running"),
        name: "gate".into(),
        elapsed_secs: 200,
        cap_secs: Some(2700),
        durations_secs: vec![580; 20],
    }];
    assert_eq!(
        crate::render_start_estimate(&state.expected_start(&id("waiting"), &timings).unwrap()),
        "— no holder will free enough: needs 8 CPUs and 1.0 GiB; at most 4 CPUs and 100.0 GiB available"
    );
}

#[test]
fn waiting_numbers_ledger_memory_both_hold_and_priority() {
    let mut state = ledger();
    start(&mut state, container("full", 8, 99));
    let mut high = container("high", 1, 2);
    high.priority = Some(100);
    state.submit(high).unwrap();
    let mut low = container("low", 1, 2);
    low.priority = Some(1);
    state.submit(low).unwrap();
    let n = state.waiting_numbers(&id("low"), &[]).unwrap();
    assert_eq!(
        crate::waiting_sentence(&n),
        "#2 of 2, behind 1 job of higher priority; needs 1 CPU; 0 free of 8 general; 0 of 0 TLA CPUs lent; 8 general CPUs held by 1 job; needs 2.0 GiB; 1.0 GiB free of 100.0 GiB; memory held by 1 job"
    );
    let first = state.waiting_numbers(&id("high"), &[]).unwrap();
    assert_eq!(
        crate::waiting_sentence(&first),
        "#1 of 2, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 8 general; 0 of 0 TLA CPUs lent; 8 general CPUs held by 1 job; needs 2.0 GiB; 1.0 GiB free of 100.0 GiB; memory held by 1 job"
    );
    state.hold_queue(QueueHold {
        since: crate::UnixMillis::from_millis(75_104_000),
        reason: "deploy".into(),
    });
    assert_eq!(
        crate::waiting_sentence(&state.waiting_numbers(&id("high"), &[]).unwrap()),
        "queue held since 20:51:44 (deploy)"
    );
    let mut memory = ledger();
    start(&mut memory, container("memory", 1, 99));
    memory.submit(container("waiting", 1, 2)).unwrap();
    assert_eq!(
        crate::waiting_sentence(&memory.waiting_numbers(&id("waiting"), &[]).unwrap()),
        "#1 of 1, behind 0 jobs of higher priority; needs 2.0 GiB; 1.0 GiB free of 100.0 GiB; memory held by 1 job"
    );
}

#[test]
fn waiting_numbers_first_end_is_a_relevant_cpu_holder() {
    let mut state = ledger();
    start(&mut state, container("general", 8, 1));
    start(&mut state, tla("model", Size::Big));
    state.submit(tla("waiting", Size::Small)).unwrap();
    let holders = [
        crate::HolderInfo {
            id: id("general"),
            cap_secs: 5,
            elapsed_secs: 0,
        },
        crate::HolderInfo {
            id: id("model"),
            cap_secs: 20,
            elapsed_secs: 0,
        },
    ];
    let numbers = state.waiting_numbers(&id("waiting"), &holders).unwrap();
    assert_eq!(
        numbers.first_end,
        Some(crate::FirstEnd {
            cap_secs: 20,
            elapsed_secs: 0,
            in_secs: Some(20)
        })
    );
    assert_eq!(numbers.cpu_holders, 1);
    assert_eq!(
        crate::waiting_sentence(&numbers),
        "#1 of 1, behind 0 jobs of higher priority; needs 2 TLA CPUs; 0 free of 8 TLA; 8 TLA CPUs held by 1 job; the first ends in about 20s (cap 20s, ran 0s)"
    );
}

#[test]
fn waiting_numbers_general_and_lent_holders_are_distinct() {
    let config = host_with(
        "[0,1,2,3]",
        "[8,9,10,11]",
        100,
        "[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 2\n",
    );
    let mut state = Ledger::new(config);
    start(&mut state, container("general", 4, 1));
    start(&mut state, container("borrower", 2, 1));
    state.submit(container("waiting", 4, 1)).unwrap();
    assert_eq!(
        crate::waiting_sentence(&state.waiting_numbers(&id("waiting"), &[]).unwrap()),
        "#1 of 1, behind 0 jobs of higher priority; needs 4 CPUs; 0 free of 4 general; 2 of 2 TLA CPUs lent by 1 job; 4 general CPUs held by 1 job"
    );
    assert!(state.freeze(&id("general")));
    let numbers = state.waiting_numbers(&id("waiting"), &[]).unwrap();
    assert_eq!((numbers.free_general, numbers.lent_tla), (4, 2));
}

#[test]
fn waiting_numbers_first_end_requires_every_relevant_holder() {
    let mut state = ledger();
    start(&mut state, container("first", 4, 1));
    start(&mut state, container("second", 4, 1));
    state.submit(container("waiting", 1, 1)).unwrap();
    let holders = [crate::HolderInfo {
        id: id("first"),
        cap_secs: 20,
        elapsed_secs: 0,
    }];
    assert_eq!(
        state
            .waiting_numbers(&id("waiting"), &holders)
            .unwrap()
            .first_end,
        None
    );
}

#[test]
fn waiting_numbers_frozen_memory_has_no_first_end() {
    let mut state = ledger();
    start(&mut state, container("frozen", 1, 50));
    start(&mut state, container("running", 1, 49));
    assert!(state.freeze(&id("frozen")));
    state.submit(container("waiting", 1, 2)).unwrap();
    let holders = [crate::HolderInfo {
        id: id("running"),
        cap_secs: 20,
        elapsed_secs: 0,
    }];
    assert_eq!(
        state
            .waiting_numbers(&id("waiting"), &holders)
            .unwrap()
            .first_end,
        None
    );
}

#[test]
fn waiting_numbers_ledger_cpu_snapshot() {
    let mut state = ledger();
    start(&mut state, container("full", 8, 1));
    state.submit(container("waiting", 1, 1)).unwrap();
    let numbers = state.waiting_numbers(&id("waiting"), &[]).unwrap();
    assert_eq!(
        crate::waiting_sentence(&numbers),
        "#1 of 1, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 8 general; 0 of 0 TLA CPUs lent; 8 general CPUs held by 1 job"
    );
    assert!(state.waiting_numbers(&id("full"), &[]).is_none());
}

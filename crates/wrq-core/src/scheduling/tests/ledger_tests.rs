use crate::host_config::{CpuId, HostConfig};
use crate::job::{JobId, JobKind, JobRequest, Side, Size};
use crate::ledger::{Admission, Ledger, QueueHold, SubmitError};

/// A host with the given CPU ids and `usable` GiB of memory (a 1 GiB reserve on top), and sizes of
/// 2, 4 and 8 CPUs that take 1 GiB each, so memory only matters where a test makes it.
fn host(general: &str, tla: &str, usable_gib: u64) -> HostConfig {
    host_with(general, tla, usable_gib, "")
}

/// [`host`] with `extra` lines of TOML appended.
fn host_with(general: &str, tla: &str, usable_gib: u64, extra: &str) -> HostConfig {
    host_with_prefix(general, tla, usable_gib, "", extra)
}

fn host_with_prefix(
    general: &str,
    tla: &str,
    usable_gib: u64,
    prefix: &str,
    extra: &str,
) -> HostConfig {
    HostConfig::parse(&format!(
        "{prefix}[cpus]\ngeneral = {general}\ntla = {tla}\n\
         [memory]\ntotal = \"{}GiB\"\nreserve = \"1GiB\"\n\
         [sizes.small]\ncpus = 2\nmemory = \"1GiB\"\n\
         [sizes.medium]\ncpus = 4\nmemory = \"1GiB\"\n\
         [sizes.big]\ncpus = 8\nmemory = \"1GiB\"\n{extra}",
        usable_gib + 1
    ))
    .unwrap()
}

/// 8 general CPUs (0-7), 8 TLA-affined ones (8-15), 100 GiB usable.
fn ledger() -> Ledger {
    Ledger::new(host("[0,1,2,3,4,5,6,7]", "[8,9,10,11,12,13,14,15]", 100))
}

#[test]
fn ci_claim_moves_the_reservation_and_frees_only_the_confirmed_excess() {
    let mut state = Ledger::new(host("[0,1,2,3]", "[]", 8));
    let full = start(&mut state, container("ci-intended", 4, 8));
    state.submit(container("ci-claimed", 1, 2)).unwrap();
    state.submit(container("next", 3, 6)).unwrap();
    assert!(state.admit_next().is_none());

    let claimed = state
        .ci_claim_grant(&full, JobId::new("ci-claimed"), 1, 2048)
        .unwrap();
    assert_eq!(claimed.cpu_count(), 1);
    let mut oversized = claimed.clone();
    oversized.memory_mib = full.memory_mib + 1;
    assert!(!state.reconcile_ci_admission(&full, oversized));
    assert_eq!(state.running(), std::slice::from_ref(&full));
    assert!(state.admit_next().is_none());

    assert!(state.reconcile_ci_admission(&full, claimed.clone()));
    assert_eq!(state.running(), &[claimed]);
    assert!(!state.withdraw(&JobId::new("ci-claimed")));
    assert!(!state.finish(&full.id));
    assert_eq!(state.admit_next().unwrap().id, JobId::new("next"));
}

#[test]
fn ci_claim_can_still_reduce_a_legacy_exclusive_grant() {
    let mut state = Ledger::new(host("[0,1,2,3]", "[]", 8));
    let mut legacy = start(&mut state, container("ci-intended", 4, 8));
    legacy.cpus = legacy.tests_pool.take().unwrap().ids;
    let grant = state
        .ci_claim_grant(&legacy, JobId::new("ci-claimed"), 1, 2048)
        .unwrap();
    assert_eq!(grant.cpus, [0]);
    assert_eq!(grant.memory_mib, 2048);
}

#[test]
fn ci_claim_keeps_pool_placement_and_rejects_existing_attempts() {
    let mut state = Ledger::new(host("[0,1,2,3,4,5]", "[]", 10));
    let full = start(&mut state, container("ci-intended", 4, 8));
    let active = start(&mut state, container("already-running", 2, 2));
    let stolen = state
        .ci_claim_grant(&full, active.id.clone(), 1, 2048)
        .unwrap();
    assert!(!state.reconcile_ci_admission(&full, stolen));
    let grant = state
        .ci_claim_grant(&full, JobId::new("ci-claimed"), 1, 2048)
        .unwrap();
    assert_eq!(
        grant.tests_pool.as_ref().unwrap().ids,
        full.tests_pool.as_ref().unwrap().ids
    );
    assert_eq!(grant.cpu_count(), 1);
    assert!(state.reconcile_ci_admission(&full, grant.clone()));
    assert!(!state.reconcile_ci_admission(&full, grant));
    assert_eq!(state.admit_next(), None);
}

#[test]
fn ci_claim_transfers_a_direct_lent_start_without_offering_its_cpu_ids() {
    let mut config = host("[0,1]", "[8,9]", 10);
    config.lend_tla_as_pool = true;
    let mut state = Ledger::new(config);
    start(&mut state, container("pool-full", 2, 1));
    state.submit(container("ci-intended", 2, 2)).unwrap();
    let full = state.admit_next().unwrap();
    assert!(state.starts_on_lent_cpus(&full.id));

    let id = JobId::new("ci-claimed");
    let grant = state.ci_claim_grant(&full, id.clone(), 1, 1024).unwrap();
    assert_eq!(grant.tests_pool.as_ref().unwrap().ids, vec![8, 9]);
    assert!(state.reconcile_ci_admission(&full, grant));
    assert!(state.starts_on_lent_cpus(&id));
    assert!(!state.starts_on_lent_cpus(&full.id));
}

#[test]
fn lent_pool_accepts_a_container_when_the_tests_pool_is_full() {
    let base = host_with("[0,1]", "[8,9]", 10, "");
    let mut config = base;
    config.lend_tla_as_pool = true;
    let mut state = Ledger::new(config);
    start(&mut state, container("general", 2, 1));
    let borrower = start(&mut state, container("borrower", 2, 1));
    let share = borrower.tests_pool.unwrap();
    assert_eq!(share.ids, vec![8, 9]);
    assert!(share.lent);
}

#[test]
fn overload_freeze_blocks_tests_starts_but_not_direct_lent_starts() {
    let mut config = host_with("[0,1]", "[8,9]", 10, "");
    config.lend_tla_as_pool = true;
    config.freeze_on_overload = true;
    let mut state = Ledger::new(config);
    let general = start(&mut state, container("general", 2, 1));
    state.freeze_overload(&general.id);
    state.submit(container("borrower", 2, 1)).unwrap();
    let lent = state.admit_next().unwrap();
    assert!(lent.tests_pool.unwrap().lent);
    assert!(state.starts_on_lent_cpus(&lent.id));
    state.submit(container("waiting", 2, 1)).unwrap();
    assert!(state.admit_next().is_none());
    let reason = state.waiting_reason(&id("waiting")).unwrap();
    assert!(
        reason.contains("tests pool: job frozen on overload"),
        "{reason}"
    );
    assert!(reason.contains("lent pool: needs 2 CPUs"), "{reason}");
    state.confirm_overload(&general.id, true);
    assert!(state.admit_next().is_none());
    state.confirm_overload(&general.id, false);
    assert!(
        state.admit_next().is_none(),
        "thawed job counts against tests capacity"
    );
    state.finish(&general.id);
    assert!(!state.admit_next().unwrap().tests_pool.unwrap().lent);
}

#[test]
fn blocked_ci_does_not_keep_an_ordinary_container_off_the_idle_lent_pool() {
    let mut config = host_with("[0,1]", "[8,9]", 10, "");
    config.lend_tla_as_pool = true;
    let mut state = Ledger::new(config);
    state
        .submit_ci(container("running-ci", 2, 1), Some("ci"))
        .unwrap();
    assert!(!state.admit_next().unwrap().tests_pool.unwrap().lent);
    let mut waiting = container("waiting-ci", 1, 1);
    waiting.priority = Some(100);
    state.submit_ci(waiting, Some("ci")).unwrap();
    let borrower = start(&mut state, container("borrower", 2, 1));
    assert!(borrower.tests_pool.unwrap().lent);
    state.submit(tla("model", Size::Small)).unwrap();
    let plan = state.next_reclaim().unwrap();
    assert_eq!(plan.borrowers, [id("borrower")]);
}

#[test]
fn oversized_ci_waits_for_lent_capacity_not_the_empty_tests_pool() {
    for load_aware in [false, true] {
        let mut state = Ledger::new(host_with_prefix(
            "[0,1,2]",
            "[8,9,10,11]",
            10,
            "lend_tla_as_pool=true\nlend_ci_as_pool=true\n",
            &format!("[admit_by_load]\nenabled={load_aware}\n"),
        ));
        let model = start(&mut state, tla("model", Size::Small));
        state.submit_ci(container("ci", 4, 1), Some("ci")).unwrap();
        assert!(state.admit_next().is_none());
        let reason = state.waiting_reason(&id("ci")).unwrap();
        if load_aware {
            assert!(reason.contains("needs 4, no eligible pool"), "{reason}");
            assert!(
                reason.contains("lent pool: only 2 eligible CPU IDs"),
                "{reason}"
            );
        } else {
            assert!(reason.contains("needs 4 CPUs"), "{reason}");
            assert!(reason.contains("0 of 2 CPUs declared"), "{reason}");
        }
        assert!(state.finish(&model.id));
        assert!(state.admit_next().unwrap().tests_pool.unwrap().lent);
    }
}

#[test]
fn lent_pool_admission_uses_counted_memory() {
    let mut state = memory_pooled();
    let mut config = state.config().clone();
    config.lend_tla_as_pool = true;
    state.reload(config);
    start(&mut state, container("general", 8, 40));
    state.observe_counted_memory(&id("general"), mib(10));
    submit(&mut state, container("borrower", 4, 70));
    state.observe_counted_memory(&id("borrower"), mib(70));
    assert!(state.admit_next().is_none());
    state.observe_counted_memory(&id("borrower"), mib(30));
    assert!(state.admit_next().unwrap().tests_pool.unwrap().lent);
}

#[test]
fn lent_pool_counts_its_shares_and_requires_idle_ids() {
    let mut config = host_with("[0,1]", "[8,9]", 10, "");
    config.lend_tla_as_pool = true;
    let mut state = Ledger::new(config.clone());
    start(&mut state, container("general", 2, 1));
    start(&mut state, container("borrower", 2, 1));
    state.submit(container("waiting", 1, 1)).unwrap();
    assert!(state.admit_next().is_none());
    let mut busy = Ledger::new(config);
    start(&mut busy, tla("model", Size::Small));
    start(&mut busy, container("general", 2, 1));
    busy.submit(container("waiting", 1, 1)).unwrap();
    assert!(busy.admit_next().is_none());
}

#[test]
fn profile_admission_applies_to_lent_pool() {
    let mut config = host_with("[0,1]", "[8,9]", 10, "");
    config.lend_tla_as_pool = true;
    config.admit_by_history.cpu = true;
    config.admit_by_history.cpu_profile = true;
    config.admit_by_history.cpu_profile_horizon_secs = 10;
    let mut state = Ledger::new(config);
    start(&mut state, container("general", 2, 1));
    start(&mut state, container("borrower", 2, 1));
    submit(&mut state, container("waiting", 2, 1));
    state.observe_cpu_profile(&id("borrower"), Some(vec![Some(2000), Some(500)]), 0, 0);
    state.observe_cpu_profile(&id("waiting"), Some(vec![Some(1500), Some(500)]), 0, 0);
    assert!(state.admit_next().is_none());
    state.observe_cpu_profile(&id("borrower"), Some(vec![Some(2000), Some(500)]), 10, 0);
    assert!(state.admit_next().unwrap().tests_pool.unwrap().lent);
}

#[test]
fn lent_pool_ignores_held_models_and_exclusive_lending_cap() {
    let mut config = host_with("[0,1]", "[8,9]", 10, "");
    config.lend_tla_as_pool = true;
    config.borrow_tla_max_cpus = 0;
    let mut state = Ledger::new(config);
    start(&mut state, container("general", 2, 1));
    state.submit(tla("model", Size::Small)).unwrap();
    assert!(state.hold(&id("model")));
    let borrower = start(&mut state, container("borrower", 2, 1));
    assert!(borrower.tests_pool.unwrap().lent);
}

#[test]
fn lent_pool_reclaim_still_works_after_switch_off() {
    let mut config = host_with("[0,1]", "[8,9]", 10, "");
    config.lend_tla_as_pool = true;
    let mut state = Ledger::new(config.clone());
    start(&mut state, container("general", 2, 1));
    start(&mut state, container("borrower", 2, 1));
    config.lend_tla_as_pool = false;
    state.reload(config);
    state.submit(container("new", 1, 1)).unwrap();
    assert!(state.admit_next().is_none());
    state.submit(tla("model", Size::Small)).unwrap();
    assert!(state.admit_next().is_none());
    let plan = state.reclaim_plan(&id("model")).unwrap();
    assert_eq!(plan.borrowers, vec![id("borrower")]);
    assert_eq!(plan.general_cpus, vec![0, 1]);
    assert_eq!(plan.model_cpus, vec![8, 9]);
    assert!(plan.lent_cpus.is_empty());
    assert!(state.apply_reclaim(&plan));
    assert!(!state.apply_reclaim(&plan));
    assert_eq!(state.admit_next().unwrap().cpus, vec![8, 9]);
    let share = state
        .running()
        .iter()
        .find(|a| a.id == id("borrower"))
        .unwrap()
        .tests_pool
        .as_ref()
        .unwrap();
    assert_eq!(share.ids, vec![0, 1]);
    assert!(!share.lent);
}

#[test]
fn lent_pool_reclaim_requires_a_runnable_unheld_model() {
    let mut config = host_with("[0,1]", "[8,9]", 3, "");
    config.lend_tla_as_pool = true;
    let mut state = Ledger::new(config);
    assert!(state.reclaim_plan(&id("missing")).is_none());
    start(&mut state, container("general", 2, 1));
    start(&mut state, container("borrower", 2, 1));
    state.submit(tla("model", Size::Small)).unwrap();
    assert!(state.hold(&id("model")));
    assert!(state.reclaim_plan(&id("model")).is_none());
    assert!(state.release(&id("model")));
    state.hold_queue(QueueHold {
        since_ms: 0,
        reason: String::new(),
    });
    assert!(state.reclaim_plan(&id("model")).is_none());
    state.release_queue();
    let plan = state.reclaim_plan(&id("model")).unwrap();
    assert!(state.grow_lent_pool(|_| None).is_empty());
    assert!(state.finish(&id("borrower")));
    assert!(!state.apply_reclaim(&plan));
    assert!(state.reclaim_plan(&id("model")).is_none());
}

#[test]
fn lent_pool_switch_off_reports_sorted_union_of_borrowers_ids() {
    let mut config = host_with("[0,1]", "[8,9,16,17]", 10, "");
    config.lend_tla_as_pool = true;
    config
        .cpu_jobs
        .insert("strict".into(), crate::CpuPolicy::RequireEfficiency);
    let mut ledger = Ledger::new(config.clone());
    ledger.observe_topology(Some(crate::ledger_topology_tests::topology()));
    start(&mut ledger, tla("model", Size::Small));
    start(&mut ledger, container("general", 2, 1));
    ledger
        .submit_named(container("strict", 1, 1), Some("strict"))
        .unwrap();
    let strict = ledger.admit_next().unwrap();
    let unrestricted = start(&mut ledger, container("unrestricted", 1, 1));
    assert_eq!(strict.tests_pool.unwrap().ids, [16, 17]);
    assert_eq!(unrestricted.tests_pool.unwrap().ids, [16, 17]);
    assert!(ledger.finish(&id("model")));
    assert_eq!(
        ledger.grow_lent_pool(|id| (id == &JobId::new("strict")).then_some("strict")),
        [(id("unrestricted"), vec![8, 9, 16, 17])]
    );
    config.lend_tla_as_pool = false;
    ledger.reload(config);
    assert_eq!(ledger.lent_pool_ids(), [8, 9, 16, 17]);
    assert!(ledger.finish(&id("unrestricted")));
    assert_eq!(ledger.lent_pool_ids(), [16, 17]);
}

#[test]
fn lent_pool_expands_after_a_model_finishes() {
    let mut config = host_with("[0,1]", "[8,9,10,11]", 10, "");
    config.lend_tla_as_pool = true;
    let mut state = Ledger::new(config);
    start(&mut state, tla("model", Size::Small));
    start(&mut state, container("general", 2, 1));
    start(&mut state, container("borrower", 2, 1));
    assert!(state.finish(&id("model")));
    let ids = vec![8, 9, 10, 11];
    assert_eq!(
        state.grow_lent_pool(|_| None),
        [(id("borrower"), ids.clone())]
    );
    assert_eq!(
        state
            .running()
            .iter()
            .find(|a| a.id == id("borrower"))
            .unwrap()
            .tests_pool
            .as_ref()
            .unwrap()
            .ids,
        ids
    );
}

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
        since_ms: 0,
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
fn device_write_observation_expires_and_never_crosses_the_utc_day() {
    let mut ledger = ledger();
    let reading = crate::DiskWriteReading {
        device: "nvme0n1".into(),
        written_today_bytes: Some(1),
        written_24h_bytes: None,
        window_secs: None,
        approximate: None,
        sampled_at_ms: Some(23 * 3_600_000 + 1_800_000),
    };
    let hour = 3_600_000;
    ledger.observe_disk_writes(Some(reading.clone()), 23 * hour + hour / 2);
    assert_eq!(ledger.disk_writes(24 * hour - 1), Some(&reading));
    assert_eq!(ledger.disk_writes(24 * hour), None);
    ledger.observe_disk_writes(Some(reading.clone()), 24 * hour);
    assert_eq!(ledger.disk_writes(24 * hour), None);
    let mut earlier = reading.clone();
    earlier.sampled_at_ms = Some(10 * hour);
    ledger.observe_disk_writes(Some(earlier.clone()), 10 * hour);
    assert_eq!(ledger.disk_writes(12 * hour - 1), Some(&earlier));
    assert_eq!(ledger.disk_writes(12 * hour), None);
    assert_eq!(ledger.disk_writes(9 * hour), None);
    ledger.observe_disk_writes(Some(earlier.clone()), 12 * hour);
    assert_eq!(ledger.disk_writes(12 * hour), None);
    earlier.sampled_at_ms = None;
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
        since_ms: 75_104_000,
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

#[test]
fn container_waits_for_general_cpus_even_when_tla_is_idle() {
    let mut state = ledger();
    start(&mut state, container("full", 8, 1));
    state.submit(container("waiting", 1, 1)).unwrap();
    assert!(state.admit_next().is_none());
    assert_eq!(
        state.waiting_reason(&id("waiting")).as_deref(),
        Some("the tests pool (8 of 8 CPUs admitted)")
    );
    let model = start(&mut state, tla("model", Size::Big));
    assert_eq!(model.cpus, (8..16).collect::<Vec<_>>());
    assert!(model.borrowed.is_empty());
}

#[test]
fn container_lends_idle_tla_cpus_up_to_the_host_cap() {
    let mut state = Ledger::new(host_with(
        "[0,1,2,3]",
        "[8,9,10,11]",
        100,
        "[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 2\n",
    ));
    start(&mut state, container("full", 4, 1));
    let loan = start(&mut state, container("loan", 2, 1));
    assert_eq!(loan.borrowed, [8, 9]);
    state.submit(container("at-cap", 1, 1)).unwrap();
    assert!(state.admit_next().is_none());
    state.finish(&id("loan"));
    state.submit(tla("waiting-model", Size::Medium)).unwrap();
    state.hold(&id("waiting-model"));
    assert!(state.admit_next().is_none());
}

#[test]
fn container_borrowing_prefers_one_contiguous_tla_run() {
    let mut state = Ledger::new(host_with(
        "[0,1,2,4,5,6]",
        "[8,9,10,11,12,13,14,15]",
        100,
        "[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 8\n",
    ));
    let loan = start(&mut state, container("loan", 8, 1));
    assert_eq!(loan.cpus, (8..16).collect::<Vec<_>>());
    assert_eq!(loan.borrowed, loan.cpus);
}

#[test]
fn container_contiguous_preference_never_exceeds_the_cap() {
    let config = host_with(
        "[0,1,2,4,5,6]",
        "[8,9,10,11,12,13,14,15]",
        100,
        "[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 2\n",
    );
    let mut state = Ledger::new(config);
    assert!(matches!(
        state.submit(container("loan", 8, 1)),
        Err(SubmitError::NeverFits { available: 6, .. })
    ));
}

#[test]
fn model_waiting_for_tla_cpus_identifies_container_borrower() {
    let mut state = Ledger::new(host_with(
        "[0,1,2,3]",
        "[8,9,10,11]",
        100,
        "[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 2\n",
    ));
    start(&mut state, container("general", 4, 1));
    start(&mut state, container("loan", 2, 1));
    state.submit(tla("model", Size::Medium)).unwrap();
    assert_eq!(
        state.waiting_reason(&id("model")).as_deref(),
        Some("TLA CPUs, held by a container job (loan)")
    );
}

#[test]
fn model_does_not_blame_a_loan_that_cannot_free_enough_cpus() {
    let mut state = Ledger::new(host_with(
        "[0,1,2,3]",
        "[8,9,10,11,12,13,14,15]",
        100,
        "[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 2\n",
    ));
    start(&mut state, container("general", 4, 1));
    start(&mut state, tla("running", Size::Medium));
    start(&mut state, container("loan", 2, 1));
    state.submit(tla("waiting", Size::Big)).unwrap();
    assert_eq!(
        state.waiting_reason(&id("waiting")).as_deref(),
        Some("CPUs")
    );
}

#[test]
fn model_waiting_for_several_container_borrowers_names_each() {
    let mut state = Ledger::new(host_with(
        "[0,1,2,3]",
        "[8,9,10,11]",
        100,
        "[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 2\n",
    ));
    start(&mut state, container("general", 4, 1));
    start(&mut state, container("first", 1, 1));
    start(&mut state, container("second", 1, 1));
    state.submit(tla("waiting", Size::Medium)).unwrap();
    assert_eq!(
        state.waiting_reason(&id("waiting")).as_deref(),
        Some("TLA CPUs, held by container jobs (first, second)")
    );
}

#[test]
fn a_model_waiting_for_busy_tla_cpus_blocks_container_lending() {
    let mut state = Ledger::new(host_with(
        "[0,1,2,3]",
        "[8,9,10,11]",
        100,
        "[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 2\n",
    ));
    start(&mut state, container("general", 4, 1));
    start(&mut state, tla("running", Size::Small));
    state.submit(tla("waiting", Size::Medium)).unwrap();
    state.submit(container("borrower", 1, 1)).unwrap();
    assert!(state.admit_next().is_none());
}

#[test]
fn full_tests_pool_lends_exclusive_tla_cpus() {
    let extra = "[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 2\n";
    let config = host_with("[0,1,2,3]", "[8,9,10,11]", 100, extra);
    let mut state = Ledger::new(config);
    let pool = start(&mut state, container("pool", 4, 1));
    assert!(pool.tests_pool.is_some());
    let loan = start(&mut state, container("loan", 2, 1));
    assert_eq!(loan.cpus, [8, 9]);
    assert_eq!(loan.borrowed, [8, 9]);
    assert!(loan.tests_pool.is_none());
    assert_eq!(state.running()[0], pool);
    state.submit(container("at-cap", 1, 1)).unwrap();
    assert!(state.admit_next().is_none());
    state.finish(&id("loan"));
    assert_eq!(state.running()[0], pool);
    state.submit(tla("model", Size::Medium)).unwrap();
    state.hold(&id("model"));
    assert!(state.admit_next().is_none());
}

#[test]
fn queued_size_preserves_sized_demands_only() {
    let mut state = ledger();
    state.submit(tla("model", Size::Medium)).unwrap();
    state.submit(container("test", 1, 1)).unwrap();
    assert_eq!(state.queued_size(&id("model")), Some(Size::Medium));
    assert_eq!(state.queued_size(&id("test")), None);
    assert_eq!(state.queued_size(&id("unknown")), None);
}

#[test]
fn explicit_recovery_goes_first_with_its_memory_and_home_cpu_policy() {
    let mut state = ledger();
    state.submit(container("tests", 1, 1)).unwrap();
    let mut request = tla("resume", Size::Big);
    request.memory_mib = Some(4096);
    state.submit_first(request.clone()).unwrap();
    assert_eq!(state.waiting_ids()[0], id("resume"));
    assert_eq!(state.queued_size(&id("resume")), Some(Size::Big));
    let admission = state.admit_next().unwrap();
    assert_eq!(admission.id, id("resume"));
    assert_eq!(admission.memory_mib, 4096);
    assert_eq!(admission.cpus, (8..16).collect::<Vec<_>>());
    assert!(state.submit_first(request.clone()).is_err());
    state.finish(&id("resume"));
    request.memory_mib = Some(0);
    assert!(state.submit_first(request.clone()).is_err());
    request.memory_mib = Some(101 * 1024);
    assert!(state.submit_first(request).is_err());
}

#[test]
fn a_tlc_checkpoint_resume_holds_the_checkpoint_cpus_and_the_size_memory() {
    // TLC recovers only with the threads that wrote its checkpoint: a medium checkpoint
    // resumed at big holds medium's 4 CPUs, never big's 8, and still gets big's memory and policy.
    let mut state = ledger();
    let mut request = tla("resume", Size::Big);
    request.cpus = Some(4);
    state.submit_first(request.clone()).unwrap();
    assert_eq!(state.queued_size(&id("resume")), Some(Size::Big));
    let admission = state.admit_next().unwrap();
    assert_eq!(admission.cpus, (8..12).collect::<Vec<_>>());
    assert_eq!(admission.memory_mib, 1024);
    state.finish(&id("resume"));
    request.memory_mib = Some(2048);
    state.submit_first(request.clone()).unwrap();
    assert_eq!(state.admit_next().unwrap().memory_mib, 2048);
    state.finish(&id("resume"));
    request.cpus = Some(0);
    assert!(state.submit_first(request).is_err());
}

fn id(name: &str) -> JobId {
    JobId::new(name)
}

fn container(name: &str, cpus: u32, memory_gib: u64) -> JobRequest {
    JobRequest {
        id: id(name),
        kind: JobKind::Container,
        priority: None,
        cpus: Some(cpus),
        memory_mib: Some(memory_gib * 1024),
        size: None,
    }
}

fn tla(name: &str, size: Size) -> JobRequest {
    JobRequest {
        id: id(name),
        kind: JobKind::Tla,
        priority: None,
        cpus: None,
        memory_mib: None,
        size: Some(size),
    }
}

fn with_priority(mut request: JobRequest, priority: i32) -> JobRequest {
    request.priority = Some(priority);
    request
}

fn submit(ledger: &mut Ledger, request: JobRequest) {
    ledger.submit(request).unwrap();
}

/// Submit and admit one job that must start at once.
fn start(ledger: &mut Ledger, request: JobRequest) -> Admission {
    if ledger.config().admit_by_load.enabled && ledger.cpu_loads.is_none() {
        ledger.observe_cpu_loads(loads(0.0, 0.0), 0);
    }
    let name = request.id.clone();
    submit(ledger, request);
    let admitted = ledger.admit_all();
    assert_eq!(
        admitted.iter().map(|a| &a.id).collect::<Vec<_>>(),
        [&name],
        "only {name} should start"
    );
    ledger.confirm_pool_start(&name, ledger.cpu_loads.as_ref().map_or(0, |(at, _)| *at));
    admitted.into_iter().next().unwrap()
}

fn ids(names: &[&str]) -> Vec<JobId> {
    names.iter().map(|name| id(name)).collect()
}

fn admitted_ids(ledger: &mut Ledger) -> Vec<JobId> {
    ledger.admit_all().into_iter().map(|a| a.id).collect()
}

#[test]
fn tools_cap_is_held_at_admission_across_reload() {
    let mut ledger = ledger();
    let mut config = ledger.config().clone();
    config.tools.max_size_bytes = 10 * 1024 * 1024 * 1024;
    ledger.reload(config);
    let admitted = start(&mut ledger, container("tools", 1, 1));
    assert_eq!(admitted.tools_max_bytes, 10 * 1024 * 1024 * 1024);
    let mut config = ledger.config().clone();
    config.tools.max_size_bytes = 1;
    ledger.reload(config);
    assert_eq!(admitted.tools_max_bytes, 10 * 1024 * 1024 * 1024);
    let mut old = serde_norway::to_value(&admitted).unwrap();
    old.as_mapping_mut().unwrap().remove("tools_max_bytes");
    let restored: Admission = serde_norway::from_value(old).unwrap();
    assert_eq!(
        restored.tools_max_bytes,
        crate::tools_volume::DEFAULT_MAX_BYTES
    );
}

// ---- submission ----------------------------------------------------------------------------

#[test]
fn a_container_job_without_cpus_is_rejected_naming_the_field() {
    let mut request = container("c", 1, 1);
    request.cpus = None;
    let error = ledger().submit(request).unwrap_err();
    assert_eq!(
        error,
        SubmitError::MissingField {
            id: id("c"),
            field: "cpus"
        }
    );
    assert_eq!(error.to_string(), "job c: `cpus` is not declared");
}

#[test]
fn a_container_job_without_memory_is_rejected_naming_the_field() {
    let mut request = container("c", 1, 1);
    request.memory_mib = None;
    assert_eq!(
        ledger().submit(request).unwrap_err(),
        SubmitError::MissingField {
            id: id("c"),
            field: "memory"
        }
    );
}

#[test]
fn a_tla_or_quint_job_without_a_size_is_rejected_naming_the_field() {
    for kind in [JobKind::Tla, JobKind::Quint] {
        let mut request = tla("t", Size::Small);
        request.kind = kind;
        request.size = None;
        assert_eq!(
            ledger().submit(request).unwrap_err(),
            SubmitError::MissingField {
                id: id("t"),
                field: "size"
            }
        );
    }
}

#[test]
fn zero_cpus_or_zero_memory_is_rejected() {
    let mut no_cpus = container("c", 1, 1);
    no_cpus.cpus = Some(0);
    assert_eq!(
        ledger().submit(no_cpus).unwrap_err(),
        SubmitError::Zero {
            id: id("c"),
            field: "cpus"
        }
    );
    let mut no_memory = container("c", 1, 1);
    no_memory.memory_mib = Some(0);
    assert_eq!(
        ledger().submit(no_memory).unwrap_err(),
        SubmitError::Zero {
            id: id("c"),
            field: "memory"
        }
    );
}

#[test]
fn an_id_already_queued_or_running_is_rejected() {
    let mut ledger = ledger();
    start(&mut ledger, container("a", 8, 1));
    submit(&mut ledger, container("b", 8, 1));
    for name in ["a", "b"] {
        assert_eq!(
            ledger.submit(container(name, 1, 1)).unwrap_err(),
            SubmitError::DuplicateId(id(name))
        );
    }
}

/// The pve example: ids 0 to 3 belong to the owner, so no job gets one. The 16 general
/// ids are the tests pool, which admits 16 declared CPUs and pins no test; the 12 TLA-affined ids
/// may be lent exclusively to container jobs under the configured cap.
#[test]
fn the_pve_example_gives_no_job_an_untouchable_id_and_refuses_more_than_it_lists() {
    let example =
        || HostConfig::parse(include_str!("../../../../../examples/mgr-host/host.toml")).unwrap();
    let mut ledger = Ledger::new(example());
    // Four 4-CPU test jobs fill the pool; a fifth borrows one TLA CPU.
    for name in ["a", "b", "c", "d"] {
        let admission = start(&mut ledger, container(name, 4, 1));
        assert_eq!(admission.cpus, Vec::<CpuId>::new());
        assert_eq!(
            admission.tests_pool.unwrap().ids,
            (16..32).collect::<Vec<_>>()
        );
    }
    assert_eq!(start(&mut ledger, container("e", 1, 1)).borrowed, [4]);
    // Two 8-CPU tests fit the pool; a third borrows.
    let mut halves = Ledger::new(example());
    start(&mut halves, container("x", 8, 1));
    start(&mut halves, container("y", 8, 1));
    assert_eq!(start(&mut halves, container("z", 1, 1)).borrowed, [4]);
    // A single test fits either the pool or the smaller exclusive borrowing cap.
    let error = Ledger::new(example())
        .submit(container("too-many", 17, 1))
        .unwrap_err();
    assert_eq!(
        error,
        SubmitError::NeverFits {
            id: id("too-many"),
            field: "cpus",
            unit: "CPUs",
            asked: 17,
            available: 16
        }
    );
    // A big TLA job holds the 12 TLA ids and no more, with the pool idle.
    let mut tla_ledger = Ledger::new(example());
    assert_eq!(
        start(&mut tla_ledger, tla("model", Size::Big)).cpus,
        (4..16).collect::<Vec<_>>()
    );
}

#[test]
fn a_job_that_could_never_fit_the_host_is_rejected() {
    let mut ledger = ledger();
    // A container may use the 8 general CPUs, but not idle TLA CPUs.
    submit(&mut ledger, container("all", 8, 1));
    let error = ledger.submit(container("too-many", 9, 1)).unwrap_err();
    assert_eq!(
        error,
        SubmitError::NeverFits {
            id: id("too-many"),
            field: "cpus",
            unit: "CPUs",
            asked: 9,
            available: 8
        }
    );
    assert_eq!(
        error.to_string(),
        "job too-many: asks for 9 CPUs, more than the host can give (8)"
    );
    let error = ledger.submit(container("fat", 1, 101)).unwrap_err();
    assert!(matches!(
        error,
        SubmitError::NeverFits {
            field: "memory",
            asked: 103_424,
            available: 102_400,
            ..
        }
    ));
}

#[test]
fn a_size_that_may_not_borrow_must_fit_its_own_side() {
    // Big is 8 CPUs and may not borrow; a host with 6 TLA-affined CPUs can never run it.
    let mut ledger = Ledger::new(host("[0,1,2,3,4,5,6,7]", "[8,9,10,11,12,13]", 100));
    let error = ledger.submit(tla("big", Size::Big)).unwrap_err();
    assert!(matches!(
        error,
        SubmitError::NeverFits {
            field: "cpus",
            asked: 8,
            available: 6,
            ..
        }
    ));
    // Medium (4) may borrow and Small too, so a size that may borrow counts the other side.
    submit(&mut ledger, tla("medium", Size::Medium));
}

// ---- priority and first in first out -------------------------------------------------------

/// Occupy every general CPU, so container jobs wait until CPUs free.
fn full(ledger: &mut Ledger) -> Admission {
    start(ledger, container("filler", 8, 1))
}

#[test]
fn a_higher_priority_is_admitted_first() {
    let mut ledger = ledger();
    let filler = full(&mut ledger);
    submit(&mut ledger, with_priority(container("low", 8, 1), 1));
    submit(&mut ledger, with_priority(container("high", 8, 1), 9));
    submit(&mut ledger, with_priority(container("mid", 8, 1), 5));
    assert_eq!(ledger.waiting_ids(), ids(&["high", "mid", "low"]));

    let mut order = Vec::new();
    let mut ending = filler.id;
    for _ in 0..3 {
        assert!(ledger.finish(&ending));
        ending = ledger.admit_all().remove(0).id;
        order.push(ending.clone());
    }
    assert_eq!(order, ids(&["high", "mid", "low"]));
}

#[test]
fn equal_priorities_go_first_in_first_out() {
    let mut ledger = ledger();
    let filler = full(&mut ledger);
    for name in ["first", "second", "third"] {
        submit(&mut ledger, container(name, 8, 1));
    }
    assert_eq!(ledger.waiting_ids(), ids(&["first", "second", "third"]));
    assert!(ledger.finish(&filler.id));
    assert_eq!(admitted_ids(&mut ledger), ids(&["first"]));
}

#[test]
fn a_kind_defaults_its_priority_so_tests_rank_above_tla() {
    let mut ledger = ledger();
    full(&mut ledger);
    start_blocked_tla_side(&mut ledger);
    submit(&mut ledger, tla("tla-first", Size::Small));
    submit(&mut ledger, container("test-later", 1, 1));
    let mut quint = tla("quint", Size::Small);
    quint.kind = JobKind::Quint;
    submit(&mut ledger, quint);
    assert_eq!(
        ledger.waiting_ids(),
        ids(&["test-later", "tla-first", "quint"])
    );
}

/// Occupy the TLA CPUs separately from the general CPUs.
fn start_blocked_tla_side(ledger: &mut Ledger) {
    start(ledger, tla("tla-filler", Size::Big));
}

#[test]
fn an_explicit_priority_beats_the_kind_default() {
    let mut ledger = ledger();
    full(&mut ledger);
    submit(&mut ledger, container("test", 1, 1));
    submit(
        &mut ledger,
        with_priority(tla("urgent-tla", Size::Small), 500),
    );
    assert_eq!(ledger.waiting_ids(), ids(&["urgent-tla", "test"]));
}

// ---- skip-ahead ----------------------------------------------------------------------------

const MINUTE_MS: u64 = 60_000;

fn aging_ledger(cpus_held: u32, policy: &str) -> Ledger {
    let mut ledger = Ledger::new(host_with("[0,1,2,3,4,5,6,7,8]", "[]", 120, policy));
    start(&mut ledger, container("running", cpus_held, 68));
    submit(&mut ledger, container("big", 8, 70));
    submit(&mut ledger, container("new", 1, 8));
    ledger
}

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

#[test]
fn a_job_is_pinned_to_its_own_sides_cpus_and_borrows_nothing_when_they_suffice() {
    let mut ledger = ledger();
    let test = start(&mut ledger, container("test", 4, 1));
    assert!(test.cpus.is_empty());
    assert_eq!(test.tests_pool.unwrap().ids, (0..8).collect::<Vec<_>>());
    assert!(test.borrowed.is_empty());
    let medium = start(&mut ledger, tla("medium", Size::Medium));
    assert_eq!(medium.cpus, [8, 9, 10, 11]);
    assert_eq!(medium.memory_mib, 1024);
}

/// The TLA ids 4-15 and general ids 16-31 of pve's lists, 100 GiB usable.
fn pve_ledger() -> Ledger {
    let tla = (4..16).collect::<Vec<CpuId>>();
    let general = (16..32).collect::<Vec<CpuId>>();
    Ledger::new(host(&format!("{general:?}"), &format!("{tla:?}"), 100))
}

#[test]
fn a_tla_job_that_finds_no_run_of_its_size_takes_the_largest_runs_and_one_that_finds_it_takes_the_run(
) {
    // Jobs hold 4-5 (small), 6-9 (medium), 10-13 (medium) and 14-15 (small); then all but 6-9 end,
    // so 4-5 and 10-15 are free: no run of 8.
    let mut ledger = pve_ledger();
    start(&mut ledger, tla("s1", Size::Small));
    let m1 = start(&mut ledger, tla("m1", Size::Medium));
    assert_eq!(m1.cpus, [6, 7, 8, 9]);
    start(&mut ledger, tla("m2", Size::Medium));
    start(&mut ledger, tla("s2", Size::Small));
    for name in ["s1", "m2", "s2"] {
        assert!(ledger.finish(&id(name)));
    }
    let big = start(&mut ledger, tla("big", Size::Big));
    assert_eq!(big.cpus, [4, 5, 10, 11, 12, 13, 14, 15]);
    assert!(big.borrowed.is_empty());
    // With 4-5 and 8-15 free instead, the run of 8 is taken.
    assert!(ledger.finish(&id("big")));
    assert!(ledger.finish(&id("m1")));
    start(&mut ledger, tla("s3", Size::Small)); // 4-5
    start(&mut ledger, tla("m3", Size::Medium)); // 6-9
    assert!(ledger.finish(&id("s3")));
    assert!(ledger.finish(&id("m3")));
    start(&mut ledger, tla("s4", Size::Small)); // 4-5
    start(&mut ledger, tla("m4", Size::Medium)); // 6-9
    assert!(ledger.finish(&id("s4")));
    assert!(ledger.finish(&id("m4")));
    let big = start(&mut ledger, tla("big2", Size::Big));
    assert_eq!(big.cpus, (4..12).collect::<Vec<_>>());
}

#[test]
fn a_running_job_keeps_the_ids_it_has_while_others_start() {
    let mut ledger = pve_ledger();
    start(&mut ledger, tla("a", Size::Small));
    start(&mut ledger, tla("b", Size::Small));
    assert!(ledger.finish(&id("a")));
    start(&mut ledger, tla("c", Size::Medium));
    let b = ledger
        .running()
        .iter()
        .find(|job| job.id == id("b"))
        .unwrap();
    assert_eq!(b.cpus, [6, 7]);
}

#[test]
fn a_container_cannot_take_idle_tla_cpus_when_nobody_waits() {
    let mut ledger = ledger();
    assert!(matches!(
        ledger.submit(container("test", 12, 1)),
        Err(SubmitError::NeverFits { available: 8, .. })
    ));
}

#[test]
fn a_tla_job_never_borrows_the_idle_tests_pool_cpus() {
    let mut ledger = ledger();
    start(&mut ledger, tla("running-big", Size::Big));
    submit(&mut ledger, tla("medium", Size::Medium));
    assert!(ledger.admit_next().is_none());
    assert_eq!(
        ledger.waiting_reason(&id("medium")).as_deref(),
        Some("CPUs")
    );
}

#[test]
fn a_big_job_never_borrows() {
    let mut ledger = ledger();
    start(&mut ledger, tla("running-small", Size::Small)); // 2 of 8 TLA CPUs, general all idle
    submit(&mut ledger, tla("big", Size::Big));
    assert_eq!(ledger.admit_all(), []);
    assert!(ledger.finish(&id("running-small")));
    let big = start_waiting(&mut ledger);
    assert_eq!(big.cpus, [8, 9, 10, 11, 12, 13, 14, 15]);
    assert!(big.borrowed.is_empty());
}

fn start_waiting(ledger: &mut Ledger) -> Admission {
    let mut admitted = ledger.admit_all();
    assert_eq!(admitted.len(), 1);
    admitted.remove(0)
}

#[test]
fn idle_tla_cpus_are_not_lent_while_a_tla_job_waits() {
    // The example from the ticket: a medium holds half of the TLA CPUs, a big one waits, and the
    // other half is not lent to tests.
    let mut ledger = ledger();
    start(&mut ledger, tla("medium", Size::Medium)); // 8-11
    submit(&mut ledger, tla("big", Size::Big)); // blocked
    start(&mut ledger, container("occupy", 8, 1));
    submit(&mut ledger, container("test", 1, 1));
    assert_eq!(ledger.admit_all(), []);
    assert!(ledger.withdraw(&id("big")));
    assert_eq!(ledger.admit_all(), []);
    assert_eq!(
        ledger.waiting_reason(&id("test")).as_deref(),
        Some("the tests pool (8 of 8 CPUs admitted)")
    );
}

/// The scene: 4 general CPUs all held by a 4 GiB job, 4 idle TLA CPUs, 1 GiB of memory
/// left, and a queued Quint-style job of `model_gib` GiB (a medium: 4 CPUs) ahead of a 4-CPU test.
fn lending_scene(model_gib: u64) -> Ledger {
    let mut ledger = Ledger::new(host("[0,1,2,3]", "[8,9,10,11]", 5));
    start(&mut ledger, container("hog", 4, 4));
    let mut model = tla("model", Size::Medium);
    model.memory_mib = Some(model_gib * 1024);
    submit(&mut ledger, model);
    submit(&mut ledger, container("wide", 4, 1));
    ledger
}

#[test]
fn a_tla_job_waiting_for_memory_does_not_make_tla_cpus_available_to_containers() {
    let mut ledger = lending_scene(2);
    assert_eq!(ledger.admit_all(), []);
    assert_eq!(
        ledger.waiting_reason(&id("wide")).as_deref(),
        Some("the tests pool (4 of 4 CPUs admitted)")
    );
    assert_eq!(
        ledger.waiting_reason(&id("model")).as_deref(),
        Some("memory (2 GiB needed, 1 GiB free)")
    );
}

#[test]
fn a_tla_job_that_fits_memory_starts_while_the_container_waits() {
    // The model fits the remaining memory and starts; the container needs general CPUs.
    let mut ledger = lending_scene(1);
    assert_eq!(
        ledger.waiting_reason(&id("wide")).as_deref(),
        Some("the tests pool (4 of 4 CPUs admitted)")
    );
    assert_eq!(admitted_ids(&mut ledger), ids(&["model"]));
    assert_eq!(ledger.running().len(), 2);
}

#[test]
fn an_idle_tla_set_is_not_named_as_the_container_obstacle() {
    let ledger = lending_scene(1);
    assert_eq!(
        ledger.waiting_reason(&id("wide")).as_deref(),
        Some("the tests pool (4 of 4 CPUs admitted)")
    );
}

#[test]
fn a_waiting_reason_gives_fractional_memory_in_tenths_of_a_gib() {
    let mut ledger = Ledger::new(host("[0]", "[]", 4));
    start(&mut ledger, container("hog", 1, 3));
    let mut request = container("big", 1, 2);
    request.memory_mib = Some(2560);
    submit(&mut ledger, request);
    assert_eq!(
        ledger.waiting_reason(&id("big")).as_deref(),
        Some("memory (2.5 GiB needed, 1 GiB free)")
    );
}

#[test]
fn a_container_never_occupies_tla_cpus() {
    let mut ledger = ledger();
    let test = start(&mut ledger, container("test", 8, 1));
    assert!(test.borrowed.is_empty());
    let big = start(&mut ledger, tla("big", Size::Big));
    assert_eq!(big.cpus, [8, 9, 10, 11, 12, 13, 14, 15]);
}

#[test]
fn lending_never_interrupts_a_running_job() {
    let mut ledger = ledger();
    start(&mut ledger, container("test", 8, 1)); // holds only general CPUs
    let before = ledger.running().to_vec();
    submit(&mut ledger, tla("big", Size::Big));
    submit(&mut ledger, tla("small", Size::Small));
    ledger.admit_all();
    assert_eq!(ledger.running().first(), before.first());
}

// ---- memory --------------------------------------------------------------------------------

#[test]
fn a_job_waits_while_the_declared_limits_would_exceed_usable_memory() {
    let mut ledger = Ledger::new(host("[0,1,2,3,4,5,6,7]", "[]", 20));
    start(&mut ledger, container("a", 1, 12));
    submit(&mut ledger, container("b", 1, 12)); // CPUs are free, memory is not
    assert_eq!(ledger.admit_all(), []);
    assert!(ledger.finish(&id("a")));
    assert_eq!(admitted_ids(&mut ledger), ids(&["b"]));
}

#[test]
fn memory_may_be_filled_exactly() {
    let mut ledger = Ledger::new(host("[0,1,2,3]", "[]", 20));
    start(&mut ledger, container("a", 1, 12));
    start(&mut ledger, container("b", 1, 8));
    submit(&mut ledger, container("c", 1, 1));
    assert_eq!(ledger.admit_all(), []);
}

#[test]
fn a_tla_jobs_memory_comes_from_its_size_and_counts_too() {
    let mut ledger = Ledger::new(
        HostConfig::parse(
            "[cpus]\ngeneral = [0,1]\ntla = [8,9,10,11]\n[memory]\ntotal = \"61GiB\"\nreserve = \"1GiB\"\n\
             [sizes.small]\ncpus = 2\nmemory = \"40GiB\"\n",
        )
        .unwrap(),
    );
    start(&mut ledger, tla("one", Size::Small));
    submit(&mut ledger, tla("two", Size::Small)); // 80 GiB of 60: waits though 2 TLA CPUs are free
    assert_eq!(ledger.admit_all(), []);
}

// ---- reload --------------------------------------------------------------------------------

#[test]
fn a_reload_applies_to_the_jobs_admitted_afterwards() {
    let mut ledger = ledger();
    let medium = start(&mut ledger, tla("running", Size::Medium));
    submit(&mut ledger, tla("waiting", Size::Medium));
    // The new config makes medium 2 CPUs and moves the TLA-affined ids.
    ledger.reload(host("[0,1,2,3,4,5,6,7]", "[8,9,10,11,12,13,14,15]", 100));
    let doubled = HostConfig::parse(
        "[cpus]\ngeneral = [0,1,2,3,4,5,6,7]\ntla = [8,9,10,11,12,13,14,15]\n\
         [memory]\ntotal = \"101GiB\"\nreserve = \"1GiB\"\n\
         [sizes.medium]\ncpus = 2\nmemory = \"3GiB\"\n",
    )
    .unwrap();
    ledger.reload(doubled.clone());
    assert_eq!(ledger.config(), &doubled);
    // The running job keeps what it holds.
    assert_eq!(ledger.running(), [medium]);
    // The waiting one is admitted at the new size, onto the CPUs the running job does not hold.
    let waiting = start_waiting(&mut ledger);
    assert_eq!((waiting.cpus.len(), waiting.memory_mib), (2, 3 * 1024));
    assert_eq!(waiting.cpus, [12, 13]);
}

#[test]
fn a_reload_that_drops_a_cpu_a_job_holds_keeps_that_cpu_busy_until_it_ends() {
    let mut ledger = ledger();
    let held = start(&mut ledger, container("test", 8, 1));
    assert_eq!(held.tests_pool.unwrap().ids, [0, 1, 2, 3, 4, 5, 6, 7]);
    // Half the old CPUs leave general; the overlapping CPUs remain busy until the job ends.
    ledger.reload(host("[4,5,6,7,8,9,10,11]", "[12,13,14,15]", 100));
    submit(&mut ledger, container("next", 8, 1));
    assert_eq!(ledger.admit_all(), []);
    assert!(ledger.finish(&id("test")));
    let next = start_waiting(&mut ledger);
    assert_eq!(next.tests_pool.unwrap().ids, [4, 5, 6, 7, 8, 9, 10, 11]);
}

// ---- finishing and withdrawing -------------------------------------------------------------

#[test]
fn finishing_or_withdrawing_an_unknown_job_changes_nothing() {
    let mut ledger = ledger();
    start(&mut ledger, container("a", 8, 1));
    submit(&mut ledger, container("b", 8, 1));
    assert!(!ledger.finish(&id("b"))); // waiting, not running
    assert!(!ledger.withdraw(&id("a"))); // running, not waiting
    assert!(!ledger.finish(&id("nope")));
    assert!(!ledger.withdraw(&id("nope")));
    assert_eq!(ledger.running().len(), 1);
    assert_eq!(ledger.waiting_ids(), ids(&["b"]));
}

#[test]
fn a_withdrawn_job_is_never_admitted() {
    let mut ledger = ledger();
    submit(&mut ledger, container("a", 4, 1));
    assert!(ledger.withdraw(&id("a")));
    assert_eq!(ledger.admit_all(), []);
}

#[test]
fn admit_next_admits_one_job_at_a_time() {
    let mut ledger = ledger();
    submit(&mut ledger, container("a", 2, 1));
    submit(&mut ledger, container("b", 2, 1));
    assert_eq!(ledger.admit_next().unwrap().id, id("a"));
    assert_eq!(ledger.admit_next().unwrap().id, id("b"));
    assert!(ledger.admit_next().is_none());
}

// ---- the invariants, over many short jobs ---------------------------------------------------

/// A small deterministic generator, so the run is the same every time.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }
}

fn assert_invariants(ledger: &Ledger) {
    let config = ledger.config();
    let known: Vec<CpuId> = config
        .home(Side::Tla)
        .iter()
        .chain(config.home(Side::General))
        .copied()
        .collect();
    let mut held: Vec<CpuId> = Vec::new();
    let mut pool_cpus = 0;
    for job in ledger.running() {
        if let Some(share) = &job.tests_pool {
            assert_eq!(share.ids, config.home(Side::General));
            assert!(job.cpus.is_empty() && job.borrowed.is_empty());
            pool_cpus += share.cpus as usize;
        } else {
            assert!(!job.cpus.is_empty(), "{} holds no CPU", job.id);
        }
        for cpu in &job.cpus {
            assert!(
                known.contains(cpu),
                "{} holds CPU {cpu}, not in the host",
                job.id
            );
            assert!(!held.contains(cpu), "CPU {cpu} is held by two jobs");
            held.push(*cpu);
        }
        assert!(job.borrowed.iter().all(|cpu| job.cpus.contains(cpu)));
    }
    assert!(pool_cpus <= config.home(Side::General).len());
    let memory: u64 = ledger.running().iter().map(|job| job.memory_mib).sum();
    assert!(
        memory <= config.usable_memory_mib(),
        "{memory} MiB admitted, only {} usable",
        config.usable_memory_mib()
    );
}

#[test]
fn many_short_jobs_respect_cpu_and_memory_grants() {
    let config = host("[0,1,2,3,4,5,6,7]", "[8,9,10,11,12,13,14,15]", 24);
    let mut ledger = Ledger::new(config);
    let mut rng = Lcg(7);
    let mut admitted_total = 0;
    for n in 0..2000 {
        match rng.next(3) {
            0 => {
                let request = match rng.next(4) {
                    0 => tla(&format!("j{n}"), Size::Small),
                    1 => tla(&format!("j{n}"), Size::Medium),
                    2 => tla(&format!("j{n}"), Size::Big),
                    _ => container(
                        &format!("j{n}"),
                        u32::try_from(1 + rng.next(8)).unwrap(),
                        1 + rng.next(10),
                    ),
                };
                let request = with_priority(request, i32::try_from(rng.next(3)).unwrap());
                ledger.submit(request).unwrap();
            }
            1 => {
                let running = ledger.running();
                if !running.is_empty() {
                    let at = usize::try_from(rng.next(running.len() as u64)).unwrap();
                    let victim = running[at].id.clone();
                    assert!(ledger.finish(&victim));
                }
            }
            _ => {
                let waiting = ledger.waiting_ids();
                if !waiting.is_empty() && rng.next(4) == 0 {
                    let at = usize::try_from(rng.next(waiting.len() as u64)).unwrap();
                    assert!(ledger.withdraw(&waiting[at]));
                }
            }
        }
        admitted_total += ledger.admit_all().len();
        assert_invariants(&ledger);
    }
    assert!(
        admitted_total > 200,
        "only {admitted_total} jobs ran: the run proves too little"
    );
}

#[test]
fn memory_limits_that_would_overflow_when_added_are_not_admitted_together() {
    // The largest host memory the parser accepts, and two jobs of 2^63 MiB each: each fits alone, but
    // their sum is more than a u64 holds.
    let config = HostConfig::parse(
        "[cpus]\ngeneral = [0,1]\ntla = []\n[memory]\ntotal = \"18446744073709551615MiB\"\nreserve = \"0MiB\"\n",
    )
    .unwrap();
    let mut ledger = Ledger::new(config);
    for name in ["a", "b"] {
        let mut request = container(name, 1, 1);
        request.memory_mib = Some(1 << 63);
        submit(&mut ledger, request);
    }
    assert_eq!(admitted_ids(&mut ledger), ids(&["a"]));
}

#[test]
fn a_reload_that_shrinks_usable_memory_below_what_runs_admits_nothing_more() {
    let mut ledger = ledger();
    start(&mut ledger, container("big", 1, 90));
    ledger.reload(host("[0,1,2,3,4,5,6,7]", "[8,9,10,11,12,13,14,15]", 50));
    submit(&mut ledger, container("next", 1, 1));
    assert_eq!(ledger.admit_all(), []);
}
#[test]
fn selective_admission_leaves_unimplemented_kinds_queued() {
    let mut ledger = Ledger::new(host("[0,1,2,3]", "[4,5,6,7]", 40));
    ledger
        .submit(JobRequest {
            id: JobId::new("model"),
            kind: JobKind::Tla,
            priority: Some(200),
            cpus: None,
            memory_mib: None,
            size: Some(Size::Small),
        })
        .unwrap();
    ledger
        .submit(JobRequest {
            id: JobId::new("test"),
            kind: JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(1),
            size: None,
        })
        .unwrap();
    assert_eq!(
        ledger
            .admit_matching(|id| id.to_string() == "test")
            .unwrap()
            .id,
        JobId::new("test")
    );
    assert!(ledger.admit_matching(|_| false).is_none());
    assert_eq!(ledger.waiting_ids(), [JobId::new("model")]);
    assert_eq!(ledger.admit_next().unwrap().id, JobId::new("model"));
}
#[test]
fn priority_changes_preserve_equal_priority_fifo_and_refuse_nonwaiting_jobs() {
    let mut ledger = ledger();
    ledger
        .submit(with_priority(container("first", 1, 1), 10))
        .unwrap();
    ledger
        .submit(with_priority(container("second", 1, 1), 10))
        .unwrap();
    assert!(ledger.reprioritize(&JobId::new("second"), 20));
    assert_eq!(
        ledger.waiting_ids(),
        [JobId::new("second"), JobId::new("first")]
    );
    assert!(ledger.reprioritize(&JobId::new("second"), 10));
    assert_eq!(
        ledger.waiting_ids(),
        [JobId::new("first"), JobId::new("second")]
    );
    ledger.admit_all();
    assert!(!ledger.reprioritize(&JobId::new("first"), 99));
    assert!(!ledger.reprioritize(&JobId::new("missing"), 99));
}

#[test]
fn waiting_reasons_name_memory_cpus_and_admission() {
    let mut ledger = Ledger::new(host("[0,1]", "[]", 2));
    ledger.submit(container("running", 1, 1)).unwrap();
    ledger.admit_all();
    ledger.submit(container("memory", 1, 2)).unwrap();
    ledger.submit(container("cpus", 2, 1)).unwrap();
    ledger.submit(container("ready", 1, 1)).unwrap();
    assert_eq!(
        ledger.waiting_reason(&id("memory")).as_deref(),
        Some("memory (2 GiB needed, 1 GiB free)")
    );
    assert_eq!(
        ledger.waiting_reason(&id("cpus")).as_deref(),
        Some("the tests pool (1 of 2 CPUs admitted)")
    );
    assert_eq!(
        ledger.waiting_reason(&id("ready")).as_deref(),
        Some("earlier queued job")
    );
    ledger.withdraw(&id("memory"));
    ledger.withdraw(&id("cpus"));
    assert_eq!(
        ledger.waiting_reason(&id("ready")).as_deref(),
        Some("admission")
    );
    assert_eq!(ledger.waiting_reason(&id("missing")), None);
}

#[test]
fn freeze_frees_the_cpus_but_keeps_the_memory() {
    // 8 general CPUs and 4 GiB of usable memory: the job holds all of it.
    let mut state = Ledger::new(host("[0,1,2,3,4,5,6,7]", "[8,9,10,11,12,13,14,15]", 4));
    let job = start(&mut state, container("frozen", 8, 3));
    assert!(state.freeze(&id("frozen")));
    assert!(state.is_frozen(&id("frozen")));
    assert_eq!(state.running(), []);
    assert_eq!(state.held_memory_mib(), 3 * 1024);
    assert_eq!(state.frozen().next(), Some(&job));
    // Its CPUs are free at once: another job takes them, but not the memory the frozen job keeps.
    submit(&mut state, container("other", 8, 2));
    assert_eq!(
        state.waiting_reason(&id("other")).as_deref(),
        Some("memory (2 GiB needed, 1 GiB free)")
    );
    submit(&mut state, container("small", 4, 1));
    assert_eq!(admitted_ids(&mut state), ids(&["small"]));
    assert!(!state.freeze(&id("small-unknown")));
    // Ending a frozen job gives its memory back.
    assert!(state.finish(&id("frozen")));
    assert!(!state.is_frozen(&id("frozen")));
    assert_eq!(state.held_memory_mib(), 1024);
    submit(&mut state, container("frozen", 1, 1));
}

#[test]
fn unfreeze_waits_for_free_cpus() {
    let mut state = ledger();
    let frozen = start(&mut state, container("frozen", 8, 1));
    assert!(state.freeze(&id("frozen")));
    let squatter = start(&mut state, container("squatter", 8, 1));
    assert_eq!(squatter.cpus, frozen.cpus);
    assert!(state.unfreeze(&id("frozen")));
    // Its CPU ids are taken: it stays frozen, however often it is asked.
    assert_eq!(state.thaw_ready(), Vec::<JobId>::new());
    assert!(state.is_frozen(&id("frozen")));
    state.finish(&id("squatter"));
    assert_eq!(state.thaw_ready(), ids(&["frozen"]));
    assert!(!state.is_frozen(&id("frozen")));
    assert_eq!(state.running(), [frozen]);
    assert!(
        !state.unfreeze(&id("frozen")),
        "a running job is not frozen"
    );
}

#[test]
fn a_frozen_job_that_was_not_asked_to_run_stays_frozen() {
    let mut state = ledger();
    start(&mut state, container("frozen", 2, 1));
    state.freeze(&id("frozen"));
    assert_eq!(state.thaw_ready(), Vec::<JobId>::new());
    assert!(state.is_frozen(&id("frozen")));
}

#[test]
fn two_frozen_jobs_on_the_same_cpus_do_not_both_come_back() {
    let mut state = ledger();
    let first = start(&mut state, container("first", 8, 1));
    state.freeze(&id("first"));
    let second = start(&mut state, container("second", 8, 1));
    assert_eq!(first.cpus, second.cpus);
    state.freeze(&id("second"));
    state.unfreeze(&id("first"));
    state.unfreeze(&id("second"));
    assert_eq!(state.thaw_ready(), ids(&["first"]));
    assert!(state.is_frozen(&id("second")));
}

#[test]
fn a_held_job_is_skipped_by_admission_until_released() {
    let mut state = ledger();
    submit(&mut state, with_priority(container("held", 2, 1), 500));
    submit(&mut state, container("behind", 2, 1));
    assert!(state.hold(&id("held")));
    assert_eq!(admitted_ids(&mut state), ids(&["behind"]));
    assert_eq!(state.waiting_ids(), ids(&["held"]), "it stays queued");
    assert!(state.admit_next().is_none());
    assert!(state.release(&id("held")));
    assert_eq!(admitted_ids(&mut state), ids(&["held"]));
    assert!(!state.hold(&id("held")), "an admitted job cannot be held");
    assert!(!state.release(&id("unknown")));
}

fn queue_hold(reason: &str) -> QueueHold {
    QueueHold {
        since_ms: 5,
        reason: reason.into(),
    }
}

#[test]
fn a_held_queue_admits_nothing_keeps_order_and_leaves_running_jobs_alone() {
    let mut state = ledger();
    let running = start(&mut state, container("running", 2, 1));
    submit(&mut state, container("first", 2, 1));
    state.hold_queue(queue_hold("deploy"));
    submit(&mut state, with_priority(container("urgent", 2, 1), 500));
    submit(&mut state, container("last", 2, 1));
    assert!(state.admit_next().is_none());
    assert_eq!(state.admit_all(), []);
    assert_eq!(
        state.waiting_ids(),
        ids(&["urgent", "first", "last"]),
        "a job submitted while held is queued in its place"
    );
    assert_eq!(state.running(), [running]);
    assert_eq!(state.queue_hold(), Some(&queue_hold("deploy")));
    // The hold is part of the stored state.
    let stored: Ledger = serde_norway::from_str(&serde_norway::to_string(&state).unwrap()).unwrap();
    assert_eq!(stored.queue_hold(), Some(&queue_hold("deploy")));

    assert_eq!(state.release_queue(), Some(queue_hold("deploy")));
    assert_eq!(state.release_queue(), None, "a second release is harmless");
    assert_eq!(admitted_ids(&mut state), ids(&["urgent", "first", "last"]));
}

#[test]
fn a_held_queue_is_the_first_thing_a_waiting_job_waits_for() {
    let mut state = ledger();
    start(&mut state, container("running", 2, 60));
    // This one also lacks memory, and "queue held" must not be hidden by it.
    submit(&mut state, container("huge", 2, 60));
    submit(&mut state, container("small", 5, 1));
    assert!(state
        .waiting_reason(&id("huge"))
        .unwrap()
        .starts_with("memory"));
    state.hold_queue(queue_hold("deploy"));
    for name in ["huge", "small"] {
        assert_eq!(
            state.waiting_reason(&id(name)).as_deref(),
            Some("queue held")
        );
    }
    assert_eq!(state.waiting_reason(&id("running")), None);
    state.release_queue();
    assert_ne!(
        state.waiting_reason(&id("small")).as_deref(),
        Some("queue held")
    );
}

#[test]
fn a_held_queue_still_lets_a_frozen_job_run_again() {
    let mut state = ledger();
    let frozen = start(&mut state, container("frozen", 2, 1));
    state.freeze(&frozen.id);
    state.hold_queue(queue_hold(""));
    state.unfreeze(&frozen.id);
    assert_eq!(state.thaw_ready(), ids(&["frozen"]));
    assert_eq!(state.running().len(), 1);
}

#[test]
fn a_held_tla_job_does_not_stop_a_container_using_general_cpus() {
    let mut state = ledger();
    submit(&mut state, tla("held", Size::Small));
    state.hold(&id("held"));
    let job = start(&mut state, container("wide", 8, 1));
    assert_eq!(job.tests_pool.unwrap().ids, (0..8).collect::<Vec<_>>());
}

#[test]
fn freezing_again_cancels_an_unfreeze_that_is_waiting_for_cpus() {
    let mut state = ledger();
    start(&mut state, container("frozen", 8, 1));
    state.freeze(&id("frozen"));
    let squatter = start(&mut state, container("squatter", 8, 1));
    state.unfreeze(&id("frozen"));
    assert!(state.freeze(&id("frozen")), "the last word is freeze");
    state.finish(&squatter.id);
    assert_eq!(state.thaw_ready(), Vec::<JobId>::new());
    assert!(state.is_frozen(&id("frozen")));
}

/// A fake filesystem of 100 GiB with `free_gib` free; the default floor there is 50 GiB.
fn filesystem(free_gib: u64) -> crate::DiskSpace {
    crate::DiskSpace {
        filesystem: "fake".into(),
        free_bytes: free_gib << 30,
        total_bytes: 100 << 30,
    }
}

#[test]
fn a_short_filesystem_admits_nothing_and_a_freed_one_admits_again() {
    let mut state = ledger();
    state.submit(container("first", 1, 1)).unwrap();
    state.observe_disk(vec![filesystem(80), filesystem(49)]);
    assert_eq!(
        state.disk_short().map(|space| space.free_bytes),
        Some(49 << 30)
    );
    assert_eq!(state.admit_next(), None);
    assert_eq!(
        state.waiting_reason(&id("first")).as_deref(),
        Some("disk space")
    );
    state.observe_disk(vec![filesystem(50)]);
    assert!(state.disk_short().is_none());
    assert_eq!(state.admit_next().map(|a| a.id), Some(id("first")));
}

#[test]
fn a_filesystem_that_was_never_measured_does_not_stop_admission() {
    let mut state = ledger();
    state.submit(container("first", 1, 1)).unwrap();
    assert_eq!(state.disk().len(), 0);
    assert!(state.admit_next().is_some());
}

#[test]
fn a_short_filesystem_leaves_the_running_jobs_alone() {
    let mut state = ledger();
    start(&mut state, container("running", 1, 1));
    state.observe_disk(vec![filesystem(1)]);
    assert_eq!(state.running().len(), 1);
    assert!(state.finish(&id("running")));
}

const CAP: &str = "[container]\nmemory_cap = \"8GiB\"\n";

fn capped_ledger(extra: &str) -> Ledger {
    Ledger::new(host_with(
        "[0,1,2,3,4,5,6,7]",
        "[8,9,10,11,12,13,14,15]",
        100,
        extra,
    ))
}

#[test]
fn a_container_job_above_the_cap_is_admitted_with_the_cap_as_its_memory() {
    let mut state = capped_ledger(CAP);
    let admission = start(&mut state, container("cover", 2, 22));
    assert_eq!(admission.memory_mib, 8 * 1024);
    assert_eq!(state.held_memory_mib(), 8 * 1024);
}

#[test]
fn a_container_job_within_the_cap_or_on_a_host_without_one_keeps_its_memory() {
    let mut state = capped_ledger(CAP);
    assert_eq!(start(&mut state, container("small", 1, 4)).memory_mib, 4096);
    let mut state = capped_ledger("");
    assert_eq!(
        start(&mut state, container("big", 1, 22)).memory_mib,
        22 * 1024
    );
}

fn cap_test_host(exclusive: bool, usable: u64) -> HostConfig {
    let prefix = if exclusive {
        "exclusive_container_memory_cap_mib=65536\n"
    } else {
        ""
    };
    host_with_prefix(
        "[0,1]",
        "[8,9,10,11]",
        usable,
        prefix,
        &format!("{CAP}may_borrow_tla=true\nborrow_tla_max_cpus=4\n"),
    )
}

#[test]
fn container_memory_cap_follows_the_cpu_grant() {
    for explicit in [false, true] {
        let exclusive = if explicit { 64 } else { 8 };
        for extra in [0, 32] {
            let mut state = Ledger::new(cap_test_host(explicit, 100));
            let pool = start(&mut state, container("pool", 2, 8 + extra));
            let borrowed = start(&mut state, container("borrowed", 2, exclusive + extra));
            assert!(pool.tests_pool.is_some());
            assert_eq!(pool.memory_mib, mib(8));
            assert_eq!(borrowed.borrowed, vec![8, 9]);
            assert_eq!(borrowed.memory_mib, mib(exclusive));
        }
    }
}

#[test]
fn tmpfs_does_not_count_against_the_pool_memory_cap() {
    let general = (0..16).collect::<Vec<_>>();
    let mut config = host_with(&format!("{general:?}"), "[16,17]", 20, CAP);
    config.admit_by_load.enabled = true;
    let mut state = Ledger::new(config);
    let refusal = state
        .submit_with_tmpfs(container("over", 8, 9), "gate", 2624)
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("above the pool cap 8192 MiB") && refusal.contains("11840 MiB"),
        "{refusal}"
    );

    state.observe_cpu_loads((0..18).map(|cpu| (cpu, [0.0; 2])).collect(), 1_000);
    state
        .submit_with_tmpfs(container("head", 8, 8), "gate", 2624)
        .unwrap();
    let admitted = state.admit_next().unwrap();
    assert!(admitted.tests_pool.is_some());
    assert_eq!(admitted.memory_mib, 10816);
    assert_eq!(state.held_memory_mib(), 10816);
    state
        .submit_with_tmpfs(container("waiting", 8, 8), "gate", 2624)
        .unwrap();
    assert!(state.admit_next().is_none());
    assert!(state
        .waiting_reason(&id("waiting"))
        .unwrap()
        .contains("10816 MiB"));
    let numbers = state.waiting_numbers(&id("waiting"), &[]).unwrap();
    assert_eq!(numbers.needs_memory_mib, 10816);
    assert_eq!(numbers.free_memory_mib, mib(20) - 10816);
}

#[test]
fn tmpfs_does_not_count_against_the_exclusive_memory_cap() {
    let mut state = Ledger::new(cap_test_host(false, 100));
    start(&mut state, container("pool", 2, 8));
    state
        .submit_with_tmpfs(container("loan", 2, 8), "gate", 2624)
        .unwrap();
    let admitted = state.admit_next().unwrap();
    assert_eq!(admitted.borrowed, vec![8, 9]);
    assert_eq!(admitted.memory_mib, 10816);
}

#[test]
fn tmpfs_may_use_an_exclusive_grant_when_the_pool_cap_is_too_low() {
    let mut state = Ledger::new(cap_test_host(true, 100));
    state
        .submit_with_tmpfs(container("tmpfs", 2, 9), "gate", mib(3))
        .unwrap();
    assert!(state.preview_container_cap(&id("tmpfs"), mib(9)).is_none());
    let grant = state.admit_next().unwrap();
    assert!(grant.tests_pool.is_none());
    assert_eq!(grant.memory_mib, mib(12));

    state
        .submit_with_tmpfs(container("queued", 4, 9), "gate", mib(3))
        .unwrap();
    state.reload(cap_test_host(false, 100));
    assert!(state.admit_next().is_none());
    assert!(state
        .waiting_reason(&id("queued"))
        .unwrap()
        .contains("above the exclusive cap 8192 MiB"));
    assert_eq!(
        state.held_memory_mib(),
        mib(12),
        "a reload does not change an admitted quota"
    );
}

#[test]
fn tmpfs_pool_cap_explains_wait_for_an_exclusive_grant() {
    let mut state = Ledger::new(cap_test_host(true, 100));
    start(&mut state, container("pool", 2, 1));
    let loan = start(&mut state, container("loan", 4, 1));
    assert!(state.finish(&id("pool")));
    state
        .submit_with_tmpfs(container("waiting", 2, 9), "gate", 2624)
        .unwrap();
    assert!(state.admit_next().is_none());
    let reason = "11840 MiB (9216 MiB + 2624 MiB tmpfs) above the pool cap 8192 MiB";
    assert!(state
        .waiting_reason(&id("waiting"))
        .unwrap()
        .contains(reason));
    assert!(crate::waiting_sentence(
        &state
            .waiting_numbers_with_estimate(&id("waiting"), &[], &[])
            .unwrap()
    )
    .contains(reason));
    assert!(state.finish(&loan.id));
    assert_eq!(state.admit_next().unwrap().borrowed, vec![8, 9]);
}

#[test]
fn tmpfs_wait_uses_exclusive_memory_when_the_pool_cap_blocks() {
    let mut config = host_with_prefix(
        "[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]",
        "[16,17,18,19,20,21,22,23]",
        24,
        "exclusive_container_memory_cap_mib=65536\n",
        &format!("{CAP}may_borrow_tla=true\nborrow_tla_max_cpus=8\n"),
    );
    config.admit_by_history.memory = true;
    let mut state = Ledger::new(config);
    for name in ["pool-a", "pool-b"] {
        let held = start(&mut state, container(name, 2, 8));
        assert!(held.tests_pool.is_some());
        state.observe_counted_memory(&held.id, mib(1));
    }
    let waiting = id("waiting");
    state
        .submit_with_tmpfs(container("waiting", 8, 9), "gate", 2624)
        .unwrap();
    assert!(state.admit_next().is_none());
    let reason =
        "memory (11840 MiB (9216 MiB + 2624 MiB tmpfs) needed, 8192 MiB free of 24576 MiB)";
    assert_eq!(state.waiting_reason(&waiting).as_deref(), Some(reason));
    let numbers = state
        .waiting_numbers_with_estimate(&waiting, &[], &[])
        .unwrap();
    assert!(numbers.waits_for_memory && !numbers.waits_for_cpus);
    assert_eq!(numbers.free_memory_mib, 8192);
    assert!(numbers.counted_memory.is_none());
    assert!(crate::waiting_sentence(&numbers).contains(reason));
}

#[test]
fn tmpfs_cap_check_preserves_an_ordinary_cpu_or_memory_refusal() {
    let mut state = Ledger::new(cap_test_host(true, 32));
    let error = state
        .submit_with_tmpfs(container("tmpfs", 20, 24), "gate", mib(10))
        .unwrap_err();
    assert!(
        matches!(error, SubmitError::NeverFits { field: "cpus", .. }),
        "{error}"
    );
    let error = state
        .submit_with_tmpfs(container("tmpfs", 4, 24), "gate", mib(10))
        .unwrap_err();
    assert!(
        error.to_string().contains(
            "34816 MiB (24576 MiB + 10240 MiB tmpfs) above the host memory cap 32768 MiB"
        ),
        "{error}"
    );
}

#[test]
fn exclusive_container_memory_waits_for_the_full_quota() {
    let mut state = Ledger::new(cap_test_host(true, 64));
    let holder = start(&mut state, container("holder", 2, 8));
    submit(&mut state, container("checker", 4, 96));
    let checker = id("checker");
    assert!(state.admit_next().is_none());
    assert!(state
        .waiting_reason(&checker)
        .unwrap()
        .contains("64 GiB needed, 56 GiB free"));
    let numbers = state.waiting_numbers(&checker, &[]).unwrap();
    assert_eq!(numbers.needs_memory_mib, mib(64));
    assert!(numbers.waits_for_memory && !numbers.waits_for_cpus);
    state.finish(&holder.id);
    assert_eq!(state.admit_next().unwrap().memory_mib, mib(64));
}

#[test]
fn exclusive_container_memory_cannot_exceed_usable_memory() {
    let mut state = Ledger::new(cap_test_host(true, 32));
    assert!(matches!(
        state.submit(container("checker", 4, 96)),
        Err(SubmitError::NeverFits {
            field: "memory",
            ..
        })
    ));
    assert_eq!(
        start(&mut state, container("test", 2, 96)).memory_mib,
        mib(8)
    );
}

#[test]
fn container_memory_fit_requires_a_whole_core_loan() {
    let config = HostConfig::parse("exclusive_container_memory_cap_mib=8192\n[cpus]\ngeneral=[0,1]\ntla=[8,9]\ntopology=[{id=0,kind='efficiency',core_id=0,siblings=[0]},{id=1,kind='efficiency',core_id=1,siblings=[1]},{id=8,kind='performance',core_id=8,siblings=[8,9]},{id=9,kind='performance',core_id=8,siblings=[8,9]}]\n[memory]\ntotal='33GiB'\nreserve='1GiB'\n[container]\nmemory_cap='64GiB'\nmay_borrow_tla=true\nborrow_tla_max_cpus=1").unwrap();
    let topology = config.cpu_topology(None);
    let mut state = Ledger::new(config);
    state.observe_topology(topology);
    assert!(matches!(
        state.submit(container("checker", 1, 64)),
        Err(SubmitError::NeverFits {
            field: "memory",
            ..
        })
    ));
    let mut config = state.config().clone();
    config.borrow_tla_max_cpus = 2;
    state.reload(config);
    assert_eq!(
        start(&mut state, container("checker", 1, 64)).borrowed,
        vec![8, 9]
    );
}

#[test]
fn container_memory_wait_can_be_either_pool_cpus_or_exclusive_memory() {
    let mut state = Ledger::new(cap_test_host(true, 68));
    let holder = start(&mut state, container("holder", 2, 8));
    let checker = id("checker");
    submit(&mut state, container("checker", 2, 96));
    let numbers = state.waiting_numbers(&checker, &[]).unwrap();
    assert!(crate::waiting_sentence(&numbers).contains("tests pool CPUs or exclusive memory"));
    assert!(state
        .waiting_reason(&checker)
        .unwrap()
        .contains("tests pool CPUs or exclusive memory"));
    let preview = state
        .preview_container_cap(&checker, mib(96))
        .unwrap()
        .to_string();
    assert!(preview.contains("8 GiB (container cap)"), "{preview}");
    assert!(preview.contains("64 GiB (exclusive-CPU cap)"), "{preview}");
    assert!(state.admit_next().is_none());
    state.finish(&holder.id);
    assert_eq!(state.admit_next().unwrap().memory_mib, mib(8));
}

#[test]
fn lent_pool_keeps_the_container_memory_cap() {
    let mut config = cap_test_host(true, 100);
    config.lend_tla_as_pool = true;
    let mut state = Ledger::new(config);
    start(&mut state, container("holder", 2, 8));
    let borrower = start(&mut state, container("borrower", 2, 96));
    assert!(borrower.tests_pool.unwrap().lent);
    assert_eq!(borrower.memory_mib, mib(8));
}

#[test]
fn the_cap_does_not_touch_a_sized_job() {
    let mut state = capped_ledger("[container]\nmemory_cap = \"512MiB\"\n");
    assert_eq!(
        start(&mut state, tla("model", Size::Small)).memory_mib,
        1024
    );
}

#[test]
fn a_job_the_host_could_never_fit_is_admitted_once_the_cap_brings_it_within_the_memory() {
    let mut state = capped_ledger(CAP);
    assert!(state.submit(container("huge", 1, 500)).is_ok());
    let mut state = capped_ledger("");
    assert!(state.submit(container("huge", 1, 500)).is_err());
}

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
        "[admit_by_load]\nenabled=true\nwarmup_secs=0\n",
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
        "[admit_by_load]\nenabled=true\nhold_pressure_pct=10\nresume_pressure_pct=5\nwarmup_secs=0\n",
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

#[test]
fn load_overbooking_checks_declared_cores_not_the_newcomers_profile() {
    let mut ledger = cover_pool(false);
    submit(&mut ledger, container("cover", 12, 1));
    // Observed ruex/cover CPU shape; the earlier clean attempts are synthetic.
    ledger.observe_load_demand([(id("cover"), (2_068, 9_772))].into());
    assert!(
        ledger.clone().admit_next().is_none(),
        "only the clean median fits"
    );
    let mut profile = vec![Some(2_068); 84];
    profile[83] = Some(11_506);
    ledger.observe_load_profile(
        id("cover"),
        "ruex/cover".into(),
        None,
        Some(profile.clone()),
        None,
    );
    assert!(
        ledger.clone().admit_next().is_none(),
        "a quiet startup does not reduce the declared demand"
    );
    profile[29] = Some(11_506);
    ledger.observe_load_profile(id("cover"), "ruex/cover".into(), None, Some(profile), None);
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
        "[admit_by_load]\nenabled=true\nhold_pressure_pct=10\nresume_pressure_pct=5\nwarmup_secs=0\n",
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
    ledger.observe_cpu_loads(loads(1.0, 1.0), 41_000);
    ledger.record_overbooking(41_000);
    assert_eq!(ledger.overbooking_totals(), (200, 1));
}

#[test]
fn load_overbooking_settling_uses_the_clock_after_candidate_checks() {
    let mut ledger = Ledger::new(host_with(
        "[0,1,2,3]",
        "[]",
        100,
        "[admit_by_load]\nenabled=true\nhold_pressure_pct=10\nresume_pressure_pct=5\nwarmup_secs=0\n",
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
                None,
                false,
                false,
                0,
                log_mib,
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
fn cpu_reservation_setting_round_trips_without_a_strict_nested_key() {
    let state = cpu_reservation_fixture("reserve_after_secs=124\n");
    let mut saved = serde_json::to_value(&state).unwrap();
    assert!(saved["config"]["admit_by_load"]
        .get("reserve_after_secs")
        .is_none());
    let restored: Ledger = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(restored.config().admit_by_load.reserve_after_secs, 124);
    saved["config"]
        .as_object_mut()
        .unwrap()
        .remove("saved_reserve_after_secs");
    let fallback_snapshot: Ledger = serde_json::from_value(saved).unwrap();
    assert_eq!(
        fallback_snapshot.config().admit_by_load.reserve_after_secs,
        600
    );
}

#[test]
fn idle_empty_pool_can_start_a_whole_pool_job() {
    let mut state = load_aware_lending();
    state.observe_cpu_loads(pool_readings(0.0, 0.0), 40_000);
    submit(&mut state, container("whole", 4, 1));
    assert!(!state.admit_next().unwrap().tests_pool.unwrap().lent);
    assert_eq!(state.overbooking_totals().1, 0);
}

fn load_aware_lending() -> Ledger {
    let mut config = host_with(
        "[0,1,2,3]",
        "[4,5,6,7,8,9,10,11]",
        100,
        "[admit_by_load]\nenabled=true\nwarmup_secs=0\n",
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

fn loads(avg10: f64, avg60: f64) -> crate::CpuLoads {
    (0..32).map(|cpu| (cpu, [avg10, avg60])).collect()
}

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

#[test]
fn profile_admission_checks_phases_and_switching() {
    let mut state = pooled("limit");
    let mut config = state.config().clone();
    config.admit_by_history.cpu = true;
    config.admit_by_history.cpu_profile = true;
    config.admit_by_history.cpu_profile_horizon_secs = 20;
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
        since_ms: 0,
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

/// 8 pool CPUs, 100 GiB usable, a small TLA size of 30 GiB, and `admit_by_history.memory` on.
fn memory_pooled() -> Ledger {
    Ledger::new(
        HostConfig::parse(
            "[cpus]\ngeneral=[0,1,2,3,4,5,6,7]\ntla=[8,9,10,11]\n\
             [memory]\ntotal='101GiB'\nreserve='1GiB'\n\
             [sizes.small]\ncpus=2\nmemory='30GiB'\n\
             [sizes.medium]\ncpus=4\nmemory='1GiB'\n\
             [sizes.big]\ncpus=8\nmemory='1GiB'\n\
             \
             [admit_by_history]\nmemory=true\n",
        )
        .unwrap(),
    )
}

fn mib(gib: u64) -> u64 {
    gib * 1024
}

#[test]
fn tmpfs_grants_are_not_discounted_by_history_while_waiting_or_running() {
    let mut state = memory_pooled();
    for (name, memory) in [("a", 50), ("b", 41)] {
        let job = container(name, 1, memory);
        state.submit_with_tmpfs(job, "gate", mib(5)).unwrap();
        state.observe_counted_memory(&id(name), mib(10));
        if name == "a" {
            assert_eq!(state.admit_next().unwrap().memory_mib, mib(55));
        }
    }
    assert!(state.admit_next().is_none(), "55 + 46 exceeds 100 GiB");
    assert!(state
        .waiting_reason(&id("b"))
        .unwrap()
        .contains("47104 MiB (41984 MiB + 5120 MiB tmpfs) counted"));
    assert!(state.finish(&id("a")));
    assert_eq!(state.admit_next().unwrap().memory_mib, mib(46));
}

#[test]
fn the_overrun_margin_follows_the_largest_gap_and_drops_when_that_job_ends() {
    let mut state = memory_pooled();
    start(&mut state, container("a", 1, 40));
    state.observe_counted_memory(&id("a"), mib(10)); // gap 30
    start(&mut state, container("b", 1, 30));
    state.observe_counted_memory(&id("b"), mib(20)); // gap 10
    submit(&mut state, container("c", 1, 45));
    state.observe_counted_memory(&id("c"), mib(41));
    // 30 counted + 41 + the largest gap, 30, is one GiB over the 100.
    assert!(state.admit_next().is_none());
    assert_eq!(
        state.waiting_reason(&id("c")).unwrap(),
        "memory (41 GiB counted plus 30 GiB overrun margin, 70 GiB free)"
    );
    let numbers = state.waiting_numbers(&id("c"), &[]).unwrap();
    assert!(numbers.waits_for_memory);
    assert_eq!(
        crate::waiting_sentence(&numbers),
        "#1 of 1, behind 0 jobs of higher priority; needs 41.0 GiB measured (45.0 declared) plus 30.0 GiB overrun margin; 70.0 GiB free of 100.0 GiB; memory held by 2 jobs"
    );
    // The job with the largest gap ends: the margin drops to the next largest.
    assert!(state.finish(&id("a")));
    assert_eq!(admitted_ids(&mut state), ids(&["c"]));
}

#[test]
fn the_overrun_margin_includes_the_gap_of_the_job_being_admitted() {
    let mut state = memory_pooled();
    start(&mut state, container("a", 1, 50));
    state.observe_counted_memory(&id("a"), mib(45)); // gap 5
    submit(&mut state, container("d", 1, 60));
    state.observe_counted_memory(&id("d"), mib(20)); // gap 40: 45 + 20 + 40 is 105
    assert!(state.admit_next().is_none());
    state.observe_counted_memory(&id("a"), mib(30)); // 30 + 20 + 40
    assert_eq!(admitted_ids(&mut state), ids(&["d"]));
}

#[test]
fn a_pool_job_without_memory_history_counts_as_declared() {
    let mut state = memory_pooled();
    start(&mut state, container("a", 1, 40));
    start(&mut state, container("b", 1, 30));
    submit(&mut state, container("c", 1, 31));
    assert!(state.admit_next().is_none(), "70 + 31 GiB declared");
    assert_eq!(
        crate::waiting_sentence(&state.waiting_numbers(&id("c"), &[]).unwrap()),
        "#1 of 1, behind 0 jobs of higher priority; needs 31.0 GiB declared plus 0.0 GiB overrun margin; 30.0 GiB free of 100.0 GiB; memory held by 2 jobs"
    );
    state.withdraw(&id("c"));
    submit(&mut state, container("d", 1, 30));
    assert_eq!(admitted_ids(&mut state), ids(&["d"]));
}

#[test]
fn counted_memory_is_capped_at_the_quota_and_ignored_when_the_switch_is_off() {
    let mut state = memory_pooled();
    start(&mut state, container("a", 1, 40));
    state.observe_counted_memory(&id("a"), mib(500));
    submit(&mut state, container("b", 1, 61));
    assert!(state.admit_next().is_none(), "a counts at its 40 GiB quota");
    state.withdraw(&id("b"));
    state.observe_counted_memory(&id("a"), mib(10));
    submit(&mut state, container("b", 1, 40));
    state.observe_counted_memory(&id("b"), mib(10));
    let mut config = state.config().clone();
    config.admit_by_history.memory = false;
    state.reload(config.clone());
    assert_eq!(admitted_ids(&mut state), ids(&["b"]), "80 GiB fit anyway");
    submit(&mut state, container("c", 1, 21));
    state.observe_counted_memory(&id("c"), mib(1));
    assert!(state.admit_next().is_none(), "off counts declarations");
    config.admit_by_history.memory = true;
    state.reload(config);
    assert_eq!(admitted_ids(&mut state), ids(&["c"]));
}

#[test]
fn tla_memory_stays_guaranteed() {
    let mut state = memory_pooled();
    start(&mut state, container("a", 1, 80));
    state.observe_counted_memory(&id("a"), mib(10));
    submit(&mut state, tla("model", Size::Small));
    assert!(state.admit_next().is_none(), "80 + 30 GiB at their quotas");
    assert_eq!(
        state.waiting_reason(&id("model")).unwrap(),
        "memory (30 GiB needed, 20 GiB free)"
    );
    assert!(!state.withdraw(&id("a")), "a runs, so it is not withdrawn");
}

#[test]
fn ended_memory_observations_do_not_survive_reuse() {
    let mut state = memory_pooled();
    start(&mut state, container("a", 1, 40));
    state.observe_counted_memory(&id("a"), mib(10));
    assert!(state.finish(&id("a")));
    start(&mut state, container("a", 1, 40));
    start(&mut state, container("e", 1, 30));
    state.observe_counted_memory(&id("e"), mib(10));
    submit(&mut state, container("b", 1, 40));
    state.observe_counted_memory(&id("b"), mib(31));
    // The old figure of 10 GiB would let b in: a counts 40 now, so 50 + 31 + 20 is 101.
    assert!(state.admit_next().is_none());
}

#[test]
fn a_pool_job_counts_a_running_tla_job_at_its_size_memory() {
    let mut state = memory_pooled();
    start(&mut state, tla("model", Size::Small));
    start(&mut state, container("a", 1, 40));
    state.observe_counted_memory(&id("a"), mib(10)); // gap 30
    submit(&mut state, container("b", 1, 20));
    state.observe_counted_memory(&id("b"), mib(20));
    // 30 (TLA) + 10 + 20 + 30 is 90.
    assert_eq!(admitted_ids(&mut state), ids(&["b"]));
    submit(&mut state, container("c", 1, 11));
    state.observe_counted_memory(&id("c"), mib(11));
    assert!(state.admit_next().is_none(), "90 + 11");
}

/// A host with idle TLA ids 8-11, a lent borrower on all of them, and a waiting model job that
/// needs two of them.
fn lent_with_waiting_model() -> Ledger {
    let mut config = host_with("[0,1]", "[8,9,10,11]", 10, "");
    config.lend_tla_as_pool = true;
    let mut state = Ledger::new(config);
    start(&mut state, container("general", 2, 1));
    start(&mut state, container("borrower", 2, 1));
    state.submit(tla("model", Size::Small)).unwrap();
    state
}

#[test]
fn next_reclaim_plans_for_the_first_model_the_lent_pool_blocks() {
    let mut state = lent_with_waiting_model();
    assert_eq!(state.reclaims(), 0);
    let plan = state.next_reclaim().unwrap();
    assert_eq!(plan.job, id("model"));
    assert_eq!(plan.borrowers, vec![id("borrower")]);
    assert_eq!(plan.lent_cpus, vec![10, 11]);
    assert!(state.apply_reclaim(&plan));
    assert_eq!(state.reclaims(), 1);
    assert!(state.next_reclaim().is_none());
    assert_eq!(state.reclaims(), 1);
}

#[test]
fn next_reclaim_is_none_without_a_blocked_model() {
    let mut state = lent_with_waiting_model();
    assert!(state.withdraw(&id("model")));
    assert!(state.next_reclaim().is_none());
    let mut state = Ledger::new(host("[0]", "[8,9]", 10));
    state.submit(tla("model", Size::Small)).unwrap();
    assert!(state.next_reclaim().is_none());
}

#[test]
fn a_reclaim_failure_is_the_waiting_reason_until_the_job_starts() {
    let mut state = lent_with_waiting_model();
    state.note_reclaim(&id("model"), Some("borrower: update failed".into()));
    assert_eq!(
        state.waiting_reason(&id("model")).as_deref(),
        Some("borrower: update failed")
    );
    state.note_reclaim(&id("model"), None);
    assert_ne!(
        state.waiting_reason(&id("model")).as_deref(),
        Some("borrower: update failed")
    );
    state.note_reclaim(&id("model"), Some("again".into()));
    let plan = state.next_reclaim().unwrap();
    assert!(state.apply_reclaim(&plan));
    assert_eq!(state.admit_next().unwrap().cpus, vec![8, 9]);
    assert!(state.waiting_reason(&id("model")).is_none());
}

#[test]
fn next_reclaim_follows_the_skip_ahead_order_of_admission() {
    // The earlier model waits for memory, which a reclaim cannot give it: the larger one behind
    // it must not reclaim and start ahead of it, as ordinary admission would not let it.
    let mut config = HostConfig::parse(
        "lend_tla_as_pool = true\n[cpus]\ngeneral = [0,1]\ntla = [8,9,10,11]\n\
         [memory]\ntotal = \"64GiB\"\nreserve = \"1GiB\"\n\
         [sizes.small]\ncpus = 2\nmemory = \"63GiB\"\n\
         [sizes.medium]\ncpus = 3\nmemory = \"1GiB\"\n\
         ",
    )
    .unwrap();
    config.lend_tla_as_pool = true;
    let mut state = Ledger::new(config);
    start(&mut state, container("general", 2, 1));
    start(&mut state, container("borrower", 2, 1));
    state.submit(tla("small", Size::Small)).unwrap();
    state.submit(tla("medium", Size::Medium)).unwrap();
    assert!(state.admit_next().is_none());
    assert!(state.reclaim_plan(&id("medium")).is_some());
    assert!(state.reclaim_plan(&id("small")).is_none());
    assert!(state.next_reclaim().is_none());
    // Without the blocked smaller job ahead of it, the larger one reclaims.
    assert!(state.withdraw(&id("small")));
    assert_eq!(state.next_reclaim().unwrap().job, id("medium"));
}

#[test]
fn next_reclaim_is_none_while_an_earlier_job_can_start_as_it_is() {
    let mut state = lent_with_waiting_model();
    state
        .submit(with_priority(container("early", 1, 1), 1000))
        .unwrap();
    // With a model job queued, the TLA lent pool does not accept new containers, so reclaim runs.
    assert!(state.reclaim_plan(&id("model")).is_some());
    assert_eq!(state.next_reclaim().unwrap().job, id("model"));
    let mut roomy = Ledger::new(host("[0,1]", "[8,9,10,11]", 100));
    roomy.submit(tla("fits", Size::Small)).unwrap();
    assert!(roomy.next_reclaim().is_none());
}

#[test]
fn a_job_queued_unlent_waits_for_the_tests_pool_while_tla_ids_are_idle() {
    let mut state = lent_with_waiting_model();
    state.withdraw(&id("model"));
    // The tests pool is full: an ordinary container job is lent TLA ids, an unlent one waits.
    let mut ordinary = state.clone();
    ordinary.submit(container("plain", 1, 1)).unwrap();
    assert!(ordinary.admit_next().unwrap().tests_pool.unwrap().lent);
    state.submit_ci(container("ci", 1, 1), Some("ci")).unwrap();
    assert!(state.admit_next().is_none());
    assert_eq!(
        state.waiting_reason(&id("ci")).as_deref(),
        Some(
            "tests pool: needs 1 CPUs (2 of 2 CPUs declared); lent pool: CI lending disabled; tests pool load unknown, lent pool load unknown, 4 free lent CPUs"
        )
    );
    // The mark survives a save and a restart, and a free tests pool admits the job.
    let stored: Ledger = serde_norway::from_str(&serde_norway::to_string(&state).unwrap()).unwrap();
    assert!(stored.clone().admit_next().is_none());
    let mut freed = stored;
    assert!(freed.finish(&id("general")));
    assert!(!freed.admit_next().unwrap().tests_pool.unwrap().lent);
}

#[test]
fn critical_policy_default_denies_and_filters_by_project_owner_and_repository() {
    let empty = crate::CriticalPolicy::default();
    assert!(!empty.allows("wrq", Some("sergey"), Some("sergey/wrq")));

    let config = HostConfig::parse(
        "
[cpus]
general = [0, 1]
tla = [2, 3]
[memory]
total = \"16GiB\"
reserve = \"2GiB\"
[critical]
projects = [\"wrq\"]
owners = [\"sergey\"]
repositories = [\"git.pve.local/sergey/wrq\"]
",
    )
    .unwrap();
    assert!(config
        .critical
        .allows("wrq", Some("sergey"), Some("git.pve.local/sergey/wrq")));
    assert!(!config
        .critical
        .allows("other", Some("sergey"), Some("git.pve.local/sergey/wrq")));
    assert!(!config
        .critical
        .allows("wrq", Some("bob"), Some("git.pve.local/sergey/wrq")));
    assert!(!config
        .critical
        .allows("wrq", Some("sergey"), Some("other/repo")));
    assert!(!config.critical.allows("wrq", None, None));
}

#[test]
fn critical_job_bypasses_priority_reservations_skip_ahead_and_lent_gate() {
    // 1. Critical ignores numeric priority and blocks smaller non-critical skip-ahead.
    let mut ledger = Ledger::new(host("[0,1,2,3]", "[4,5,6,7]", 100));
    ledger.submit(container("running", 2, 1)).unwrap();
    assert_eq!(ledger.admit_next().unwrap().id, id("running"));

    ledger
        .submit(with_priority(container("high-prio", 2, 1), 9999))
        .unwrap();
    ledger
        .submit(with_priority(container("small-skip", 1, 1), 500))
        .unwrap();
    ledger
        .submit(with_priority(container("crit", 4, 1), 1))
        .unwrap();
    ledger.mark_critical(&id("crit"));

    // While `crit` (4 CPUs) is blocked by `running` (2 CPUs), neither `high-prio` nor
    // `small-skip` may skip ahead of it.
    assert!(ledger.admit_next().is_none());

    // Once `running` finishes, `crit` runs before `high-prio` (9999).
    assert!(ledger.finish(&id("running")));
    assert_eq!(ledger.admit_next().unwrap().id, id("crit"));

    // 2. Critical container job can use the lent TLA pool even while a non-critical model waits,
    // and a blocked critical job prevents non-critical lent spillover while another critical job passes.
    let mut lent = lent_with_waiting_model();
    lent.submit(container("crit-big", 2, 1)).unwrap();
    lent.mark_critical(&id("crit-big"));
    assert_eq!(lent.admit_next().unwrap().id, id("crit-big"));

    let mut lent_blocked = lent_with_waiting_model();
    lent_blocked.withdraw(&id("model"));
    lent_blocked.submit(container("lent-hold", 1, 1)).unwrap();
    assert!(lent_blocked.admit_next().unwrap().tests_pool.unwrap().lent);
    // Tests pool is full (2/2), lent pool has 1/4 free. A blocked 2-CPU critical job stops
    // a 1-CPU non-critical job from spilling onto lent, while a 1-CPU critical job passes.
    lent_blocked.submit(container("crit-need2", 2, 1)).unwrap();
    lent_blocked.mark_critical(&id("crit-need2"));
    lent_blocked.submit(container("plain-1", 1, 1)).unwrap();
    assert!(lent_blocked.admit_next().is_none());
    lent_blocked.submit(container("crit-1", 1, 1)).unwrap();
    lent_blocked.mark_critical(&id("crit-1"));
    let admitted = lent_blocked.admit_next().unwrap();
    assert_eq!(admitted.id, id("crit-1"));
    assert!(admitted.tests_pool.unwrap().lent);

    // 3. Critical job ignores an active non-critical memory reservation.
    let mut mem_config = HostConfig::parse(
        "
[cpus]
general = [0, 1, 2, 3]
tla = [4, 5, 6, 7]
[memory]
total = \"12GiB\"
reserve = \"2GiB\"
[admission]
reserve_after = \"1m\"
reserve_max = \"2h\"
",
    )
    .unwrap();
    mem_config.lend_tla_as_pool = false;
    let mut mem_ledger = Ledger::new(mem_config);
    mem_ledger.submit(container("holder", 1, 6)).unwrap();
    assert_eq!(mem_ledger.admit_next().unwrap().id, id("holder"));
    mem_ledger.submit(container("aged", 2, 6)).unwrap();
    assert!(mem_ledger.admit_next().is_none());
    mem_ledger.refresh_reservation_ages(120_000, |_| None, |j| (j == &id("aged")).then_some(0));
    assert!(mem_ledger.memory_reservation_active(&id("aged")));
    mem_ledger.submit(container("crit-mem", 1, 2)).unwrap();
    mem_ledger.mark_critical(&id("crit-mem"));
    assert_eq!(mem_ledger.admit_next().unwrap().id, id("crit-mem"));
}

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
settle_secs = 30
warmup_secs = 0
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
settle_secs = 30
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
settle_secs = 10
warmup_secs = 120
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
settle_secs = 0
warmup_secs = 60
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

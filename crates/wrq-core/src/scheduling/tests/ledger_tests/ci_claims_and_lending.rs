// Ci claims and lending tests; included in the original test module.

// r[verify ci.claim-transfer]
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

// r[verify ci.claim-conflict]
// r[verify ci.claim-placement]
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

// r[verify ci.claim-placement]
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

// r[verify sched.freeze-accounting]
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

// r[verify sched.skip-ahead]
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

// r[verify sched.lent-pool]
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
    config.admit_by_history.cpu_profile_horizon = std::time::Duration::from_secs(10);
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

// r[verify sched.lent-pool]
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

// r[verify sched.lending-disable]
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

// r[verify sched.lend-reclaim]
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
        since: crate::UnixMillis::from_millis(0),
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

// Reclaim and critical tests; included in the original test module.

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
    assert!(state.apply_reclaim_at(&plan, u64::MAX));
    assert_eq!(
        serde_json::to_value(&state).unwrap()["tests_reclaimed_at"]["borrower"],
        u64::MAX
    );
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

// r[verify sched.reclaim-failure]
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

// r[verify sched.critical-policy]
#[test]
fn critical_policy_default_denies_and_filters_by_project_owner_and_repository() {
    let empty = crate::CriticalPolicy::default();
    assert!(!empty.allows("wrq", Some("alice"), Some("martynovs/wrq")));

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
owners = [\"alice\"]
repositories = [\"github.com/martynovs/wrq\"]
",
    )
    .unwrap();
    assert!(config
        .critical
        .allows("wrq", Some("alice"), Some("github.com/martynovs/wrq")));
    assert!(!config
        .critical
        .allows("other", Some("alice"), Some("github.com/martynovs/wrq")));
    assert!(!config
        .critical
        .allows("wrq", Some("bob"), Some("github.com/martynovs/wrq")));
    assert!(!config
        .critical
        .allows("wrq", Some("alice"), Some("other/repo")));
    assert!(!config.critical.allows("wrq", None, None));
}

// r[verify sched.critical-order]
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
fn reclaimed_freeze_order_compares_saved_and_recovered_numeric_times() {
    let mut saved = serde_json::to_value(ledger()).unwrap();
    saved["load_freeze_order"] = serde_json::json!({"early": 1, "late": 2});
    saved["pool_starts"] = serde_json::json!({"early": [100, false], "late": [300, false]});
    let mut restored: Ledger = serde_json::from_value(saved).unwrap();
    let reclaimed = [(id("middle"), Some(200)), (id("late"), Some(300))].into();

    assert!(restored.restore_reclaimed_load_freeze(&reclaimed));
    assert!(!restored.restore_reclaimed_load_freeze(&reclaimed));
    assert_eq!(
        serde_json::to_value(&restored).unwrap()["load_freeze_order"],
        serde_json::json!({"early": 1, "middle": 2, "late": 3})
    );
}

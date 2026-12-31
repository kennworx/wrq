// Counted memory tests; included in the original test module.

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

// r[verify sched.tmpfs-memory]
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

// r[verify sched.counted-memory]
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

// r[verify sched.counted-memory]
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

// r[verify sched.model-memory]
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

// r[verify sched.model-memory]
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

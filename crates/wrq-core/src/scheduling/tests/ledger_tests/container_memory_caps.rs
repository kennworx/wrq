// Container memory caps tests; included in the original test module.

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

// r[verify sched.memory-cap]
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

// r[verify sched.tmpfs-cap]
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

// r[verify sched.tmpfs-cap]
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

// r[verify sched.memory-cap]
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

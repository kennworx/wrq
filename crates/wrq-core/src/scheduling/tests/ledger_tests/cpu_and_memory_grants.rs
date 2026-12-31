// Cpu and memory grants tests; included in the original test module.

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

/// TLA ids 4-15, general ids 16-31 and 100 GiB usable.
fn example_ledger() -> Ledger {
    let tla = (4..16).collect::<Vec<CpuId>>();
    let general = (16..32).collect::<Vec<CpuId>>();
    Ledger::new(host(&format!("{general:?}"), &format!("{tla:?}"), 100))
}

// r[verify sched.pinning]
#[test]
fn a_tla_job_that_finds_no_run_of_its_size_takes_the_largest_runs_and_one_that_finds_it_takes_the_run(
) {
    // Jobs hold 4-5 (small), 6-9 (medium), 10-13 (medium) and 14-15 (small); then all but 6-9 end,
    // so 4-5 and 10-15 are free: no run of 8.
    let mut ledger = example_ledger();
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

// r[verify sched.admission]
#[test]
fn a_running_job_keeps_the_ids_it_has_while_others_start() {
    let mut ledger = example_ledger();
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

// r[verify sched.admission]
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

// r[verify sched.exclusive-loan]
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

// r[verify sched.memory-fit]
#[test]
fn a_job_waits_while_the_declared_limits_would_exceed_usable_memory() {
    let mut ledger = Ledger::new(host("[0,1,2,3,4,5,6,7]", "[]", 20));
    start(&mut ledger, container("a", 1, 12));
    submit(&mut ledger, container("b", 1, 12)); // CPUs are free, memory is not
    assert_eq!(ledger.admit_all(), []);
    assert!(ledger.finish(&id("a")));
    assert_eq!(admitted_ids(&mut ledger), ids(&["b"]));
}

// r[verify sched.memory-fit]
#[test]
fn memory_may_be_filled_exactly() {
    let mut ledger = Ledger::new(host("[0,1,2,3]", "[]", 20));
    start(&mut ledger, container("a", 1, 12));
    start(&mut ledger, container("b", 1, 8));
    submit(&mut ledger, container("c", 1, 1));
    assert_eq!(ledger.admit_all(), []);
}

// r[verify sched.memory-fit]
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

// r[verify sched.reload]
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

// r[verify sched.reload]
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

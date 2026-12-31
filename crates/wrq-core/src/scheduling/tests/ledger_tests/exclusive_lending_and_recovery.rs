// Exclusive lending and recovery tests; included in the original test module.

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

// r[verify sched.exclusive-loan]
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

// r[verify sched.exclusive-loan]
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
    ledger.confirm_pool_start(
        &name,
        ledger
            .cpu_loads
            .as_ref()
            .map_or(0, |(at, _)| at.as_millis()),
    );
    admitted.into_iter().next().unwrap()
}

fn ids(names: &[&str]) -> Vec<JobId> {
    names.iter().map(|name| id(name)).collect()
}

fn admitted_ids(ledger: &mut Ledger) -> Vec<JobId> {
    ledger.admit_all().into_iter().map(|a| a.id).collect()
}

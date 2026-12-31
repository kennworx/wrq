// Submission and priority tests; included in the original test module.

// r[verify jobs.tools-cap]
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

// r[verify sched.resource-request]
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

// r[verify sched.resource-request]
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

// r[verify sched.resource-request]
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

// r[verify sched.resource-request]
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

/// In the example host config, ids 0 to 3 are reserved, so no job gets one. The 16 general
/// ids are the tests pool, which admits 16 declared CPUs and pins no test; the 12 TLA-affined ids
/// may be lent exclusively to container jobs under the configured cap.
// r[verify sched.cpu-sets]
#[test]
fn the_host_example_gives_no_job_an_untouchable_id_and_refuses_more_than_it_lists() {
    let example = || {
        HostConfig::parse(include_str!(
            "../../../../../../examples/mgr-host/host.toml"
        ))
        .unwrap()
    };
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

// r[verify sched.capacity]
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

// r[verify sched.priority]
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

// r[verify sched.priority]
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

// r[verify sched.priority]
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

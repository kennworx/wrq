// Lifecycle and freeze tests; included in the original test module.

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

// r[verify sched.admission]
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
// r[verify sched.priority-change]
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

// r[verify sched.freeze-accounting]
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

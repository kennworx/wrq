// Placement and recovery tests; included in the original test module.

// r[verify sched.platforms]
#[test]
fn pool_platforms_match_mismatch_and_default() {
    let mut pool = Pool::new(
        vec![host("a", "linux/amd64"), host("b", "linux/arm64")],
        100,
    )
    .unwrap();
    let error = pool.submit(job("missing", 1)).unwrap_err().to_string();
    for field in ["platforms", "linux/amd64", "linux/arm64"] {
        assert!(error.contains(field), "{error}");
    }
    let mut declared = job("declared", 1);
    declared.platforms = Some(vec!["linux/arm64".into()]);
    pool.submit(declared).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
    let mut unknown = job("unknown", 1);
    unknown.platforms = Some(vec!["windows/amd64".into()]);
    let error = pool.submit(unknown).unwrap_err().to_string();
    assert!(error.contains("linux/amd64") && error.contains("linux/arm64"));
    let mut single = Pool::new(
        vec![host("a", "linux/amd64"), host("b", "linux/amd64")],
        100,
    )
    .unwrap();
    single.submit(job("default", 1)).unwrap();
    assert_eq!(single.admit_next(|_| true).unwrap().host, "a");
    let mut mismatch = job("mismatch", 1);
    mismatch.platforms = Some(vec!["linux/arm64".into()]);
    single.submit(mismatch).unwrap_err();
}

// r[verify sched.placement]
// r[verify sched.spread]
#[test]
fn pool_eligibility_load_capacity_and_host_pin() {
    let mut a = host("a", "linux/amd64");
    a.kinds = vec![JobKind::Tla];
    let mut pool = Pool::new(vec![a, host("b", "linux/amd64")], 100).unwrap();
    pool.submit(job("container", 1)).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
    pool.submit(job("too-large", 5)).unwrap_err();
    let mut tla = job("tla", 1);
    tla.request.kind = JobKind::Tla;
    tla.request.size = Some(crate::Size::Small);
    tla.pinned = Some("b".into());
    pool.submit(tla).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
    assert!(pool.finish(&JobId::new("tla")));
    assert!(!pool.finish(&JobId::new("absent")));

    let mut pool = Pool::new(
        vec![host("a", "linux/amd64"), host("b", "linux/amd64")],
        100,
    )
    .unwrap();
    pool.submit(job("first", 2)).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "a");
    pool.submit(job("second", 1)).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
    assert!(pool.hosts["a"].load() > pool.hosts["b"].load());
    assert!(pool.admit_next(|_| true).is_none());
}

#[test]
fn pool_waiting_reasons_are_host_specific_and_explain_capacity() {
    let mut a = host("a", "linux/amd64");
    let occupying = JobRequest {
        id: JobId::new("occupying"),
        kind: JobKind::Container,
        priority: None,
        cpus: Some(1),
        memory_mib: Some(7000),
        size: None,
    };
    a.ledger.submit(occupying.clone()).unwrap();
    a.ledger.admit_next().unwrap();
    let mut pool = Pool::new(vec![a, host("b", "linux/arm64")], 100).unwrap();
    let mut pinned = job("resume", 1);
    pinned.request.kind = JobKind::Tla;
    pinned.request.cpus = None;
    pinned.request.memory_mib = None;
    pinned.request.size = Some(crate::Size::Small);
    pinned.pinned = Some("a".into());
    pool.submit(pinned).unwrap();

    assert_eq!(
        pool.waiting_reason("a", &JobId::new("resume")),
        Some("memory (1 GiB needed, 0.1 GiB free)".into())
    );
    assert_eq!(
        pool.waiting_reason("b", &JobId::new("resume")),
        Some("pinned to a".into())
    );
}

// r[verify sched.placement]
#[test]
fn pool_waiting_reasons_name_unavailable_and_ineligible_hosts() {
    let id = JobId::new("queued");
    let mut kind_a = host("a", "linux/amd64");
    kind_a.kinds = vec![JobKind::Container];
    let mut kind_pool = Pool::new(vec![kind_a, host("b", "linux/arm64")], 100).unwrap();
    let mut tla = job("queued", 1);
    tla.request.kind = JobKind::Tla;
    tla.request.cpus = None;
    tla.request.memory_mib = None;
    tla.request.size = Some(crate::Size::Small);
    kind_pool.submit(tla).unwrap();
    assert_eq!(
        kind_pool.waiting_reason("a", &id),
        Some("kind not supported".into())
    );
    assert_eq!(kind_pool.waiting_reason("missing", &id), None);
    assert_eq!(kind_pool.waiting_reason("b", &JobId::new("missing")), None);

    let mut platform_pool = Pool::new(
        vec![host("a", "linux/amd64"), host("b", "linux/arm64")],
        100,
    )
    .unwrap();
    let mut arm = job("queued", 1);
    arm.platforms = Some(vec!["linux/arm64".into()]);
    platform_pool.submit(arm).unwrap();
    assert_eq!(
        platform_pool.waiting_reason("a", &id),
        Some("platform linux/amd64 not supported".into())
    );

    let mut offline = host("a", "linux/amd64");
    offline.available = false;
    let mut offline_pool = Pool::new(vec![offline, host("b", "linux/arm64")], 100).unwrap();
    let mut container = job("queued", 1);
    container.platforms = Some(vec!["linux/amd64".into(), "linux/arm64".into()]);
    offline_pool.submit(container).unwrap();
    assert_eq!(
        offline_pool.waiting_reason("a", &id),
        Some("runner unavailable".into())
    );

    let mut small = host("a", "linux/amd64");
    small.ledger.reload(
        HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[]\n[memory]\ntotal='8GiB'\nreserve='1GiB'")
            .unwrap(),
    );
    let mut capacity_pool = Pool::new(vec![small, host("b", "linux/arm64")], 100).unwrap();
    let mut too_many_cpus = job("queued", 2);
    too_many_cpus.platforms = Some(vec!["linux/amd64".into(), "linux/arm64".into()]);
    capacity_pool.submit(too_many_cpus).unwrap();
    assert_eq!(capacity_pool.waiting_reason("a", &id), Some("cpus".into()));

    let mut ready_pool = Pool::new(vec![host("a", "linux/amd64")], 100).unwrap();
    ready_pool.submit(job("queued", 1)).unwrap();
    assert_eq!(ready_pool.waiting_reason("a", &id), None);

    let mut ordered_pool = Pool::new(vec![host("a", "linux/amd64")], 100).unwrap();
    let mut first = job("first", 1);
    first.request.priority = Some(100);
    ordered_pool.submit(first).unwrap();
    ordered_pool.submit(job("queued", 1)).unwrap();
    assert_eq!(
        ordered_pool.waiting_reason("a", &id),
        Some("earlier queued job".into())
    );
}

// r[verify sched.volume-affinity]
#[test]
fn pool_volume_preference_respects_margin_and_unavailable_hosts() {
    let mut b = host("b", "linux/amd64");
    b.volumes.insert("project/worktree/cache".into());
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), b], 100).unwrap();
    let mut warm = job("warm", 1);
    warm.volumes.insert("project/worktree/cache".into());
    pool.submit(warm.clone()).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
    warm.request.id = JobId::new("cold");
    pool.submit(warm).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "a");
    pool.hosts.get_mut("a").unwrap().available = false;
    pool.submit(job("only-b", 1)).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
}

#[test]
fn pool_keeps_priority_fifo_skip_ahead_and_lending() {
    let mut larger = host("a", "linux/amd64");
    larger.ledger.reload(HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2,3,4,5]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'").unwrap());
    let mut pool = Pool::new(vec![larger], 100).unwrap();
    pool.submit(job("running", 3)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.submit(job("blocked", 2)).unwrap();
    pool.submit(job("small", 1)).unwrap();
    assert_eq!(
        pool.admit_next(|_| true).unwrap().admission.id,
        JobId::new("small")
    );
    pool.finish(&JobId::new("running"));
    assert!(pool.reprioritize(&JobId::new("blocked"), 200));
    assert!(!pool.reprioritize(&JobId::new("absent"), 200));
    pool.submit(job("later", 2)).unwrap();
    assert_eq!(
        pool.waiting_ids(),
        [JobId::new("blocked"), JobId::new("later")]
    );
    assert_eq!(
        pool.admit_next(|_| true).unwrap().admission.id,
        JobId::new("blocked")
    );
    assert!(pool.withdraw(&JobId::new("later")));
    assert!(!pool.withdraw(&JobId::new("absent")));

    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 100).unwrap();
    let mut tla = job("tla", 1);
    tla.request.kind = JobKind::Tla;
    tla.request.size = Some(crate::Size::Small);
    pool.submit(tla).unwrap();
    pool.submit(job("container", 2)).unwrap();
    assert!(pool.admit_next(|_| true).is_some());
    assert!(pool.admit_next(|_| false).is_none());
    assert!(pool.admit_next(|_| true).is_some());
}

#[test]
fn pool_rejects_duplicate_ids_and_invalid_host_lists() {
    Pool::new(Vec::new(), 100).unwrap_err();
    Pool::new(
        vec![host("a", "linux/amd64"), host("a", "linux/amd64")],
        100,
    )
    .unwrap_err();
    Pool::new(vec![host("", "linux/amd64")], 100).unwrap_err();
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 100).unwrap();
    pool.submit(job("same", 1)).unwrap();
    pool.submit(job("same", 1)).unwrap_err();
    pool.admit_next(|_| true).unwrap();
    pool.submit(job("same", 1)).unwrap_err();
    let mut memory = job("memory", 1);
    memory.request.memory_mib = Some(8000);
    pool.submit(memory).unwrap_err();
    let mut no_cpu = job("zero", 0);
    no_cpu.platforms = Some(Vec::new());
    pool.submit(no_cpu).unwrap_err();
}

// r[verify sched.model-pin]
// r[verify jobs.resume-order]
#[test]
fn pool_resume_is_first_on_its_host_without_interrupting_running_jobs() {
    let mut pool = Pool::new(
        vec![host("a", "linux/amd64"), host("b", "linux/amd64")],
        100,
    )
    .unwrap();
    let mut running = job("running", 2);
    running.request.kind = JobKind::Tla;
    running.request.size = Some(crate::Size::Small);
    running.pinned = Some("b".into());
    pool.submit(running).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
    let mut ordinary = job("ordinary", 2);
    ordinary.pinned = Some("b".into());
    ordinary.request.priority = Some(i32::MAX);
    pool.submit(ordinary).unwrap();
    let mut resume = job("resume", 1);
    resume.request.kind = JobKind::Tla;
    resume.request.size = Some(crate::Size::Small);
    resume.pinned = Some("b".into());
    pool.submit_first(resume.clone()).unwrap();
    pool.submit_first(resume).unwrap_err();
    assert!(
        pool.admit_next(|id| *id == JobId::new("resume")).is_none(),
        "a pinned resume cannot use idle host a"
    );
    assert_eq!(
        pool.hosts["b"].ledger.running()[0].id,
        JobId::new("running")
    );
    pool.finish(&JobId::new("running"));
    let saved = serde_norway::to_string(&pool).unwrap();
    let mut pool: Pool = serde_norway::from_str(&saved).unwrap();
    let admission = pool.admit_next(|_| true).unwrap();
    assert_eq!(admission.host, "b");
    assert_eq!(admission.admission.id, JobId::new("resume"));
    assert!(pool.withdraw(&JobId::new("ordinary")));
}

#[test]
fn pool_refused_start_restores_placement_after_reload() {
    let mut pool = pool_of(&["a", "b"]);
    let mut original = job("retry", 1);
    original.name = Some("build".into());
    original.pinned = Some("b".into());
    original.volumes.insert("cache".into());
    pool.submit_first(original).unwrap();
    let id = JobId::new("retry");
    let placed = pool.admit_selected(|_, _| true).unwrap();
    assert_eq!(placed.host, "b");
    let mut pool: Pool = serde_norway::from_str(&serde_norway::to_string(&pool).unwrap()).unwrap();
    assert!(pool.retry_refused_start(&id));
    assert!(!pool.retry_refused_start(&id));
    assert!(pool.hosts["b"].ledger.running().is_empty());
    assert_eq!(pool.pinned_host(&id), Some("b"));
    let mut later = job("later", 1);
    later.request.priority = Some(i32::MAX);
    pool.submit(later).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().admission.id, id);
}

#[test]
fn fenced_take_back_preserves_queue_entry_and_separates_cleanup_from_job() {
    for first in [false, true] {
        let mut pool = pool_of(&["a", "b"]);
        let mut original = job("retry", 1);
        original.request.priority = Some(10);
        if first {
            pool.submit_first(original).unwrap();
        } else {
            pool.submit(original).unwrap();
        }
        let id = JobId::new("retry");
        assert!(!pool.retry_lost_placement(
            &id,
            "retry".into(),
            RetiredPlacement {
                host: "a".into(),
                instance: "runner".into(),
                deadline_ms: 60_000
            },
            &[],
        ));
        let adm = pool.admit_selected(|_, host| host == "a").unwrap();
        assert_eq!(adm.admission.id, id);
        let mut peer = job("peer", 1);
        peer.request.priority = Some(if first { 11 } else { 10 });
        pool.submit(peer).unwrap();
        let mut lower = job("lower", 1);
        lower.request.priority = Some(9);
        pool.submit(lower).unwrap();
        assert!(pool.retry_lost_placement(
            &id,
            "retry".into(),
            RetiredPlacement {
                host: "a".into(),
                instance: "runner".into(),
                deadline_ms: 60_000
            },
            &[],
        ));
        assert_eq!(pool.hosts["a"].ledger.running().len(), 1);
        let adm = pool.admit_selected(|_, _| true).unwrap();
        assert_eq!(adm.host, "b");
        assert_eq!(adm.admission.id, id);
        pool.release_retired_placement("retry");
        assert!(pool.hosts["a"].ledger.running().is_empty());
        assert_eq!(pool.hosts["b"].ledger.running()[0].id, id);
    }
}

#[test]
fn overlapping_refusals_keep_fifo_across_reload() {
    for order in [["a", "b"], ["b", "a"]] {
        let mut pool = pool_of(&["host"]);
        for id in ["a", "b", "c"] {
            pool.submit(job(id, 1)).unwrap();
        }
        for id in ["a", "b"] {
            assert_eq!(
                pool.admit_selected(|_, _| true).unwrap().admission.id,
                JobId::new(id)
            );
        }
        let mut pool: Pool =
            serde_norway::from_str(&serde_norway::to_string(&pool).unwrap()).unwrap();
        for id in order {
            assert!(pool.retry_refused_start(&JobId::new(id)));
        }
        for id in ["a", "b", "c"] {
            let placed = pool.admit_next(|_| true).unwrap();
            assert_eq!(placed.admission.id, JobId::new(id));
            pool.finish(&placed.admission.id);
        }
    }
}

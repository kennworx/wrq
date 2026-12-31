// Waiting views tests; included in the original test module.

#[test]
fn pool_waiting_view_individual_hold_keeps_queue_position() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(job("held", 1)).unwrap();
    pool.submit(job("next", 1)).unwrap();
    assert!(pool.hold(&JobId::new("held")));
    let view = pool.waiting_view(&[]);
    assert_eq!(
        crate::waiting_sentence(&view.numbers("a", 0).unwrap()),
        "#1 of 2, behind 0 jobs of higher priority"
    );
    assert_eq!(
        crate::waiting_sentence(&view.numbers("a", 1).unwrap()),
        "#2 of 2, behind 0 jobs of higher priority"
    );
    assert_eq!(
        pool.admit_next(|_| true).unwrap().admission.id,
        JobId::new("next")
    );
}

#[test]
fn pool_waiting_view_tests_pool_counts_capacity() {
    let mut a = host("a", "linux/amd64");
    a.ledger.reload(HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n").unwrap());
    let mut pool = Pool::new(vec![a], 0).unwrap();
    pool.submit(job("full", 2)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.submit(job("waiting", 1)).unwrap();
    assert_eq!(
        crate::waiting_sentence(&pool.waiting_view(&[]).numbers("a", 0).unwrap()),
        "#1 of 1, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 2 general; 0 of 0 TLA CPUs lent; 2 general CPUs held by 1 job"
    );
}

#[test]
fn pool_waiting_view_publication_500_jobs() {
    let mut a = host("a", "linux/amd64");
    let general = (0..50).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
    a.ledger.reload(
        HostConfig::parse(&format!(
            "[cpus]\ntla=[]\ngeneral=[{general}]\n[memory]\ntotal='128GiB'\nreserve='1GiB'"
        ))
        .unwrap(),
    );
    let mut pool = Pool::new(vec![a], 0).unwrap();
    for n in 0..50 {
        pool.submit(job(&format!("running-{n}"), 1)).unwrap();
        pool.admit_next(|_| true).unwrap();
    }
    for n in 0..500 {
        pool.submit(job(&format!("waiting-{n}"), 1)).unwrap();
    }
    let timings: Vec<_> = (0..50)
        .map(|n| crate::EstimateTiming {
            id: JobId::new(&format!("running-{n}")),
            name: "gate".into(),
            elapsed_secs: 200,
            cap_secs: Some(2700),
            durations_secs: vec![580; 20],
        })
        .collect();
    let start = std::time::Instant::now();
    let view = pool.waiting_view(&[]);
    for n in 0..500 {
        assert!(view.numbers_with_estimate("a", n, &timings).is_some());
    }
    let elapsed = start.elapsed();
    println!("publication: {elapsed:?}; per record: {:?}", elapsed / 500);
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "publication took {elapsed:?}"
    );
}

#[test]
fn pool_expected_start_uses_host_ledger_and_global_hold() {
    let host = host("a", "linux/amd64");
    let model = |id| {
        let mut spec = job(id, 1);
        spec.request.kind = JobKind::Tla;
        spec.request.cpus = None;
        spec.request.memory_mib = None;
        spec.request.size = Some(crate::Size::Small);
        spec
    };
    let mut pool = Pool::new(vec![host], 0).unwrap();
    pool.submit(model("running-1")).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.submit(model("running-2")).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.submit(model("waiting")).unwrap();
    let timings = ["running-1", "running-2"].map(|id| crate::EstimateTiming {
        id: JobId::new(id),
        name: "gate".into(),
        elapsed_secs: 200,
        cap_secs: Some(2700),
        durations_secs: vec![580; 20],
    });
    let view = pool.waiting_view(&[]);
    let estimate = view.expected_start("a", 0, &timings).unwrap();
    assert_eq!(
        crate::render_start_estimate(&estimate),
        "expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s); estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds"
    );
    pool.hold_queue(QueueHold {
        since: crate::UnixMillis::from_millis(0),
        reason: String::new(),
    });
    let held = pool
        .waiting_view(&[])
        .expected_start("a", 0, &timings)
        .unwrap();
    assert_eq!(crate::render_start_estimate(&held), "— queue held");
}

#[test]
fn pool_waiting_view_uses_global_queue() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(job("full", 2)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.submit(job("waiting", 1)).unwrap();
    let view = pool.waiting_view(&[]);
    let numbers = view.numbers("a", 0).unwrap();
    assert_eq!(
        crate::waiting_sentence(&numbers),
        "#1 of 1, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 2 general; 0 of 0 TLA CPUs lent; 2 general CPUs held by 1 job"
    );
}

#[test]
fn pool_waiting_view_reports_memory_both_priority_and_hold() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    let mut full = job("full", 2);
    full.request.memory_mib = Some(6 * 1024);
    pool.submit(full).unwrap();
    pool.admit_next(|_| true).unwrap();
    let mut high = job("high", 1);
    high.request.memory_mib = Some(2 * 1024);
    high.request.priority = Some(100);
    pool.submit(high).unwrap();
    let mut low = job("low", 1);
    low.request.memory_mib = Some(2 * 1024);
    low.request.priority = Some(1);
    pool.submit(low).unwrap();
    let view = pool.waiting_view(&[]);
    assert_eq!(
        crate::waiting_sentence(&view.numbers("a", 1).unwrap()),
        "#2 of 2, behind 1 job of higher priority; needs 1 CPU; 0 free of 2 general; 0 of 0 TLA CPUs lent; 2 general CPUs held by 1 job; needs 2.0 GiB; 1.0 GiB free of 7.0 GiB; memory held by 1 job"
    );
    pool.hold_queue(QueueHold {
        since: crate::UnixMillis::from_millis(75_104_000),
        reason: "deploy".into(),
    });
    assert_eq!(
        crate::waiting_sentence(&pool.waiting_view(&[]).numbers("a", 0).unwrap()),
        "queue held since 20:51:44 (deploy)"
    );
}

#[test]
fn pool_waiting_view_memory_only_and_tla_wait() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    let mut full = job("memory", 1);
    full.request.memory_mib = Some(6 * 1024);
    pool.submit(full).unwrap();
    pool.admit_next(|_| true).unwrap();
    let mut wait = job("wait", 1);
    wait.request.memory_mib = Some(2 * 1024);
    pool.submit(wait).unwrap();
    assert_eq!(
        crate::waiting_sentence(&pool.waiting_view(&[]).numbers("a", 0).unwrap()),
        "#1 of 1, behind 0 jobs of higher priority; needs 2.0 GiB; 1.0 GiB free of 7.0 GiB; memory held by 1 job"
    );
    let mut other = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    other.submit(job("general", 2)).unwrap();
    other.admit_next(|_| true).unwrap();
    let mut running = job("model", 1);
    running.request.kind = JobKind::Tla;
    running.request.size = Some(crate::Size::Small);
    other.submit(running.clone()).unwrap();
    other.admit_next(|_| true).unwrap();
    running.request.id = JobId::new("model2");
    other.submit(running.clone()).unwrap();
    other.admit_next(|_| true).unwrap();
    running.request.id = JobId::new("waiting-model");
    other.submit(running).unwrap();
    assert_eq!(
        crate::waiting_sentence(&other.waiting_view(&[]).numbers("a", 0).unwrap()),
        "#1 of 1, behind 0 jobs of higher priority; needs 1 TLA CPU; 0 free of 2 TLA; 2 TLA CPUs held by 2 jobs"
    );
}

#[test]
fn pool_waiting_view_separates_lent_holders() {
    let mut a = host("a", "linux/amd64");
    let config = HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[container]\nmay_borrow_tla=true\nborrow_tla_max_cpus=2").unwrap();
    a.ledger.reload(config);
    let mut pool = Pool::new(vec![a], 0).unwrap();
    pool.submit(job("full", 2)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.submit(job("borrower", 2)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.submit(job("waiting", 1)).unwrap();
    assert_eq!(
        crate::waiting_sentence(&pool.waiting_view(&[]).numbers("a", 0).unwrap()),
        "#1 of 1, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 2 general; 2 of 2 TLA CPUs lent by 1 job; 2 general CPUs held by 1 job"
    );
}

#[test]
fn pool_waiting_view_capacity_is_not_current_load() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), host("b", "linux/amd64")], 0).unwrap();
    pool.hosts.get_mut("b").unwrap().available = false;
    pool.submit(job("full", 2)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.hosts.get_mut("b").unwrap().available = true;
    let mut wait = job("waiting", 2);
    wait.request.memory_mib = Some(2 * 1024);
    pool.submit(wait).unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2,3]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'").unwrap();
    pool.hosts.get_mut("b").unwrap().ledger.reload(config);
    let view = pool.waiting_view(&[]);
    assert!(view.no_host_reason(0).is_none());
    assert!(view.numbers("b", 0).is_none());
    assert_eq!(
        crate::waiting_sentence(&view.numbers("a", 0).unwrap()),
        "#1 of 1, behind 0 jobs of higher priority; needs 2 CPUs; 0 free of 2 general; 0 of 0 TLA CPUs lent; 2 general CPUs held by 1 job"
    );
}

#[test]
fn pool_waiting_view_explains_host_exclusions() {
    let mut a = host("a", "linux/amd64");
    let mut config = a.ledger.config().clone();
    config.allow_privileged = true;
    a.ledger.reload(config);
    let mut pool = Pool::new(vec![a], 0).unwrap();
    let mut item = job("queued", 1);
    item.requires_privileged = true;
    item.pinned = Some("a".into());
    pool.submit(item).unwrap();
    let mut config = pool.hosts["a"].ledger.config().clone();
    config.allow_privileged = false;
    pool.hosts.get_mut("a").unwrap().ledger.reload(config);
    assert_eq!(
        pool.waiting_view(&[]).no_host_reason(0).as_deref(),
        Some("no host can run it: a: host allow_privileged = true required")
    );
    pool.hosts.get_mut("a").unwrap().kinds.clear();
    assert_eq!(
        pool.waiting_view(&[]).no_host_reason(0).as_deref(),
        Some("no host can run it: a: kind not supported")
    );
    let mut renamed = pool.hosts.remove("a").unwrap();
    renamed.name = "b".into();
    pool.hosts.insert("b".into(), renamed);
    assert_eq!(
        pool.waiting_view(&[]).no_host_reason(0).as_deref(),
        Some("no host can run it: b: pinned to a")
    );
}

#[test]
fn pool_waiting_view_reports_each_hosts_actual_constraint() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), host("b", "linux/amd64")], 0).unwrap();
    pool.submit(job("queued", 2)).unwrap();
    let smaller = HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'").unwrap();
    pool.hosts.get_mut("a").unwrap().ledger.reload(smaller);
    pool.hosts.get_mut("b").unwrap().available = false;
    assert_eq!(
        pool.waiting_view(&[]).no_host_reason(0).as_deref(),
        Some("no host can run it: a: cpus; b: runner unavailable")
    );
}

#[test]
fn pool_waiting_view_skips_unavailable_and_ineligible_hosts() {
    let mut a = host("a", "linux/amd64");
    let b = host("b", "linux/arm64");
    a.available = false;
    let mut pool = Pool::new(vec![a, b], 0).unwrap();
    let mut item = job("queued", 1);
    item.platforms = Some(vec!["linux/amd64".into()]);
    pool.submit(item).unwrap();
    let view = pool.waiting_view(&[]);
    assert!(view.numbers("a", 0).is_none());
    assert!(view.numbers("b", 0).is_none());
    assert_eq!(
        view.no_host_reason(0).as_deref(),
        Some("no host can run it: a: runner unavailable; b: platform linux/arm64 not supported")
    );
}

// Reservation and reclaim tests; included in the original test module.

#[test]
fn aging_reservation_ignores_intake_ineligible_jobs() {
    let mut a = host("a", "linux/amd64");
    a.ledger.reload(HostConfig::parse("[cpus]\ntla=[]\ngeneral=[1,2,3]\n[memory]\ntotal='121GiB'\nreserve='1GiB'\n[admission]").unwrap());
    let mut running = job("running", 1);
    running.request.memory_mib = Some(68 * 1024);
    a.ledger.submit(running.request).unwrap();
    a.ledger.admit_next().unwrap();
    let mut pool = Pool::new(vec![a], 0).unwrap();
    for (id, cpus, gib, priority) in [("big", 2, 70, 0), ("fenced", 1, 80, 1), ("small", 1, 8, 0)] {
        let mut queued = job(id, cpus);
        queued.request.memory_mib = Some(gib * 1024);
        queued.request.priority = Some(priority);
        pool.submit(queued).unwrap();
    }
    let now = 31 * 60_000;
    let eligible = |id: &JobId, _: &str| id != &JobId::new("fenced");
    let age = |id: &JobId, _: &str| (id == &JobId::new("big")).then_some(0);
    let placed = pool.admit_reclaiming_on(
        |pool| {
            pool.refresh_reservations(now, eligible, age);
        },
        eligible,
        |_, _| true,
        |_, _, _| unreachable!(),
    );
    assert!(
        placed.is_empty(),
        "the eligible big job reserves memory before the small job skips it"
    );
    assert_eq!(
        pool.waiting_reason("a", &JobId::new("small")).as_deref(),
        Some("held for big: needs 70 GiB, 52 free")
    );
}

#[test]
fn aging_reservation_activates_between_admissions_in_one_batch() {
    let mut a = host("a", "linux/amd64");
    a.ledger.reload(HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2,3]\n[memory]\ntotal='121GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='8GiB'\n[sizes.big]\ncpus=2\nmemory='70GiB'\n[admission]").unwrap());
    let mut running = job("running", 1);
    running.request.memory_mib = Some(40 * 1024);
    a.ledger.submit(running.request).unwrap();
    a.ledger.admit_next().unwrap();
    let mut pool = Pool::new(vec![a], 0).unwrap();
    let mut older = job("older", 1);
    older.request.priority = Some(900);
    older.request.memory_mib = Some(20 * 1024);
    pool.submit(older).unwrap();
    for (id, size) in [("big", crate::Size::Big), ("small", crate::Size::Small)] {
        let mut model = job(id, 1);
        model.request.kind = JobKind::Tla;
        model.request.size = Some(size);
        model.request.cpus = None;
        model.request.memory_mib = None;
        pool.submit(model).unwrap();
    }
    let now = 31 * 60_000;
    let age = |id: &JobId, _: &str| (id == &JobId::new("big")).then_some(0);
    assert!(!pool.refresh_reservations(now, |_, _| true, age));
    let placed = pool.admit_reclaiming_on(
        |pool| {
            pool.refresh_reservations(now, |_, _| true, age);
        },
        |_, _| true,
        |_, _| true,
        |_, _, _| unreachable!(),
    );
    assert_eq!(
        placed
            .into_iter()
            .map(|p| p.admission.id)
            .collect::<Vec<_>>(),
        [JobId::new("older")]
    );
    assert_eq!(
        pool.waiting_reason("a", &JobId::new("small")).as_deref(),
        Some("held for big: needs 70 GiB, 60 free")
    );
}

#[test]
fn pool_reclaim_defers_later_models_on_same_host_until_next_pass() {
    let mut a = host("a", "linux/amd64");
    a.ledger.reload(HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[0]\ngeneral=[2]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n").unwrap());
    for id in ["fill", "borrower"] {
        a.ledger.submit(job(id, 1).request).unwrap();
        a.ledger.admit_next().unwrap();
    }
    assert!(a.ledger.finish(&JobId::new("fill")));
    let mut pool = Pool::new(vec![a], 0).unwrap();
    let mut ordinary = job("ordinary", 1);
    ordinary.request.priority = Some(-1);
    pool.submit(ordinary).unwrap();
    for id in ["first", "second"] {
        let mut model = job(id, 1);
        model.request.kind = JobKind::Tla;
        model.request.size = Some(crate::Size::Small);
        model.pinned = Some("a".into()); // An existing checkpoint pin must survive deferral.
        pool.submit(model).unwrap();
    }
    let first = JobId::new("first");
    let mut calls = 0;
    let note = "reclaim on host a for TLA CPUs 0: waiting for runner confirmation";
    let placed = pool.admit_reclaiming_on(
        |_| {},
        |_, _| true,
        |_, _| true,
        |_, ledger, plan| {
            calls += 1;
            ledger.note_reclaim_wait(&plan.job, note.into());
            calls > 1 // The reply becomes available immediately after the first check.
        },
    );
    assert_eq!(
        placed
            .into_iter()
            .map(|p| p.admission.id)
            .collect::<Vec<_>>(),
        [JobId::new("ordinary")]
    );
    assert_eq!(pool.waiting_reason("a", &first).as_deref(), Some(note));
    assert_eq!(pool.pinned_host(&first), Some("a"));
    let placed = pool.admit_reclaiming_on(
        |_| {},
        |_, _| true,
        |_, _| true,
        |_, _, plan| {
            assert_eq!(plan.job, first);
            true
        },
    );
    assert_eq!(
        placed
            .into_iter()
            .map(|p| p.admission.id)
            .collect::<Vec<_>>(),
        [first]
    );
}

#[test]
fn pool_submission_hosts_match_placement_eligibility_and_pin() {
    let mut consent = host("consent", "linux/amd64");
    let mut config = consent.ledger.config().clone();
    config.allow_privileged = true;
    consent.ledger.reload(config);
    let mut wrong_kind = consent.clone();
    wrong_kind.name = "kind".into();
    wrong_kind.kinds = vec![JobKind::Tla];
    let mut wrong_platform = consent.clone();
    wrong_platform.name = "platform".into();
    wrong_platform.platform = "linux/arm64".into();
    let mut silent = consent.clone();
    silent.name = "silent".into();
    silent.available = false;
    let mut too_small = consent.clone();
    too_small.name = "capacity".into();
    let config = HostConfig::parse("allow_privileged=true\n[cpus]\ntla=[0,1]\ngeneral=[2]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'").unwrap();
    too_small.ledger.reload(config);
    let mut pool = Pool::new(
        vec![
            consent,
            silent,
            wrong_kind,
            wrong_platform,
            too_small,
            host("no-consent", "linux/amd64"),
        ],
        0,
    )
    .unwrap();
    let mut job = job("eligible", 2);
    job.platforms = Some(vec!["linux/amd64".into()]);
    job.requires_privileged = true;
    assert_eq!(
        pool.submission_hosts(&mut job).unwrap(),
        BTreeSet::from(["consent".into(), "silent".into()])
    );
    job.pinned = Some("consent".into());
    assert_eq!(
        pool.submission_hosts(&mut job).unwrap(),
        BTreeSet::from(["consent".into()])
    );
    pool.submit(job).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "consent");
}

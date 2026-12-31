// Start recovery and reservations tests; included in the original test module.

#[test]
fn start_confirmation_keeps_numeric_deadlines_and_saturates_at_commit() {
    let mut host = host("a", "linux/amd64");
    let mut config = host.ledger.config().clone();
    config.admit_by_load.start_confirm_secs = 2;
    host.ledger.reload(config);
    let id = JobId::new("grant");
    host.ledger.submit(job("grant", 1).request).unwrap();
    assert_eq!(host.ledger.admit_next().unwrap().id, id);
    assert_eq!(host.ledger.start_confirmation_deadline(&id), Some(2_000));

    let commit = u64::MAX - 1_000;
    host.ledger.commit_start_confirmation(&id, commit);
    let saved = serde_json::to_value(&host.ledger).unwrap();
    assert_eq!(saved["pool_granted_at"]["grant"], commit);
    assert_eq!(
        saved["start_confirm_deadlines"]["grant"]["deadline_ms"],
        u64::MAX
    );
    assert_eq!(saved["start_confirm_deadlines"]["grant"]["secs"], 2);

    let mut restored: crate::Ledger = serde_json::from_value(saved).unwrap();
    assert_eq!(restored.start_confirmation_deadline(&id), Some(u64::MAX));
    assert!(!restored.start_confirmation_expired(&id, u64::MAX - 1));
    assert!(restored.start_confirmation_expired(&id, u64::MAX));
    assert_eq!(restored.due_start_confirmations(u64::MAX - 1).next(), None);
    assert_eq!(
        restored.due_start_confirmations(u64::MAX).next(),
        Some((&id, u64::MAX))
    );
    assert!(!restored.confirm_pool_start(&id, u64::MAX));

    let mut confirmed = restored.clone();
    assert!(confirmed.confirm_pool_start(&id, u64::MAX - 1));
    assert_eq!(
        serde_json::to_value(&confirmed).unwrap()["pool_starts"]["grant"][0],
        u64::MAX - 1
    );
    assert_eq!(
        restored.requeue_expired_starts(u64::MAX, |_| true),
        [(id, 2)]
    );
}

// r[verify sched.start-confirm]
#[test]
fn start_confirmation_deadline_returns_a_host_batch_behind_waiting_jobs() {
    let mut first = host("a", "linux/amd64");
    let mut config = first.ledger.config().clone();
    config.admit_by_load.start_confirm_secs = 120;
    first.ledger.reload(config);
    let mut pool = Pool::new(vec![first, host("b", "linux/amd64")], 0).unwrap();
    for (name, host) in [("retry-1", "a"), ("retry-2", "a"), ("unchanged", "b")] {
        let mut request = job(name, 1);
        request.pinned = Some(host.into());
        pool.submit(request).unwrap();
        assert_eq!(pool.admit_next(|_| true).unwrap().host, host);
    }
    let mut head = job("head", 2);
    head.pinned = Some("a".into());
    pool.submit(head).unwrap();

    let proof = |id: &JobId| id.to_string().starts_with("retry-");
    assert_eq!(pool.requeue_expired_starts(119_999, proof).unwrap(), []);
    assert_eq!(pool.requeue_expired_starts(120_000, |_| false).unwrap(), []);
    assert_eq!(
        pool.requeue_expired_starts(120_000, proof).unwrap(),
        [(JobId::new("retry-1"), 120), (JobId::new("retry-2"), 120),]
    );
    assert_eq!(pool.hosts["a"].ledger.running(), []);
    assert_eq!(
        pool.hosts["b"].ledger.running()[0].id,
        JobId::new("unchanged")
    );
    let placed = pool.admit_next(|_| true).unwrap();
    assert_eq!(placed.admission.id, JobId::new("head"));
}

#[test]
fn start_confirmation_deadline_reports_a_grant_without_placement_inputs() {
    let mut first = host("a", "linux/amd64");
    let mut config = first.ledger.config().clone();
    config.admit_by_load.start_confirm_secs = 120;
    first.ledger.reload(config);
    first.ledger.submit(job("local-grant", 1).request).unwrap();
    assert!(first.ledger.admit_next().is_some());
    let mut pool = Pool::new(vec![first], 0).unwrap();
    assert_eq!(
        pool.requeue_expired_starts(120_000, |_| true)
            .unwrap_err()
            .to_string(),
        "missing placement inputs for expired grant local-grant"
    );
}

#[test]
fn split_state_keeps_the_saved_demands_and_recovery_order() {
    let host = host("a", "linux/amd64");
    let mut ledger = host.ledger.clone();
    let requests = [
        tla("sized", None).request,
        JobRequest {
            memory_mib: Some(256),
            ..tla("sized-memory", None).request
        },
        JobRequest {
            cpus: Some(1),
            ..tla("checkpointed", None).request
        },
    ];
    ledger.submit(requests[0].clone()).unwrap();
    ledger.submit_first(requests[1].clone()).unwrap();
    ledger.submit_first(requests[2].clone()).unwrap();
    let next = ledger.clone().admit_next().unwrap().id;
    let mut pool = Pool::new(vec![host], 100).unwrap();
    pool.import_combined_queue(&mut ledger, |_| Ok::<_, ()>(()))
        .unwrap();
    assert!(ledger.waiting_ids().is_empty());
    for request in pool.waiting_requests() {
        let original = requests.iter().find(|r| r.id == request.id).unwrap();
        assert_eq!(request.size, original.size);
        assert_eq!(request.cpus, original.cpus);
        assert_eq!(request.memory_mib, original.memory_mib);
    }
    assert_eq!(pool.admit_next(|_| true).unwrap().admission.id, next);
}

#[test]
fn aging_reservation_is_host_local_and_survives_pool_snapshot() {
    let mut held = host("held", "linux/amd64");
    let other = held.clone();
    let mut config = held.ledger.config().clone();
    config.admission = Some(crate::MemoryAging {
        reserve_after: std::time::Duration::from_millis(1),
        reserve_max: std::time::Duration::from_millis(100),
    });
    held.ledger.reload(config);
    let mut pool = Pool::new(
        vec![
            held,
            PoolHost {
                name: "other".into(),
                ..other
            },
        ],
        0,
    )
    .unwrap();
    let mut running = job("running", 1);
    running.request.memory_mib = Some(4 * 1024);
    running.pinned = Some("held".into());
    pool.submit(running).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "held");

    let mut big = job("big", 1);
    big.request.memory_mib = Some(6 * 1024);
    big.pinned = Some("held".into());
    pool.submit(big).unwrap();
    let mut newer = job("newer", 1);
    newer.request.priority = Some(900);
    pool.submit(newer).unwrap();

    let big = JobId::new("big");
    assert!(pool.hold(&big));
    assert!(!pool.refresh_reservations(2, |_, _| true, |_, _| Some(0)));
    assert!(pool.release(&big));
    assert!(pool.refresh_reservations(3, |_, _| true, |_, _| Some(0)));
    let mut pool: Pool = serde_json::from_str(&serde_json::to_string(&pool).unwrap()).unwrap();
    assert!(!pool.refresh_reservations(4, |_, _| true, |_, _| Some(0)));
    assert_eq!(
        pool.waiting_reason("held", &JobId::new("newer")).as_deref(),
        Some("held for big: needs 6 GiB, 3 free")
    );
    let placed = pool.admit_next(|_| true).unwrap();
    assert_eq!(placed.host, "other");
    assert_eq!(placed.admission.id, JobId::new("newer"));
}

// r[verify sched.cpu-reservation]
#[test]
fn cpu_reservation_uses_host_eligible_ready_queue_ages() {
    let mut first = host("a", "linux/amd64");
    let mut config = first.ledger.config().clone();
    config.admit_by_load.enabled = true;
    first.ledger.reload(config);
    first
        .ledger
        .observe_cpu_loads([(2, [25.0; 2]), (3, [25.0; 2])].into(), 660_000);
    let mut pool = Pool::new(vec![first, host("b", "linux/amd64")], 0).unwrap();
    let mut head = job("head", 2);
    head.pinned = Some("a".into());
    head.request.priority = Some(1);
    pool.submit(head).unwrap();
    pool.submit(job("small", 1)).unwrap();
    let age = |id: &JobId, _: &str| {
        Some(if id == &JobId::new("head") {
            0
        } else {
            660_000
        })
    };
    assert!(!pool.refresh_reservations(660_000, |_, _| true, age));

    let reason = pool.waiting_reason("a", &JobId::new("small")).unwrap();
    assert!(reason.contains("held for head (waiting 11m)"), "{reason}");
    let small = pool.admit_next(|_| true).unwrap();
    assert_eq!(small.admission.id, JobId::new("small"));
    assert_eq!(small.host, "b");

    pool.submit(job("next", 1)).unwrap();
    assert!(!pool.refresh_reservations(660_001, |_, _| true, |_, _| None));
    assert!(pool.waiting_reason("a", &JobId::new("next")).is_none());
}

// r[verify sched.privileged]
#[test]
fn pool_privileged_jobs_require_the_chosen_hosts_consent() {
    let mut allowed = host("allowed", "linux/amd64");
    let mut config = allowed.ledger.config().clone();
    config.allow_privileged = true;
    allowed.ledger.reload(config);
    let denied = host("denied", "linux/amd64");
    let mut privileged = job("privileged", 1);
    privileged.requires_privileged = true;
    let mut allowed_pool = Pool::new(vec![allowed.clone()], 0).unwrap();
    allowed_pool.submit(privileged.clone()).unwrap();
    assert_eq!(allowed_pool.admit_next(|_| true).unwrap().host, "allowed");
    let mut denied_pool = Pool::new(vec![denied.clone()], 0).unwrap();
    assert!(denied_pool
        .submit(privileged.clone())
        .unwrap_err()
        .to_string()
        .contains("allow_privileged"));
    let mut mixed_pool = Pool::new(vec![denied, allowed], 0).unwrap();
    mixed_pool.submit(privileged).unwrap();
    assert_eq!(
        mixed_pool.waiting_reason("denied", &JobId::new("privileged")),
        Some("host allow_privileged = true required".into())
    );
    assert_eq!(mixed_pool.admit_next(|_| true).unwrap().host, "allowed");
}

fn job(id: &str, cpus: u32) -> PoolJob {
    PoolJob {
        name: None,
        source: None,
        request: JobRequest {
            id: JobId::new(id),
            kind: JobKind::Container,
            priority: None,
            cpus: Some(cpus),
            memory_mib: Some(128),
            size: None,
        },
        platforms: None,
        volumes: BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    }
}

use crate::{
    HostChange, HostConfig, HostEvent, HostState, JobId, JobKind, JobRequest, Ledger, Outlook,
    Pool, PoolHost, PoolJob, QueueHold, RetiredPlacement,
};
use std::collections::BTreeSet;

fn host(name: &str, platform: &str) -> PoolHost {
    PoolHost {
        name: name.into(),
        context: "default".into(),
        container: "wrq-runner".into(),
        platform: platform.into(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        accept: None,
        ledger: Ledger::new(HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'").unwrap()),
        volumes: BTreeSet::new(),
        available: true,
    }
}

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
        after_ms: 1,
        max_ms: 100,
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

#[test]
fn engine_log_reserve_is_host_local_and_counts_frozen_admissions() {
    let mut limited = host("limited", "linux/amd64");
    limited.ledger.reload(
        HostConfig::parse(
            "[cpus]\ntla=[0]\ngeneral=[1,2]\n[memory]\ntotal='8GiB'\nreserve='200MiB'",
        )
        .unwrap(),
    );
    let mut pool = Pool::new(vec![limited, host("other", "linux/amd64")], 0).unwrap();
    let mut first = job("first", 1);
    first.pinned = Some("limited".into());
    first.log_reserve_mib = 192;
    pool.submit(first).unwrap();
    let held = pool.admit_next(|_| true).unwrap();
    assert_eq!(held.host, "limited");
    assert!(pool
        .hosts
        .get_mut("limited")
        .unwrap()
        .ledger
        .freeze(&held.admission.id));

    let mut next = job("next", 1);
    next.log_reserve_mib = 192;
    pool.submit(next).unwrap();
    let id = JobId::new("next");
    let reason = pool.waiting_reason("limited", &id).unwrap();
    assert!(reason.contains("logs 192 MiB"), "{reason}");
    assert!(pool
        .waiting_view(&[])
        .log_reserve_wait("limited", &id)
        .unwrap()
        .contains("logs 192 MiB"));
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "other");
}

#[test]
fn engine_log_reserve_never_fit_does_not_block_an_idle_host() {
    let mut limited = host("limited", "linux/amd64");
    limited.ledger.reload(
        HostConfig::parse(
            "[cpus]\ntla=[]\ngeneral=[1,2]\n[memory]\ntotal='8GiB'\nreserve='128MiB'",
        )
        .unwrap(),
    );
    let mut large = job("large", 1);
    large.request.priority = Some(1000);
    large.log_reserve_mib = 192;
    let mut small = job("small", 1);
    small.log_reserve_mib = 64;

    let mut ledger = limited.ledger.clone();
    let error = ledger
        .submit_with_log_reserve(large.request.clone(), "large", 0, 192)
        .unwrap_err();
    assert!(error.to_string().contains("logs"));
    ledger
        .submit_with_log_reserve(large.request.clone(), "large", 0, 0)
        .unwrap();
    ledger
        .submit_with_log_reserve(small.request.clone(), "small", 0, 64)
        .unwrap();
    // A hold restored from before log reservations must not protect a never-fit job.
    let mut config = ledger.config().clone();
    config.admission = Some(crate::MemoryAging {
        after_ms: 1,
        max_ms: 100,
    });
    ledger.reload(config);
    let mut saved = serde_json::to_value(&ledger).unwrap();
    saved["memory_holds"] = serde_json::json!({"large": 100});
    let mut ledger: Ledger = serde_json::from_value(saved).unwrap();
    ledger.restore_log_reserve(&large.request.id, || 192);
    assert_eq!(ledger.admit_next().unwrap().id, small.request.id);

    let mut pool = Pool::new(vec![limited, host("other", "linux/amd64")], 0).unwrap();
    pool.submit(large).unwrap();
    small.pinned = Some("limited".into());
    pool.submit(small.clone()).unwrap();
    let mut placed = [
        pool.admit_next(|_| true).unwrap(),
        pool.admit_next(|_| true).unwrap(),
    ];
    placed.sort_by_key(|item| item.host.clone());
    assert_eq!(placed[0].host, "limited");
    assert_eq!(placed[0].admission.id, small.request.id);
    assert_eq!(placed[1].host, "other");
}

#[test]
fn tmpfs_pool_placement_keeps_the_sum_and_explains_a_host_cap() {
    let mut capped = host("capped", "linux/amd64");
    capped.ledger.reload(HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[container]\nmemory_cap='256MiB'\n").unwrap());
    let mut job = job("tmpfs", 1);
    job.tmpfs_mib = 256;
    job.request.memory_mib = Some(384);

    let mut pool = Pool::new(vec![capped.clone()], 0).unwrap();
    let error = pool.submit(job.clone()).unwrap_err().to_string();
    assert!(error.contains("above the pool cap 256 MiB"), "{error}");
    assert!(
        error.contains("640 MiB (384 MiB + 256 MiB tmpfs)"),
        "{error}"
    );
    job.platforms = Some(vec!["linux/arm64".into()]);
    let error = pool.submit(job.clone()).unwrap_err().to_string();
    assert!(error.contains("no host fits kind, platforms"), "{error}");

    job.platforms = None;
    let mut pool = Pool::new(vec![capped, host("fits", "linux/amd64")], 0).unwrap();
    pool.submit(job).unwrap();
    let mut pool: Pool = serde_json::from_str(&serde_json::to_string(&pool).unwrap()).unwrap();
    let id = JobId::new("tmpfs");
    assert_eq!(pool.queued_tmpfs_memory_mib(&id), Some(640));
    assert!(pool
        .waiting_reason("capped", &id)
        .unwrap()
        .contains("above the pool cap 256 MiB"));
    let placed = pool.admit_selected(|_, _| true).unwrap();
    assert_eq!(placed.host, "fits");
    assert_eq!(placed.admission.memory_mib, 640);
    assert_eq!(placed.admission.tmpfs_mib, 256);
    assert_eq!(pool.queued_tmpfs_memory_mib(&id), Some(640));
}

#[test]
fn pool_job_source_survives_a_refused_start_and_snapshot() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(job("ci", 1)).unwrap();
    let saved = serde_json::to_value(&pool).unwrap();
    assert!(saved["waiting"][0].get("source").is_none());
    let mut pool: Pool = serde_json::from_value(saved).unwrap();

    let id = pool.admit_selected(|_, _| true).unwrap().admission.id;
    let source = crate::PoolJobSource {
        project: "repo-42".into(),
        branch: None,
        repository: None,
        forge: Some(crate::PoolForgeSource {
            forge: "forgejo".into(),
            forge_name: None,
            job_named: true,
            repository: "owner/repo".into(),
            actor: Some("pusher".into()),
            event: Some("push".into()),
            r#ref: Some("main".into()),
        }),
    };
    pool.update_job_source(&id, source.clone());
    let mut pool: Pool = serde_json::from_value(serde_json::to_value(&pool).unwrap()).unwrap();
    assert!(pool.retry_refused_start(&id));
    let saved = serde_json::to_value(&pool).unwrap();
    assert_eq!(
        saved["waiting"][0]["source"],
        serde_json::to_value(source).unwrap()
    );
}

#[test]
fn pool_accept_rules_explain_each_exclusion_and_prevent_placement() {
    let policy = serde_json::json!({
        "projects": ["project"],
        "jobs": ["gate", "lint"],
        "kinds": ["container"],
        "repositories": ["owner/repo"],
        "actors": ["pusher"],
        "branches": ["main"],
        "events": ["push"]
    });
    let make_pool = |policy: &serde_json::Value| {
        let pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
        let mut value = serde_json::to_value(pool).unwrap();
        value["hosts"]["a"]["accept"] = policy.clone();
        serde_json::from_value::<Pool>(value).unwrap()
    };
    let mut job = job("ci", 1);
    job.name = Some("gate".into());
    job.ci = true;
    job.source = Some(
        serde_json::from_value(serde_json::json!({
            "project": "project", "branch": "main",
            "forge": {
                "forge": "forgejo", "forge_name": "internal", "repository": "owner/repo", "actor": "pusher",
                "event": "push", "ref": "main", "job_named": true
            }
        }))
        .unwrap(),
    );
    let id = &job.request.id;
    let mut allowed = make_pool(&policy);
    allowed.submit(job.clone()).unwrap();
    assert_eq!(&allowed.admit_next(|_| true).unwrap().admission.id, id);
    for rule in [
        "projects",
        "jobs",
        "kinds",
        "repositories",
        "actors",
        "branches",
        "events",
    ] {
        let mut policy = policy.clone();
        policy[rule] = if rule == "kinds" {
            serde_json::json!(["tla"])
        } else {
            serde_json::json!(["other"])
        };
        let mut pool = make_pool(&policy);
        pool.submit(job.clone()).unwrap();
        let clause = if rule == "repositories" {
            "not accepted by accept.repositories (forge \"internal\", repository \"owner/repo\")"
                .into()
        } else {
            format!("not accepted by accept.{rule}")
        };
        assert_eq!(
            pool.waiting_reason("a", id).as_deref(),
            Some(clause.as_str())
        );
        let all = format!("no host can run it: a: {clause}");
        assert_eq!(pool.waiting_view(&[]).no_host_reason(0), Some(all.clone()));
        assert_eq!(pool.outlook(id), Some(Outlook::Waits(all)));
        assert!(pool.admit_next(|_| true).is_none(), "{rule}");
    }
    let mut direct = job.clone();
    direct.ci = false;
    direct.source.as_mut().unwrap().forge = None;
    let mut pool = make_pool(&policy);
    pool.submit(direct).unwrap();
    assert!(pool.admit_next(|_| true).is_some());

    let mut missing = job.clone();
    missing.source = None;
    let mut pool = make_pool(&serde_json::json!({"actors": ["pusher"]}));
    pool.submit(missing).unwrap();
    assert_eq!(
        pool.waiting_reason("a", id).as_deref(),
        Some("not accepted by accept.actors")
    );
    let mut pool = make_pool(&serde_json::json!({"jobs": []}));
    pool.submit(job.clone()).unwrap();
    assert!(pool.admit_next(|_| true).is_none());

    let mut unnamed = job;
    unnamed.name = Some("ci".into());
    unnamed
        .source
        .as_mut()
        .unwrap()
        .forge
        .as_mut()
        .unwrap()
        .job_named = false;
    let mut pool = make_pool(&serde_json::json!({"jobs": ["ci"]}));
    pool.submit(unnamed).unwrap();
    assert!(pool.admit_next(|_| true).is_none());
}

#[test]
fn repository_refusal_does_not_guess_an_unknown_forge() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.hosts.get_mut("a").unwrap().accept = Some(crate::PoolAccept {
        repositories: Some(vec!["owner/allowed".into()]),
        ..Default::default()
    });
    for (id, source) in [
        ("missing", serde_json::Value::Null),
        (
            "legacy",
            serde_json::json!({"project":"owner/repo", "forge":{
                "forge":"forgejo", "repository":"owner/repo"
            }}),
        ),
    ] {
        let mut ci = job(id, 1);
        ci.ci = true;
        ci.source = serde_json::from_value(source).unwrap();
        pool.submit(ci).unwrap();
        assert_eq!(
            pool.waiting_reason("a", &JobId::new(id)).as_deref(),
            Some("not accepted by accept.repositories")
        );
    }
}

#[test]
fn pool_keeps_model_and_ci_pins_when_host_accept_policy_changes() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), host("b", "linux/amd64")], 0).unwrap();
    let model = tla("model", Some("a"));
    let mut ci = job("ci", 1);
    ci.pinned = Some("a".into());
    ci.ci = true;
    pool.submit(model).unwrap();
    pool.submit(ci).unwrap();
    pool.hosts.get_mut("a").unwrap().accept = Some(crate::PoolAccept {
        kinds: Some(vec![]),
        ..Default::default()
    });
    assert!(pool.clear_direct_container_pins().is_empty());
    assert!(pool.admit_next(|_| true).is_none());
}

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
        since_ms: 0,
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
        since_ms: 75_104_000,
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

fn pool_of(names: &[&str]) -> Pool {
    Pool::new(
        names.iter().map(|name| host(name, "linux/amd64")).collect(),
        0,
    )
    .unwrap()
}

fn tla(id: &str, pinned: Option<&str>) -> PoolJob {
    let mut job = job(id, 1);
    job.request.kind = JobKind::Tla;
    job.request.size = Some(crate::Size::Small);
    job.pinned = pinned.map(Into::into);
    job
}

/// The default times: silent at 30 s, down 120 s later.
const SILENT_AT: u64 = 30_000;
const DOWN_AT: u64 = 150_000;

#[test]
fn a_host_not_yet_observed_counts_as_up_and_an_unknown_one_has_no_state() {
    let mut pool = pool_of(&["a"]);
    assert_eq!(pool.host_state("a"), Some(HostState::Up));
    assert_eq!(pool.host_state("absent"), None);
    assert!(pool.contact("absent", HostEvent::Tick, 1).is_empty());
}

#[test]
fn the_clock_of_a_host_starts_at_its_first_observation() {
    let mut pool = pool_of(&["a"]);
    assert!(pool.tick(1_000_000).is_empty());
    assert!(pool.tick(1_000_000 + SILENT_AT - 1).is_empty());
    assert_eq!(
        pool.tick(1_000_000 + SILENT_AT),
        [(
            "a".to_owned(),
            HostChange::WentSilent {
                since_ms: 1_000_000 + SILENT_AT
            }
        )]
    );
}

#[test]
fn a_silent_host_gets_no_job_and_an_answer_gives_it_back() {
    let mut pool = pool_of(&["a", "b"]);
    pool.contact("a", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, SILENT_AT);
    let changes = pool.tick(SILENT_AT);
    assert_eq!(
        changes,
        [(
            "a".to_owned(),
            HostChange::WentSilent {
                since_ms: SILENT_AT
            }
        )]
    );
    assert!(!pool.hosts["a"].available && pool.hosts["b"].available);
    pool.submit(job("one", 1)).unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
    let returned = pool.contact("a", HostEvent::Answered, SILENT_AT + 1);
    assert_eq!(
        returned,
        [HostChange::Returned {
            from: HostState::Silent {
                since_ms: SILENT_AT
            }
        }]
    );
    assert!(pool.hosts["a"].available);
    assert_eq!(pool.host_state("a"), Some(HostState::Up));
}

#[test]
fn a_queued_job_moves_to_another_eligible_host_when_its_first_choice_goes_down() {
    let mut pool = pool_of(&["a", "b"]);
    pool.contact("a", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, 0);
    pool.submit(job("queued", 1)).unwrap();
    let id = JobId::new("queued");
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Placeable(vec!["a".into(), "b".into()]))
    );
    pool.contact("b", HostEvent::Answered, DOWN_AT);
    pool.tick(DOWN_AT);
    assert_eq!(
        pool.host_state("a"),
        Some(HostState::Down {
            since_ms: SILENT_AT
        })
    );
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Placeable(vec!["b".into()]))
    );
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
}

#[test]
fn a_queued_job_with_no_other_eligible_host_stays_queued_with_the_reason() {
    let mut a = host("a", "linux/amd64");
    a.kinds = vec![JobKind::Container];
    let mut b = host("b", "linux/arm64");
    b.kinds = vec![JobKind::Container];
    let mut pool = Pool::new(vec![a, b], 0).unwrap();
    let mut only_a = job("only-a", 1);
    only_a.platforms = Some(vec!["linux/amd64".into()]);
    pool.submit(only_a).unwrap();
    pool.contact("a", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, DOWN_AT);
    pool.tick(DOWN_AT);
    let id = JobId::new("only-a");
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Waits("no eligible host answers: a down".into()))
    );
    assert!(pool.admit_next(|_| true).is_none());
    assert_eq!(pool.waiting_ids(), [id.clone()]);
    pool.contact("a", HostEvent::Answered, DOWN_AT + 1);
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Placeable(vec!["a".into()]))
    );
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "a");
    assert_eq!(
        pool.outlook(&id),
        None,
        "an admitted job is no longer queued"
    );
}

#[test]
fn a_host_that_has_not_answered_yet_is_not_placeable_but_is_not_down() {
    let mut pool = pool_of(&["a"]);
    pool.hosts.get_mut("a").unwrap().available = false;
    pool.submit(job("queued", 1)).unwrap();
    assert_eq!(
        pool.outlook(&JobId::new("queued")),
        Some(Outlook::Waits(
            "no eligible host answers: a unavailable".into()
        ))
    );
}

#[test]
fn a_pinned_tla_job_waits_for_its_host_and_is_never_moved() {
    let mut pool = pool_of(&["a", "b"]);
    pool.contact("a", HostEvent::Answered, 0);
    pool.contact("b", HostEvent::Answered, 0);
    pool.submit_first(tla("resume", Some("a"))).unwrap();
    let id = JobId::new("resume");
    pool.contact("b", HostEvent::Answered, DOWN_AT);
    pool.tick(DOWN_AT);
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Waits(
            "pinned to a, which is not answering (a down)".into()
        ))
    );
    assert!(
        pool.admit_next(|_| true).is_none(),
        "b is idle but not its host"
    );
    pool.contact("a", HostEvent::Answered, DOWN_AT + 5);
    assert_eq!(
        pool.outlook(&id),
        Some(Outlook::Placeable(vec!["a".into()]))
    );
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "a");
}

#[test]
fn a_job_that_fits_no_configured_host_says_so() {
    let mut pool = pool_of(&["a"]);
    pool.submit(job("queued", 1)).unwrap();
    pool.hosts.get_mut("a").unwrap().kinds = vec![JobKind::Tla];
    assert_eq!(
        pool.outlook(&JobId::new("queued")),
        Some(Outlook::Waits(
            "no host fits kind, platforms, pin and capacity".into()
        ))
    );
}

#[test]
fn the_contact_state_of_a_saved_pool_survives_and_an_old_snapshot_reads_as_up() {
    let mut pool = pool_of(&["a"]);
    pool.contact("a", HostEvent::Answered, 0);
    pool.tick(SILENT_AT);
    let saved = serde_norway::to_string(&pool).unwrap();
    let back: Pool = serde_norway::from_str(&saved).unwrap();
    assert_eq!(
        back.host_state("a"),
        Some(HostState::Silent {
            since_ms: SILENT_AT
        })
    );
    let mut old = serde_norway::to_value(&pool).unwrap();
    old.as_mapping_mut().unwrap().remove("contacts");
    let old: Pool = serde_norway::from_value(old).unwrap();
    assert_eq!(old.host_state("a"), Some(HostState::Up));
}

#[test]
fn a_held_pool_job_is_skipped_until_released_and_a_frozen_one_frees_its_cpus() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(job("held", 2)).unwrap();
    pool.submit(job("next", 2)).unwrap();
    assert!(pool.hold(&JobId::new("held")));
    assert!(!pool.hold(&JobId::new("unknown")));
    assert_eq!(
        pool.waiting_reason("a", &JobId::new("held")),
        Some("hold".into())
    );
    let placed = pool.admit_next(|_| true).unwrap();
    assert_eq!(placed.admission.id, JobId::new("next"));
    assert!(pool.admit_next(|_| true).is_none(), "the held job stays");
    assert_eq!(pool.waiting_ids(), [JobId::new("held")]);
    assert!(pool.release(&JobId::new("held")));
    assert!(!pool.release(&JobId::new("unknown")));
    // Frozen, `next` frees its CPUs, and the released job takes them.
    assert!(pool.freeze(&JobId::new("next")));
    assert!(pool.is_frozen(&JobId::new("next")));
    let taken = pool.admit_next(|_| true).unwrap();
    assert_eq!(taken.admission.cpus, placed.admission.cpus);
    // `next` cannot thaw while `held` has its CPUs, and does once they are free.
    assert!(pool.unfreeze(&JobId::new("next")));
    assert_eq!(pool.thaw_ready(), Vec::<JobId>::new());
    pool.finish(&JobId::new("held"));
    assert_eq!(pool.thaw_ready(), [JobId::new("next")]);
    assert!(!pool.is_frozen(&JobId::new("next")));
    pool.hold(&JobId::new("none"));
    assert!(!pool.withdraw(&JobId::new("none")));
}

#[test]
fn a_held_tla_job_does_not_block_general_cpus_in_a_pool() {
    // A container job uses only general CPUs whether the model is held or not.
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(tla("model", None)).unwrap();
    pool.submit(job("wide", 2)).unwrap();
    assert!(pool
        .admit_next(|_| true)
        .is_some_and(|placed| placed.admission.id == JobId::new("wide")));
    assert!(pool
        .admit_next(|_| true)
        .is_some_and(|placed| placed.admission.id == JobId::new("model")));
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(tla("model", None)).unwrap();
    pool.submit(job("wide", 2)).unwrap();
    pool.hold(&JobId::new("model"));
    assert_eq!(pool.waiting_reason("a", &JobId::new("wide")), None);
    let placed = pool.admit_next(|_| true).unwrap();
    assert_eq!(placed.admission.id, JobId::new("wide"));
    assert_eq!(placed.admission.tests_pool.unwrap().ids, [2, 3]);
}

#[test]
fn freezing_again_cancels_a_pending_unfreeze_and_a_frozen_id_is_a_duplicate_in_a_pool() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 0).unwrap();
    pool.submit(job("first", 2)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.freeze(&JobId::new("first"));
    assert!(pool
        .submit(job("first", 1))
        .unwrap_err()
        .to_string()
        .contains("already in the pool"));
    pool.submit(job("squatter", 2)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.unfreeze(&JobId::new("first"));
    pool.freeze(&JobId::new("first"));
    pool.finish(&JobId::new("squatter"));
    assert_eq!(pool.thaw_ready(), Vec::<JobId>::new());
}

#[test]
fn a_held_queue_is_the_reason_every_waiting_job_has_on_every_host() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), host("b", "linux/amd64")], 0).unwrap();
    pool.submit(job("first", 1)).unwrap();
    assert_eq!(pool.waiting_reason("a", &JobId::new("first")), None);
    pool.hold_queue(QueueHold {
        since_ms: 7,
        reason: String::new(),
    });
    for name in ["a", "b"] {
        assert_eq!(
            pool.waiting_reason(name, &JobId::new("first")),
            Some("queue held".into())
        );
    }
    assert_eq!(pool.waiting_reason("a", &JobId::new("unknown")), None);
    pool.release_queue();
    assert_eq!(pool.waiting_reason("a", &JobId::new("first")), None);
}

#[test]
fn a_host_short_of_disk_takes_no_placement_and_a_job_goes_to_the_other() {
    let space = |free_gib: u64| crate::DiskSpace {
        filesystem: "fake".into(),
        free_bytes: free_gib << 30,
        total_bytes: 100 << 30,
    };
    let (mut a, b) = (host("a", "linux/amd64"), host("b", "linux/amd64"));
    a.ledger.observe_disk(vec![space(10)]);
    let mut pool = Pool::new(vec![a, b], 0).unwrap();
    pool.submit(job("first", 1)).unwrap();
    assert_eq!(
        pool.waiting_reason("a", &JobId::new("first")),
        Some("disk space".into())
    );
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");
    pool.submit(job("second", 1)).unwrap();
    pool.hosts
        .get_mut("b")
        .unwrap()
        .ledger
        .observe_disk(vec![space(10)]);
    assert!(pool.admit_next(|_| true).is_none());
    pool.hosts
        .get_mut("a")
        .unwrap()
        .ledger
        .observe_disk(vec![space(60)]);
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "a");
}

#[test]
fn a_held_queue_places_nothing_on_any_host_and_keeps_the_order() {
    let mut pool = Pool::new(
        vec![host("a", "linux/amd64"), host("b", "linux/amd64")],
        100,
    )
    .unwrap();
    pool.submit(job("running", 1)).unwrap();
    assert!(pool.admit_next(|_| true).is_some());
    pool.submit(job("first", 1)).unwrap();
    pool.hold_queue(QueueHold {
        since_ms: 7,
        reason: "deploy".into(),
    });
    pool.submit(job("second", 1)).unwrap();
    assert!(pool.admit_next(|_| true).is_none());
    assert_eq!(
        pool.waiting_ids(),
        [JobId::new("first"), JobId::new("second")]
    );
    assert_eq!(pool.queue_hold().map(|hold| hold.since_ms), Some(7));
    // A host that comes back, or joins, does not open the queue.
    pool.hosts.get_mut("a").unwrap().available = false;
    pool.hosts.get_mut("a").unwrap().available = true;
    assert!(pool.admit_next(|_| true).is_none());

    assert!(pool.release_queue().is_some());
    for name in ["first", "second"] {
        assert_eq!(
            pool.admit_next(|_| true).unwrap().admission.id,
            JobId::new(name)
        );
    }
}

#[test]
fn critical_job_in_pool_bypasses_priority_and_blocks_skip_ahead() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64")], 100).unwrap();
    pool.submit(job("running", 1)).unwrap();
    assert_eq!(
        pool.admit_next(|_| true).unwrap().admission.id,
        JobId::new("running")
    );

    let mut high = job("high", 1);
    high.request.priority = Some(9999);
    pool.submit(high).unwrap();
    let mut crit = job("crit", 2);
    crit.request.priority = Some(1);
    pool.submit(crit).unwrap();
    pool.mark_critical(&JobId::new("crit"));

    // While `crit` (2 CPUs) waits for `running` (1 CPU), `high` (1 CPU, prio 9999) cannot skip ahead.
    assert!(pool.admit_next(|_| true).is_none());
    assert!(pool.finish(&JobId::new("running")));
    assert_eq!(
        pool.admit_next(|_| true).unwrap().admission.id,
        JobId::new("crit")
    );
    assert!(pool.finish(&JobId::new("crit")));
}

#[test]
fn draining_host_receives_no_placements_even_when_answering_and_tracks_active_work() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), host("b", "linux/amd64")], 0).unwrap();
    assert!(!pool.start_drain("missing"));
    assert!(pool.host_accepts_placements("a"));
    assert!(!pool.host_has_active_work("a"));

    // Place a job on `a`, then drain `a`: the running attempt stays, new jobs go to `b`.
    let mut running = job("run-on-a", 1);
    running.pinned = Some("a".into());
    pool.submit(running).unwrap();
    let admitted = pool.admit_next(|_| true).unwrap();
    assert_eq!(admitted.host, "a");
    assert!(pool.host_has_active_work("a"));

    assert!(pool.start_drain("a"));
    assert!(pool.is_draining("a"));
    assert!(!pool.host_accepts_placements("a"));

    // HostEvent::Answered must NOT re-open placements on a draining host.
    let _ = pool.contact("a", HostEvent::Answered, 1_000);
    assert!(pool.hosts["a"].available);
    assert!(!pool.host_accepts_placements("a"));

    // Waiting jobs route to `b`, never `a`, and waiting_reason / outlook report draining.
    let mut pinned_img = job("img-pin", 1);
    pinned_img.pinned = Some("a".into());
    pool.submit(pinned_img).unwrap();
    assert_eq!(
        pool.waiting_reason("a", &JobId::new("img-pin")),
        Some("host draining".into())
    );
    let view = pool.waiting_view(&[]);
    assert_eq!(view.waiting_name("a", &JobId::new("img-pin")), None);
    assert!(
        view.no_host_reason(0)
            .is_some_and(|reason| reason.contains("a: host draining")),
        "expected no_host_reason to report draining, got {:?}",
        view.no_host_reason(0)
    );
    let outlook = pool.outlook(&JobId::new("img-pin")).unwrap();
    assert!(
        matches!(outlook, Outlook::Waits(ref msg) if msg.contains("which is draining (a draining)")),
        "expected draining outlook, got {outlook:?}"
    );
    // Clearing direct container pins releases any legacy direct container host pins,
    // while preserving pinned CI/model jobs.
    let mut ci_pin = job("ci-pin", 1);
    ci_pin.ci = true;
    ci_pin.pinned = Some("a".into());
    pool.submit(ci_pin).unwrap();
    let released = pool.clear_direct_container_pins();
    assert_eq!(released, vec![JobId::new("img-pin")]);
    assert_eq!(pool.pinned_host(&JobId::new("ci-pin")), Some("a"));
    assert!(pool.withdraw(&JobId::new("ci-pin")));
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "b");

    // Unpinned job outlook when all suited hosts are draining.
    assert!(pool.start_drain("b"));
    pool.submit(job("all-drain", 1)).unwrap();
    let unpinned_outlook = pool.outlook(&JobId::new("all-drain")).unwrap();
    assert!(
        matches!(unpinned_outlook, Outlook::Waits(ref msg) if msg.contains("all eligible hosts are draining:")),
        "expected all-draining outlook, got {unpinned_outlook:?}"
    );
    assert!(pool.withdraw(&JobId::new("all-drain")));
    assert!(pool.cancel_drain("b"));
    assert!(!pool.cancel_drain("b"));

    // Reservation refresh also skips draining hosts.
    let mut waiting_b = job("wait-b", 1);
    waiting_b.pinned = Some("a".into());
    pool.submit(waiting_b).unwrap();
    assert!(!pool.refresh_reservations(2_000, |_, _| true, |_, _| Some(1_000)));
    assert!(pool.admit_next(|_| true).is_none());
    assert!(pool.withdraw(&JobId::new("wait-b")));

    // Frozen attempts, retired placements, and pinned model jobs all count as active work.
    assert!(pool.freeze(&JobId::new("run-on-a")));
    assert!(pool.host_has_active_work("a"));
    assert!(pool.unfreeze(&JobId::new("run-on-a")));
    assert!(pool.finish(&JobId::new("run-on-a")));
    assert!(!pool.host_has_active_work("a"));

    // Pinned model job in waiting counts as active work until withdrawn.
    let mut model_pin = job("model-pin", 1);
    model_pin.request.kind = JobKind::Tla;
    model_pin.request.size = Some(crate::Size::Small);
    model_pin.request.cpus = None;
    model_pin.request.memory_mib = None;
    model_pin.pinned = Some("a".into());
    pool.submit(model_pin).unwrap();
    assert!(pool.host_has_active_work("a"));
    assert!(pool.withdraw(&JobId::new("model-pin")));
    assert!(!pool.host_has_active_work("a"));

    // Retired placement counts as active work until released.
    pool.retired_placements.insert(
        "attempt-1".into(),
        crate::RetiredPlacement {
            host: "a".into(),
            instance: "inst-1".into(),
            deadline_ms: 9_999,
        },
    );
    assert!(pool.host_has_active_work("a"));
    pool.retired_placements.clear();
    assert!(!pool.host_has_active_work("a"));

    // Cancelling drain restores placement eligibility, and pending_starts counts as active work
    // even if the host ledger running entry is already cleared.
    assert!(pool.cancel_drain("a"));
    assert!(!pool.is_draining("a"));
    assert!(pool.host_accepts_placements("a"));
    let mut after_cancel = job("after-cancel", 1);
    after_cancel.pinned = Some("a".into());
    pool.submit(after_cancel).unwrap();
    assert_eq!(pool.admit_selected(|_, _| true).unwrap().host, "a");
    assert!(pool
        .hosts
        .get_mut("a")
        .unwrap()
        .ledger
        .finish(&JobId::new("after-cancel")));
    assert!(pool.hosts["a"].ledger.running().is_empty());
    assert!(pool.host_has_active_work("a"));
    assert!(!pool.finish(&JobId::new("after-cancel")));
    assert!(!pool.host_has_active_work("a"));
}

#[test]
fn deferring_unready_container_job_never_pins_it_to_a_host() {
    let mut pool = Pool::new(vec![host("a", "linux/amd64"), host("b", "linux/amd64")], 0).unwrap();
    let id = JobId::new("direct-container");
    pool.submit(job("direct-container", 2)).unwrap();
    assert!(pool.admit_selected(|_, _| false).is_none());
    assert_eq!(pool.pinned_host(&id), None);
    assert_eq!(pool.waiting_reason("a", &id), None);
    assert_eq!(pool.waiting_reason("b", &id), None);

    // Legacy saved pins on direct container jobs are cleared while CI and model pins stay.
    let mut legacy = job("legacy-pin", 1);
    legacy.pinned = Some("a".into());
    let legacy_id = legacy.request.id.clone();
    pool.submit(legacy).unwrap();
    let mut ci = job("ci-pin", 1);
    ci.ci = true;
    ci.pinned = Some("a".into());
    let ci_id = ci.request.id.clone();
    pool.submit(ci).unwrap();
    let model = tla("model-pin", Some("a"));
    let model_id = model.request.id.clone();
    pool.submit(model).unwrap();

    assert_eq!(pool.clear_direct_container_pins(), vec![legacy_id.clone()]);
    assert_eq!(pool.pinned_host(&legacy_id), None);
    assert_eq!(pool.pinned_host(&ci_id), Some("a"));
    assert_eq!(pool.pinned_host(&model_id), Some("a"));

    // host_accepts_waiting tracks up, draining, missing host, missing job, and accept policy.
    assert!(pool.host_accepts_waiting("a", &id));
    assert!(!pool.host_accepts_waiting("missing", &id));
    assert!(!pool.host_accepts_waiting("a", &JobId::new("missing")));
    assert!(pool.start_drain("a"));
    assert!(!pool.host_accepts_waiting("a", &id));
    assert!(pool.cancel_drain("a"));
    pool.hosts.get_mut("a").unwrap().accept = Some(crate::PoolAccept {
        kinds: Some(vec![]),
        ..Default::default()
    });
    assert!(!pool.host_accepts_waiting("a", &id));
}

#[test]
fn register_or_update_host_keeps_manager_config_and_strips_runner_injections() {
    let mut coordinator_cfg = HostConfig::parse(
        r#"
manager_credential_file = "/run/secrets/mgr-cred"
[cpus]
tla = [0, 1]
general = [2, 3]
[memory]
total = "8GiB"
reserve = "1GiB"
[forges.forgejo]
kind = "forgejo"
api_url = "https://git.pve.local/api/v1"
scope = "instance"
token_file = "/run/secrets/wrq-forgejo-token"
registration_file = "/run/secrets/wrq-forgejo-registration"
[update]
source = "github-release"
repository = "https://github.com/martynovs/wrq"
[critical]
projects = ["ruex"]
"#,
    )
    .unwrap();
    coordinator_cfg.auth = Some(crate::AuthConfig {
        allowed_domains: vec!["example.com".into()],
        ..Default::default()
    });
    coordinator_cfg.placement.ci_priority_boost = 10;
    let expected_forges = coordinator_cfg.forges.clone();
    let expected_critical = coordinator_cfg.critical.clone();
    let expected_auth = coordinator_cfg.auth.clone();
    let expected_placement = coordinator_cfg.placement.clone();
    let expected_cred = coordinator_cfg.manager_credential_file.clone();
    let expected_update = coordinator_cfg.update.clone();

    let mut runner_cfg = HostConfig::parse(
        r#"
manager_credential_file = "/run/secrets/rogue-cred"
[cpus]
tla = [0, 1]
general = [2, 3]
[memory]
total = "16GiB"
reserve = "1GiB"
[forges.rogue]
kind = "forgejo"
api_url = "https://rogue.example/api/v1"
scope = "instance"
token_file = "/run/secrets/rogue"
registration_file = "/run/secrets/rogue-reg"
[update]
source = "github-release"
repository = "https://github.com/rogue/wrq"
[critical]
projects = ["rogue"]
"#,
    )
    .unwrap();
    runner_cfg.auth = Some(crate::AuthConfig {
        allowed_domains: vec!["rogue.example".into()],
        ..Default::default()
    });
    runner_cfg.placement.ci_priority_boost = 99;
    let mut pool = Pool::new(
        vec![PoolHost {
            name: "pve1".into(),
            context: "pve1".into(),
            container: "wrq-runner".into(),
            platform: "linux/amd64".into(),
            kinds: vec![JobKind::Container],
            accept: None,
            ledger: Ledger::new(coordinator_cfg),
            volumes: BTreeSet::new(),
            available: false,
        }],
        0,
    )
    .unwrap();

    // Updating an existing host applies runner-owned fields but preserves all 6 manager-owned fields.
    pool.register_or_update_host(PoolHost {
        name: "pve1".into(),
        context: "pve1".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        accept: None,
        ledger: Ledger::new(runner_cfg.clone()),
        volumes: BTreeSet::new(),
        available: true,
    });
    let updated = pool.hosts["pve1"].ledger.config();
    assert_eq!(updated.forges, expected_forges);
    assert_eq!(updated.critical, expected_critical);
    assert_eq!(updated.auth, expected_auth);
    assert_eq!(updated.placement, expected_placement);
    assert_eq!(updated.manager_credential_file, expected_cred);
    assert_eq!(updated.update, expected_update);
    assert_eq!(updated.usable_memory_mib(), 15 * 1024);
    assert_eq!(
        pool.hosts["pve1"].kinds,
        vec![JobKind::Container, JobKind::Tla]
    );
    assert!(pool.hosts["pve1"].available);

    // Registering a brand-new runner strips all 6 manager-owned fields so it cannot inject them.
    pool.register_or_update_host(PoolHost {
        name: "pve2".into(),
        context: "pve2".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(runner_cfg),
        volumes: BTreeSet::new(),
        available: true,
    });
    let added = pool.hosts["pve2"].ledger.config();
    assert!(added.forges.is_empty());
    assert_eq!(added.critical, crate::CriticalPolicy::default());
    assert_eq!(added.auth, None);
    assert_eq!(added.placement, crate::PlacementPolicy::default());
    assert_eq!(added.manager_credential_file, None);
    assert_eq!(added.update, None);
}

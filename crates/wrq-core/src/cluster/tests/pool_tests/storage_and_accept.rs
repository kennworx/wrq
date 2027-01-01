// Storage and accept tests; included in the original test module.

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
        reserve_after: std::time::Duration::from_millis(1),
        reserve_max: std::time::Duration::from_millis(100),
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

// r[verify sched.tmpfs-cap]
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

// r[verify sched.placement]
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
    assert!(pool.release_ineligible_image_pins().is_empty());
    assert!(pool.admit_next(|_| true).is_none());
}

#[test]
fn pool_config_parses_steal_limits_and_rejects_zero_claim_timeout() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("h.toml"),
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let pool_path = dir.path().join("pool.toml");
    fs::write(
        &pool_path,
        concat!(
            "steal_max_cpus = 6\n",
            "steal_max_timeout_secs = 900\n",
            "steal_claim_timeout_secs = 45\n",
            "[steal_priority]\n",
            "\"https://github.com/martynovs/wrq\" = 10\n",
            "[[hosts]]\n",
            "name = \"h1\"\n",
            "context = \"local\"\n",
            "platform = \"linux/amd64\"\n",
            "kinds = [\"container\"]\n",
            "config = \"h.toml\"\n",
        ),
    )
    .unwrap();
    let loaded = load_configured_pool(&pool_path).unwrap();
    assert_eq!(loaded.steal.max_cpus, 6);
    assert_eq!(loaded.steal.max_timeout_secs, 900);
    assert_eq!(loaded.steal.claim_timeout_secs, 45);
    assert_eq!(
        loaded
            .steal
            .priority
            .get("https://github.com/martynovs/wrq"),
        Some(&10)
    );

    fs::write(
        &pool_path,
        concat!(
            "steal_claim_timeout_secs = 0\n",
            "[[hosts]]\n",
            "name = \"h1\"\n",
            "context = \"local\"\n",
            "platform = \"linux/amd64\"\n",
            "kinds = [\"container\"]\n",
            "config = \"h.toml\"\n",
        ),
    )
    .unwrap();
    assert!(load_configured_pool(&pool_path).is_err());
}

// r[verify cluster.peer-freshness]
// r[verify cluster.peer-selection]
#[test]
fn priority_selector_ranks_fresh_views_ties_randomly_skips_active_and_respects_local_jobs() {
    let mut pool = local_pool_4cpu();
    let mut cfg = StealConfig::default();
    cfg.max_cpus = 4;
    cfg.max_timeout_secs = 1800;
    cfg.priority
        .insert("https://github.com/martynovs/wrq".into(), 10);
    cfg.priority
        .insert("https://github.com/martynovs/other".into(), 10);

    let views = vec![
        PeerQueueView {
            peer_id: "peer-stale".into(),
            peer_name: "stale-friend".into(),
            stale: true,
            last_fresh_ms: 0,
            entries: vec![entry(
                "s1",
                "https://github.com/martynovs/wrq",
                2,
                1024,
                600,
            )],
        },
        PeerQueueView {
            peer_id: "peer-fresh".into(),
            peer_name: "fresh-friend".into(),
            stale: false,
            last_fresh_ms: 1000,
            entries: vec![
                entry("low", "https://github.com/someone/low", 2, 1024, 600),
                entry("hi-a", "https://github.com/martynovs/wrq", 2, 1024, 600),
                entry("hi-b", "https://github.com/martynovs/other", 2, 1024, 600),
                entry(
                    "too-long",
                    "https://github.com/martynovs/wrq",
                    2,
                    1024,
                    3600,
                ),
            ],
        },
    ];

    let mut exec = PeerExecutorState::new("local-mgr");
    let pick0 = select_steal_candidate(&pool, &views, &cfg, &exec, 0).unwrap();
    let pick1 = select_steal_candidate(&pool, &views, &cfg, &exec, 1).unwrap();
    assert_eq!(pick0.peer_id, "peer-fresh");
    assert_eq!(pick0.priority, 10);
    assert_eq!(pick0.entry.entry_id, "hi-a");
    assert_eq!(pick1.entry.entry_id, "hi-b");

    // Once hi-a has a live placeholder, selector must not re-select hi-a; it picks hi-b.
    exec.reserve_placeholder(&mut pool, &cfg, &pick0, "ph-a")
        .unwrap();
    let next = select_steal_candidate(&pool, &views, &cfg, &exec, 0).unwrap();
    assert_eq!(next.entry.entry_id, "hi-b");

    // With 4 CPUs reserved (max_cpus = 4), no further entry is selected.
    exec.reserve_placeholder(&mut pool, &cfg, &next, "ph-b")
        .unwrap();
    assert!(select_steal_candidate(&pool, &views, &cfg, &exec, 0).is_none());

    // Release both and verify waiting local job blocks stealing.
    assert!(exec.release_unaccepted(&mut pool, "ph-a"));
    assert!(exec.release_unaccepted(&mut pool, "ph-b"));
    assert!(!exec.release_unaccepted(&mut pool, "missing"));
    assert!(!pool.release_steal_placeholder("unknown-host", "ph-a"));

    let local_job = PoolJob {
        request: JobRequest {
            id: JobId::new("local-j1"),
            kind: JobKind::Container,
            size: None,
            cpus: Some(2),
            memory_mib: Some(1024),
            priority: None,
        },
        name: Some("local".into()),
        source: None,
        platforms: Some(vec!["linux/amd64".into()]),
        volumes: BTreeSet::new(),
        pinned: None,
        requires_privileged: false,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        ci: false,
    };
    pool.submit(local_job).unwrap();
    assert!(select_steal_candidate(&pool, &views, &cfg, &exec, 0).is_none());

    // Cover has_waiting_local_for_host and reserve_steal_placeholder edge cases.
    assert!(pool.has_waiting_local_for_host("nonexistent-host"));
    assert!(pool
        .reserve_steal_placeholder(
            "local-1",
            "ph-bad-plat",
            JobKind::Container,
            "linux/arm64",
            1,
            512
        )
        .is_none());
    pool.hold_queue(wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis(1),
        reason: "maint".into(),
    });
    assert!(pool.has_waiting_local_for_host("local-1"));
    let _ = pool.release_queue();
    let _ = pool.withdraw(&JobId::new("local-j1"));
    assert!(pool
        .reserve_steal_placeholder(
            "local-1",
            "ph-arm",
            JobKind::Container,
            "linux/arm64",
            1,
            512
        )
        .is_none());
    assert!(pool
        .reserve_steal_placeholder(
            "local-1",
            "ph-oom",
            JobKind::Container,
            "linux/amd64",
            1,
            999_999
        )
        .is_none());
}

// r[verify cluster.peer-placeholder]
#[test]
fn placeholder_reserves_local_ledger_blocks_overcommit_and_enforces_timeouts_and_restart() {
    let mut pool = local_pool_4cpu();
    let cfg = StealConfig {
        max_cpus: 4,
        max_timeout_secs: 1800,
        claim_timeout_secs: 30,
        priority: BTreeMap::new(),
        allow_model_checks: false,
    };
    let owner = SecretKey::generate().public();
    let view = PeerQueueView {
        peer_id: owner.to_string(),
        peer_name: "friend".into(),
        stale: false,
        last_fresh_ms: 1000,
        entries: vec![entry(
            "e1",
            "https://github.com/martynovs/wrq",
            3,
            2048,
            600,
        )],
    };
    let mut exec = PeerExecutorState::new("local-mgr");
    let cand = select_steal_candidate(&pool, &[view], &cfg, &exec, 0).unwrap();

    let ph = exec
        .reserve_placeholder(&mut pool, &cfg, &cand, "ph-1")
        .expect("reserve 3 CPUs");
    assert_eq!(ph.stage, StealPlaceholderStage::Reserved);
    assert_eq!(ph.cpus, 3);
    assert_eq!(exec.active_steal_cpus(), 3);
    // Duplicate placeholder id is refused.
    assert!(exec
        .reserve_placeholder(&mut pool, &cfg, &cand, "ph-1")
        .is_none());

    // Local job needing 2 CPUs cannot overcommit while placeholder holds 3 of 4 CPUs.
    let local_job = PoolJob {
        request: JobRequest {
            id: JobId::new("local-2c"),
            kind: JobKind::Container,
            size: None,
            cpus: Some(2),
            memory_mib: Some(1024),
            priority: None,
        },
        name: Some("local".into()),
        source: None,
        platforms: Some(vec!["linux/amd64".into()]),
        volumes: BTreeSet::new(),
        pinned: None,
        requires_privileged: false,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        ci: false,
    };
    pool.submit(local_job).unwrap();
    assert!(pool.admit_next(|_| true).is_none());

    // Claim timeout (30 s) releases Claimed placeholder and frees CPUs so local job admits.
    exec.mark_claimed("ph-1", "claim-1", 10_000).unwrap();
    assert_eq!(exec.placeholder_views()[0].stage, "claimed");
    assert!(exec.expire_claim_timeouts(&mut pool, 30, 39_999).is_empty());
    assert_eq!(
        exec.expire_claim_timeouts(&mut pool, 30, 40_000),
        vec!["ph-1".to_owned()]
    );
    assert_eq!(exec.active_steal_cpus(), 0);
    assert!(exec.placeholder_views().is_empty());
    assert!(pool.admit_next(|_| true).is_some());

    // Restart releases unaccepted Reserved placeholders automatically.
    assert!(pool.finish(&JobId::new("local-2c")));
    let _ = exec
        .reserve_placeholder(&mut pool, &cfg, &cand, "ph-2")
        .unwrap();
    assert_eq!(
        exec.recover_after_restart(&mut pool, None),
        vec!["ph-2".to_owned()]
    );
    assert_eq!(exec.active_steal_cpus(), 0);

    // Cover all StealPlaceholderStage::as_str variants.
    assert_eq!(StealPlaceholderStage::Reserved.as_str(), "reserved");
    assert_eq!(StealPlaceholderStage::Claimed.as_str(), "claimed");
    assert_eq!(StealPlaceholderStage::Accepted.as_str(), "accepted");
    assert_eq!(StealPlaceholderStage::Fetching.as_str(), "fetching");
    assert_eq!(StealPlaceholderStage::Running.as_str(), "running");
    assert_eq!(StealPlaceholderStage::Finished.as_str(), "finished");
    assert_eq!(StealPlaceholderStage::Released.as_str(), "released");
}

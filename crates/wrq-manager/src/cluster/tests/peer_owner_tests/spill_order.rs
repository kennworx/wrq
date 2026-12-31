#[test]
fn spill_order_parses_validates_and_controls_elastic_demand() {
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
            "spill_order = [\"local\", \"peers\"]\n",
            "peer_after_secs = 20\n",
            "peer_queue_stale_secs = 45\n",
            "max_steal_failures_per_peer = 2\n",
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
    assert_eq!(
        loaded.spill_order,
        vec![SpillDestination::Local, SpillDestination::Peers]
    );
    assert_eq!(loaded.peer_sync.peer_after_secs, 20);
    assert_eq!(loaded.peer_sync.peer_queue_stale_secs, 45);
    assert_eq!(loaded.peer_sync.max_steal_failures_per_peer, 2);

    // Duplicate spill_order rejected.
    fs::write(
        &pool_path,
        concat!(
            "spill_order = [\"local\", \"local\"]\n",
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

    // When spill_order omits Elastic, waiting jobs do NOT trigger elastic scale-out.
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coord =
        Manager::open_pool(store, dir.path().join("root"), loaded.pool, 30_000).unwrap();
    let tpl = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    coord.set_elastic_groups(vec![ElasticGroupConfig {
        name: "gcp".into(),
        provider: "fake".into(),
        project: "p".into(),
        zone: "z".into(),
        zones: vec!["z".into()],
        instance_group: "mig".into(),
        instance_template: None,
        provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
        platform: "linux/amd64".into(),
        host_template: tpl,
        kinds: vec![JobKind::Container],
        min_hosts: 0,
        max_hosts: 2,
        scale_out_after_secs: 60,
        idle_secs: 300,
        max_host_hours_per_day: 24,
        credentials_file: None,
    }]);
    coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .submit(PoolJob {
            request: JobRequest {
                id: JobId::new("j-spill"),
                kind: JobKind::Container,
                size: None,
                cpus: Some(2),
                memory_mib: Some(1024),
                priority: None,
            },
            name: Some("gate".into()),
            source: None,
            platforms: Some(vec!["linux/amd64".into()]),
            volumes: BTreeSet::new(),
            pinned: None,
            requires_privileged: false,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            ci: false,
        })
        .unwrap();
    let job: Job = serde_json::from_value(serde_json::json!({
        "id": "j-spill",
        "source": Source {
            project: "wrq".into(),
            worktree: "/tmp/wt".into(),
            agent: None,
            branch: None,
            repository: None,
            owner: None,
        },
        "name": "gate",
        "job_file": "",
        "args": [],
        "tree": "/tmp/wt",
        "phase": Phase::Queued,
        "outcome": null,
        "submitted_at":"1970-01-01T00:00:00.000Z",
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until":"1970-01-01T00:00:00.000Z"
    }))
    .unwrap();
    coord.state.jobs.insert("j-spill".into(), job);

    // Without Elastic in spill_order: unmet_jobs = 0, desired = 0.
    coord.set_spill_order(vec![SpillDestination::Local, SpillDestination::Peers]);
    let targets = coord.evaluate_elastic_dry_run(100_000);
    assert_eq!(targets[0].unmet_jobs, 0);
    assert_eq!(targets[0].desired_hosts, 0);

    // With Elastic in spill_order: unmet_jobs = 1, desired = 1.
    coord.set_spill_order(vec![
        SpillDestination::Local,
        SpillDestination::Peers,
        SpillDestination::Elastic,
    ]);
    let targets = coord.evaluate_elastic_dry_run(100_000);
    assert_eq!(targets[0].unmet_jobs, 1);
    assert_eq!(targets[0].desired_hosts, 1);

    // Once j-spill is Offered/Stolen on a peer, elastic unmet demand drops back to 0.
    let archive_path = dir.path().join("spill.tar.gz");
    fs::write(&archive_path, b"spill").unwrap();
    let meta = vec![claimable("j-spill", archive_path, sha256_bytes(b"spill"))];
    let peer = SecretKey::generate().public();
    let publisher = PeerQueuePublisher::new(PeerQueueSyncConfig::default());
    let blobs = PeerBlobRegistry::new();
    let (granted, _) = coord
        .state
        .peer_owner
        .handle_claim(
            &publisher,
            &blobs,
            peer,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer, "j-spill"),
                placeholder_id: "ph-s".into(),
            },
            &meta,
            100_000,
        )
        .unwrap();
    assert!(granted.granted);
    let targets = coord.evaluate_elastic_dry_run(100_000);
    assert_eq!(targets[0].unmet_jobs, 0);
    assert_eq!(targets[0].desired_hosts, 0);
}

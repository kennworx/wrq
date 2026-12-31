// r[verify cluster.runner-enrollment]
// r[verify cluster.runner-binding]
#[tokio::test]
async fn runtime_iroh_enrollment_survives_restart_and_refuses_mismatch_and_departure() {
    let dir = TempDir::new().unwrap();
    let pool_toml = write_elastic_pool(
        &dir,
        "[[elastic]]\nname = \"gcp-small\"\nprovider = \"gce\"\nproject = \"my-gcp-project\"\nzone = \"europe-west4-a\"\ninstance_group = \"wrq-elastic-small\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 4\ncredentials_file = \"sa.json\"\n",
    );
    let configured = load_configured_pool(&pool_toml).unwrap();
    let mgr_key = SecretKey::generate();
    let audience = mgr_key.public().to_string();
    let verifier: Arc<dyn EnrollmentVerifier> =
        Arc::new(GceJwtVerifier::with_static_jwks(&test_jwks_json("k1")).unwrap());
    let static_hosts: std::collections::BTreeSet<String> =
        configured.pool.hosts.keys().cloned().collect();
    let authority = Arc::new(EnrollmentAuthority::new(
        configured.elastic_groups.clone(),
        static_hosts.clone(),
        Arc::clone(&verifier),
        EnrolledHosts::default(),
        audience.clone(),
    ));

    let hub = Arc::new(
        QuicRunnerHub::bind_iroh_with_enrollment(
            mgr_key.clone(),
            IrohRelayConfig::Disabled,
            BTreeMap::new(),
            Some(Arc::clone(&authority)),
            "mgr-elastic".into(),
            "runner-tok".into(),
        )
        .await
        .unwrap(),
    );
    let hub_addr = hub.iroh_addr().unwrap();
    let now = now_unix_secs();

    let mk_hello = |host: &str, cred: Option<String>| Hello {
        protocol_version: PROTOCOL_VERSION,
        capabilities: CAP_EXEC_V1 | CAP_TELEMETRY_V1,
        host: host.to_owned(),
        instance: host.to_owned(),
        runner_version: "0.1.0-test".to_owned(),
        auth_token: "runner-tok".to_owned(),
        host_config_json: None,
        platform: String::new(),
        kinds: Vec::new(),
        enrollment_credential: cred,
    };

    let vm1_key = SecretKey::generate();
    let other_key = SecretKey::generate();

    // 1. Unenrolled host without credential is refused.
    assert!(IrohRunnerClient::connect(
        vm1_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        mk_hello("wrq-vm-1", None),
    )
    .await
    .is_err());

    // 2. Wrong project/zone or expired JWT is refused.
    let wrong_proj = sign_test_jwt(
        "RS256",
        "k1",
        &audience,
        now + 300,
        now,
        "wrong-proj",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(IrohRunnerClient::connect(
        vm1_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        mk_hello("wrq-vm-1", Some(wrong_proj)),
    )
    .await
    .is_err());

    let expired_jwt = sign_test_jwt(
        "RS256",
        "k1",
        &audience,
        now - 10,
        now - 60,
        "my-gcp-project",
        "europe-west4-a",
        "wrq-vm-1",
    );
    assert!(IrohRunnerClient::connect(
        vm1_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        mk_hello("wrq-vm-1", Some(expired_jwt)),
    )
    .await
    .is_err());

    // 3. Valid JWT enrolls wrq-vm-1 live without restarting the coordinator.
    let valid_jwt = sign_test_jwt(
        "RS256",
        "k1",
        &audience,
        now + 300,
        now,
        "my-gcp-project",
        "europe-west4-a",
        "wrq-vm-1",
    );
    let (vm1_client, welcome) = IrohRunnerClient::connect(
        vm1_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        mk_hello("wrq-vm-1", Some(valid_jwt.clone())),
    )
    .await
    .unwrap();
    assert_eq!(welcome.manager_id, "mgr-elastic");

    for _ in 0..50 {
        if hub.is_connected("wrq-vm-1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hub.is_connected("wrq-vm-1"));

    // Sync into coordinator pool and persist to SQLite.
    let coord_root = dir.path().join("coord");
    fs::create_dir_all(&coord_root).unwrap();
    let db_path = coord_root.join("state.sqlite");
    let store = SqliteStore::open(&db_path).unwrap();
    let mut coord =
        Manager::open_pool(store, coord_root.clone(), configured.pool.clone(), 1000).unwrap();
    let mut remotes = Runners::new();
    let mut epoch = 0u64;
    let synced = sync_registered_runners(&mut coord, &mut remotes, &hub, &mut epoch).unwrap();
    assert_eq!(synced, 1);
    assert!(coord
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("wrq-vm-1"));
    assert!(coord.state.enrolled_hosts.is_active("wrq-vm-1"));

    // 4. Mismatched identity: another key presenting valid JWT for wrq-vm-1 is refused!
    assert!(IrohRunnerClient::connect(
        other_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        mk_hello("wrq-vm-1", Some(valid_jwt.clone())),
    )
    .await
    .is_err());

    // 5. Same endpoint_id trying to enroll as a different instance name is refused!
    let vm2_jwt = sign_test_jwt(
        "RS256",
        "k1",
        &audience,
        now + 300,
        now,
        "my-gcp-project",
        "europe-west4-a",
        "wrq-vm-2",
    );
    assert!(authority
        .enroll_connecting_runner(vm1_key.public(), "wrq-vm-2", &vm2_jwt, now)
        .is_err());

    // 5b. Elastic instance_name colliding with a static host ("local-1") is refused,
    // and idempotent re-enrollment with the same endpoint_id succeeds.
    let static_collision_jwt = sign_test_jwt(
        "RS256",
        "k1",
        &audience,
        now + 300,
        now,
        "my-gcp-project",
        "europe-west4-a",
        "local-1",
    );
    assert!(authority
        .enroll_connecting_runner(other_key.public(), "local-1", &static_collision_jwt, now)
        .is_err());
    let re_enrolled = authority
        .enroll_connecting_runner(vm1_key.public(), "wrq-vm-1", &valid_jwt, now)
        .unwrap();
    assert_eq!(re_enrolled.host, "wrq-vm-1");

    // 6. Manager restart retains wrq-vm-1 and its bound endpoint_id without editing pool.toml!
    vm1_client.close();
    hub.shutdown();
    drop(coord);

    let reloaded_cfg = load_configured_pool(&pool_toml).unwrap();
    let restarted_store = SqliteStore::open(&db_path).unwrap();
    let mut restarted = Manager::open_pool(
        restarted_store,
        coord_root.clone(),
        reloaded_cfg.pool.clone(),
        1000,
    )
    .unwrap();
    assert!(restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("wrq-vm-1"));
    assert_eq!(
        restarted
            .state
            .enrolled_hosts
            .active_identities()
            .get(&vm1_key.public())
            .map(String::as_str),
        Some("wrq-vm-1")
    );

    // Reopen hub with persisted enrolled_hosts: wrq-vm-1 reconnects cleanly even without re-sending JWT,
    // and coordinator's [[elastic]] template/kinds override any untrusted self-reported Hello fields!
    let restarted_auth = Arc::new(EnrollmentAuthority::new(
        reloaded_cfg.elastic_groups.clone(),
        static_hosts,
        Arc::clone(&verifier),
        restarted.state.enrolled_hosts.clone(),
        audience.clone(),
    ));
    let hub2 = Arc::new(
        QuicRunnerHub::bind_iroh_with_enrollment(
            mgr_key,
            IrohRelayConfig::Disabled,
            BTreeMap::new(),
            Some(Arc::clone(&restarted_auth)),
            "mgr-elastic".into(),
            "runner-tok".into(),
        )
        .await
        .unwrap(),
    );
    let hub2_addr = hub2.iroh_addr().unwrap();
    let mut untrusted_hello = mk_hello("wrq-vm-1", None);
    untrusted_hello.platform = "linux/arm64".into();
    untrusted_hello.kinds = vec![wrq_core::JobKind::Tla, wrq_core::JobKind::Quint];
    let (vm1_reconnected, _) = IrohRunnerClient::connect(
        vm1_key.clone(),
        IrohRelayConfig::Disabled,
        hub2_addr.clone(),
        untrusted_hello,
    )
    .await
    .unwrap();
    for _ in 0..50 {
        if hub2.is_connected("wrq-vm-1") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hub2.is_connected("wrq-vm-1"));
    let connected_vm1 = hub2
        .connected_hosts()
        .into_iter()
        .find(|r| r.host == "wrq-vm-1")
        .unwrap();
    assert_eq!(connected_vm1.platform, "linux/amd64");
    assert_eq!(connected_vm1.kinds, vec![wrq_core::JobKind::Container]);
    assert!(connected_vm1.host_config.is_some());

    // 7. Clean departure requires draining + removable (or lost), revokes identity, removes host
    // from pool, and refuses future reconnects.
    assert!(restarted
        .depart_enrolled_host(Some(&hub2), "wrq-vm-1")
        .is_err());
    restarted.start_drain_host(Some(&hub2), "wrq-vm-1").unwrap();
    assert!(restarted
        .try_mark_host_removable(Some(&hub2), "wrq-vm-1")
        .unwrap());
    restarted
        .depart_enrolled_host(Some(&hub2), "wrq-vm-1")
        .unwrap();
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("wrq-vm-1"));
    assert!(!restarted.state.enrolled_hosts.is_active("wrq-vm-1"));
    assert!(restarted
        .depart_enrolled_host(Some(&hub2), "nonexistent")
        .is_err());

    assert!(IrohRunnerClient::connect(
        vm1_key,
        IrohRelayConfig::Disabled,
        hub2_addr,
        mk_hello("wrq-vm-1", Some(valid_jwt)),
    )
    .await
    .is_err());

    vm1_reconnected.close();
    hub2.shutdown();

    // 8. Restart after departure keeps the departed host out of the pool (both static+elastic and elastic-only).
    let final_store = SqliteStore::open(&db_path).unwrap();
    let final_coord =
        Manager::open_pool(final_store, coord_root.clone(), reloaded_cfg.pool, 1000).unwrap();
    assert!(!final_coord
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("wrq-vm-1"));
    assert!(final_coord.state.enrolled_hosts.hosts["wrq-vm-1"].departed);
    drop(final_coord);

    // Elastic-only restart (Pool::empty) retains active enrolled hosts and prunes departed ones.
    let elastic_only_root = dir.path().join("elastic-only");
    fs::create_dir_all(&elastic_only_root).unwrap();
    let eo_db = elastic_only_root.join("state.sqlite");
    let eo_store = SqliteStore::open(&eo_db).unwrap();
    let mut eo_coord = Manager::open_pool(
        eo_store,
        elastic_only_root.clone(),
        wrq_core::Pool::empty(100),
        1000,
    )
    .unwrap();
    let host_tpl = reloaded_cfg.elastic_groups[0].host_template.clone();
    for (name, departed) in [("vm-live", false), ("vm-gone", true)] {
        eo_coord
            .state
            .pool
            .as_mut()
            .unwrap()
            .register_or_update_host(wrq_core::PoolHost {
                name: name.to_owned(),
                context: name.to_owned(),
                container: "wrq-runner".to_owned(),
                platform: "linux/amd64".to_owned(),
                kinds: vec![wrq_core::JobKind::Container],
                accept: None,
                ledger: wrq_core::Ledger::new(host_tpl.clone()),
                volumes: std::collections::BTreeSet::new(),
                available: true,
            });
        eo_coord.state.enrolled_hosts.hosts.insert(
            name.to_owned(),
            crate::enrollment::EnrolledHost {
                host: name.to_owned(),
                group: "gcp-small".to_owned(),
                endpoint_id: SecretKey::generate().public().to_string(),
                platform: "linux/amd64".to_owned(),
                kinds: vec![wrq_core::JobKind::Container],
                host_config: host_tpl.clone(),
                enrolled_at_secs: 1,
                departed,
                phase: if departed {
                    crate::enrollment::ElasticHostPhase::Departed
                } else {
                    crate::enrollment::ElasticHostPhase::Serving
                },
            },
        );
    }
    let eo_state = eo_coord.state.clone();
    drop(eo_coord);
    let mut eo_save = SqliteStore::open(&eo_db).unwrap();
    crate::Store::save(&mut eo_save, &eo_state).unwrap();
    drop(eo_save);

    let eo_reopen = SqliteStore::open(&eo_db).unwrap();
    let eo_restarted = Manager::open_pool(
        eo_reopen,
        elastic_only_root,
        wrq_core::Pool::empty(100),
        1000,
    )
    .unwrap();
    let eo_hosts = &eo_restarted.state.pool.as_ref().unwrap().hosts;
    assert!(eo_hosts.contains_key("vm-live"));
    assert!(!eo_hosts.contains_key("vm-gone"));
}

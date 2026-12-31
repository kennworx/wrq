// r[verify cluster.elastic-scale]
#[tokio::test]
async fn elastic_host_drain_blocks_placements_and_refuses_removable_while_work_remains() {
    use crate::enrollment::{ElasticHostPhase, EnrolledHost};
    use crate::{Job, Source};
    use std::collections::BTreeSet;
    use wrq_core::{HostConfig, HostEvent, JobKind, Ledger, Pool, PoolHost};
    use wrq_runner::Phase;

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("state.sqlite");
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();

    let mut host_tpl = HostConfig::parse(
        "[cpus]\ntla = [0]\ngeneral = [1]\n[memory]\ntotal = \"4GiB\"\nreserve = \"1GiB\"\n",
    )
    .unwrap();
    let static_host = PoolHost {
        name: "static-1".into(),
        context: "local".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        accept: None,
        ledger: Ledger::new(host_tpl.clone()),
        volumes: BTreeSet::new(),
        available: true,
    };
    let store = SqliteStore::open(&db_path).unwrap();
    let mut coord = Manager::open_pool(
        store,
        root.clone(),
        Pool::new(vec![static_host.clone()], 100).unwrap(),
        1000,
    )
    .unwrap();

    // Enroll elastic host `vm-drain` into both pool and enrolled_hosts.
    host_tpl.admit_by_load.start_confirm_secs = 0;
    host_tpl.admit_by_load.reserve_after_secs = 47;
    host_tpl.admit_by_load.warmup_secs = 23;
    let ep_id = SecretKey::generate().public();
    let elastic_pool_host = PoolHost {
        name: "vm-drain".into(),
        context: "vm-drain".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        accept: None,
        ledger: Ledger::new(host_tpl.clone()),
        volumes: BTreeSet::new(),
        available: true,
    };
    coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .register_or_update_host(elastic_pool_host);
    coord.state.enrolled_hosts.hosts.insert(
        "vm-drain".into(),
        EnrolledHost {
            host: "vm-drain".into(),
            group: "gcp-small".into(),
            endpoint_id: ep_id.to_string(),
            platform: "linux/amd64".into(),
            kinds: vec![JobKind::Container, JobKind::Tla],
            host_config: host_tpl.clone(),
            enrolled_at_secs: 100,
            departed: false,
            phase: ElasticHostPhase::Serving,
        },
    );

    // Build an enrollment authority + hub to test phase synchronization.
    let group = crate::pool_config::ElasticGroupConfig {
        name: "gcp-small".into(),
        provider: "gce".into(),
        project: "my-proj".into(),
        zone: "us-central1-a".into(),
        zones: vec!["us-central1-a".into()],
        instance_group: "wrq-ig".into(),
        instance_template: None,
        provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
        platform: "linux/amd64".into(),
        host_template: host_tpl.clone(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        min_hosts: 0,
        max_hosts: 2,
        scale_out_after_secs: 60,
        idle_secs: 300,
        max_host_hours_per_day: 24,
        credentials_file: None,
    };
    let verifier = Arc::new(GceJwtVerifier::with_static_jwks(&test_jwks_json("k1")).unwrap());
    let auth = Arc::new(EnrollmentAuthority::new(
        vec![group],
        BTreeSet::from(["static-1".to_owned()]),
        verifier,
        coord.state.enrolled_hosts.clone(),
        "wrq-test".into(),
    ));
    let hub = Arc::new(
        QuicRunnerHub::bind_iroh_with_enrollment(
            SecretKey::generate(),
            IrohRelayConfig::Disabled,
            BTreeMap::new(),
            Some(auth.clone()),
            "mgr-drain".into(),
            "runner-tok".into(),
        )
        .await
        .unwrap(),
    );

    // Invalid transitions before draining.
    assert!(coord.cancel_drain_host(Some(&hub), "vm-drain").is_err());
    assert!(coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .is_err());
    assert!(coord.start_drain_host(Some(&hub), "nonexistent").is_err());
    assert!(coord
        .try_mark_host_removable(Some(&hub), "nonexistent")
        .is_err());

    // Start drain: pool stops accepting placements even after HostEvent::Answered.
    coord.start_drain_host(Some(&hub), "vm-drain").unwrap();
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Draining
    );
    assert_eq!(
        auth.host_record("vm-drain").unwrap().effective_phase(),
        ElasticHostPhase::Draining
    );
    {
        let pool = coord.state.pool.as_mut().unwrap();
        let _ = pool.contact("vm-drain", HostEvent::Answered, 5_000);
        assert!(!pool.host_accepts_placements("vm-drain"));
    }

    // Cancel drain restores Serving, then re-drain for removable checks.
    coord.cancel_drain_host(Some(&hub), "vm-drain").unwrap();
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Serving
    );
    assert!(coord
        .state
        .pool
        .as_ref()
        .unwrap()
        .host_accepts_placements("vm-drain"));
    coord.start_drain_host(Some(&hub), "vm-drain").unwrap();
    // Idempotent second start_drain succeeds.
    coord.start_drain_host(Some(&hub), "vm-drain").unwrap();

    // Helper to build a minimal Job record on `vm-drain`.
    let make_job = |id: &str, phase: Phase| -> Job {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "source": Source {
                project: "test-proj".into(),
                worktree: "/tmp/wt".into(),
                agent: None,
                branch: Some("main".into()),
                repository: None,
                owner: None,
            },
            "name": "test",
            "job_file": "",
            "args": [],
            "tree": root,
            "phase": phase,
            "outcome": null,
            "submitted_at":"1970-01-01T00:00:00.001Z",
            "cpu_ids": [],
            "attempt": null,
            "fault": null,
            "host": "vm-drain",
            "lease_until":"1970-01-01T00:00:00.000Z"
        }))
        .unwrap()
    };

    // 1. Active attempts (Running, Stopping, cleaning_up, host_lost_cpu_hold) block removable,
    // while a running job on another host (`static-1`) does not.
    let mut other_host_job = make_job("job-other", Phase::Running);
    other_host_job.host = Some("static-1".into());
    coord.state.jobs.insert("job-other".into(), other_host_job);
    assert!(!coord.host_has_active_work("vm-drain"));

    coord
        .state
        .jobs
        .insert("job-run".into(), make_job("job-run", Phase::Running));
    assert!(coord.host_has_active_work("vm-drain"));
    assert!(!coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .unwrap());
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Draining
    );
    coord.state.jobs.get_mut("job-run").unwrap().phase = Phase::Stopping;
    assert!(coord.host_has_active_work("vm-drain"));
    coord.state.jobs.get_mut("job-run").unwrap().phase = Phase::Ended;
    coord.state.jobs.get_mut("job-run").unwrap().cleaning_up = true;
    assert!(coord.host_has_active_work("vm-drain"));
    coord.state.jobs.get_mut("job-run").unwrap().cleaning_up = false;
    coord
        .state
        .jobs
        .get_mut("job-run")
        .unwrap()
        .host_lost_cpu_hold = true;
    assert!(coord.host_has_active_work("vm-drain"));
    coord
        .state
        .jobs
        .get_mut("job-run")
        .unwrap()
        .host_lost_cpu_hold = false;
    assert!(!coord.host_has_active_work("vm-drain"));

    // Static host drain and cancel-drain work without requiring enrollment.
    coord.start_drain_host(Some(&hub), "static-1").unwrap();
    assert!(coord.state.pool.as_ref().unwrap().is_draining("static-1"));
    coord.cancel_drain_host(Some(&hub), "static-1").unwrap();
    assert!(!coord.state.pool.as_ref().unwrap().is_draining("static-1"));

    // 2. Unsettled placement preparation blocks removable while active, NOT once Ended.
    let mut prep_job = make_job("job-prep", Phase::Queued);
    prep_job.placement_preparation = Some(crate::pool_placement_lease::Preparation::new(
        "inst-1".into(),
        10,
    ));
    coord.state.jobs.insert("job-prep".into(), prep_job);
    assert!(!coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .unwrap());
    // When the job finishes normally, placement_preparation may remain on the ended record
    // and must NOT block host removal.
    coord.state.jobs.get_mut("job-prep").unwrap().phase = Phase::Ended;
    assert!(!coord.host_has_active_work("vm-drain"));
    coord
        .state
        .jobs
        .get_mut("job-prep")
        .unwrap()
        .placement_preparation = None;

    // 3. Unsettled placement lease blocks removable.
    let mut lease_job = make_job("job-lease", Phase::Queued);
    lease_job.placement_lease = Some(
        serde_json::from_value(serde_json::json!({
            "grant": {
                "instance": "inst-1",
                "deadline": "1970-01-01T00:00:00.500Z"
            },
            "renew_at": 250
        }))
        .unwrap(),
    );
    coord.state.jobs.insert("job-lease".into(), lease_job);
    assert!(!coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .unwrap());
    coord
        .state
        .jobs
        .get_mut("job-lease")
        .unwrap()
        .placement_lease = None;

    // 4. Pinned checkpoint (paused TLA/Quint job) blocks removable.
    let mut paused_job = make_job("job-ckpt", Phase::Paused);
    paused_job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: "att-ckpt".into(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    coord.state.jobs.insert("job-ckpt".into(), paused_job);
    assert!(!coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .unwrap());
    coord.state.jobs.get_mut("job-ckpt").unwrap().phase = Phase::Ended;
    coord.state.jobs.get_mut("job-ckpt").unwrap().checkpoint = None;

    // Once all work is zero, try_mark_host_removable succeeds and persists Removable.
    assert!(coord
        .try_mark_host_removable(Some(&hub), "vm-drain")
        .unwrap());
    assert_eq!(
        coord.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Removable
    );
    assert_eq!(
        auth.host_record("vm-drain").unwrap().effective_phase(),
        ElasticHostPhase::Removable
    );
    // Cannot drain or cancel-drain from Removable.
    assert!(coord.start_drain_host(Some(&hub), "vm-drain").is_err());
    assert!(coord.cancel_drain_host(Some(&hub), "vm-drain").is_err());

    // Restart with a contact policy read from typed numeric columns.
    drop(coord);
    let db = rusqlite::Connection::open(&db_path).unwrap();
    let silent_after: i64 = db
        .query_row(
            "SELECT value__host_config__contact__silent_after_secs
             FROM ledger_state__value__enrolled_hosts__hosts WHERE item_key='vm-drain'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(silent_after, 30);
    db.execute(
        "UPDATE ledger_state__value__enrolled_hosts__hosts
         SET value__host_config__contact__silent_after_secs=17,
             value__host_config__contact__down_after_secs=55,
             value__host_config__contact__lost_grace_secs=83
         WHERE item_key='vm-drain'",
        [],
    )
    .unwrap();
    drop(db);
    let reopen = SqliteStore::open(&db_path).unwrap();
    let mut restarted = Manager::open_pool(
        reopen,
        root.clone(),
        Pool::new(vec![static_host], 100).unwrap(),
        1000,
    )
    .unwrap();
    assert_eq!(
        restarted.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Removable
    );
    let restored = &restarted.state.enrolled_hosts.hosts["vm-drain"].host_config;
    assert_eq!(restored.admit_by_load, host_tpl.admit_by_load);
    let contact = &restored.contact;
    assert_eq!(
        (
            contact.silent_after.as_secs(),
            contact.down_after.as_secs(),
            contact.lost_grace.as_secs()
        ),
        (17, 55, 83)
    );
    assert!(restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .is_draining("vm-drain"));
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .host_accepts_placements("vm-drain"));

    // Departing while Removable refuses if active work somehow appeared, succeeds when empty.
    restarted
        .state
        .jobs
        .insert("job-race".into(), make_job("job-race", Phase::Running));
    assert!(restarted
        .depart_enrolled_host(Some(&hub), "vm-drain")
        .is_err());
    restarted.state.jobs.remove("job-race");

    // Departing clears pool.draining and marks Departed.
    restarted
        .depart_enrolled_host(Some(&hub), "vm-drain")
        .unwrap();
    assert_eq!(
        restarted.state.enrolled_hosts.hosts["vm-drain"].effective_phase(),
        ElasticHostPhase::Departed
    );
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .is_draining("vm-drain"));
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("vm-drain"));

    // Verify mark_host_lost from Serving, Draining, and Removable, plus build-pin release.
    for (name, target_phase) in [
        ("vm-spot-serving", ElasticHostPhase::Serving),
        ("vm-spot-draining", ElasticHostPhase::Draining),
        ("vm-spot-removable", ElasticHostPhase::Removable),
    ] {
        restarted.state.enrolled_hosts.hosts.insert(
            name.into(),
            EnrolledHost {
                host: name.into(),
                group: "gcp-small".into(),
                endpoint_id: SecretKey::generate().public().to_string(),
                platform: "linux/amd64".into(),
                kinds: vec![JobKind::Container],
                host_config: host_tpl.clone(),
                enrolled_at_secs: 200,
                departed: false,
                phase: target_phase,
            },
        );
        restarted
            .state
            .pool
            .as_mut()
            .unwrap()
            .register_or_update_host(PoolHost {
                name: name.into(),
                context: name.into(),
                container: "wrq-runner".into(),
                platform: "linux/amd64".into(),
                kinds: vec![JobKind::Container],
                accept: None,
                ledger: Ledger::new(host_tpl.clone()),
                volumes: BTreeSet::new(),
                available: true,
            });
        if name == "vm-spot-serving" {
            let build_pin = wrq_core::PoolJob {
                request: wrq_core::JobRequest {
                    id: wrq_core::JobId::new("spot-build-pin"),
                    kind: JobKind::Container,
                    size: None,
                    cpus: Some(1),
                    memory_mib: Some(512),
                    priority: None,
                },
                name: None,
                source: None,
                platforms: Some(vec!["linux/amd64".into()]),
                volumes: BTreeSet::new(),
                pinned: Some(name.into()),
                requires_privileged: false,
                tmpfs_mib: 0,
                log_reserve_mib: 0,
                ci: false,
            };
            restarted
                .state
                .pool
                .as_mut()
                .unwrap()
                .submit(build_pin)
                .unwrap();
        }
        restarted.mark_host_lost(Some(&hub), name).unwrap();
        assert_eq!(
            restarted.state.enrolled_hosts.hosts[name].effective_phase(),
            ElasticHostPhase::Lost
        );
        assert!(restarted.state.pool.as_ref().unwrap().is_draining(name));
        assert!(!restarted.state.pool.as_ref().unwrap().hosts[name].available);
        if name == "vm-spot-serving" {
            assert_eq!(
                restarted
                    .state
                    .pool
                    .as_ref()
                    .unwrap()
                    .pinned_host(&wrq_core::JobId::new("spot-build-pin")),
                None
            );
            assert!(restarted
                .state
                .pool
                .as_mut()
                .unwrap()
                .withdraw(&wrq_core::JobId::new("spot-build-pin")));
        }
    }
    restarted
        .depart_enrolled_host(Some(&hub), "vm-spot-serving")
        .unwrap();
    assert_eq!(
        restarted.state.enrolled_hosts.hosts["vm-spot-serving"].effective_phase(),
        ElasticHostPhase::Departed
    );
    // Cannot transition Departed -> Lost.
    assert!(restarted
        .mark_host_lost(Some(&hub), "vm-spot-serving")
        .is_err());

    // Direct EnrolledHosts::mark_removable error paths + legacy departed JSON without `phase`.
    assert!(restarted
        .state
        .enrolled_hosts
        .mark_removable("missing-host")
        .is_err());
    assert!(restarted
        .state
        .enrolled_hosts
        .mark_removable("vm-spot-serving")
        .is_err());
    let mut legacy =
        serde_json::to_value(&restarted.state.enrolled_hosts.hosts["vm-spot-serving"]).unwrap();
    legacy.as_object_mut().unwrap().remove("phase");
    legacy["departed"] = true.into();
    let legacy: EnrolledHost = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.effective_phase(), ElasticHostPhase::Departed);

    // EnrollmentAuthority::set_phase refuses to un-depart an already departed host.
    auth.set_phase("vm-drain", ElasticHostPhase::Serving);
    assert_eq!(
        auth.host_record("vm-drain").unwrap().effective_phase(),
        ElasticHostPhase::Departed
    );

    // Real lagging-hub-snapshot + connected-runner test: hub holds `vm-lag` as Serving while
    // coordinator holds it as Draining (and then Removable), and coordinator also has
    // `vm-spot-draining` (not in hub).
    let lag_key = SecretKey::generate();
    let lag_ep = lag_key.public();
    let lag_record = EnrolledHost {
        host: "vm-lag".into(),
        group: "gcp-small".into(),
        endpoint_id: lag_ep.to_string(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        host_config: host_tpl.clone(),
        enrolled_at_secs: 300,
        departed: false,
        phase: ElasticHostPhase::Serving,
    };
    let mut lag_initial = EnrolledHosts::default();
    lag_initial
        .hosts
        .insert("vm-lag".into(), lag_record.clone());
    let lag_auth = Arc::new(EnrollmentAuthority::new(
        vec![crate::pool_config::ElasticGroupConfig {
            name: "gcp-small".into(),
            provider: "gce".into(),
            project: "my-proj".into(),
            zone: "us-central1-a".into(),
            zones: vec!["us-central1-a".into()],
            instance_group: "wrq-ig".into(),
            instance_template: None,
            provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
            platform: "linux/amd64".into(),
            host_template: host_tpl.clone(),
            kinds: vec![JobKind::Container],
            min_hosts: 0,
            max_hosts: 2,
            scale_out_after_secs: 60,
            idle_secs: 300,
            max_host_hours_per_day: 24,
            credentials_file: None,
        }],
        BTreeSet::from(["static-1".to_owned()]),
        Arc::new(GceJwtVerifier::with_static_jwks(&test_jwks_json("k1")).unwrap()),
        lag_initial,
        "wrq-test".into(),
    ));
    let lag_hub = Arc::new(
        QuicRunnerHub::bind_iroh_with_enrollment(
            SecretKey::generate(),
            IrohRelayConfig::Disabled,
            BTreeMap::from([(lag_ep, "vm-lag".to_owned())]),
            Some(lag_auth.clone()),
            "mgr-lag".into(),
            "runner-tok".into(),
        )
        .await
        .unwrap(),
    );
    let lag_addr = lag_hub.iroh_addr().unwrap();
    let _lag_client = IrohRunnerClient::connect(
        lag_key,
        IrohRelayConfig::Disabled,
        lag_addr,
        Hello {
            protocol_version: PROTOCOL_VERSION,
            capabilities: CAP_EXEC_V1 | CAP_TELEMETRY_V1,
            host: "vm-lag".into(),
            instance: "vm-lag".into(),
            runner_version: "0.1.0-test".into(),
            auth_token: "runner-tok".into(),
            host_config_json: None,
            platform: String::new(),
            kinds: Vec::new(),
            enrollment_credential: None,
        },
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !lag_hub.connected_hosts().iter().any(|r| r.host == "vm-lag") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let mut lag_draining = lag_record;
    lag_draining.phase = ElasticHostPhase::Draining;
    restarted
        .state
        .enrolled_hosts
        .hosts
        .insert("vm-lag".into(), lag_draining);
    let mut remotes = Runners::new();
    let mut epoch = u64::MAX; // force sync pass
    let _ = sync_registered_runners(&mut restarted, &mut remotes, &lag_hub, &mut epoch).unwrap();
    // Manager-owned Draining phase is preserved, pool re-applies drain, and coordinator-only
    // hosts are NOT dropped.
    assert_eq!(
        restarted.state.enrolled_hosts.hosts["vm-lag"].effective_phase(),
        ElasticHostPhase::Draining
    );
    assert!(restarted.state.pool.as_ref().unwrap().is_draining("vm-lag"));
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .host_accepts_placements("vm-lag"));
    assert!(restarted
        .state
        .enrolled_hosts
        .hosts
        .contains_key("vm-spot-draining"));
    // Once Removable, sync_registered_runners skips re-registering the connected runner into pool.
    assert!(restarted.try_mark_host_removable(None, "vm-lag").unwrap());
    restarted
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .remove("vm-lag");
    let mut epoch_rem = u64::MAX;
    let _ =
        sync_registered_runners(&mut restarted, &mut remotes, &lag_hub, &mut epoch_rem).unwrap();
    assert!(!restarted
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("vm-lag"));
    // Hub-side departure propagates into coordinator on sync.
    lag_auth.set_phase("vm-lag", ElasticHostPhase::Departed);
    let mut epoch2 = u64::MAX;
    let _ = sync_registered_runners(&mut restarted, &mut remotes, &lag_hub, &mut epoch2).unwrap();
    assert_eq!(
        restarted.state.enrolled_hosts.hosts["vm-lag"].effective_phase(),
        ElasticHostPhase::Departed
    );
}

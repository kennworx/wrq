#[test]
fn pool_device_writes_follow_the_named_runner_info() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let ledger = &mut coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("0")
        .unwrap()
        .ledger;
    let mut config = ledger.config().clone();
    config.disk.device = Some("nvme0n1".into());
    ledger.reload(config);
    let now = crate::service::now();
    let reading = wrq_core::DiskWriteReading {
        device: "nvme0n1".into(),
        sampled_at: Some(wrq_core::UnixMillis::from_millis(now)),
        written_today_bytes: Some(6_000_000_000_001),
        written_24h_bytes: Some(50),
        window: Some(std::time::Duration::from_hours(24)),
        approximate: Some(true),
    };
    let reply = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        disk_writes: Some(reading.clone()),
        ..Default::default()
    };
    let wire = serde_json::to_vec(&reply).unwrap();
    let reply = serde_json::from_slice(&wire).unwrap();
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), now).unwrap();
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "0");
    assert_eq!(host["disk_writes"]["level"], "warn");
    assert_eq!(
        host["disk_writes"]["written_today_bytes"],
        6_000_000_000_001_u64
    );
    assert_eq!(host["disk_writes"]["window"], "1d");
    crate::pool_service::settle_task(
        &mut coordinator,
        "@0",
        Err(anyhow::anyhow!("runner offline")),
        now,
    )
    .unwrap();
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "0");
    assert!(host["disk_writes"]["written_today_bytes"].is_null());
    assert!(host["disk_writes"].get("level").is_none());
    let reply = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        disk_writes: Some(reading.clone()),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), now).unwrap();
    let reply = crate::runner_transport::RunnerReply {
        host: Some("other".into()),
        disk_writes: Some(reading),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), now).unwrap();
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "0");
    assert!(host["disk_writes"]["written_today_bytes"].is_null());
    assert!(host["disk_writes"].get("level").is_none());
}

#[test]
fn state_volume_is_per_host_and_an_old_runner_clears_it() {
    use serde_json::json;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]),
        120_000,
    )
    .unwrap();
    let old = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        ..Default::default()
    };
    let mut wire = serde_json::to_value(old).unwrap();
    assert!(wire.get("state_volume").is_none());
    let sizes = json!({"database_bytes":11,"backups_bytes":12,"attempts_bytes":13,"archives_bytes":14,"samples_bytes":15,"partial":false});
    wire["state_volume"] = sizes.clone();
    let reply = serde_json::from_value(wire.clone()).unwrap();
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), 1).unwrap();
    let view =
        |c: &crate::Manager<_>, name| crate::http_views::host(&c.state.host_view_input(), name);
    assert_eq!(view(&coordinator, "0")["state_volume"], sizes);
    assert!(view(&coordinator, "1").get("state_volume").is_none());
    wire.as_object_mut().unwrap().remove("state_volume");
    let reply = serde_json::from_value(wire).unwrap();
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(reply), 2).unwrap();
    assert!(view(&coordinator, "0").get("state_volume").is_none());
}

fn fake_disk(free_gib: u64) -> wrq_core::DiskSpace {
    wrq_core::DiskSpace {
        filesystem: "fake".into(),
        free_bytes: free_gib << 30,
        total_bytes: 100 << 30,
    }
}

// r[verify sched.disk-floor]
#[test]
fn a_runner_reporting_a_short_disk_stops_placement_on_its_host_until_it_reports_room() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let report = |free_gib| crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        disk: vec![fake_disk(free_gib)],
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(report(5)), 1).unwrap();
    let pool = coordinator.state.pool.as_mut().unwrap();
    pool.submit(wrq_core::PoolJob {
        source: None,
        name: None,
        request: wrq_core::JobRequest {
            id: wrq_core::JobId::new("waits"),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(128),
            size: None,
        },
        platforms: None,
        volumes: std::collections::BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    assert!(pool.admit_next(|_| true).is_none());
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "0");
    assert_eq!(host["disk"][0]["free_bytes"], 5u64 << 30);
    assert_eq!(host["disk"][0]["floor_bytes"], 50u64 << 30);
    assert_eq!(host["disk"][0]["short"], true);
    assert_eq!(host["waiting"][0]["waiting_for"], "disk space");
    assert_eq!(
        coordinator
            .state
            .waiting_for(&wrq_core::JobId::new("waits")),
        Some("disk space on 0".into())
    );
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(report(60)), 2).unwrap();
    let pool = coordinator.state.pool.as_mut().unwrap();
    assert_eq!(pool.admit_next(|_| true).unwrap().host, "0");
}

#[test]
fn a_held_queue_is_one_reason_whatever_the_number_of_hosts() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]),
        120_000,
    )
    .unwrap();
    let waits = wrq_core::JobId::new("waits");
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .submit(wrq_core::PoolJob {
            source: None,
            name: None,
            request: wrq_core::JobRequest {
                id: waits.clone(),
                kind: wrq_core::JobKind::Container,
                priority: None,
                cpus: Some(1),
                memory_mib: Some(128),
                size: None,
            },
            platforms: None,
            volumes: std::collections::BTreeSet::new(),
            pinned: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            requires_privileged: false,
            ci: false,
        })
        .unwrap();
    coordinator
        .handle(&crate::Request::new("queue-hold"), 1)
        .unwrap();
    assert_eq!(
        coordinator.state.waiting_for(&waits),
        Some("queue held".into())
    );
    for host in ["0", "1"] {
        let record = crate::http_views::host(&coordinator.state.host_view_input(), host);
        assert_eq!(record["waiting"][0]["waiting_for"], "queue held");
    }
}

#[test]
fn runner_info_volume_error_preserves_volumes_and_updates_telemetry() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    let now = crate::service::now();
    let initial = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        volumes: std::collections::BTreeSet::from(["cargo-registry".into()]),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(initial), now).unwrap();
    let reading = wrq_core::DiskWriteReading {
        device: "nvme1n1".into(),
        sampled_at: Some(wrq_core::UnixMillis::from_millis(now)),
        written_today_bytes: Some(1234),
        written_24h_bytes: Some(5678),
        window: Some(std::time::Duration::from_hours(24)),
        approximate: Some(false),
    };
    let pressure = wrq_core::CpuPressure {
        avg10: 12.5,
        avg60: 8.0,
        load1_per_cpu: 1.5,
    };
    let degraded = crate::runner_transport::RunnerReply {
        host: Some("0".into()),
        volumes_error: Some("/volumes timed out".into()),
        disk_writes: Some(reading),
        cpu_pressure: Some(pressure),
        state_volume: Some(wrq_core::StateVolumeSize {
            attempts_bytes: 42,
            ..Default::default()
        }),
        ..Default::default()
    };
    crate::pool_service::settle_task(&mut coordinator, "@0", Ok(degraded), now).unwrap();
    let host = coordinator
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .get("0")
        .unwrap();
    assert!(host.volumes.contains("cargo-registry"));
    assert_eq!(host.ledger.cpu_pressure, Some(pressure));
    assert_eq!(
        host.ledger.state_volume.as_ref().map(|s| s.attempts_bytes),
        Some(42)
    );
    assert_eq!(
        host.ledger
            .disk_writes(now)
            .and_then(|d| d.written_today_bytes),
        Some(1234)
    );
}

#[test]
fn bind_expected_host_sets_host_for_lent_pool_admission() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("j1").unwrap(),
        1_000,
    )
    .unwrap();
    let mut job = coordinator.state.jobs.get("j1").unwrap().clone();
    job.host = Some("host2".into());
    let mut lent_req = crate::runner_transport::RunnerRequest::new("runner-start", "a1");
    lent_req.admission = Some(wrq_core::Admission {
        id: wrq_core::JobId::new("j1"),
        cpus: vec![4, 5],
        memory_mib: 1024,
        borrowed: vec![4, 5],
        tests_pool: Some(wrq_core::TestsShare {
            ids: vec![4, 5],
            cpus: 2,
            lent: true,
        }),
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
    });
    crate::pool_service::bind_expected_host(&mut lent_req, &job);
    assert_eq!(lent_req.expected_host.as_deref(), Some("host2"));

    let mut normal_req = crate::runner_transport::RunnerRequest::new("runner-start", "a2");
    normal_req.admission = Some(wrq_core::Admission {
        id: wrq_core::JobId::new("j2"),
        cpus: vec![16, 17],
        memory_mib: 1024,
        borrowed: vec![],
        tests_pool: Some(wrq_core::TestsShare {
            ids: vec![16, 17],
            cpus: 2,
            lent: false,
        }),
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
    });
    crate::pool_service::bind_expected_host(&mut normal_req, &job);
    assert_eq!(normal_req.expected_host, None);
}

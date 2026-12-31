#[test]
fn ledger_host_waiting_numbers_and_contract_round_trip() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let ledger = &mut coordinator.state.ledger;
    *ledger = wrq_core::Ledger::new(config);
    let request = |name, cpus, memory_mib| wrq_core::JobRequest {
        id: wrq_core::JobId::new(name),
        kind: wrq_core::JobKind::Container,
        priority: None,
        cpus: Some(cpus),
        memory_mib: Some(memory_mib),
        size: None,
    };
    ledger.submit(request("full", 2, 6 * 1024)).unwrap();
    ledger.admit_next().unwrap();
    ledger.submit(request("waiting", 1, 2 * 1024)).unwrap();
    let holders = [wrq_core::HolderInfo {
        id: wrq_core::JobId::new("full"),
        cap_secs: 1080,
        elapsed_secs: 890,
    }];
    let mut input = coordinator.state.host_view_input();
    input.holders = &holders;
    let record = crate::http_views::host(&input, "fixture");
    let wait = &record["waiting"][0];
    assert_eq!(
        wait["why"],
        "#1 of 1, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 2 general; 0 of 0 TLA CPUs lent; 2 general CPUs held by 1 job; needs 2.0 GiB; 1.0 GiB free of 7.0 GiB; memory held by 1 job; the first ends in about 3m10s (cap 18m, ran 14m50s)"
    );
    assert_eq!(
        wait["short"],
        "needs 1 CPU; 0 free of 2 general; needs 2.0 GiB; 1.0 GiB free of 7.0 GiB; the first ends in about 3m10s (cap 18m, ran 14m50s)"
    );
    assert_eq!(wait["numbers"]["first_end"]["elapsed_secs"], 890);
    assert_eq!(wait["numbers"]["position"], 1);
    assert_eq!(record["waiting"].as_array().unwrap().len(), 1);
    let typed: wrq_api::types::Waiting = serde_json::from_value(wait.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), *wait);
    for cap in [Some(1080), None] {
        let timings = [wrq_core::EstimateTiming {
            id: wrq_core::JobId::new("full"),
            name: "gate".into(),
            elapsed_secs: 890,
            cap_secs: cap,
            durations_secs: vec![],
        }];
        let mut with_timing = coordinator.state.host_view_input();
        with_timing.holders = &holders;
        with_timing.estimate_timings = Some(&timings);
        let record = crate::http_views::host(&with_timing, "fixture");
        let wait = &record["waiting"][0];
        let result = &wait["numbers"]["estimate"]["result"];
        assert_eq!(
            *result,
            json!({"state":"unavailable", "reason":"expected start unavailable for shared CPU pools"})
        );
        let typed: wrq_api::types::Waiting = serde_json::from_value(wait.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), *wait);
        let numbers: wrq_core::WaitingNumbers =
            serde_json::from_value(wait["numbers"].clone()).unwrap();
        assert_eq!(serde_json::to_value(numbers).unwrap(), wait["numbers"]);
    }
    coordinator.state.ledger.hold_queue(wrq_core::QueueHold {
        since: wrq_core::UnixMillis::from_millis(75_104_000),
        reason: "deploy".into(),
    });
    let record = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(
        record["waiting"][0]["why"],
        "queue held since 20:51:44 (deploy)"
    );
    coordinator.state.ledger = wrq_core::Ledger::new(coordinator.state.ledger.config().clone());
    coordinator
        .state
        .ledger
        .submit(request("full", 2, 1024))
        .unwrap();
    coordinator.state.ledger.admit_next().unwrap();
    coordinator
        .state
        .ledger
        .submit(request("cpu", 1, 1024))
        .unwrap();
    let cpu = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(
        cpu["waiting"][0]["why"],
        "#1 of 1, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 2 general; 0 of 0 TLA CPUs lent; 2 general CPUs held by 1 job"
    );
}

#[test]
fn host_record_reports_cpu_topology() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
    )
    .unwrap();
    coordinator.state.ledger = wrq_core::Ledger::new(config);
    let mut topology = wrq_core::CpuTopology::parse(
        Some("0-1"),
        Some("2"),
        &[
            wrq_core::CpuFacts {
                id: 0,
                core_id: Some("0"),
                thread_siblings_list: Some("0-1"),
            },
            wrq_core::CpuFacts {
                id: 1,
                core_id: Some("0"),
                thread_siblings_list: Some("0-1"),
            },
        ],
    )
    .unwrap();
    topology.source = wrq_core::CpuTopologySource::Sysfs;
    coordinator.state.ledger.observe_topology(Some(topology));
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(host["topology_source"], "sysfs");
    assert_eq!(host["topology"][0]["id"], 0);
    assert_eq!(host["topology"][0]["kind"], "performance");
    assert_eq!(host["topology"][0]["siblings"], serde_json::json!([0, 1]));
    assert_eq!(host["topology"][0]["core_id"], 0);
    crate::http_tests::assert_host_contract(json!([host]));
    coordinator.state.ledger.observe_topology(None);
    let unknown = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
    assert_eq!(unknown["topology_source"], "unknown");
    assert_eq!(unknown["topology"][0]["kind"], "unknown");
    assert_eq!(unknown["topology"][0]["siblings"], serde_json::json!([]));
}

#[test]
fn pool_host_records_cpu_and_combined_waits() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let job = |name, memory_mib| wrq_core::PoolJob {
        source: None,
        name: None,
        request: wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(memory_mib),
            size: None,
        },
        platforms: None,
        volumes: std::collections::BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    };
    pool.submit(job("running", 62 * 1024)).unwrap();
    pool.admit_next(|_| true).unwrap();
    pool.submit(job("both", 2 * 1024)).unwrap();
    pool.submit(job("cpu", 1024)).unwrap();
    coordinator.state.pool = Some(pool);
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "0");
    assert_eq!(
        host["waiting"][0]["why"],
        "#1 of 2, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 1 general; 0 of 0 TLA CPUs lent; 1 general CPU held by 1 job; needs 2.0 GiB; 1.0 GiB free of 63.0 GiB; memory held by 1 job"
    );
    assert_eq!(
        host["waiting"][1]["why"],
        "#2 of 2, behind 0 jobs of higher priority; needs 1 CPU; 0 free of 1 general; 0 of 0 TLA CPUs lent; 1 general CPU held by 1 job"
    );
    let typed: wrq_api::types::Waiting =
        serde_json::from_value(host["waiting"][0].clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), host["waiting"][0]);
}

#[test]
fn hosts_snapshot_names_the_build_only_on_its_pool_pin() {
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
        pool.submit(wrq_core::PoolJob {
            name: None,
            source: None,
            request: wrq_core::JobRequest {
                id: wrq_core::JobId::new("job-1"),
                kind: wrq_core::JobKind::Container,
                priority: None,
                cpus: Some(1),
                memory_mib: Some(128),
                size: None,
            },
            platforms: None,
            volumes: Default::default(),
            pinned: Some("0".into()),
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            requires_privileged: false,
            ci: false,
        })
        .unwrap();
        coordinator.state.pool = Some(pool);
        coordinator.state.jobs.get_mut("job-1").unwrap().progress = Some(crate::Progress {
            waiting_for: Some("building image (1 m)".into()),
            ..Default::default()
        });
        let snapshot =
            crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "fixture");
        let mut input = coordinator.state.host_view_input();
        input.service_waits = &snapshot.service_waits;
        let pinned = crate::http_views::host(&input, "0");
        let other = crate::http_views::host(&input, "1");
        assert_eq!(pinned["waiting"][0]["why"], "building image (1 m)");
        assert_eq!(other["waiting"][0]["waiting_for"], "pinned to 0");
    });
    drop(fixture);
}

#[test]
fn pool_host_records_explain_pin_and_memory_obstacles_per_host() {
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]);
        let host = pool.hosts.get_mut("0").unwrap();
        let memory = host.ledger.config().usable_memory_mib().saturating_sub(500);
        host.ledger
            .submit(wrq_core::JobRequest {
                id: wrq_core::JobId::new("occupying"),
                kind: wrq_core::JobKind::Container,
                priority: None,
                cpus: Some(1),
                memory_mib: Some(memory),
                size: None,
            })
            .unwrap();
        host.ledger.admit_next().unwrap();
        let resume = wrq_core::PoolJob {
            source: None,
            name: None,
            request: wrq_core::JobRequest {
                id: wrq_core::JobId::new("resume"),
                kind: wrq_core::JobKind::Tla,
                priority: None,
                cpus: None,
                memory_mib: None,
                size: Some(wrq_core::Size::Small),
            },
            platforms: None,
            volumes: std::collections::BTreeSet::new(),
            pinned: Some("0".into()),
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            requires_privileged: false,
            ci: false,
        };
        pool.submit(resume).unwrap();
        coordinator.state.pool = Some(pool);
        let host_a = crate::http_views::host(&coordinator.state.host_view_input(), "0");
        assert_eq!(host_a["waiting"][0]["id"], "resume");
        assert_eq!(host_a["waiting"][0]["numbers"]["needs_memory_mib"], 1024);
        assert_eq!(host_a["waiting"][0]["numbers"]["free_memory_mib"], 500);
        assert_eq!(
            host_a["waiting"][0]["why"],
            "#1 of 1, behind 0 jobs of higher priority; needs 1.0 GiB; 0.5 GiB free of 63.0 GiB; memory held by 1 job"
        );
        assert_eq!(
            host_a["waiting"][0]["waiting_for"],
            "memory (1 GiB needed, 0.4 GiB free)"
        );
        let host_b = crate::http_views::host(&coordinator.state.host_view_input(), "1");
        assert_eq!(host_b["waiting"][0]["id"], "resume");
        assert_eq!(host_b["waiting"][0]["waiting_for"], "pinned to 0");
        assert!(host_b["waiting"][0]["numbers"].is_null());
        coordinator
            .state
            .pool
            .as_mut()
            .unwrap()
            .hold_queue(wrq_core::QueueHold {
                since: wrq_core::UnixMillis::from_millis(75_104_000),
                reason: "deploy".into(),
            });
        let held = crate::http_views::host(&coordinator.state.host_view_input(), "0");
        assert_eq!(
            held["waiting"][0]["why"],
            "queue held since 20:51:44 (deploy)"
        );
    });
    drop(fixture);
}

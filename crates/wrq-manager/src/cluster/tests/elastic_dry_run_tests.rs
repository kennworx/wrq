use crate::{
    enrollment::{
        ElasticHostPhase, EnrolledHost, EnrolledHosts, EnrollmentAuthority, GceJwtVerifier,
    },
    pool_config::ElasticGroupConfig,
    runner_quic::QuicRunnerHub,
    IrohRelayConfig, Job, Manager, Request, Source, SqliteStore,
};
use iroh_base::SecretKey;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
use wrq_core::{
    HostConfig, JobId, JobKind, JobRequest, Ledger, Pool, PoolHost, PoolJob, QueueHold, Size,
};
use wrq_runner::Phase;

fn host_template() -> HostConfig {
    HostConfig::parse(
        "[cpus]\ntla = [0]\ngeneral = [1, 2]\n[memory]\ntotal = \"4GiB\"\nreserve = \"1GiB\"\n[sizes.small]\ncpus = 1\nmemory = \"1GiB\"\n",
    )
    .unwrap()
}

fn sample_group() -> ElasticGroupConfig {
    ElasticGroupConfig {
        name: "gcp-small".into(),
        provider: "gce".into(),
        project: "my-proj".into(),
        zone: "us-central1-a".into(),
        zones: vec!["us-central1-a".into()],
        instance_group: "wrq-ig".into(),
        instance_template: None,
        provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
        platform: "linux/amd64".into(),
        host_template: host_template(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        min_hosts: 0,
        max_hosts: 3,
        scale_out_after_secs: 60,
        idle_secs: 300,
        max_host_hours_per_day: 2,
        credentials_file: None,
    }
}

fn pool_container_job(id: &str, cpus: Option<u32>, memory_mib: Option<u64>) -> PoolJob {
    PoolJob {
        request: JobRequest {
            id: JobId::new(id),
            kind: JobKind::Container,
            size: None,
            cpus,
            memory_mib,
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
    }
}

fn coordinator_job(id: &str, root: &std::path::Path, submitted_ms: u64) -> Job {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "source": Source {
            project: "wrq".into(),
            worktree: "/tmp/wt".into(),
            agent: None,
            branch: Some("main".into()),
            repository: None,
            owner: None,
        },
        "name": "gate",
        "job_file": "",
        "args": [],
        "tree": root,
        "phase": Phase::Queued,
        "outcome": null,
        "submitted_at":wrq_core::UnixMillis::from_millis(submitted_ms).to_utc_text().unwrap(),
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until":"1970-01-01T00:00:00.000Z"
    }))
    .unwrap()
}

// r[verify cluster.elastic-demand]
#[tokio::test]
async fn dry_run_tracks_burst_holds_subsecond_ticks_idle_scale_in_and_utc_rollover() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("state.sqlite");
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();

    let tpl = host_template();
    let static_host = PoolHost {
        name: "host1".into(),
        context: "local".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        accept: None,
        ledger: Ledger::new(tpl.clone()),
        volumes: BTreeSet::new(),
        available: true,
    };
    let store = SqliteStore::open(&db_path).unwrap();
    let mut coord = Manager::open_pool(
        store,
        root.clone(),
        Pool::new(vec![static_host], 100).unwrap(),
        1000,
    )
    .unwrap();

    // Without elastic groups, tick is a no-op and queue_status omits elastic_targets.
    coord.tick_elastic_dry_run(1_000);
    let empty_reply = coord
        .queue_status(&Request::new("queue-status"), 1_000)
        .unwrap();
    assert!(empty_reply.elastic_targets.is_empty());

    // Configure one elastic group and verify hub.elastic_groups() mirrors it.
    let group = sample_group();
    let auth = Arc::new(EnrollmentAuthority::new(
        vec![group.clone()],
        BTreeSet::from(["host1".to_owned()]),
        Arc::new(
            GceJwtVerifier::with_static_jwks(
                r#"{"keys":[{"kid":"k1","kty":"RSA","n":"AQAB","e":"AQAB"}]}"#,
            )
            .unwrap(),
        ),
        EnrolledHosts::default(),
        "wrq-test".into(),
    ));
    let hub = Arc::new(
        QuicRunnerHub::bind_iroh_with_enrollment(
            SecretKey::generate(),
            IrohRelayConfig::Disabled,
            BTreeMap::new(),
            Some(auth),
            "mgr".into(),
            "tok".into(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(hub.elastic_groups().len(), 1);
    assert_eq!(hub.elastic_groups()[0].name, "gcp-small");

    crate::pool_service::init_elastic_dry_run_from_hub(&mut coord, None, 1_000);
    crate::pool_service::init_elastic_dry_run_from_hub(&mut coord, Some(&hub), 1_000);

    // Submit 4 waiting jobs at t = 10_000 ms:
    // - j1: memory_mib=2800 + tmpfs_mib=256 = 3056 <= 3072 usable, with log_reserve_mib=512
    //   (2800+256+512=3568 > 3072, proving log_reserve_mib is NOT charged against usable_memory_mib)
    // - j2: explicit cpus=2, mem=512
    // - j3: TLA job with size=Small (resolves cpus/memory from template)
    // - j-held: individually held job (must NOT count as unmet demand)
    let mut j1 = pool_container_job("j1", Some(2), Some(2800));
    j1.tmpfs_mib = 256;
    j1.log_reserve_mib = 512;
    coord.state.pool.as_mut().unwrap().submit(j1).unwrap();
    coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .submit(pool_container_job("j2", Some(2), Some(512)))
        .unwrap();
    coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .submit(PoolJob {
            request: JobRequest {
                id: JobId::new("j3"),
                kind: JobKind::Tla,
                size: Some(Size::Small),
                cpus: None,
                memory_mib: None,
                priority: None,
            },
            name: Some("model".into()),
            source: None,
            platforms: None,
            volumes: BTreeSet::new(),
            pinned: None,
            requires_privileged: false,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            ci: false,
        })
        .unwrap();
    coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .submit(pool_container_job("j-held", Some(2), Some(512)))
        .unwrap();
    assert!(coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .hold(&JobId::new("j-held")));

    for id in ["j1", "j2", "j3", "j-held"] {
        coord
            .state
            .jobs
            .insert(id.into(), coordinator_job(id, &root, 10_000));
    }

    // At t = 40_000 ms (30s wait < 60s scale_out_after_secs): steady at 0.
    coord.tick_elastic_dry_run(40_000);
    assert_eq!(coord.state.elastic_targets[0].desired_hosts, 0);
    assert_eq!(coord.state.elastic_targets[0].reason, "steady");

    // At t = 75_000 ms (65s wait >= 60s): j1 + j2 + j3 count (j-held excluded) => unmet 3, desired 2.
    coord.tick_elastic_dry_run(75_000);
    let reply = coord
        .queue_status(&Request::new("queue-status"), 75_000)
        .unwrap();
    let burst = &reply.elastic_targets[0];
    assert!(burst.dry_run);
    assert_eq!(burst.unmet_jobs, 3);
    assert_eq!(burst.desired_hosts, 2);
    assert_eq!(burst.reason, "unmet_demand");

    // Holding the whole queue suppresses unmet demand (desired returns to 0).
    coord.state.pool.as_mut().unwrap().hold_queue(QueueHold {
        since: wrq_core::UnixMillis::from_millis(75_000),
        reason: "maint".into(),
    });
    let held_targets = coord.evaluate_elastic_dry_run(75_000);
    assert_eq!(held_targets[0].unmet_jobs, 0);
    assert_eq!(held_targets[0].desired_hosts, 0);
    let _ = coord.state.pool.as_mut().unwrap().release_queue();

    // Withdraw waiting jobs, enroll one Serving host and one Draining host.
    for id in ["j1", "j2", "j3", "j-held"] {
        assert!(coord.state.pool.as_mut().unwrap().withdraw(&JobId::new(id)));
        coord.state.jobs.remove(id);
    }
    for (name, phase) in [
        ("vm-1", ElasticHostPhase::Serving),
        ("vm-2", ElasticHostPhase::Draining),
    ] {
        coord.state.enrolled_hosts.hosts.insert(
            name.into(),
            EnrolledHost {
                host: name.into(),
                group: "gcp-small".into(),
                endpoint_id: SecretKey::generate().public().to_string(),
                platform: "linux/amd64".into(),
                kinds: vec![JobKind::Container],
                host_config: tpl.clone(),
                enrolled_at_secs: 75,
                departed: false,
                phase,
            },
        );
    }

    // Start idle tracking at t = 100_000 ms; sub-second 100ms ticks still accumulate host-ms!
    coord.tick_elastic_dry_run(100_000);
    for step in 1..=20 {
        coord.tick_elastic_dry_run(100_000 + step * 100);
    }
    // 20 * 100ms = 2s across 2 running VMs (Serving + Draining) = 4 host-seconds.
    assert!(coord.state.elastic_targets[0].host_hours_used_today > 0.0);

    // Active job on vm-1 resets its idle timer; once ended, 300s of idle triggers scale-in.
    let mut busy = coordinator_job("busy-1", &root, 102_000);
    busy.phase = Phase::Running;
    busy.host = Some("vm-1".into());
    coord.state.jobs.insert("busy-1".into(), busy);
    coord.tick_elastic_dry_run(200_000);
    assert_eq!(coord.state.elastic_targets[0].desired_hosts, 1);

    coord.state.jobs.get_mut("busy-1").unwrap().phase = Phase::Ended;
    coord.tick_elastic_dry_run(250_000);
    assert_eq!(coord.state.elastic_targets[0].desired_hosts, 1);
    assert_eq!(coord.evaluate_elastic_dry_run(549_999)[0].desired_hosts, 1);
    for (now, eligible) in [(549_999, false), (550_000, true)] {
        let candidates = coord.elastic_dry_run.drain_candidates(
            "gcp-small",
            &coord.state.enrolled_hosts,
            300,
            false,
            now,
        );
        assert_eq!(candidates, if eligible { vec!["vm-1"] } else { vec![] });
    }
    coord.tick_elastic_dry_run(550_000);
    assert_eq!(coord.state.elastic_targets[0].desired_hosts, 0);
    assert_eq!(coord.state.elastic_targets[0].reason, "idle_scale_in");

    // Accumulate >= 2 host-hours (3_600_000 ms * 2 VMs = 2.0 host-hours) => spending cap reached.
    coord.tick_elastic_dry_run(550_000 + 3_600_000);
    assert!(coord.state.elastic_targets[0].spending_cap_reached);
    assert!(coord.state.elastic_targets[0].host_hours_used_today >= 2.0);

    // UTC day rollover: jump across midnight to day 1 + 10s; only the 10s in the new day is billed!
    let next_day_ms = 86_400_000 + 10_000;
    coord.tick_elastic_dry_run(next_day_ms);
    assert!(!coord.state.elastic_targets[0].spending_cap_reached);
    let after_rollover = coord.state.elastic_targets[0].host_hours_used_today;
    // 10s * 2 VMs = 20 host-seconds = ~0.0056 host-hours (NOT hours from the previous day!).
    assert!(after_rollover < 0.01);

    // Backward NTP clock jump across midnight neither double-bills nor wipes day 1 usage.
    coord.tick_elastic_dry_run(86_400_000 - 5_000);
    coord.tick_elastic_dry_run(next_day_ms);
    assert!((coord.state.elastic_targets[0].host_hours_used_today - after_rollover).abs() < 1e-9);
}

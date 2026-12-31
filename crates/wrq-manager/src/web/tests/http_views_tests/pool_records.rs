// Saved configurations can still carry the former admission modes.
fn two_cpu_pool_config() -> wrq_core::HostConfig {
    wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap()
}

/// A fixture whose host has a tests pool of its two general CPUs, with `job-1` (1 CPU) admitted in it.
fn pool_fixture() -> crate::http_tests::Fixture {
    crate::http_tests::Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(two_cpu_pool_config());
        admit_all(coordinator);
    })
}

#[test]
fn job_detail_and_status_expose_lent_pool_allocation_and_move() {
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        admit_all(coordinator);
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        let admitted = job.admitted.as_mut().unwrap();
        admitted.pool_lent = true;
        admitted.pool_size = Some(2);
        job.lent_move = Some(crate::model::LentMove {
            at_ms: 12345,
            cpu_ids: vec![4, 5],
        });
    });
    let moved = json!({"at_ms": 12345, "cpu_ids": [4, 5]});
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job["pool_lent"], true);
    assert_eq!(job["lent_placement"], "pending");
    assert_eq!(job["lent_move"], moved);
    let (status, reply) = fixture.get("/api/v1/client/status?id=job-1");
    assert_eq!(status, 200);
    assert_eq!(reply["jobs"][0]["admitted"]["pool_lent"], true);
    assert_eq!(reply["jobs"][0]["lent_placement"], "pending");
    assert_eq!(reply["jobs"][0]["lent_move"], moved);
}

#[test]
fn pool_views_decode_with_pre_cut_clients() {
    // Projections of the generated types before !1579 (9d4bbc9a^): preserve
    // the distinction between required `mode` and optional `pool_mode`.
    #[derive(serde::Deserialize)]
    struct OldPoolView {
        size: u64,
        mode: String,
    }
    #[derive(serde::Deserialize)]
    struct OldPoolShare {
        cpus: u32,
        mode: String,
    }
    #[derive(serde::Deserialize)]
    struct OldAdmission {
        tests_pool: Option<OldPoolShare>,
    }
    #[derive(serde::Deserialize)]
    struct OldHost {
        tests_pool: Option<OldPoolView>,
        running: Vec<OldAdmission>,
    }
    #[derive(serde::Deserialize)]
    struct OldPoolConfig {
        cpus: Vec<u32>,
        mode: String,
    }
    #[derive(Debug, serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OldPoolMode {
        Shares,
        Limit,
    }
    #[derive(serde::Deserialize)]
    struct OldAdmitted {
        cpus: u32,
        #[serde(deserialize_with = "serde::Deserialize::deserialize")]
        pool_size: Option<u32>,
        pool_mode: Option<OldPoolMode>,
    }
    let fixture = pool_fixture();
    let (status, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(status, 200);
    let (status, reply) = fixture.get("/api/v1/client/status?id=job-1");
    assert_eq!(status, 200);
    for allocation in [job, reply["jobs"][0]["admitted"].clone()] {
        let old: OldAdmitted = serde_json::from_value(allocation).unwrap();
        assert_eq!((old.cpus, old.pool_size), (1, Some(2)));
        assert!(old.pool_mode.is_none());
    }
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    let hosts: Vec<OldHost> = serde_json::from_value(hosts).unwrap();
    let host = &hosts[0];
    let pool = host.tests_pool.as_ref().unwrap();
    assert_eq!((pool.size, pool.mode.as_str()), (2, "limit"));
    let share = host.running[0].tests_pool.as_ref().unwrap();
    assert_eq!((share.cpus, share.mode.as_str()), (1, "limit"));
    let (status, config) = fixture.get("/api/v1/config");
    assert_eq!(status, 200);
    let pool: OldPoolConfig =
        serde_json::from_value(config["config"]["tests_pool"].clone()).unwrap();
    assert_eq!((pool.cpus, pool.mode.as_str()), (vec![0, 1], "limit"));
}

#[test]
fn frozen_pool_admission_keeps_the_legacy_mode() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(two_cpu_pool_config());
        admit_all(coordinator);
        assert!(coordinator
            .state
            .ledger
            .freeze(&wrq_core::JobId::new("job-1")));
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    let share = &hosts[0]["frozen"][0]["tests_pool"];
    assert_eq!(share["cpus"], 1);
    assert_eq!(share["mode"], "limit");
    serde_json::from_value::<Vec<wrq_api::types::Host>>(hosts).unwrap();
}

#[test]
fn a_job_in_the_tests_pool_shows_the_pool_size_and_no_cpu_ids() {
    let fixture = pool_fixture();
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job["cpu_ids"], json!([]));
    assert_eq!(job["cpus"], 1);
    assert_eq!(job["pool_size"], 2);
    let (_, listed) = fixture.get("/api/v1/jobs");
    assert_eq!(listed[0]["pool_size"], 2);
    // A job that holds ids of its own has no pool size.
    let (_, queued) = crate::http_tests::Fixture::with_state(|_| {}).get("/api/v1/jobs/job-1");
    assert_eq!(queued["pool_size"], Value::Null);
    assert!(queued.get("pool_mode").is_none());
}

#[test]
fn reopening_a_pool_job_keeps_its_quota_private_marker_and_public_size() {
    use crate::{Manager, SqliteStore, Store};

    for pooled_hosts in [false, true] {
        let fixture = Fixture::with_state(|coordinator| {
            let config = two_cpu_pool_config;
            coordinator.state.ledger.reload(config());
            admit_all(coordinator);
            if pooled_hosts {
                let job = coordinator.state.jobs.get_mut("job-1").unwrap();
                let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
                pool.hosts.get_mut("1").unwrap().ledger = coordinator.state.ledger.clone();
                job.host = Some("1".into());
                coordinator.state.pool = Some(pool);
                coordinator.state.ledger = wrq_core::Ledger::new(config());
            }
            let root = coordinator.root.clone();
            let mut store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
            let admission = if let Some(pool) = &coordinator.state.pool {
                &pool.hosts["1"].ledger.running()[0]
            } else {
                &coordinator.state.ledger.running()[0]
            };
            let wire = crate::runner_transport::RunnerRequest::new("runner-start", "job-1");
            let mut wire = wire;
            wire.admission = Some(admission.clone());
            let encoded = serde_json::to_value(wire).unwrap();
            assert_eq!(encoded["admission"]["tests_pool"]["mode"], "limit");
            store.save(&coordinator.state).unwrap();
            *coordinator = if pooled_hosts {
                let mut configured =
                    crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
                for host in configured.hosts.values_mut() {
                    host.ledger.reload(config());
                }
                Manager::open_pool(store, root, configured, 120_000).unwrap()
            } else {
                Manager::open(store, root, config(), 120_000).unwrap()
            };
        });
        let (status, listed) = fixture.get("/api/v1/jobs");
        assert_eq!(status, 200);
        assert_eq!(listed[0]["pool_size"], 2);
        assert!(listed[0].get("pool_mode").is_none());
        assert_eq!(listed[0]["cpus"], 1);
        let (status, reply) = fixture.get("/api/v1/client/status?id=job-1");
        assert_eq!(status, 200);
        assert_eq!(reply["jobs"][0]["admitted"]["pool_size"], 2);
        assert!(reply["jobs"][0]["admitted"].get("pool_mode").is_none());
        assert_eq!(reply["jobs"][0]["admitted"]["cpus"], 1);
    }
}

#[test]
fn host_separates_lent_borrowers_from_the_tests_pool() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9,10,11]\ngeneral=[0,1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n").unwrap());
        for id in ["job-2", "job-3"] {
            crate::fixtures::submit(
                coordinator,
                crate::fixtures::container_submission(id).unwrap(),
                2000,
            )
            .unwrap();
        }
        coordinator.state.ledger.admit_all();
    });
    let (_, hosts) = fixture.get("/api/v1/hosts");
    let host = &hosts[0];
    assert_eq!(
        host["lent_pool"],
        json!({"cpus":[8,9,10,11], "size":4, "used":1, "jobs":[{"id":"job-3", "cpus":1}], "load":null, "mode":"limit"})
    );
    assert_eq!(host["free_cpus"], json!([]));
    assert_eq!(host["tests_pool"]["used"], 2);
    assert_eq!(host["tests_pool"]["jobs"].as_array().unwrap().len(), 2);
}

#[test]
fn hosts_report_only_the_load_of_its_pool_cpus() {
    let fixture = Fixture::with_state(|coordinator| {
        let ledger = &mut coordinator.state.ledger;
        ledger.reload(wrq_core::HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9]\ngeneral=[0,1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n").unwrap());
        ledger.cpu_loads = Some((
            crate::service::now_unix(),
            [
                (0, [20.0, 30.0]),
                (1, [60.0, 70.0]),
                (8, [10.0, 5.0]),
                (99, [100.0, 100.0]),
            ]
            .into(),
        ));
        let snapshot = crate::allocation_snapshot::capture(
            &coordinator.state,
            "fixture",
            crate::service::now(),
        );
        let loads = snapshot[0].host.pool_loads.as_ref().unwrap();
        assert_eq!(loads.tests.unwrap().avg10.to_bits(), 40.0_f64.to_bits());
        assert_eq!(loads.lent, None);
        assert_eq!(
            coordinator
                .state
                .ledger
                .pool_load(&[0, 1], crate::service::now() + 6_000),
            None
        );
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(
        hosts[0]["tests_pool"]["load"],
        json!({"avg10":40.0,"avg60":50.0,"max_cpu_avg10":60.0})
    );
    assert_eq!(hosts[0]["lent_pool"]["load"], Value::Null);
    serde_json::from_value::<Vec<wrq_api::types::Host>>(hosts).unwrap();
}

#[test]
fn the_host_record_shows_the_tests_pool_as_one_block_with_its_jobs() {
    let (_, hosts) = pool_fixture().get("/api/v1/hosts");
    assert_eq!(
        hosts[0]["tests_pool"],
        json!({"cpus":[0, 1], "size":2, "used":1, "jobs":[{"id":"job-1", "cpus":1}], "load":null, "mode":"limit"})
    );
    // The pool's CPUs are held by no job one by one, but they are not free ids either: what is free
    // in the pool is `size - used`.
    assert_eq!(hosts[0]["free_cpus"], json!([]));
    assert!(hosts[0]["cpus"]
        .as_array()
        .unwrap()
        .iter()
        .all(|cpu| cpu["job"].is_null()));
    let (_, plain) = crate::http_tests::Fixture::with_state(|_| {}).get("/api/v1/hosts");
    assert_eq!(
        plain[0]["tests_pool"],
        json!({"cpus":[0, 1], "size":2, "used":0, "jobs":[], "load":null, "mode":"limit"})
    );
}

#[test]
fn running_jobs_report_elapsed_time_from_admitted_ms_before_attempt_starts() {
    let now = crate::service::now();
    let mut model_id = String::new();
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(
            wrq_core::HostConfig::parse(
                "[cpus]\ntla=[0,1,2,3]\ngeneral=[4,5]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'",
            )
            .unwrap(),
        );
        let container = coordinator.state.jobs.get_mut("job-1").unwrap();
        container.phase = wrq_runner::Phase::Running;
        container.attempt = None;
        container.admitted_ms = Some(now.saturating_sub(45_000));

        let tla_sub = crate::manager_tests::tla_submission();
        model_id = tla_sub.id.clone();
        coordinator
            .submit(&tla_sub, now.saturating_sub(100_000))
            .unwrap();
        let model = coordinator.state.jobs.get_mut(&model_id).unwrap();
        model.phase = wrq_runner::Phase::Running;
        model.attempt = None;
        model.admitted_ms = Some(now.saturating_sub(90_000));
    });

    let (status, list) = fixture.get("/api/v1/jobs");
    assert_eq!(status, 200);
    let rows = list.as_array().unwrap();
    let c_row = rows.iter().find(|r| r["id"] == "job-1").unwrap();
    let m_row = rows.iter().find(|r| r["id"] == model_id).unwrap();
    let c_elapsed = c_row["elapsed_s"].as_u64().unwrap();
    let m_elapsed = m_row["elapsed_s"].as_u64().unwrap();
    assert!(
        (45..=50).contains(&c_elapsed),
        "container elapsed_s={c_elapsed}"
    );
    assert!(
        (90..=95).contains(&m_elapsed),
        "model elapsed_s={m_elapsed}"
    );

    let (status, m_detail) = fixture.get(&format!("/api/v1/jobs/{model_id}"));
    assert_eq!(status, 200);
    let m_running = m_detail["tla"]["running_s"].as_u64().unwrap();
    assert!(
        (90..=95).contains(&m_running),
        "model tla.running_s={m_running}"
    );

    // Once the container attempt starts with started_ms > 0, active_times switches to it.
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.phase = wrq_runner::Phase::Running;
    job.admitted_ms = Some(now.saturating_sub(60_000));
    job.attempt = Some(
        serde_json::from_value(json!({
            "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_at":null, "steps":[], "diagnostics":[]
        }))
        .unwrap(),
    );
    assert_eq!(
        job.active_timestamps(),
        Some((
            wrq_core::UnixMillis::from_millis(now.saturating_sub(60_000)),
            None
        ))
    );
    job.attempt.as_mut().unwrap().started_ms = now.saturating_sub(10_000);
    assert_eq!(
        job.active_timestamps(),
        Some((
            wrq_core::UnixMillis::from_millis(now.saturating_sub(10_000)),
            None
        ))
    );
}

#[test]
fn client_waiting_records_publish_snapshot_for_ls_and_status() {
    #[derive(serde::Deserialize)]
    struct Legacy {
        id: String,
    }
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse(
            "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
        )
        .unwrap();
        coordinator.state.ledger = wrq_core::Ledger::new(config);
        let request = |name, cpus| wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(cpus),
            memory_mib: Some(1024),
            size: None,
        };
        coordinator
            .state
            .ledger
            .submit(request("running", 2))
            .unwrap();
        coordinator.state.ledger.admit_next().unwrap();
        coordinator
            .state
            .ledger
            .submit(request("job-1", 1))
            .unwrap();
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Queued;
    });
    for path in ["/api/v1/client/ls", "/api/v1/client/status"] {
        let (status, response) = fixture.get(path);
        assert_eq!(status, 200, "{response}");
        let job = response["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == "job-1")
            .unwrap();
        let waiting = &job["waiting"][0];
        assert_eq!(waiting["host"], "fixture");
        assert_eq!(waiting["numbers"]["needs_cpus"], 1);
        assert!(waiting["full"]
            .as_str()
            .unwrap()
            .contains("expected start unavailable for shared CPU pools"));
        assert_eq!(
            waiting["short"],
            "needs 1 CPU; 0 free of 2 general; — expected start unavailable for shared CPU pools"
        );
        let legacy: Legacy = serde_json::from_value(job.clone()).unwrap();
        assert_eq!(legacy.id, "job-1");
    }
}

#[test]
fn concise_room_reason_is_shared_by_hosts_list_and_queue_status() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut config = wrq_core::HostConfig::parse("[cpus]\ntla=[16,17,18,19,20,21,22,23,24,25,26,27]\ngeneral=[0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true").unwrap();
        config.lend_tla_as_pool = true;
        let ledger = &mut coordinator.state.ledger;
        *ledger = wrq_core::Ledger::new(config);
        let request = |name, cpus| wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(cpus),
            memory_mib: Some(128),
            size: None,
        };
        let readings = |lent| {
            (0..28)
                .map(|cpu| (cpu, [if cpu < 16 { 0.0 } else { lent }; 2]))
                .collect()
        };
        ledger.observe_cpu_loads(readings(0.0), 1_000);
        ledger.submit(request("fill", 16)).unwrap();
        assert_eq!(
            ledger.admit_next().unwrap().id,
            wrq_core::JobId::new("fill")
        );
        assert!(ledger.confirm_pool_start(&wrq_core::JobId::new("fill"), 1_000));
        ledger.observe_cpu_loads(readings(95.0), 401_000);
        ledger.submit(request("ramp", 1)).unwrap();
        let ramp = ledger.admit_next().unwrap().id;
        assert_eq!(ramp, wrq_core::JobId::new("ramp"));
        assert!(ledger.confirm_pool_start(&ramp, 401_000));
        ledger.observe_load_profile(
            ramp,
            "long job name ".repeat(350),
            Some(401_000),
            None,
            None,
        );
        ledger.submit(request("job-1", 8)).unwrap();
        assert!(ledger.admit_next().is_none());
    });
    let (status, response) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200, "{response}");
    let reason = response[0]["waiting"][0]["why"].as_str().unwrap();
    assert!(reason.len() < 300, "{reason}");
    assert!(reason.contains("settling (30 s)"), "{reason}");
    assert_eq!(
        reason.matches("needs 8, best pool has ").count(),
        1,
        "{reason}"
    );
    assert!(
        reason.contains("lent pool: admission brake holding"),
        "{reason}"
    );
    for path in [
        "/api/v1/client/ls",
        "/api/v1/client/status",
        "/api/v1/client/ls?id=job-1",
    ] {
        let (status, response) = fixture.get(path);
        assert_eq!(status, 200, "{response}");
        let waiting = &response["jobs"][0]["waiting"][0];
        assert_eq!(waiting["full"], reason);
        assert_ne!(waiting["truncated"], true);
    }
    let (status, response) = fixture.get("/api/v1/client/queue-status");
    assert_eq!(status, 200, "{response}");
    assert_eq!(
        response["head_waiting"],
        format!("#1 job-1 on fixture: {reason}")
    );
}

#[test]
fn tmpfs_queue_memory_split_preserves_previous_client_shape() {
    let fixture = Fixture::with_state(|coordinator| {
        let host = |cap| {
            wrq_core::HostConfig::parse(&format!(
            "[cpus]\ngeneral=[0,1]\ntla=[]\n[memory]\ntotal='30GiB'\nreserve='1GiB'\n[container]\nmemory_cap='{cap}GiB'"
        )).unwrap()
        };
        let ledger = &mut coordinator.state.ledger;
        *ledger = wrq_core::Ledger::new(host(9));
        let request = |name, memory| wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Container,
            priority: None,
            cpus: Some(2),
            memory_mib: Some(memory),
            size: None,
        };
        ledger
            .submit_with_tmpfs(request("job-1", 9216), "gate", 2624)
            .unwrap();
        ledger.submit(request("no-tmpfs", 128)).unwrap();
        ledger.reload(host(8));
    });
    let split = json!({"memory_mib": 9216, "tmpfs_mib": 2624});
    let reason = "11840 MiB (9216 MiB + 2624 MiB tmpfs) above the pool cap 8192 MiB";
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200, "{hosts}");
    let mut wait = hosts[0]["waiting"][0].clone();
    assert_eq!(wait["memory_split"], split);
    for key in ["waiting_for", "why", "short"] {
        assert!(wait[key].as_str().unwrap().contains(reason), "{wait}");
    }
    assert!(hosts[0]["waiting"][1].get("memory_split").is_none());
    let previous: legacy::LegacyWaiting = serde_json::from_value(wait.clone()).unwrap();
    wait.as_object_mut().unwrap().remove("memory_split");
    assert_eq!(serde_json::to_value(previous).unwrap(), wait);
    let _: wrq_api::types::Waiting = serde_json::from_value(wait).unwrap();

    let (status, mut queue) = fixture.get("/api/v1/client/queue-status");
    assert_eq!(status, 200, "{queue}");
    assert_eq!(queue["head_memory_split"], split);
    assert!(
        queue["head_waiting"].as_str().unwrap().contains(reason),
        "{queue}"
    );
    let previous: legacy::ClientQueueStatus = serde_json::from_value(queue.clone()).unwrap();
    queue.as_object_mut().unwrap().remove("head_memory_split");
    assert_eq!(serde_json::to_value(previous).unwrap(), queue);
    let _: wrq_api::types::ClientQueueStatus = serde_json::from_value(queue).unwrap();
}

#[test]
fn client_waiting_limits_hosts_and_marks_truncation() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64"; 9]);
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
            volumes: std::collections::BTreeSet::new(),
            pinned: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            requires_privileged: false,
            ci: false,
        })
        .unwrap();
        coordinator.state.pool = Some(pool);
        coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Queued;
    });
    for path in ["/api/v1/client/ls", "/api/v1/client/status"] {
        let (status, response) = fixture.get(path);
        assert_eq!(status, 200, "{response}");
        let job = response["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == "job-1")
            .unwrap();
        assert_eq!(job["waiting"].as_array().unwrap().len(), 8);
        assert_eq!(job["waiting_truncated"], true);
        for record in job["waiting"].as_array().unwrap() {
            for key in ["host", "short", "full"] {
                assert!(record[key].as_str().unwrap().len() <= 512);
            }
        }
    }
}

#[test]
fn client_waiting_status_and_ls_obey_response_limits() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut pool = crate::pool_config_tests::pool(&["linux/amd64"; 8]);
        pool.hold_queue(wrq_core::QueueHold {
            since: wrq_core::UnixMillis::from_millis(0),
            reason: "x".repeat(600),
        });
        let template = coordinator.state.jobs["job-1"].clone();
        for index in 0..100 {
            let id = format!("waiting-{index:03}");
            pool.submit(wrq_core::PoolJob {
                source: None,
                name: None,
                request: wrq_core::JobRequest {
                    id: wrq_core::JobId::new(&id),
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
            let mut job = template.clone();
            job.id = id.clone();
            job.phase = wrq_runner::Phase::Queued;
            coordinator.state.jobs.insert(id, job);
        }
        coordinator.state.pool = Some(pool);
    });
    for path in ["/api/v1/client/ls?limit=200", "/api/v1/client/status"] {
        let (status, _, body) = fixture.raw("GET", path);
        assert_eq!(status, 200);
        assert!(body.len() <= 1_048_576, "{path}: {}", body.len());
        let response: serde_json::Value = serde_json::from_slice(&body).unwrap();
        if path.ends_with("status") {
            assert_eq!(response["truncated"], true);
            assert!(response["omitted"].as_u64().unwrap() > 0);
            let jobs = response["jobs"].as_array().unwrap();
            assert!(jobs.iter().any(|job| job["waiting"].is_array()));
            for job in jobs {
                assert_ne!(job["waiting_truncated"], true);
                if let Some(waiting) = job["waiting"].as_array() {
                    assert_eq!(waiting.len(), 8);
                }
            }
        } else {
            assert!(response["next"].is_string());
        }
    }
}

#[test]
fn client_waiting_clips_long_hold_reason_on_utf8_boundaries() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.hold_queue(wrq_core::QueueHold {
            since: wrq_core::UnixMillis::from_millis(0),
            reason: format!("quoted tests pool: actual room {}", "🙂".repeat(200)),
        });
        coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Queued;
    });
    let (status, response) = fixture.get("/api/v1/client/ls");
    assert_eq!(status, 200);
    let record = &response["jobs"][0]["waiting"][0];
    assert_eq!(record["truncated"], true);
    assert!(record["full"].as_str().unwrap().len() <= 512);
    assert!(record["short"].as_str().unwrap().len() <= 512);
    assert!(record["numbers"]["hold"]["reason"].as_str().unwrap().len() <= 512);
}

#[test]
fn waiting_estimate_contract_now_round_trip() {
    let estimate = wrq_core::WaitingEstimate {
        result: wrq_core::StartEstimate::Now,
        interchangeable_cpus: true,
        ignores_lending: true,
        ignores_shares: true,
        first_position_only: true,
    };
    let json = serde_json::to_value(&estimate).unwrap();
    assert_eq!(json["result"], json!({"state":"now"}));
    let typed: wrq_api::types::WaitingEstimate = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), json);
    let core: wrq_core::WaitingEstimate = serde_json::from_value(json).unwrap();
    assert_eq!(core, estimate);
}

#[test]
fn http_hosts_failed_drain_reports_holder_timing_unavailable() {
    #[derive(serde::Deserialize)]
    struct LegacyWaiting {
        id: String,
        waiting_for: Option<String>,
    }
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse(
            "[cpus]\ntla=[0,1]\ngeneral=[]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[sizes.medium]\ncpus=2\nmemory='1GiB'",
        )
        .unwrap();
        coordinator.state.ledger = wrq_core::Ledger::new(config);
        let request = |name, cpus| wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Tla,
            priority: None,
            cpus: None,
            memory_mib: None,
            size: Some(if cpus == 2 {
                wrq_core::Size::Medium
            } else {
                wrq_core::Size::Small
            }),
        };
        coordinator
            .state
            .ledger
            .submit(request("job-1", 2))
            .unwrap();
        coordinator.state.ledger.admit_next().unwrap();
        coordinator
            .state
            .ledger
            .submit(request("waiting", 1))
            .unwrap();
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.phase = wrq_runner::Phase::Running;
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.job_file = "invalid".into();
        job.attempt = Some(crate::AttemptStatus::from(&attempt));
    });
    let (status, error) = fixture.get("/api/v1/queue");
    assert_eq!(status, 500, "{error}");
    for path in ["/api/v1/hosts", "/api/v1/ledger"] {
        let (status, hosts) = fixture.get(path);
        assert_eq!(status, 200);
        let wait = &hosts[0]["waiting"][0];
        let why = wait["why"].as_str().unwrap();
        assert!(why.ends_with("; — holder timing unavailable"), "{why}");
        assert_eq!(
            wait["short"],
            "needs 1 TLA CPU; 0 free of 2 TLA; — holder timing unavailable"
        );
        assert_eq!(
            wait["numbers"]["estimate"]["result"],
            json!({"state":"unavailable", "reason":"holder timing unavailable"})
        );
        assert!(wait["numbers"]["first_end"].is_null());
        let typed: wrq_api::types::Waiting = serde_json::from_value(wait.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), *wait);
        let legacy: LegacyWaiting = serde_json::from_value(wait.clone()).unwrap();
        assert_eq!(legacy.id, "waiting");
        assert!(legacy.waiting_for.is_some());
    }
}

#[test]
fn http_hosts_waiting_holder_timing_comes_from_drain_snapshot() {
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse(
            "[cpus]\ntla=[0,1]\ngeneral=[]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[sizes.medium]\ncpus=2\nmemory='1GiB'",
        )
        .unwrap();
        coordinator.state.ledger = wrq_core::Ledger::new(config);
        let request = |name, cpus| wrq_core::JobRequest {
            id: wrq_core::JobId::new(name),
            kind: wrq_core::JobKind::Tla,
            priority: None,
            cpus: None,
            memory_mib: None,
            size: Some(if cpus == 2 {
                wrq_core::Size::Medium
            } else {
                wrq_core::Size::Small
            }),
        };
        coordinator
            .state
            .ledger
            .submit(request("job-1", 2))
            .unwrap();
        coordinator.state.ledger.admit_next().unwrap();
        coordinator
            .state
            .ledger
            .submit(request("waiting", 1))
            .unwrap();
        for _ in 0..20 {
            coordinator.state.duration_history.record("gate", 580);
        }
        let now = crate::service::now();
        let attempt: wrq_runner::Attempt = serde_json::from_value(json!({
            "id":"job-1", "host":"fixture", "project_name":"fixture", "tree":".", "compose":"compose.yml", "service":"job",
            "source_project":"test", "source_worktree":"/a", "cpu_ids":[0,1], "memory_limit":1073741824,
            "phase":"Running", "outcome":null, "started_at":wrq_core::UnixMillis::from_millis(now.saturating_sub(10_000)).to_utc_text().unwrap(), "ended_at":null, "timeout":"18m", "boot_id":"test",
            "outputs":[], "stop_reason":null, "cleaned":false,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_at":null, "steps":[], "diagnostics":[], "log":[], "omitted":0, "seen":{}
        })).unwrap();
        let mut waiting = coordinator.state.jobs["job-1"].clone();
        waiting.id = "waiting".into();
        waiting.phase = wrq_runner::Phase::Queued;
        coordinator.state.jobs.insert(waiting.id.clone(), waiting);
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.phase = wrq_runner::Phase::Running;
        job.job_file = job.job_file.replace("5s", "18m");
        job.attempt = Some(crate::AttemptStatus::from(&attempt));
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    let wait = &hosts[0]["waiting"][0];
    let timing = &wait["numbers"]["first_end"];
    assert_eq!(timing["cap_secs"], 1080);
    let elapsed = timing["elapsed_secs"].as_u64().unwrap();
    assert!((10..=15).contains(&elapsed), "elapsed={elapsed}");
    let why = wait["why"].as_str().unwrap();
    let left = 1080 - elapsed;
    let expected = format!(
        "the first ends in about {}m{}s (cap 18m, ran {}s)",
        left / 60,
        left % 60,
        elapsed
    );
    assert!(why.contains(&expected), "{why}");
    let remaining = 580 - elapsed;
    let expected_start = format!(
        "expected start in about {}m{}s (estimate from the last 20 runs of gate: median 9m40s)",
        remaining / 60,
        remaining % 60
    );
    assert!(why.contains(&expected_start), "{why}");
    assert_eq!(wait["numbers"]["estimate"]["result"]["state"], "available");
    assert_eq!(wait["numbers"]["estimate"]["result"]["source"], "gate");
    assert_eq!(wait["numbers"]["estimate"]["result"]["in_secs"], remaining);
    for path in ["/api/v1/hosts", "/api/v1/ledger"] {
        let (status, records) = fixture.get(path);
        assert_eq!(status, 200);
        let record = &records[0]["waiting"][0];
        let typed: wrq_api::types::Waiting = serde_json::from_value(record.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), *record);
        assert_eq!(
            record["numbers"]["estimate"]["result"]["state"],
            "available"
        );
        let first = &record["numbers"]["first_end"];
        assert_eq!(
            first["in_secs"],
            1080 - first["elapsed_secs"].as_u64().unwrap()
        );
    }
    for path in ["/api/v1/client/ls", "/api/v1/client/status"] {
        let (status, response) = fixture.get(path);
        assert_eq!(status, 200);
        let jobs = response["jobs"].as_array().unwrap();
        let waiting = jobs.iter().find(|job| job["id"] == "waiting").unwrap();
        assert_eq!(
            waiting["waiting"][0]["numbers"]["estimate"]["result"]["state"],
            "available"
        );
        assert!(waiting["waiting"][0]["short"]
            .as_str()
            .unwrap()
            .contains("last 20 runs of gate"));
        let running = jobs.iter().find(|job| job["id"] == "job-1").unwrap();
        assert!(running.get("waiting").is_none());
    }
}

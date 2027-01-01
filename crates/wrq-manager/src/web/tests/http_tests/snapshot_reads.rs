#[test]
fn hosts_request_does_not_snapshot_ended_jobs() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 1400, (60, 120));
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let address = http.address();
    let started = std::time::Instant::now();
    let client = std::thread::spawn(move || request(&address, "GET", "/api/v1/hosts", ""));
    while !client.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "request timed out"
        );
        http.poll(&mut coordinator).unwrap();
        std::thread::yield_now();
    }
    let (status, hosts) = client.join().unwrap();
    eprintln!("hosts request: {:?}", started.elapsed());
    assert_eq!(status, 200);
    assert!(hosts.is_array());
    assert!(!http.has_snapshot(), "hosts took a whole-state snapshot");
}

#[cfg(target_os = "linux")]
#[test]
fn stats_request_does_not_snapshot_ended_jobs() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 1400, (60, 120));
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let address = http.address();
    let started = std::time::Instant::now();
    let client = std::thread::spawn(move || request(&address, "GET", "/api/v1/stats", ""));
    while !client.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "request timed out"
        );
        http.poll(&mut coordinator).unwrap();
        std::thread::yield_now();
    }
    let (status, stats) = client.join().unwrap();
    eprintln!("stats request: {:?}", started.elapsed());
    assert_eq!(status, 200);
    assert_eq!(stats["runs"], 1400);
    assert!(!http.has_snapshot(), "stats took a whole-state snapshot");
}

#[cfg(target_os = "linux")]
#[test]
fn jobs_request_does_not_snapshot_ended_model_checks() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.name = "model".into();
    job.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    job.tla = Some(wrq_core::TlaInput {
        configuration: "model.tla".into(),
        size: None,
        identity: "test".into(),
    });
    crate::runner_use_tests::ended_jobs(&mut coordinator, 2000, (60, 120));
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let address = http.address();
    let started = std::time::Instant::now();
    let client = std::thread::spawn(move || request(&address, "GET", "/api/v1/jobs", ""));
    while !client.is_finished() {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "request timed out"
        );
        http.poll(&mut coordinator).unwrap();
        std::thread::yield_now();
    }
    let (status, jobs) = client.join().unwrap();
    eprintln!("jobs request: {:?}", started.elapsed());
    assert_eq!(status, 200);
    assert_eq!(jobs.as_array().unwrap().len(), 101);
    assert!(!http.has_snapshot(), "jobs took a whole-state snapshot");
}

#[test]
fn queue_snapshot_reports_unavailable_and_invalid_drain() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    assert_eq!(
        http.unpublished_queue_and_capabilities_status(),
        (true, true)
    );
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.attempt = Some(crate::AttemptStatus::from(
        &crate::level_facts_tests::attempt_after("job-1", 0, &[]),
    ));
    job.job_file = "invalid".into();
    // Publication is synchronous; checking its result needs no listener or loop.
    http.publish_list_snapshot(&mut coordinator);
    let error = http.snapshot_queue_at(0).unwrap_err();
    assert!(
        error.to_string().starts_with("the job file is invalid:"),
        "{error}"
    );
}

#[test]
fn generated_capabilities_read_completes_without_the_loop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _sent = send.send(request(&address, "GET", "/api/v1/client/capabilities", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn generated_queue_read_completes_without_the_loop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _sent = send.send(request(&address, "GET", "/api/v1/client/queue-status", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn queue_read_completes_without_an_operation_on_the_loop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    let address = http.address();
    let handlers = http.handler_ids();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut socket = TcpStream::connect(address).unwrap();
        write!(
            socket,
            "GET /api/v1/queue HTTP/1.0\r\nHost: fixture\r\n\r\n"
        )
        .unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        let _sent = send.send(response);
    });
    let start = std::time::Instant::now();
    while handlers.lock().unwrap().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(2));
        http.poll(&mut coordinator).unwrap();
        std::thread::yield_now();
    }
    let response = receive.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(response.starts_with("HTTP/1.0 200"), "{response}");
    let timing = response
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("server-timing:"))
        .unwrap();
    let millis: f64 = timing
        .split("total;dur=")
        .nth(1)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(millis < 2000.0, "{timing}");
}

#[test]
fn hosts_read_completes_without_an_operation_on_the_loop() {
    let _docker = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 200, (0, 0));
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(request(&address, "GET", "/api/v1/hosts", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn lent_pool_and_job_move_reads_use_published_snapshot_without_the_loop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator.state.ledger.reload(wrq_core::HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[4,5]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n").unwrap());
    coordinator.state.jobs.get_mut("job-1").unwrap().lent_move = Some(crate::model::LentMove {
        at_ms: 123,
        cpu_ids: vec![0, 1],
    });
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let hosts = request(&address, "GET", "/api/v1/hosts", "");
        let job = request(&address, "GET", "/api/v1/jobs/job-1", "");
        let _ = send.send((hosts, job));
    });
    let (hosts, job) = receive.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(hosts.0, 200);
    assert_eq!(hosts.1[0]["lent_pool"]["cpus"], serde_json::json!([4, 5]));
    assert_eq!(job.0, 200);
    assert_eq!(
        job.1["lent_move"],
        serde_json::json!({"at_ms":123,"cpu_ids":[0,1]})
    );
}

#[test]
fn active_detail_snapshot_matches_old_mixed_view() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let base = coordinator.state.jobs["job-1"].clone();
    for (id, phase, held, frozen) in [
        ("running", wrq_runner::Phase::Running, false, false),
        ("waiting", wrq_runner::Phase::Queued, false, false),
        ("held", wrq_runner::Phase::Queued, true, false),
        ("frozen", wrq_runner::Phase::Running, false, true),
    ] {
        let mut job = base.clone();
        job.id = id.into();
        job.phase = phase;
        job.held = held.then(|| "hold".into());
        job.frozen = frozen;
        if phase == wrq_runner::Phase::Running {
            job.attempt = Some(crate::AttemptStatus::from(
                &crate::level_facts_tests::attempt_after(id, 0, &[]),
            ));
        }
        coordinator.state.jobs.insert(id.into(), job);
    }
    let mut model = base.clone();
    model.id = "model".into();
    model.name = "model".into();
    model.phase = wrq_runner::Phase::Running;
    model.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
    model.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: None,
        identity: "test".into(),
    });
    let records = [crate::level_facts_tests::record("level", 3)];
    let mut attempt = crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(
        "model", 0, &records,
    ));
    attempt.last_output_at = Some(wrq_core::UnixMillis::from_millis(7000));
    model.attempt = Some(attempt);
    model.prior_running_ms = 4000;
    coordinator
        .state
        .jobs
        .insert(model.id.clone(), model.clone());
    model.id = "quint".into();
    model.name = "q".into();
    model.resume = Some(crate::Resume {
        timeout_secs: Some(50),
        ..Default::default()
    });
    model.job_file = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']".into();
    coordinator.state.jobs.insert(model.id.clone(), model);
    let mut cache = crate::jobs::ListViewCache::default();
    let http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    for _ in 0..2 {
        let snapshot = cache.publish(&mut coordinator.state, "fixture");
        for now in [10_000, 30_000] {
            for id in ["running", "waiting", "held", "frozen", "model", "quint"] {
                let (old, actual) = http
                    .parity_detail_at(&coordinator.state, &snapshot, id, now)
                    .unwrap();
                assert_eq!(actual, old, "{id} at {now}");
            }
        }
        let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[container]\nmemory_cap='16MiB'\n[sizes.small]\ncpus=2\nmemory='1GiB'\ntime_cap='7m'").unwrap();
        coordinator.state.ledger.reload(config);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn socket_ls_shared_jobs_memory_cost() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 200, (60, 120));
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    let before = crate::allocation_tests::start();
    let shared = snapshot.client_jobs.clone();
    let shared_bytes = before.finish();
    let before = crate::allocation_tests::start();
    let public: Vec<_> = coordinator
        .state
        .jobs
        .values()
        .map(crate::Job::public)
        .collect();
    let public_bytes = before.finish();
    eprintln!(
        "socket ls: {} jobs, shared={shared_bytes} bytes, public clones={public_bytes} bytes",
        shared.len()
    );
    assert_eq!(shared.len(), public.len());
    assert!(shared_bytes < public_bytes);
}

#[cfg(target_os = "linux")]
#[test]
fn active_detail_snapshot_memory_cost() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 200, (60, 120));
    for job in coordinator.state.jobs.values_mut() {
        job.phase = wrq_runner::Phase::Running;
        job.name = "model".into();
        job.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into();
        job.tla = Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "test".into(),
        });
    }
    let before = crate::allocation_tests::start();
    let mut cache = crate::jobs::ListViewCache::default();
    let snapshot = cache.publish(&mut coordinator.state, "fixture");
    let used = before.finish();
    eprintln!(
        "active detail snapshot: {used} bytes for {} jobs",
        snapshot.jobs.len()
    );
    assert_eq!(snapshot.jobs.len(), 201);
}

#[test]
fn fixture_poll_discards_previous_request_costs() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    let _replies = http.enqueue_test_operations(2);
    http.poll(&mut coordinator).unwrap();
    http.poll(&mut coordinator).unwrap();
    assert!(http.take_request_costs().is_empty());
}

#[test]
fn operation_flood_is_bounded_per_drain() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let replies = http.enqueue_test_operations(1000);
    http.poll_bounded(&mut coordinator).unwrap();
    assert_eq!(
        replies
            .iter()
            .filter(|reply| reply.try_recv().is_ok())
            .count(),
        64
    );
}

#[test]
fn loop_request_cost_names_http_path_and_client() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    for (path, expected) in [
        (
            "/api/v1/client/status?secret=value",
            "/api/v1/client/status",
        ),
        ("/api/v1/client/status", "/api/v1/client/status"),
    ] {
        let address = http.address();
        let client = std::thread::spawn(move || request(&address, "GET", path, ""));
        let mut costs = Vec::new();
        let started = std::time::Instant::now();
        while !client.is_finished() {
            assert!(started.elapsed() < Duration::from_secs(2));
            http.poll(&mut coordinator).unwrap();
            costs.extend(http.take_request_costs());
            std::thread::yield_now();
        }
        assert_eq!(client.join().unwrap().0, 200);
        assert_eq!(costs.len(), 1, "{costs:?}");
        assert!(
            costs[0].contains(&format!("path={expected:?}")),
            "{costs:?}"
        );
        assert!(costs[0].contains("client=127.0.0.1:"), "{costs:?}");
        assert!(costs[0].contains("elapsed_ms="), "{costs:?}");
        assert!(!costs[0].contains("secret"), "{costs:?}");
    }
}

#[test]
fn runner_usage_stats_read_numeric_samples_and_rollups() {
    use wrq_api::types::Stats;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (status, old) = request(&address, "GET", "/api/v1/stats", "");
    assert_eq!(status, 200);
    assert!(old.get("runner_usage").is_none());
    let _: Stats = serde_json::from_value(old).unwrap();
    let db = rusqlite::Connection::open(root.path().join(crate::sample_store::FILE)).unwrap();
    let minute = i64::try_from(crate::service::now() / 60_000 * 60_000).unwrap() - 120_000;
    db.execute(
        "INSERT INTO runner_usage VALUES (?1, 'fixture', 4000, 128, 4, NULL, NULL, NULL)",
        [minute],
    )
    .unwrap();
    db.execute(
        "INSERT INTO runner_thread_usage VALUES (?1, 'exited', 1000, 0), (?1, 'tick', 3000, 4)",
        [minute],
    )
    .unwrap();
    db.execute("INSERT INTO runner_path_usage VALUES (?1, '/api/v1/jobs/{id}', '2xx', 3, 150, 400, 15, 63), (?1, '/api/v1/jobs/{id}', '4xx', 1, 100, 5, 3, 3), (?1, '/api/v1/status', '2xx', 1, 200, 10, 7, 7)", [minute]).unwrap();
    let hour = minute.div_euclid(3_600_000) * 3_600_000 - 7_200_000;
    db.execute(
        "INSERT INTO runner_usage_rollups VALUES (?1, 'prior', 2000, NULL, 4, NULL, NULL, NULL, 2)",
        [hour],
    )
    .unwrap();
    db.execute("INSERT INTO runner_thread_usage_rollups VALUES (?1, 'prior', 'exited', 250, 0), (?1, 'prior', 'tick', 1750, 4)", [hour]).unwrap();
    db.execute("INSERT INTO runner_path_usage_rollups VALUES (?1, '/api/v1/status', '2xx', 7, 600, 1000, 31, 127)", [hour]).unwrap();
    let (status, new) = request(&address, "GET", "/api/v1/stats?window=24h", "");
    assert_eq!(status, 200);
    let new: Stats = serde_json::from_value(new).unwrap();
    let usage = new.runner_usage.unwrap();
    assert_eq!(
        (
            usage.hour.minutes,
            usage.hour.process_cpu_ms,
            usage.hour.exited_cpu_ms
        ),
        (1, 4000, 1000)
    );
    assert_eq!(
        (
            usage.day.minutes,
            usage.day.process_cpu_ms,
            usage.day.exited_cpu_ms
        ),
        (3, 6000, 1250)
    );
    assert_eq!(usage.day.thread_groups.first().unwrap().cpu_ms, 4750);
    let top = usage.hour.top_paths.first().unwrap();
    assert_eq!((top.path.as_str(), top.cpu_us), ("/api/v1/jobs/{id}", 250));
    let top = usage.day.top_paths.first().unwrap();
    assert_eq!((top.path.as_str(), top.cpu_us), ("/api/v1/status", 800));

    let (status, version) = request(&address, "GET", "/api/v1/client/version", "");
    assert_eq!(status, 200);
    let version: wrq_api::types::ClientVersion = serde_json::from_value(version).unwrap();
    let latest = version.runner_usage_minute.unwrap();
    assert_eq!(
        wrq_core::UnixMillis::from_utc_text(&latest.sampled_at)
            .unwrap()
            .as_millis(),
        u64::try_from(minute).unwrap()
    );
    assert_eq!(latest.process_cpu_ms, 4000);
    assert_eq!(latest.rss_mib, Some(128));
    assert_eq!(latest.open_connections, None);
    assert_eq!(latest.thread_groups.first().unwrap().threads, 4);
    assert_eq!(latest.paths.first().unwrap().p99_us, 7);

    let snapshots = crate::http::list_snapshots(Some(&http), "fixture");
    let mut live = latest;
    live.sampled_at = wrq_core::format_utc_millis(minute + 60_000).unwrap();
    live.build = "idle".into();
    let idle = std::sync::Arc::clone(&snapshots.lock().unwrap().idle);
    idle.minute(minute + 60_000, live);
    let (status, version) = request(&address, "GET", "/api/v1/client/version", "");
    assert_eq!(status, 200);
    assert_eq!(version["runner_usage_minute"]["build"], "idle");
    let (status, result) = request(&address, "GET", "/api/v1/stats?window=24h", "");
    assert_eq!(status, 200);
    let combined: Stats = serde_json::from_value(result).unwrap();
    let hour = combined.runner_usage.unwrap().hour;
    assert_eq!((hour.minutes, hour.process_cpu_ms), (2, 8000));
    assert_eq!(hour.top_paths[0].cpu_us, 500);
}

#[test]
fn empty_stats_read_completes_without_loop_operation() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(request(&address, "GET", "/api/v1/stats", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn active_detail_read_completes_without_loop_operation() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(request(&address, "GET", "/api/v1/jobs/job-1", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

#[test]
fn jobs_read_completes_without_an_operation_on_the_loop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let (send, receive) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let _ = send.send(request(&address, "GET", "/api/v1/jobs", ""));
    });
    assert_eq!(receive.recv_timeout(Duration::from_secs(5)).unwrap().0, 200);
}

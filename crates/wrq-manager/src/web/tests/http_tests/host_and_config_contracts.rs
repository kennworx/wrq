#[test]
fn state_volume_hosts_response_decodes_with_the_previous_client() {
    use serde_json::json;
    let sizes = json!({"database_bytes":11,"backups_bytes":12,"attempts_bytes":13,"archives_bytes":0,"samples_bytes":15,"partial":true,"incomplete":{"attempts":"partial","archives":"unknown"}});
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
        let reply = crate::runner_transport::RunnerReply {
            host: Some("0".into()),
            ..Default::default()
        };
        let mut wire = serde_json::to_value(reply).unwrap();
        wire["state_volume"] = sizes.clone();
        let reply = serde_json::from_value(wire).unwrap();
        crate::pool_service::settle_task(coordinator, "@0", Ok(reply), 1).unwrap();
    });
    let (status, mut value) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(value[0]["state_volume"], sizes);
    assert_host_contract(value.clone());
    let decoded: Vec<previous_host_types::Host> = serde_json::from_value(value.clone()).unwrap();
    value[0].as_object_mut().unwrap().remove("state_volume");
    let old: Vec<previous_host_types::Host> = serde_json::from_value(value).unwrap();
    assert_eq!(decoded, old);
}

#[test]
fn hosts_and_ledger_contract_matches_http_answers() {
    let fixture = contract_fixture();
    for path in ["/api/v1/hosts", "/api/v1/ledger"] {
        let (status, value) = fixture.get(path);
        assert_eq!(status, 200);
        assert_eq!(value.as_array().unwrap().len(), 2);
        assert_eq!(value[0]["running"].as_array().unwrap().len(), 1);
        assert_eq!(value[0]["waiting"].as_array().unwrap().len(), 1);
        assert_eq!(value[0]["disk"].as_array().unwrap().len(), 1);
        assert_eq!(value[0]["tests_pool"]["jobs"].as_array().unwrap().len(), 1);
        assert!(value[0]["running"][0]["tests_pool"].is_object());
        assert_eq!(value[1]["frozen"].as_array().unwrap().len(), 1);
        assert_eq!(value[0]["running"][0]["memory_mib"], 150);
        assert_eq!(value[1]["frozen"][0]["memory_mib"], 150);
        assert_host_contract(value);
    }
    let (_, value) = Fixture::new().get("/api/v1/hosts");
    assert_eq!(value[0].get("cpu_pressure"), Some(&serde_json::Value::Null));
    assert_host_contract(value);
}

#[test]
fn image_hygiene_report_is_shared_by_status_version_and_hosts() {
    let report = wrq_core::ImageReport {
        count: 301,
        wrq_count: 280,
        total_bytes: 1 << 30,
        count_warn: 300,
        warn: true,
        sweep_ms: 1234,
        dangling: Some(75),
        no_progress_passes: Some(3),
        kept: [("used by a container".into(), 301)].into(),
        ..Default::default()
    };
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let store = SqliteStore::open(std::path::Path::new(":memory:")).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let mut coordinator = Manager::open(store, root.path().into(), config, 120_000).unwrap();
    coordinator.local_host = Some("fixture".into());
    let expected = serde_json::to_value(&report).unwrap();
    coordinator.state.ledger.image_report = Some(report);
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let wake = http.take_wake();
    let address = http.address();

    // Only status needs a live coordinator operation; the other routes read snapshots.
    let status = std::thread::scope(|scope| {
        let client = scope.spawn(|| image_report_http_json(&address, "/api/v1/client/status"));
        wake.recv_timeout(Duration::from_secs(2))
            .expect("HTTP status did not wake the coordinator");
        http.poll_bounded(&mut coordinator).unwrap();
        client.join().unwrap()
    });
    assert_eq!(status["image_reports"]["fixture"], expected, "HTTP status");
    for verb in ["version", "versions"] {
        let value = image_reports_over_http(&address, verb);
        assert_eq!(value["fixture"], expected, "HTTP {verb}");
    }
    let hosts = image_report_http_json(&address, "/api/v1/hosts");
    assert_eq!(hosts[0]["image_report"], expected);
    for verb in ["status", "version", "versions"] {
        let reply = coordinator
            .handle(&Request::new(verb), crate::service::now())
            .unwrap();
        assert_eq!(
            serde_json::to_value(&reply.image_reports["fixture"]).unwrap(),
            expected,
            "exec {verb}"
        );
    }
}

fn pool_image_reports_fixture(root: &std::path::Path) -> (Manager<SqliteStore>, serde_json::Value) {
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]);
    let config = pool.hosts["0"].ledger.config().clone();
    let store = SqliteStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut coordinator =
        Manager::open_with_samples(store, root.into(), config.into(), 120_000, |_| None).unwrap();
    let expected: std::collections::BTreeMap<_, _> = [("0", 301), ("1", 100)]
        .into_iter()
        .map(|(host, count)| {
            let report = wrq_core::ImageReport {
                count,
                count_warn: 300,
                warn: count > 300,
                ..Default::default()
            };
            pool.hosts.get_mut(host).unwrap().ledger.image_report = Some(report.clone());
            (host.to_owned(), report)
        })
        .collect();
    coordinator.state.pool = Some(pool);
    (coordinator, serde_json::to_value(expected).unwrap())
}

fn image_reports_over_http(address: &str, verb: &str) -> serde_json::Value {
    image_report_http_json(address, &format!("/api/v1/client/{verb}"))["image_reports"].clone()
}

fn image_report_http_json(address: &str, path: &str) -> serde_json::Value {
    let response = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(2))
        .build()
        .get(&format!("http://{address}{path}"))
        .call()
        .unwrap_or_else(|err| panic!("HTTP {path}: {err}"));
    assert_eq!(response.status(), 200, "HTTP {path}");
    serde_json::from_reader(response.into_reader())
        .unwrap_or_else(|err| panic!("HTTP {path} body: {err}"))
}

#[test]
fn image_hygiene_reports_each_pool_host_on_http_status() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, expected) = pool_image_reports_fixture(root.path());
    let status = crate::http::get_status_in_process(&mut coordinator);
    assert_eq!(status["image_reports"], expected);
}

#[test]
fn image_hygiene_reports_each_pool_host_on_both_version_transports() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, expected) = pool_image_reports_fixture(root.path());
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    // Version reads use the published snapshot; they need no coordinator polling loop.
    for verb in ["version", "versions"] {
        assert_eq!(
            image_reports_over_http(&http.address(), verb),
            expected,
            "HTTP {verb}"
        );
        let exec = coordinator
            .handle(&Request::new(verb), crate::service::now())
            .unwrap();
        assert_eq!(
            serde_json::to_value(exec.image_reports).unwrap(),
            expected,
            "exec {verb}"
        );
    }
}

#[test]
fn hosts_contract_carries_latest_cpu_pressure() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.cpu_pressure = Some(wrq_core::CpuPressure {
            avg10: 5.0,
            avg60: 3.0,
            load1_per_cpu: 0.7,
        });
    });
    let (status, value) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(
        value[0]["cpu_pressure"],
        serde_json::json!({"avg10": 5.0, "avg60": 3.0, "load1_per_cpu": 0.7})
    );
    assert_host_contract(value);
}

#[test]
fn github_forge_status_is_visible_without_credential_paths() {
    let fixture = Fixture::with_state(|coordinator| {
        let config = wrq_core::HostConfig::parse(
            "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[forges.cloud]\nkind='github'\nrepositories=['owner/repo']\ntoken_file='/unused/github'\njob_label='wrq-ci'\nimage='example.invalid/actions-runner:current'\n",
        )
        .unwrap();
        coordinator.state.ledger = wrq_core::Ledger::new(config);
    });
    let (status, value) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(
        value[0]["forge_status"],
        serde_json::json!({"cloud": "github: active"})
    );
    assert!(!value.to_string().contains("/unused/github"));
    assert_host_contract(value);
}

#[test]
fn queue_contract_matches_http_answer() {
    let fixture = contract_fixture();
    for held in [false, true] {
        if held {
            assert_eq!(
                fixture
                    .json("POST", "/api/v1/queue/hold", "{\"reason\":\"deploy\"}")
                    .0,
                200
            );
        }
        let (status, value) = fixture.get("/api/v1/queue");
        assert_eq!(status, 200);
        assert_eq!(value["queue_hold"].is_object(), held);
        assert_eq!(value["drain"]["jobs"].as_array().unwrap().len(), 1);
        let typed: wrq_api::types::Queue = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value);
    }
}

#[test]
fn disk_write_settings_round_trip_the_config_contract() {
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\ndevice='nvme0n1'\ndaily_write_warn=8\n").unwrap();
    let value = serde_json::to_value(config.disk).unwrap();
    let typed: wrq_api::types::DiskPolicy = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), value);
}

#[test]
fn scratch_storage_round_trips_the_config_contract() {
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[storage]\nscratch_dir='/srv/ci/scratch'\n").unwrap();
    assert_host_config_contract(crate::http::page_config(&config));
}

#[test]
fn admission_switches_round_trip_the_config_contract() {
    let config = wrq_core::HostConfig::parse("lend_tla_as_pool=true\nfreeze_on_overload=true\n[overload_freeze]\nwindow='20s'\n[admit_by_history]\ncpu=true\nmemory=true\n[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n").unwrap();
    assert_host_config_contract(crate::http::page_config(&config));
}

#[test]
fn fallback_history_distinguishes_missing_corrupt_and_unreadable_files() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let path = root.join(crate::STARTUP_FALLBACK_FILE);
    assert!(crate::startup::fallback_history(root).unwrap().is_null());
    std::fs::write(&path, "invalid").unwrap();
    assert_eq!(
        crate::startup::fallback_history(root).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(path).unwrap();
    assert_eq!(
        crate::startup::fallback_history(root).unwrap_err().kind(),
        std::io::ErrorKind::IsADirectory
    );
}

#[test]
fn pending_startup_fallback_is_hidden_until_the_source_is_excluded() {
    let message = "3.0.0 failed; falling back to 1.0.0";
    let fixture = Fixture::with_state(|coordinator| {
        std::fs::create_dir_all(coordinator.root.join("versions/3.0.0")).unwrap();
        std::fs::write(
            coordinator.root.join(crate::STARTUP_FALLBACK_FILE),
            serde_json::json!({"fallback":{"source":"3.0.0","target":"1.0.0","message":message}})
                .to_string(),
        )
        .unwrap();
    });
    let marker = fixture.root.path().join("versions/3.0.0/failed");
    for pending_marker in [None, Some("unrelated exclusion\n")] {
        if let Some(contents) = pending_marker {
            std::fs::write(&marker, contents).unwrap();
        }
        for route in ["/api/v1/status", "/api/v1/config"] {
            assert!(fixture.get(route).1["startup_fallback"].is_null());
        }
    }
    let previous = "4.0.0 failed; falling back to 3.0.0";
    let root = fixture.root.path();
    std::fs::create_dir(root.join("versions/4.0.0")).unwrap();
    std::fs::write(root.join("versions/4.0.0/failed"), format!("{previous}\n")).unwrap();
    std::fs::write(
        root.join(crate::STARTUP_FALLBACK_FILE),
        serde_json::json!({
            "fallback":{"source":"3.0.0","target":"1.0.0","message":message},
            "previous_fallback":{"source":"4.0.0","target":"3.0.0","message":previous}
        })
        .to_string(),
    )
    .unwrap();
    for route in ["/api/v1/status", "/api/v1/config"] {
        assert_eq!(fixture.get(route).1["startup_fallback"], previous);
    }
    std::fs::write(&marker, format!("{message}\n")).unwrap();
    for route in ["/api/v1/status", "/api/v1/config"] {
        assert_eq!(fixture.get(route).1["startup_fallback"], message);
    }
}

#[test]
fn startup_fallback_is_reported_in_status_and_config() {
    let fixture = Fixture::with_state(|coordinator| {
        std::fs::write(
            coordinator.root.join(crate::STARTUP_FALLBACK_FILE),
            r#"{"message":"2.0.0 failed; falling back to 1.0.0"}"#,
        )
        .unwrap();
    });
    for route in ["/api/v1/status", "/api/v1/config"] {
        assert_eq!(
            fixture.get(route).1["startup_fallback"],
            "2.0.0 failed; falling back to 1.0.0"
        );
    }
}

#[test]
fn storage_mounts_do_not_change_the_config_http_contract() {
    let fixture = Fixture::with_state(|coordinator| {
        let mut config = coordinator.state.ledger.config().clone();
        config.disk.storage_mounts.push(wrq_core::StorageMount {
            host: "/host".into(),
            container: "/mounted".into(),
        });
        coordinator.state.ledger.reload(config);
    });
    let (_, value) = fixture.get("/api/v1/config");
    assert_config_response_contract(value);
}

#[test]
fn older_host_config_without_image_retention_is_readable() {
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let mut value = crate::http::page_config(&config);
    value.as_object_mut().unwrap().remove("image_keep_versions");
    let typed: wrq_api::types::HostConfig = serde_json::from_value(value).unwrap();
    assert!(typed.image_keep_versions.is_none());
}

#[test]
fn config_contract_matches_http_answers() {
    let rich = contract_fixture();
    let (_, value) = rich.get("/api/v1/config");
    let config = &value["hosts"][0]["config"];
    assert!(config["tests_pool"].is_object());
    assert_eq!(config["forgejo"]["freeze_cap"], "30s");
    assert_eq!(config["container_memory_cap_mib"], 512);
    assert_eq!(
        config["tools"]["max_size_bytes"],
        10_u64 * 1024 * 1024 * 1024
    );
    assert_eq!(config["may_borrow_tla"], false);
    assert_eq!(config["borrow_tla_max_cpus"], 0);
    let mut older_answer = value;
    older_answer["hosts"][0]["config"]["forgejo"]
        .as_object_mut()
        .unwrap()
        .remove("freeze_cap");
    assert_config_response_contract(older_answer);
    for fixture in [rich, Fixture::new()] {
        let (status, value) = fixture.get("/api/v1/config");
        assert_eq!(status, 200);
        assert_config_response_contract(value);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn hosts_contract_reports_the_local_disk_write_reading() {
    let fixture = Fixture::with_state(|coordinator| {
        let ledger = &mut coordinator.state.ledger;
        let mut config = ledger.config().clone();
        config.disk.device = Some("nvme0n1".into());
        ledger.reload(config);
        ledger.observe_disk_writes(
            Some(wrq_core::DiskWriteReading {
                device: "nvme0n1".into(),
                sampled_at: Some(crate::service::now_unix()),
                written_today_bytes: Some(1_200_000_000_000),
                written_24h_bytes: Some(3_400_000_000_000),
                window: Some(std::time::Duration::from_secs(86_401)),
                approximate: Some(true),
            }),
            crate::service::now(),
        );
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert_eq!(hosts[0]["disk_writes"]["level"], "ok");
    assert_eq!(hosts[0]["disk_writes"]["window"], "86401s");
    assert_eq!(
        hosts[0]["disk_writes"]["text"],
        "disk nvme0n1: written today 1.2 TB (approx., from the sampled hours) (warn at 6 TB), last ~24 h 3.4 TB, level ok"
    );
    assert_host_contract(hosts);
}

#[test]
fn hosts_contract_never_reports_stale_device_writes_as_ok() {
    let fixture = Fixture::with_state(|coordinator| {
        let ledger = &mut coordinator.state.ledger;
        let mut config = ledger.config().clone();
        config.disk.device = Some("nvme0n1".into());
        ledger.reload(config);
        let now = crate::service::now();
        ledger.observe_disk_writes(
            Some(wrq_core::DiskWriteReading {
                device: "nvme0n1".into(),
                sampled_at: Some(wrq_core::UnixMillis::from_millis(now - 7_200_000)),
                written_today_bytes: Some(123),
                written_24h_bytes: None,
                window: None,
                approximate: None,
            }),
            now,
        );
    });
    let (status, hosts) = fixture.get("/api/v1/hosts");
    assert_eq!(status, 200);
    assert!(hosts[0]["disk_writes"]["written_today_bytes"].is_null());
    assert!(hosts[0]["disk_writes"].get("level").is_none());
}

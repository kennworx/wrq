use crate::{load_pool, Manager, SqliteStore};
use std::fs;

#[test]
fn pool_configuration_loads_host_files_and_rejects_bad_entries() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
    fs::write(dir.path().join("host.toml"), config).unwrap();
    let path = dir.path().join("pool.toml");
    let entry = "[[hosts]]\nname='a'\ncontext='default'\nplatform='linux/amd64'\nkinds=['container','tla','quint']\nconfig='host.toml'\n";
    fs::write(&path, entry).unwrap();
    let pool = load_pool(&path).unwrap();
    assert_eq!(pool.volume_margin, 100);
    assert_eq!(pool.hosts["a"].container, "wrq-runner");
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coordinator = Manager::open_pool(store, dir.path().into(), pool.clone(), 100).unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::manager_tests::submission());
    coordinator.handle(&request, 0).unwrap();
    assert_eq!(coordinator.state.waiting_ids().len(), 1);
    drop(coordinator);
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coordinator = Manager::open_pool(store, dir.path().into(), pool, 100).unwrap();
    assert_eq!(coordinator.state.waiting_ids().len(), 1);
    let mut priority = crate::Request::new("priority");
    priority.id = Some("job-1".into());
    priority.priority = Some(321);
    coordinator.handle(&priority, 1).unwrap();
    let mut wait = crate::Request::new("wait");
    wait.id = Some("job-1".into());
    assert!(coordinator
        .handle(&wait, 2)
        .unwrap()
        .progress
        .contains("position 1"));
    let mut cancel = crate::Request::new("cancel");
    cancel.id = Some("job-1".into());
    coordinator.handle(&cancel, 3).unwrap();
    assert_eq!(coordinator.state.waiting_ids(), []);
    fs::write(&path, format!("{entry}{entry}")).unwrap();
    assert!(load_pool(&path)
        .unwrap_err()
        .to_string()
        .contains("distinct"));
    fs::write(&path, "hosts=[]").unwrap();
    load_pool(&path).unwrap_err();
    fs::write(&path, entry.replace("context='default'", "context=''")).unwrap();
    load_pool(&path).unwrap_err();
    fs::write(&path, entry.replace("name='a'", "name=''")).unwrap();
    load_pool(&path).unwrap_err();
}

// r[verify cluster.placement-timing]
#[test]
fn placement_lease_pool_config_enforces_the_timing_envelope() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let host = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[contact]\nlost_grace='100s'\n";
    fs::write(dir.path().join("host.toml"), host).unwrap();
    let path = dir.path().join("pool.toml");
    let entry = "[[hosts]]\nname='a'\ncontext='default'\nplatform='linux/amd64'\nkinds=['container']\nconfig='host.toml'\n";
    for (lease, renew, grace, losses, valid) in [
        (10, 1, 90, 3, false),
        (80, 1, 90, 3, false),
        (100, 1, 130, 3, false),
        (60, 31, 90, 3, false),
        (60, 30, 90, 0, false),
        (60, 30, 90, 1, true),
        (80, 1, 110, 4, true),
    ] {
        fs::write(
            &path,
            format!(
                "[placement_lease]\nlease='{lease}s'\nrenew='{renew}s'\ngrace='{grace}s'\nmax_losses={losses}\n{entry}"
            ),
        )
        .unwrap();
        let loaded = load_pool(&path);
        assert_eq!(
            loaded.is_ok(),
            valid,
            "lease {lease}, renew {renew}, grace {grace}, losses {losses}"
        );
        if let Ok(loaded) = loaded {
            assert_eq!(loaded.placement_lease.max_losses, losses);
        }
    }
    fs::write(
        dir.path().join("host.toml"),
        host.replace("100s", "1000000000100s"),
    )
    .unwrap();
    fs::write(
        &path,
        format!(
            "[placement_lease]\nlease='1000000000000s'\nrenew='15s'\ngrace='1000000000030s'\n{entry}"
        ),
    )
    .unwrap();
    let error = load_pool(&path).err().unwrap();
    assert!(error.to_string().contains("UTC year 9999"), "{error}");
    for input in ["lease_secs=60", "lease=60", "lease='60001ms'"] {
        fs::write(&path, format!("[placement_lease]\n{input}\n{entry}")).unwrap();
        assert!(load_pool(&path).is_err(), "accepted {input}");
    }
}

#[test]
fn pool_config_parses_accept_only_in_host_entries() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("host.toml"),
        "[cpus]\ngeneral=[0]\ntla=[]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let path = dir.path().join("pool.toml");
    let entry = "[[hosts]]\nname='a'\ncontext='default'\nplatform='linux/amd64'\nkinds=['container']\nconfig='host.toml'\n";
    fs::write(
        &path,
        format!("{entry}[hosts.accept]\nkinds=['container']\nactors=['pusher']\n"),
    )
    .unwrap();
    load_pool(&path).unwrap();
    for invalid in [
        format!("{entry}[hosts.accept]\nlabels=['trusted']\n"),
        format!("{entry}[hosts.accept]\nkinds=['not-a-kind']\n"),
        format!("accept={{}}\n{entry}"),
    ] {
        fs::write(&path, invalid).unwrap();
        load_pool(&path).unwrap_err();
    }
}

#[test]
fn a_pool_host_accepts_lending_and_load_admission_in_limit_mode() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = "lend_tla_as_pool=true\n[cpus]\ntla=[1]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n";
    fs::write(dir.path().join("host.toml"), config).unwrap();
    let path = dir.path().join("pool.toml");
    let entry = "[[hosts]]\nname='a'\ncontext='default'\nplatform='linux/amd64'\nkinds=['container','tla','quint']\nconfig='host.toml'\n";
    fs::write(&path, entry).unwrap();
    assert!(
        load_pool(&path).unwrap().hosts["a"]
            .ledger
            .config()
            .lend_tla_as_pool
    );
    let with_brake = format!("{config}\n[admit_by_load]\nenabled=true\n");
    fs::write(dir.path().join("host.toml"), &with_brake).unwrap();
    let pool = load_pool(&path).unwrap();
    let host = pool.hosts["a"].ledger.config();
    assert!(host.admit_by_load.enabled);
    assert!(host.lend_tla_as_pool);
    fs::write(
        dir.path().join("host.toml"),
        format!("{config}\n[pools.tests]\nmode='shares'\n"),
    )
    .unwrap();
    let error = load_pool(&path).unwrap_err().to_string();
    assert!(
        error.contains("[cpus] general") && error.contains("always on"),
        "{error}"
    );
}

// r[verify cluster.peer-config]
#[test]
fn mgr_config_refuses_invalid_accept_at_its_line() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("pool.toml");
    let id = iroh_base::SecretKey::generate().public();
    fs::write(
        &path,
        format!("hosts=[]\n[[peers]]\nname='friend'\nid='{id}'\nmax_cpus=2\nmax_memory='1GiB'\nkinds=['container']\n[peers.accept]\nlabels=['trusted']\n"),
    )
    .unwrap();
    let error = load_pool(&path).unwrap_err().to_string();
    assert!(error.contains("line 9") && error.contains("invalid pool TOML"));
}

// r[verify cluster.peer-config]
#[test]
fn mgr_config_refuses_a_malformed_peer_id_at_its_line() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("pool.toml");
    fs::write(
        &path,
        "hosts=[]\n[[peers]]\nname='friend'\nid='not-a-public-key'\nmax_cpus=2\nmax_memory='1GiB'\nkinds=['container']\naccept={}\n",
    )
    .unwrap();
    let error = load_pool(&path).unwrap_err().to_string();
    assert!(error.contains("line 4") && error.contains("invalid pool TOML"));
}

// r[verify cluster.peer-config]
#[test]
fn mgr_config_refuses_a_duplicate_peer_id_at_the_second_line() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("pool.toml");
    let id = iroh_base::SecretKey::generate().public();
    let peer = |name| {
        format!("[[peers]]\nname='{name}'\nid='{id}'\nmax_cpus=2\nmax_memory='1GiB'\nkinds=['container']\naccept={{}}\n")
    };
    fs::write(&path, format!("hosts=[]\n{}{}", peer("a"), peer("b"))).unwrap();
    let error = load_pool(&path).unwrap_err().to_string();
    assert!(error.contains("line 11") && error.contains("duplicate peer id"));
}

#[test]
fn mgr_key_is_not_in_coordinator_status_or_http_views() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use std::fmt::Write as _;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("host.toml"),
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let path = dir.path().join("pool.toml");
    let peer_id = iroh_base::SecretKey::generate().public();
    fs::write(
        &path,
        format!("[[hosts]]\nname='a'\ncontext='default'\nplatform='linux/amd64'\nkinds=['container']\nconfig='host.toml'\n[mgr]\nkey_file='private-identity'\n[[peers]]\nname='friend'\nid='{peer_id}'\nmax_cpus=2\nmax_memory='1GiB'\nkinds=['container']\n[peers.accept]\nprojects=['wrq']\n"),
    )
    .unwrap();
    let configured = crate::load_configured_pool(&path).unwrap();
    let peer = configured.peers.first().unwrap();
    assert_eq!(peer.id(), peer_id);
    assert_eq!(peer.name, "friend");
    assert_eq!(peer.max_cpus.get(), 2);
    assert_eq!(peer.max_memory.bytes(), 1 << 30);
    assert_eq!(peer.kinds, [wrq_core::Kind::Container]);
    assert_eq!(peer.accept.projects.as_ref().unwrap(), &["wrq"]);

    let key = fs::read(dir.path().join("private-identity")).unwrap();
    let seed = <&[u8; 32]>::try_from(key.as_slice()).unwrap();
    assert!(crate::mgr_id(&path).unwrap() == iroh_base::SecretKey::from_bytes(seed).public());
    let mut hex = String::new();
    for byte in &key {
        write!(hex, "{byte:02x}").unwrap();
    }
    let b64 = STANDARD.encode(&key);
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        coordinator.state.pool = Some(configured.pool);
    });
    for route in [
        "/api/v1/status",
        "/api/v1/hosts",
        "/api/v1/config",
        "/api/v1/client/status",
    ] {
        let (status, _, body) = fixture.raw("GET", route);
        assert_eq!(status, 200);
        assert!(!body.windows(key.len()).any(|part| part == key));
        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains(&hex));
        assert!(!text.contains(&b64));
        assert!(!text.contains("private-identity"));
    }
}

pub(crate) fn pool(platforms: &[&str]) -> wrq_core::Pool {
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    wrq_core::Pool::new(
        platforms
            .iter()
            .enumerate()
            .map(|(index, platform)| wrq_core::PoolHost {
                name: index.to_string(),
                context: index.to_string(),
                container: "wrq-runner".into(),
                platform: (*platform).into(),
                kinds: vec![
                    wrq_core::JobKind::Container,
                    wrq_core::JobKind::Tla,
                    wrq_core::JobKind::Quint,
                ],
                accept: None,
                ledger: wrq_core::Ledger::new(config.clone()),
                volumes: std::collections::BTreeSet::new(),
                available: true,
            })
            .collect(),
        100,
    )
    .unwrap()
}

#[test]
fn pool_privileged_submission_preserves_service_and_chosen_host_consent() {
    for (declared, allowed) in [(false, false), (false, true), (true, false), (true, true)] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut hosts = pool(&["linux/amd64", "linux/amd64"]);
        let permitted = hosts.hosts.get_mut("1").unwrap();
        let mut config = permitted.ledger.config().clone();
        config.allow_privileged = allowed;
        permitted.ledger.reload(config);
        let mut coordinator = crate::Manager::open_pool(
            crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
            root.path().into(),
            hosts,
            120_000,
        )
        .unwrap();
        let mut submission = crate::manager_tests::submission();
        if declared {
            submission.job_file.push_str("\nprivileged=true\n");
        }
        submission.archive = crate::archive_tests::archive_files(&[(
            "compose.yml",
            "services: {job: {privileged: true}}\n",
        )]);
        let mut request = crate::Request::new("submit");
        request.submission = Some(submission);
        let result = coordinator.handle(&request, 0);
        if declared && allowed {
            assert_eq!(result.unwrap().jobs[0].privileged_services, ["job"]);
            let pool = coordinator.state.pool.as_mut().unwrap();
            for host in pool.hosts.values_mut() {
                host.available = true;
            }
            assert_eq!(pool.admit_next(|_| true).unwrap().host, "1");
        } else {
            let error = result.unwrap_err().to_string();
            assert!(
                error.contains(if declared {
                    "allow_privileged"
                } else {
                    "job-file declaration"
                }),
                "{error}"
            );
        }
    }
}

#[test]
fn mixed_pool_submission_is_atomic_and_records_platforms() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Manager::open_pool(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        pool(&["linux/amd64", "linux/arm64"]),
        100,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::manager_tests::submission());
    let error = coordinator.handle(&request, 0).unwrap_err().to_string();
    assert!(
        error.contains("platforms")
            && error.contains("linux/amd64")
            && error.contains("linux/arm64")
    );
    assert!(coordinator.state.jobs.is_empty() && coordinator.state.waiting_ids().is_empty());
    request
        .submission
        .as_mut()
        .unwrap()
        .job_file
        .push_str("\nplatforms=['windows/amd64']");
    assert!(coordinator
        .handle(&request, 0)
        .unwrap_err()
        .to_string()
        .contains("pool platforms"));
    request.submission.as_mut().unwrap().job_file = crate::manager_tests::submission().job_file
        + "\nplatforms=['linux/arm64']\nvolumes=['cache']";
    let job = coordinator.handle(&request, 0).unwrap().jobs.remove(0);
    assert_eq!(job.platforms, Some(vec!["linux/arm64".into()]));
    let queued = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs[&job.id],
        "0",
        true,
    )
    .unwrap();
    assert!(queued["host"].is_null());
    let placement = coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    assert_eq!(placement.host, "1");
    let host = crate::http_views::host(&coordinator.state.host_view_input(), "1");
    assert_eq!(host["platform"], "linux/arm64");
    assert_eq!(host["running"].as_array().unwrap().len(), 1);
    coordinator.state.finish(&wrq_core::JobId::new(&job.id));
}

#[test]
fn tla_resubmission_retains_the_host_that_started_it() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Manager::open_pool(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        pool(&["linux/amd64", "linux/arm64"]),
        100,
    )
    .unwrap();
    let mut request = crate::Request::new("submit");
    request.submission = Some(crate::manager_tests::tla_submission());
    let id = coordinator.handle(&request, 0).unwrap().jobs.remove(0).id;
    let placed = coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.host = Some(placed.host.clone());
    job.phase = wrq_runner::Phase::Ended;
    job.outcome = Some(wrq_runner::Outcome::Timeout);
    coordinator.state.finish(&wrq_core::JobId::new(&id));
    assert_eq!(
        coordinator.handle(&request, 1).unwrap().jobs.remove(0).host,
        Some(placed.host.clone())
    );
    let pool = coordinator.state.pool.as_mut().unwrap();
    pool.hosts.get_mut(&placed.host).unwrap().available = false;
    assert!(pool.admit_next(|_| true).is_none());
}

#[test]
fn a_pool_host_entry_can_name_its_container() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
    fs::write(dir.path().join("host.toml"), config).unwrap();
    let path = dir.path().join("pool.toml");
    let entry = "[[hosts]]\nname='{name}'\ncontext='default'\nplatform='linux/amd64'\nkinds=['container']\nconfig='host.toml'\n";
    let named = entry.replace("{name}", "a") + "container='wrq-acceptance'\n";
    let other = entry.replace("{name}", "b");
    fs::write(&path, named + &other).unwrap();
    let pool = load_pool(&path).unwrap();
    assert_eq!(pool.hosts["a"].container, "wrq-acceptance");
    assert_eq!(pool.hosts["b"].container, "wrq-runner");
    let remote = crate::runner_transport::Remote::from(&pool.hosts["a"]);
    assert_eq!(remote.container, "wrq-acceptance");
}

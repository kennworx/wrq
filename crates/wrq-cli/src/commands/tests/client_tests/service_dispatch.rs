#[test]
fn runner_config_for_host_preserves_host_and_tla_cpus() {
    let parsed = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[4, 5, 6]\ngeneral=[16, 17]\n[memory]\ntotal='16GiB'\nreserve='2GiB'\n",
    )
    .unwrap();
    let topology = wrq_manager::cpu_discovery::runner_topology(&parsed);
    let runner_cfg = crate::client::runner_config_for_host(
        "pve2".into(),
        &parsed,
        topology.clone(),
        Some(std::time::Duration::from_secs(90)),
    );
    assert_eq!(runner_cfg.host, "pve2");
    assert_eq!(runner_cfg.tla_cpus, vec![4, 5, 6]);
    assert_eq!(runner_cfg.timeout_cap, std::time::Duration::from_secs(90));
    let serve_cfg = crate::client::runner_config_for_host("pve1".into(), &parsed, topology, None);
    assert_eq!(serve_cfg.host, "pve1");
    assert_eq!(serve_cfg.tla_cpus, vec![4, 5, 6]);
}

#[test]
fn switching_note_reports_only_an_actual_switch() {
    assert_eq!(switching_note(None), "");
    assert_eq!(
        switching_note(Some("v1".into())),
        "; switching to version v1"
    );
}

#[test]
fn split_state_command_uses_explicit_offline_paths() {
    use std::{fs, sync::atomic::AtomicBool};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let source = dir.path().join("snapshot");
    let output = dir.path().join("split");
    let pool = dir.path().join("pool.toml");
    fs::create_dir(&source).unwrap();
    let host = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'";
    fs::write(dir.path().join("host.toml"), host).unwrap();
    fs::write(&pool, "[[hosts]]\nname='fixture'\ncontext='fake'\nplatform='linux/amd64'\nkinds=['container']\nconfig='host.toml'").unwrap();
    let store = wrq_manager::SqliteStore::open(&source.join("state.sqlite")).unwrap();
    let mut coordinator = wrq_manager::Manager::open(
        store,
        source.clone(),
        wrq_core::HostConfig::parse(host).unwrap(),
        100,
    )
    .unwrap();
    coordinator
        .handle(&wrq_manager::Request::new("queue-hold"), 1)
        .unwrap();
    drop(coordinator);
    let (command, _) = crate::cli::parse([
        "wrq",
        "split-state",
        source.to_str().unwrap(),
        output.to_str().unwrap(),
        "--pool",
        pool.to_str().unwrap(),
        "--host",
        "fixture",
    ])
    .unwrap();
    let mut out = Vec::new();
    assert_eq!(
        crate::client::execute_with_stop(&command, &mut out, &AtomicBool::new(false)).unwrap(),
        0
    );
    assert!(output.join("READY").is_file());
    assert!(String::from_utf8(out)
        .unwrap()
        .starts_with("Split prepared in "));
}

#[test]
fn dispatch_rejects_missing_service_configs() {
    use crate::cli::Command;
    use std::sync::atomic::AtomicBool;
    let stop = AtomicBool::new(true);
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let missing = root.path().join("missing");
    let sample_cfg = root.path().join("host.toml");
    std::fs::write(
        &sample_cfg,
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    for command in [
        Command::Coordinate {
            pool: Some(missing.clone()),
            archive_cap: 1,
            listen_runners: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: None,
        },
        Command::Coordinate {
            pool: None,
            archive_cap: 1,
            listen_runners: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: None,
        },
        Command::Coordinate {
            pool: Some(missing.clone()),
            archive_cap: 1,
            listen_runners: Some("127.0.0.1:0".parse().unwrap()),
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: None,
        },
        Command::Coordinate {
            pool: Some(missing.clone()),
            archive_cap: 1,
            listen_runners: Some("127.0.0.1:0".parse().unwrap()),
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: Some("tok".into()),
        },
        Command::Runner {
            config: missing.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: None,
            manager_iroh: None,
            iroh_key_file: None,
            iroh_relay: None,
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: None,
            manager_cert_sha256: None,
        },
        Command::Runner {
            config: sample_cfg.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: Some("127.0.0.1:1".parse().unwrap()),
            manager_iroh: None,
            iroh_key_file: None,
            iroh_relay: None,
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: None,
            manager_cert_sha256: None,
        },
        Command::Runner {
            config: sample_cfg.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: Some("127.0.0.1:1".parse().unwrap()),
            manager_iroh: None,
            iroh_key_file: None,
            iroh_relay: None,
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: Some("tok".into()),
            manager_cert_sha256: Some("bad-hex".into()),
        },
        Command::Runner {
            config: sample_cfg.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: None,
            manager_iroh: Some("not-an-endpoint-id".into()),
            iroh_key_file: None,
            iroh_relay: None,
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: Some("tok".into()),
            manager_cert_sha256: None,
        },
        Command::Serve {
            config: missing.clone(),
            host: Some("test".into()),
            archive_cap: 1,
        },
    ] {
        assert!(crate::client::execute_with_stop(&command, &mut Vec::new(), &stop).is_err());
    }
    // Valid QUIC runner dispatch builds QuicRunnerOptions (may succeed if default root is writable).
    let _ = crate::client::execute_with_stop(
        &Command::Runner {
            config: sample_cfg.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: Some("127.0.0.1:1".parse().unwrap()),
            manager_iroh: None,
            iroh_key_file: None,
            iroh_relay: None,
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: Some("tok".into()),
            manager_cert_sha256: None,
        },
        &mut Vec::new(),
        &stop,
    );
    let mgr_id = wrq_manager::IrohSecretKey::generate().public().to_string();
    let _ = crate::client::execute_with_stop(
        &Command::Runner {
            config: sample_cfg.clone(),
            host: Some("test".into()),
            timeout_cap: 1,
            archive_cap: 1,
            manager: None,
            manager_iroh: Some(mgr_id.clone()),
            iroh_key_file: Some(root.path().join("runner-iroh.key")),
            iroh_relay: Some("disabled".into()),
            enrollment_credential_file: None,
            auth_token_file: None,
            auth_token_openbao: None,
            auth_token: Some("tok".into()),
            manager_cert_sha256: None,
        },
        &mut Vec::new(),
        &stop,
    );
    // Mutual exclusion, unconfigured None, and default iroh key/relay fallbacks.
    let parsed_cfg =
        wrq_core::HostConfig::parse(&std::fs::read_to_string(&sample_cfg).unwrap()).unwrap();
    assert!(crate::client::resolve_runner_link_options(
        root.path(),
        &parsed_cfg,
        Some("127.0.0.1:9443".parse().unwrap()),
        Some(&mgr_id),
        None,
        None,
        None,
        None,
        None,
        Some("tok"),
        None,
    )
    .is_err());
    assert!(crate::client::resolve_runner_link_options(
        root.path(),
        &parsed_cfg,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap()
    .is_none());
    let cred_file = root.path().join("gce.jwt");
    std::fs::write(&cred_file, "test-jwt-token\n").unwrap();
    let default_iroh = crate::client::resolve_runner_link_options(
        root.path(),
        &parsed_cfg,
        None,
        Some(&mgr_id),
        None,
        None,
        Some(&cred_file),
        None,
        None,
        Some("tok"),
        None,
    )
    .unwrap()
    .expect("default iroh options");
    assert!(root.path().join("runner-iroh.key").is_file());
    let iroh_opts = default_iroh.iroh.expect("iroh");
    assert_eq!(iroh_opts.relay, wrq_manager::IrohRelayConfig::Default);
    assert_eq!(
        iroh_opts.enrollment_credential.as_deref(),
        Some("test-jwt-token")
    );
    // Missing enrollment credential file returns an error.
    assert!(crate::client::resolve_runner_link_options(
        root.path(),
        &parsed_cfg,
        None,
        Some(&mgr_id),
        None,
        None,
        Some(&root.path().join("no-such.jwt")),
        None,
        None,
        Some("tok"),
        None,
    )
    .is_err());
    // Coordinate pool: dynamic --listen-runners only, plain static pool, iroh-only, elastic, and dual.
    let (dyn_pool, dyn_opts) = crate::client::resolve_coordinate_pool(
        root.path(),
        None,
        Some("127.0.0.1:0".parse().unwrap()),
        None,
        None,
        Some("tok"),
    )
    .unwrap();
    assert!(dyn_pool.hosts.is_empty());
    let dyn_opts = dyn_opts.expect("dynamic quic options");
    assert!(dyn_opts.listen_addr.is_some());
    assert!(dyn_opts.iroh.is_none());

    let plain_pool = root.path().join("plain-pool.toml");
    std::fs::write(
        &plain_pool,
        "[[hosts]]\nname = \"local-1\"\ncontext = \"local-1\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\n",
    )
    .unwrap();
    let (_plain, plain_quic) = crate::client::resolve_coordinate_pool(
        root.path(),
        Some(&plain_pool),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(plain_quic.is_none());

    let runner_ep = wrq_manager::IrohSecretKey::generate().public();
    let iroh_pool = root.path().join("iroh-pool.toml");
    std::fs::write(
        &iroh_pool,
        format!(
            "[mgr]\nkey_file = \"mgr.key\"\n\n[[hosts]]\nname = \"cloud-1\"\ncontext = \"cloud-1\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\nendpoint_id = \"{runner_ep}\"\n"
        ),
    )
    .unwrap();
    let (_pool, quic_opts) = crate::client::resolve_coordinate_pool(
        root.path(),
        Some(&iroh_pool),
        None,
        None,
        None,
        Some("tok"),
    )
    .unwrap();
    let quic_opts = quic_opts.expect("iroh pool options");
    assert!(quic_opts.listen_addr.is_none());
    assert!(quic_opts.iroh.is_some());
    let (_pool, dual_opts) = crate::client::resolve_coordinate_pool(
        root.path(),
        Some(&iroh_pool),
        Some("127.0.0.1:0".parse().unwrap()),
        None,
        None,
        Some("tok"),
    )
    .unwrap();
    let dual_opts = dual_opts.expect("dual pool options");
    assert!(dual_opts.listen_addr.is_some());
    assert!(dual_opts.iroh.is_some());

    // Elastic group pool builds EnrollmentAuthority automatically.
    let elastic_pool = root.path().join("elastic-pool.toml");
    std::fs::write(
        &elastic_pool,
        "[mgr]\nkey_file = \"mgr.key\"\n\n[[elastic]]\nname = \"e1\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
    )
    .unwrap();
    let (_epool, e_opts) = crate::client::resolve_coordinate_pool(
        root.path(),
        Some(&elastic_pool),
        None,
        None,
        None,
        Some("tok"),
    )
    .unwrap();
    assert!(e_opts.unwrap().iroh.unwrap().enrollment.is_some());

    // Persisted enrolled_hosts in state.sqlite are loaded into EnrollmentAuthority on restart.
    let db_path = root.path().join("state.sqlite");
    let store = wrq_manager::SqliteStore::open(&db_path).unwrap();
    let mut coord = wrq_manager::Manager::open_pool(
        store,
        root.path().to_path_buf(),
        wrq_core::Pool::empty(100),
        1000,
    )
    .unwrap();
    let persisted_ep = wrq_manager::IrohSecretKey::generate().public();
    coord.state.enrolled_hosts.hosts.insert(
        "vm-saved".to_owned(),
        wrq_manager::EnrolledHost {
            host: "vm-saved".to_owned(),
            group: "e1".to_owned(),
            endpoint_id: persisted_ep.to_string(),
            platform: "linux/amd64".to_owned(),
            kinds: vec![wrq_core::JobKind::Container],
            host_config: parsed_cfg,
            enrolled_at_secs: 1,
            departed: false,
            phase: wrq_manager::ElasticHostPhase::Serving,
        },
    );
    let state = coord.state.clone();
    drop(coord);
    let mut save_store = wrq_manager::SqliteStore::open(&db_path).unwrap();
    wrq_manager::Store::save(&mut save_store, &state).unwrap();
    drop(save_store);
    let (_epool2, e_opts2) = crate::client::resolve_coordinate_pool(
        root.path(),
        Some(&elastic_pool),
        None,
        None,
        None,
        Some("tok"),
    )
    .unwrap();
    let auth2 = e_opts2.unwrap().iroh.unwrap().enrollment.unwrap();
    assert_eq!(
        auth2
            .active_identities()
            .get(&persisted_ep)
            .map(String::as_str),
        Some("vm-saved")
    );

    // resolve_coordinate_options loads PeerRuntimeConfig with [mgr] + [[peers]], rejects missing [mgr],
    // and rejects combining iroh runner hosts with [[peers]] on one [mgr] identity.
    let peer_pool = root.path().join("peer-pool.toml");
    let friend_id = wrq_manager::IrohSecretKey::generate().public();
    std::fs::write(
        &peer_pool,
        format!(
            "[mgr]\nkey_file = \"mgr.key\"\n\
             [[hosts]]\nname = \"h1\"\ncontext = \"local\"\nplatform = \"linux/amd64\"\n\
             kinds = [\"container\"]\nconfig = \"host.toml\"\n\
             [[peers]]\nname = \"friend\"\nid = \"{friend_id}\"\n\
             max_cpus = 2\nmax_memory = \"2GiB\"\nkinds = [\"container\"]\n\
             [peers.accept]\nprojects = [\"wrq\"]\njobs = [\"gate\"]\n"
        ),
    )
    .unwrap();
    let (_ppool, pquic, peer_cfg) = crate::client::resolve_coordinate_options(
        root.path(),
        Some(&peer_pool),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    assert!(pquic.is_none());
    let peer_cfg = peer_cfg.unwrap();
    assert_eq!(peer_cfg.peers.len(), 1);
    assert_eq!(peer_cfg.peers[0].name, "friend");

    let peer_no_mgr = root.path().join("peer-no-mgr.toml");
    std::fs::write(
        &peer_no_mgr,
        format!(
            "[[hosts]]\nname = \"h1\"\ncontext = \"local\"\nplatform = \"linux/amd64\"\n\
             kinds = [\"container\"]\nconfig = \"host.toml\"\n\
             [[peers]]\nname = \"friend\"\nid = \"{friend_id}\"\n\
             max_cpus = 2\nmax_memory = \"2GiB\"\nkinds = [\"container\"]\n\
             [peers.accept]\nprojects = [\"wrq\"]\n"
        ),
    )
    .unwrap();
    let err = crate::client::resolve_coordinate_options(
        root.path(),
        Some(&peer_no_mgr),
        None,
        None,
        None,
        None,
    )
    .err()
    .expect("missing [mgr] must fail");
    assert!(err.to_string().contains("[mgr]"), "err: {err}");

    let peer_conflict = root.path().join("peer-conflict.toml");
    let runner_id = wrq_manager::IrohSecretKey::generate().public();
    std::fs::write(
        &peer_conflict,
        format!(
            "[mgr]\nkey_file = \"mgr.key\"\n\
             [[hosts]]\nname = \"h1\"\ncontext = \"local\"\nendpoint_id = \"{runner_id}\"\nplatform = \"linux/amd64\"\n\
             kinds = [\"container\"]\nconfig = \"host.toml\"\n\
             [[peers]]\nname = \"friend\"\nid = \"{friend_id}\"\n\
             max_cpus = 2\nmax_memory = \"2GiB\"\nkinds = [\"container\"]\n\
             [peers.accept]\nprojects = [\"wrq\"]\n"
        ),
    )
    .unwrap();
    let err = crate::client::resolve_coordinate_options(
        root.path(),
        Some(&peer_conflict),
        None,
        None,
        None,
        Some("tok"),
    )
    .err()
    .expect("iroh runner + peers conflict must fail");
    assert!(err.to_string().contains("[[peers]]"), "err: {err}");
}

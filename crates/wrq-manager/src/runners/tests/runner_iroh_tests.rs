use crate::{
    pool_config::{
        load_configured_pool, load_mgr_secret_key, load_runner_secret_key, IrohRelayConfig,
    },
    pool_service::{start_quic_hub, IrohPoolOptions, QuicPoolOptions},
    runner_events::{RunnerEventLog, TelemetryPayloadV1},
    runner_iroh::IrohRunnerClient,
    runner_quic::{
        Hello, QuicRunnerClient, QuicRunnerHub, CAP_EXEC_V1, CAP_TELEMETRY_V1, PROTOCOL_VERSION,
    },
    runner_service::{run_quic_bridge, IrohRunnerOptions, QuicRunnerOptions},
    runner_transport::{QuicRemote, RunnerClient, RunnerReply, RunnerRequest},
};
use iroh_base::SecretKey;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tempfile::TempDir;

fn sample_hello(host: &str, token: &str) -> Hello {
    Hello {
        protocol_version: PROTOCOL_VERSION,
        capabilities: CAP_EXEC_V1 | CAP_TELEMETRY_V1,
        host: host.to_owned(),
        instance: format!("{host}-inst"),
        runner_version: "0.1.0-test".to_owned(),
        auth_token: token.to_owned(),
        host_config_json: None,
        platform: "linux/amd64".to_owned(),
        kinds: vec![wrq_core::JobKind::Container],
        enrollment_credential: None,
    }
}

// r[verify cluster.runner-iroh]
#[tokio::test]
async fn iroh_runner_handshake_exec_telemetry_and_rejections() {
    let mgr_key = SecretKey::generate();
    let runner_key = SecretKey::generate();
    let unknown_key = SecretKey::generate();

    let mut allowed = BTreeMap::new();
    allowed.insert(runner_key.public(), "cloud-a".to_owned());

    let hub = QuicRunnerHub::bind_iroh(
        mgr_key,
        IrohRelayConfig::Disabled,
        allowed,
        "mgr-iroh".into(),
        "shared-secret".into(),
    )
    .await
    .unwrap();
    let hub_addr = hub.iroh_addr().unwrap();
    assert!(hub.iroh_endpoint_id().is_some());

    // 1. Unknown runner endpoint identity is rejected before processing any RPC.
    let err = IrohRunnerClient::connect(
        unknown_key,
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        sample_hello("cloud-a", "shared-secret"),
    )
    .await;
    assert!(err.is_err(), "unknown endpoint_id must be rejected");
    assert!(!hub.is_connected("cloud-a"));

    // 2. Known endpoint identity with wrong auth token is rejected.
    let err = IrohRunnerClient::connect(
        runner_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        sample_hello("cloud-a", "wrong-token"),
    )
    .await;
    assert!(err.is_err(), "wrong auth token must be rejected");
    assert!(!hub.is_connected("cloud-a"));

    // 3. Known endpoint identity claiming wrong host name is rejected.
    let err = IrohRunnerClient::connect(
        runner_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        sample_hello("other-host", "shared-secret"),
    )
    .await;
    assert!(err.is_err(), "mismatched host name must be rejected");
    assert!(!hub.is_connected("other-host"));

    // 4. Old numeric-time and newer unknown protocols are both rejected.
    for protocol_version in [1, PROTOCOL_VERSION + 1] {
        let mut bad_proto = sample_hello("cloud-a", "shared-secret");
        bad_proto.protocol_version = protocol_version;
        let err = IrohRunnerClient::connect(
            runner_key.clone(),
            IrohRelayConfig::Disabled,
            hub_addr.clone(),
            bad_proto,
        )
        .await;
        assert!(
            err.is_err(),
            "unsupported protocol version {protocol_version} was accepted"
        );
    }

    // 5. Valid endpoint identity + matching host + valid token connects, pings, execs, and replays telemetry.
    let (client, welcome) = IrohRunnerClient::connect(
        runner_key.clone(),
        IrohRelayConfig::Disabled,
        hub_addr.clone(),
        sample_hello("cloud-a", "shared-secret"),
    )
    .await
    .unwrap();
    assert_eq!(welcome.manager_id, "mgr-iroh");
    assert_eq!(welcome.protocol_version, PROTOCOL_VERSION);

    let client = Arc::new(client);
    let serve_client = Arc::clone(&client);
    let handler = Arc::new(|req: Vec<u8>| {
        let mut out = b"iroh-reply:".to_vec();
        out.extend_from_slice(&req);
        Ok(out)
    });
    let serve_task = tokio::spawn(async move { serve_client.serve_loop(handler).await });

    for _ in 0..50 {
        if hub.is_connected("cloud-a") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hub.is_connected("cloud-a"));

    hub.ping("cloud-a", 42).await.unwrap();
    let reply = hub.exchange("cloud-a", b"hello".to_vec()).await.unwrap();
    assert_eq!(reply, b"iroh-reply:hello");

    let dir = TempDir::new().unwrap();
    let mut log = RunnerEventLog::open(&dir.path().join("events.sqlite")).unwrap();
    log.append(
        1000,
        &TelemetryPayloadV1::Heartbeat {
            active_attempts: 1,
            load_general_tenths: 5,
            load_lent_tenths: 0,
        },
    )
    .unwrap();
    let ack = client.replay_and_ack(&mut log, 0).await.unwrap();
    assert_eq!(ack, 1);
    assert_eq!(hub.ack_seq("cloud-a"), 1);
    assert_eq!(hub.drain_telemetry().len(), 1);
    // Second replay with no new events is a no-op.
    assert_eq!(client.replay_and_ack(&mut log, ack).await.unwrap(), 1);

    // Reconnecting with the same runner identity replaces the previous iroh connection cleanly.
    let (replacement, _) = IrohRunnerClient::connect(
        runner_key,
        IrohRelayConfig::Disabled,
        hub_addr,
        sample_hello("cloud-a", "shared-secret"),
    )
    .await
    .unwrap();
    replacement.close();

    client.close();
    let _ = serve_task.await;
    hub.shutdown();
}

#[tokio::test]
async fn iroh_and_noq_quic_coexist_concurrently_on_one_hub() {
    let mgr_key = SecretKey::generate();
    let iroh_runner_key = SecretKey::generate();
    let mut allowed = BTreeMap::new();
    allowed.insert(iroh_runner_key.public(), "cloud-b".to_owned());

    let mut hub = QuicRunnerHub::bind(
        "127.0.0.1:0".parse().unwrap(),
        "mgr-dual".into(),
        "dual-secret".into(),
    )
    .unwrap();
    let id = hub
        .attach_iroh(
            mgr_key,
            IrohRelayConfig::Disabled,
            allowed,
            "mgr-dual".into(),
            "dual-secret".into(),
        )
        .await
        .unwrap();
    assert_eq!(hub.iroh_endpoint_id(), Some(id));

    let (noq_client, _) = QuicRunnerClient::connect(
        hub.local_addr(),
        sample_hello("local-a", "dual-secret"),
        Some(hub.cert_sha256()),
    )
    .await
    .unwrap();
    let (iroh_client, _) = IrohRunnerClient::connect(
        iroh_runner_key,
        IrohRelayConfig::Disabled,
        hub.iroh_addr().unwrap(),
        sample_hello("cloud-b", "dual-secret"),
    )
    .await
    .unwrap();

    let noq_client = Arc::new(noq_client);
    let iroh_client = Arc::new(iroh_client);
    let t1 = {
        let c = Arc::clone(&noq_client);
        tokio::spawn(async move { c.serve_loop(Arc::new(Ok)).await })
    };
    let t2 = {
        let c = Arc::clone(&iroh_client);
        tokio::spawn(async move { c.serve_loop(Arc::new(Ok)).await })
    };

    for _ in 0..50 {
        if hub.is_connected("local-a") && hub.is_connected("cloud-b") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hub.is_connected("local-a"));
    assert!(hub.is_connected("cloud-b"));
    assert_eq!(hub.connected_hosts().len(), 2);

    assert_eq!(
        hub.exchange("local-a", b"via-noq".to_vec()).await.unwrap(),
        b"via-noq"
    );
    assert_eq!(
        hub.exchange("cloud-b", b"via-iroh".to_vec()).await.unwrap(),
        b"via-iroh"
    );

    noq_client.close();
    iroh_client.close();
    let _ = tokio::join!(t1, t2);
    hub.shutdown();
}

// r[verify cluster.runner-relay]
#[test]
fn iroh_bridge_and_pool_config_round_trip() {
    let dir = TempDir::new().unwrap();
    let sock_path = dir.path().join("runner.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    listener.set_nonblocking(true).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let stop_sock = Arc::clone(&stop);
    let sock_thread = std::thread::spawn(move || {
        while !stop_sock.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut line = String::new();
                    let _ = BufReader::new(&stream).read_line(&mut line);
                    let reply = RunnerReply {
                        version: wrq_core::PROTOCOL_VERSION,
                        host: Some("cloud-c".into()),
                        ..RunnerReply::default()
                    };
                    let _ = stream.write_all(&serde_json::to_vec(&reply).unwrap());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let mgr_key = SecretKey::generate();
    let runner_key_path = dir.path().join("runner-iroh.key");
    let runner_key = load_runner_secret_key(&runner_key_path, true).unwrap();
    assert_eq!(
        load_runner_secret_key(&runner_key_path, false)
            .unwrap()
            .public(),
        runner_key.public()
    );

    let mut host_identities = BTreeMap::new();
    host_identities.insert(runner_key.public(), "cloud-c".to_owned());

    // start_quic_hub with iroh-only succeeds; with neither fails.
    assert!(start_quic_hub(
        QuicPoolOptions {
            listen_addr: None,
            iroh: None,
            auth_token: "tok".into(),
        },
        "mgr-none"
    )
    .is_err());

    let hub = start_quic_hub(
        QuicPoolOptions {
            listen_addr: None,
            iroh: Some(IrohPoolOptions {
                secret_key: mgr_key.clone(),
                relay: IrohRelayConfig::Disabled,
                host_identities: host_identities.clone(),
                enrollment: None,
            }),
            auth_token: "iroh-bridge-tok".into(),
        },
        "mgr-iroh-only",
    )
    .unwrap();
    let remote = QuicRemote {
        host: "cloud-c".into(),
        hub: Arc::clone(&hub),
    };
    assert!(remote.disconnected());
    let error = remote
        .call(&RunnerRequest::new("runner-info", "info"))
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "runner `cloud-c` is not connected over QUIC"
    );

    let opts = QuicRunnerOptions {
        manager_addr: None,
        iroh: Some(IrohRunnerOptions {
            manager_addr: hub.iroh_addr().unwrap(),
            secret_key: runner_key.clone(),
            relay: IrohRelayConfig::Disabled,
            enrollment_credential: None,
        }),
        auth_token: "iroh-bridge-tok".into(),
        expected_cert_sha256: None,
        host_config: None,
        platform: "linux/amd64".into(),
        kinds: vec![wrq_core::JobKind::Container],
    };
    let (stop_bridge, cancelled) = tokio::sync::oneshot::channel();
    let sock_clone = sock_path.clone();
    let event_path = sock_path.with_file_name("runner-events.sqlite");
    let event_log = RunnerEventLog::open(&event_path).unwrap();
    let (inventory, changes) = tokio::sync::watch::channel(());
    let bridge_thread = std::thread::spawn(move || {
        run_quic_bridge(
            &sock_clone,
            "cloud-c",
            &opts,
            cancelled,
            event_log,
            None,
            changes,
        );
    });

    for _ in 0..100 {
        if hub.is_connected("cloud-c") {
            break;
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    assert!(hub.is_connected("cloud-c"));

    assert!(!remote.disconnected());
    let reply = remote
        .call(&RunnerRequest::new("runner-info", "info"))
        .unwrap();
    assert_eq!(reply.host.as_deref(), Some("cloud-c"));
    let changed = remote.inventory_changes().unwrap();
    assert!(changed.swap(false, Ordering::AcqRel));
    inventory.send(()).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !changed.load(Ordering::Acquire) {
        assert!(
            std::time::Instant::now() < deadline,
            "missing inventory change"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }

    // Dual-mode start_quic_hub (both noq + iroh).
    let dual_hub = start_quic_hub(
        QuicPoolOptions {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            iroh: Some(IrohPoolOptions {
                secret_key: mgr_key,
                relay: IrohRelayConfig::Disabled,
                host_identities,
                enrollment: None,
            }),
            auth_token: "dual-tok".into(),
        },
        "mgr-dual",
    )
    .unwrap();
    assert!(dual_hub.iroh_endpoint_id().is_some());
    dual_hub.shutdown();

    drop(stop_bridge);
    bridge_thread.join().unwrap();
    stop.store(true, Ordering::Relaxed);
    hub.shutdown();
    let _ = sock_thread.join();

    // Exercise iroh connect failure and unconfigured bridge branches cleanly.
    let (stop_err, stop_err_bg) = tokio::sync::oneshot::channel();
    let sock_err = sock_path.clone();
    let bad_iroh_opts = QuicRunnerOptions {
        manager_addr: None,
        iroh: Some(IrohRunnerOptions {
            manager_addr: iroh::EndpointAddr::from(SecretKey::generate().public()),
            secret_key: SecretKey::generate(),
            relay: IrohRelayConfig::Disabled,
            enrollment_credential: None,
        }),
        auth_token: "bad".into(),
        expected_cert_sha256: None,
        host_config: None,
        platform: "linux/amd64".into(),
        kinds: vec![wrq_core::JobKind::Container],
    };
    let event_log = RunnerEventLog::open(&event_path).unwrap();
    let err_thread = std::thread::spawn(move || {
        run_quic_bridge(
            &sock_err,
            "cloud-err",
            &bad_iroh_opts,
            stop_err_bg,
            event_log,
            None,
            tokio::sync::watch::channel(()).1,
        );
    });
    wrq_runner::clock::sleep_blocking(Duration::from_millis(80));
    stop_err.send(()).unwrap();
    err_thread.join().unwrap();

    let (stop_none, stop_none_bg) = tokio::sync::oneshot::channel();
    let sock_none = sock_path;
    let empty_opts = QuicRunnerOptions {
        manager_addr: None,
        iroh: None,
        auth_token: "bad".into(),
        expected_cert_sha256: None,
        host_config: None,
        platform: "linux/amd64".into(),
        kinds: vec![wrq_core::JobKind::Container],
    };
    let event_log = RunnerEventLog::open(&event_path).unwrap();
    let none_thread = std::thread::spawn(move || {
        run_quic_bridge(
            &sock_none,
            "cloud-none",
            &empty_opts,
            stop_none_bg,
            event_log,
            None,
            tokio::sync::watch::channel(()).1,
        );
    });
    wrq_runner::clock::sleep_blocking(Duration::from_millis(80));
    stop_none.send(()).unwrap();
    none_thread.join().unwrap();

    // Pure endpoint builder and custom relay helper cover all relay modes without network I/O.
    let custom_relay = IrohRelayConfig::parse("https://relay.example.com").unwrap();
    let other_url: iroh_base::RelayUrl = "https://other.example.com".parse().unwrap();
    let bare = iroh::EndpointAddr::from(SecretKey::generate().public());
    let attached = crate::runner_iroh::apply_custom_relay(bare.clone(), &custom_relay);
    assert_eq!(attached.relay_urls().count(), 1);
    let preserved = crate::runner_iroh::apply_custom_relay(
        bare.clone().with_relay_url(other_url.clone()),
        &custom_relay,
    );
    assert_eq!(preserved.relay_urls().next(), Some(&other_url));
    assert_eq!(
        crate::runner_iroh::apply_custom_relay(bare.clone(), &IrohRelayConfig::Default)
            .relay_urls()
            .count(),
        0
    );
    assert_eq!(
        crate::runner_iroh::apply_custom_relay(bare, &IrohRelayConfig::Disabled)
            .relay_urls()
            .count(),
        0
    );
    let _ = crate::runner_iroh::build_iroh_endpoint(
        SecretKey::generate(),
        IrohRelayConfig::Default,
        true,
    );
    let _ =
        crate::runner_iroh::build_iroh_endpoint(SecretKey::generate(), custom_relay.clone(), false);
    let _ = crate::runner_iroh::build_iroh_endpoint(
        SecretKey::generate(),
        IrohRelayConfig::Disabled,
        true,
    );

    // Relay config parsing + pool config [iroh] and [[hosts]] endpoint_id.
    assert_eq!(
        IrohRelayConfig::parse("default").unwrap(),
        IrohRelayConfig::Default
    );
    assert_eq!(
        IrohRelayConfig::parse("").unwrap(),
        IrohRelayConfig::Default
    );
    assert_eq!(
        IrohRelayConfig::parse("disabled").unwrap(),
        IrohRelayConfig::Disabled
    );
    assert!(matches!(custom_relay, IrohRelayConfig::Custom(_)));
    if let IrohRelayConfig::Custom(url) = &custom_relay {
        let with_tok = crate::runner_iroh::custom_relay_map(url.clone(), Some("  abc123  "));
        let blank_tok = crate::runner_iroh::custom_relay_map(url.clone(), Some("   "));
        let no_tok = crate::runner_iroh::custom_relay_map(url.clone(), None);
        assert_eq!(
            with_tok
                .get(url)
                .and_then(|c| c.auth_token.clone())
                .as_deref(),
            Some("abc123")
        );
        assert!(blank_tok
            .get(url)
            .and_then(|c| c.auth_token.clone())
            .is_none());
        assert!(no_tok.get(url).and_then(|c| c.auth_token.clone()).is_none());
    }
    assert!(IrohRelayConfig::parse("not a url :::").is_err());

    let host_toml = dir.path().join("host.toml");
    fs::write(
        &host_toml,
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let pool_toml = dir.path().join("pool.toml");
    let ep_id = runner_key.public();
    fs::write(
        &pool_toml,
        format!(
            "[mgr]\nkey_file = \"mgr.key\"\n\n[iroh]\nrelay = \"https://relay.example.com\"\n\n[[hosts]]\nname = \"cloud-c\"\ncontext = \"cloud-c\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\nendpoint_id = \"{ep_id}\"\n"
        ),
    )
    .unwrap();
    let configured = load_configured_pool(&pool_toml).unwrap();
    assert_eq!(
        configured.host_identities.get(&ep_id).map(String::as_str),
        Some("cloud-c")
    );
    assert!(matches!(configured.iroh_relay, IrohRelayConfig::Custom(_)));
    let loaded_mgr = load_mgr_secret_key(&pool_toml, false).unwrap();
    assert!(loaded_mgr.is_some());

    // Pool without [mgr] returns Ok(None) for load_mgr_secret_key, and rejects endpoint_id hosts.
    let no_mgr_pool = dir.path().join("no-mgr-pool.toml");
    fs::write(
        &no_mgr_pool,
        "[[hosts]]\nname = \"h1\"\ncontext = \"c1\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\n",
    )
    .unwrap();
    assert!(load_mgr_secret_key(&no_mgr_pool, false).unwrap().is_none());

    let no_mgr_iroh_pool = dir.path().join("no-mgr-iroh-pool.toml");
    fs::write(
        &no_mgr_iroh_pool,
        format!(
            "[[hosts]]\nname = \"h1\"\ncontext = \"c1\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\nendpoint_id = \"{ep_id}\"\n"
        ),
    )
    .unwrap();
    assert!(load_configured_pool(&no_mgr_iroh_pool).is_err());

    // Empty [mgr] key_file fails load_mgr_secret_key.
    let empty_mgr_pool = dir.path().join("empty-mgr-pool.toml");
    fs::write(
        &empty_mgr_pool,
        "[mgr]\nkey_file = \"\"\n\n[[hosts]]\nname = \"h1\"\ncontext = \"c1\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\n",
    )
    .unwrap();
    assert!(load_mgr_secret_key(&empty_mgr_pool, false).is_err());

    // Duplicate host endpoint_id is rejected.
    let dup_pool = dir.path().join("dup-pool.toml");
    fs::write(
        &dup_pool,
        format!(
            "[mgr]\nkey_file = \"mgr.key\"\n\n[[hosts]]\nname = \"h1\"\ncontext = \"c1\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\nendpoint_id = \"{ep_id}\"\n\n[[hosts]]\nname = \"h2\"\ncontext = \"c2\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"host.toml\"\nendpoint_id = \"{ep_id}\"\n"
        ),
    )
    .unwrap();
    assert!(load_configured_pool(&dup_pool).is_err());
}

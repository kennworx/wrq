use crate::runner_quic::{
    Hello, QuicRunnerClient, QuicRunnerHub, CAP_EXEC_V1, CAP_TELEMETRY_V1, PROTOCOL_VERSION,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

fn hello(host: &str, token: &str) -> Hello {
    Hello {
        protocol_version: PROTOCOL_VERSION,
        capabilities: CAP_EXEC_V1 | CAP_TELEMETRY_V1,
        host: host.to_owned(),
        instance: format!("inst-{host}"),
        runner_version: "0.1.0-test".to_owned(),
        auth_token: token.to_owned(),
        host_config_json: None,
        platform: String::new(),
        kinds: Vec::new(),
        enrollment_credential: None,
    }
}

// r[verify cluster.runner-register]
#[tokio::test]
async fn hub_orchestrates_multiple_runners_over_noq_quic_and_handles_reconnect() {
    let hub = Arc::new(
        QuicRunnerHub::bind(
            "127.0.0.1:0".parse().unwrap(),
            "mgr-1".to_owned(),
            "secret-token".to_owned(),
        )
        .unwrap(),
    );
    let addr = hub.local_addr();
    let fp = hub.cert_sha256();
    assert!(hub.connected_hosts().is_empty());
    assert!(!hub.is_connected("node-a"));
    assert!(hub.exchange("node-a", b"hi".to_vec()).await.is_err());

    let mut handles = Vec::new();
    for host in ["node-a", "node-b"] {
        let (client, welcome) =
            QuicRunnerClient::connect(addr, hello(host, "secret-token"), Some(fp))
                .await
                .unwrap();
        assert_eq!(welcome.protocol_version, PROTOCOL_VERSION);
        assert_eq!(welcome.manager_id, "mgr-1");
        assert_eq!(welcome.capabilities, CAP_EXEC_V1 | CAP_TELEMETRY_V1);

        let host_owned = host.to_owned();
        let client = Arc::new(client);
        let client_loop = Arc::clone(&client);
        let task = tokio::spawn(async move {
            let handler = Arc::new(move |req: Vec<u8>| {
                if req == b"fail" {
                    anyhow::bail!("boom from {host_owned}");
                }
                let mut out = format!("{host_owned}:").into_bytes();
                out.extend_from_slice(&req);
                Ok(out)
            });
            let _disconnected = client_loop.serve_loop(handler).await;
        });
        handles.push((client, task));
    }

    // Wait briefly for hub accept tasks to register both peers.
    for _ in 0..50 {
        if hub.is_connected("node-a") && hub.is_connected("node-b") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(hub.connected_hosts().len(), 2);

    hub.ping("node-a", 42).await.unwrap();
    hub.ping("node-b", 99).await.unwrap();
    assert_eq!(
        hub.exchange("node-a", b"job-1".to_vec()).await.unwrap(),
        b"node-a:job-1"
    );
    assert_eq!(
        hub.exchange("node-b", b"job-2".to_vec()).await.unwrap(),
        b"node-b:job-2"
    );
    let err = hub
        .exchange("node-a", b"fail".to_vec())
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("boom from node-a"), "{err}");

    // Blocking bridge works from a background thread.
    let hub_blocking = Arc::clone(&hub);
    let reply = tokio::task::spawn_blocking(move || {
        hub_blocking.exchange_blocking("node-b", b"sync".to_vec())
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(reply, b"node-b:sync");

    // Reconnect of node-a replaces its old connection cleanly.
    let (client_a2, welcome_a2) =
        QuicRunnerClient::connect(addr, hello("node-a", "secret-token"), None)
            .await
            .unwrap();
    assert_eq!(welcome_a2.manager_id, "mgr-1");
    let client_a2 = Arc::new(client_a2);
    let client_a2_loop = Arc::clone(&client_a2);
    let task_a2 = tokio::spawn(async move {
        let handler = Arc::new(|req: Vec<u8>| {
            let mut out = b"node-a-v2:".to_vec();
            out.extend_from_slice(&req);
            Ok(out)
        });
        let _disconnected = client_a2_loop.serve_loop(handler).await;
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_eq!(
        hub.exchange("node-a", b"after".to_vec()).await.unwrap(),
        b"node-a-v2:after"
    );

    for (client, task) in handles {
        client.close();
        let _ = task.await;
    }
    client_a2.close();
    let _ = task_a2.await;
    hub.shutdown();
}

// r[verify cluster.runner-auth]
#[tokio::test]
async fn hub_rejects_bad_auth_bad_version_and_wrong_cert_pin() {
    let hub = QuicRunnerHub::bind(
        "127.0.0.1:0".parse().unwrap(),
        "mgr-1".to_owned(),
        "right-token".to_owned(),
    )
    .unwrap();
    let addr = hub.local_addr();
    let fp = hub.cert_sha256();

    // Wrong SHA-256 pin fails TLS handshake.
    let mut wrong_fp = fp;
    wrong_fp[0] ^= 0xff;
    assert!(
        QuicRunnerClient::connect(addr, hello("node-x", "right-token"), Some(wrong_fp))
            .await
            .is_err()
    );

    // Wrong auth token is rejected by manager.
    assert!(
        QuicRunnerClient::connect(addr, hello("node-x", "wrong-token"), Some(fp))
            .await
            .is_err()
    );

    // Old numeric-time and newer unknown protocols are both rejected.
    for protocol_version in [1, PROTOCOL_VERSION + 1] {
        let mut bad_ver = hello("node-x", "right-token");
        bad_ver.protocol_version = protocol_version;
        assert!(QuicRunnerClient::connect(addr, bad_ver, Some(fp))
            .await
            .is_err());
    }

    hub.shutdown();
}

// r[verify cluster.runner-register]
#[test]
fn quic_bridge_forwards_runner_requests_through_unix_socket_and_quic_remote() {
    use crate::{
        pool_service::{build_remotes, start_quic_hub, QuicPoolOptions},
        runner_events::RunnerEventLog,
        runner_service::{forward_to_runner_sock, run_quic_bridge, QuicRunnerOptions},
        runner_transport::{QuicRemote, RunnerClient, RunnerReply, RunnerRequest},
    };
    use std::{
        io::{BufRead as _, BufReader, Write as _},
        os::unix::net::UnixListener,
        time::Duration,
    };

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let sock_path = dir.path().join("runner.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    listener.set_nonblocking(true).unwrap();

    // Direct error paths: missing socket, missing verb, empty/oversized/control-char verb, multiline body.
    assert!(
        forward_to_runner_sock(&dir.path().join("missing.sock"), b"{\"verb\":\"ping\"}").is_err()
    );
    assert!(forward_to_runner_sock(&sock_path, b"{}").is_err());
    assert!(forward_to_runner_sock(&sock_path, b"{\"verb\":\"\"}").is_err());
    assert!(forward_to_runner_sock(&sock_path, b"{\"verb\":\"ping\\nforged\"}").is_err());
    assert!(forward_to_runner_sock(&sock_path, b"{\"verb\":\"ping\"}\n").is_err());
    let long_verb = format!("{{\"verb\":\"{}\"}}", "a".repeat(128));
    assert!(forward_to_runner_sock(&sock_path, long_verb.as_bytes()).is_err());

    let stop = Arc::new(AtomicBool::new(false));
    let stop_sock = Arc::clone(&stop);
    let sock_thread = std::thread::spawn(move || {
        while !stop_sock.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut verb_line = String::new();
                    let mut body_line = String::new();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let _ = reader.read_line(&mut verb_line);
                    let _ = reader.read_line(&mut body_line);
                    let body: serde_json::Value = serde_json::from_str(&body_line).unwrap();
                    assert_eq!(body["verb"].as_str(), Some(verb_line.trim_end()));
                    let reply = RunnerReply {
                        version: wrq_core::PROTOCOL_VERSION,
                        host: Some("node-q".into()),
                        ..RunnerReply::default()
                    };
                    let bytes = serde_json::to_vec(&reply).unwrap();
                    let _ = stream.write_all(&bytes);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    // Direct socket forward works.
    let raw = forward_to_runner_sock(&sock_path, b"{\"verb\":\"runner-info\"}").unwrap();
    let parsed: RunnerReply = serde_json::from_slice(&raw).unwrap();
    assert_eq!(parsed.host.as_deref(), Some("node-q"));

    // Hub + QuicRunnerOptions bridge + QuicRemote round-trip.
    let hub = start_quic_hub(
        QuicPoolOptions {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            iroh: None,
            auth_token: "bridge-secret".into(),
        },
        "mgr-q",
    )
    .unwrap();
    assert_eq!(hub.spill_order(), crate::pool_config::default_spill_order());
    let host_cfg = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let opts = QuicRunnerOptions {
        manager_addr: Some(hub.local_addr()),
        iroh: None,
        auth_token: "bridge-secret".into(),
        expected_cert_sha256: Some(hub.cert_sha256()),
        host_config: Some(host_cfg.clone()),
        platform: String::new(),
        kinds: Vec::new(),
    };
    let (stop_bridge, cancelled) = tokio::sync::oneshot::channel();
    let (loads, samples) = tokio::sync::watch::channel(Arc::default());
    let (inventory, changes) = tokio::sync::watch::channel(());
    let sock_clone = sock_path.clone();
    let event_path = dir.path().join("runner-events.sqlite");
    let event_log = RunnerEventLog::open(&event_path).unwrap();
    let bridge_thread = std::thread::spawn(move || {
        run_quic_bridge(
            &sock_clone,
            "node-q",
            &opts,
            cancelled,
            event_log,
            Some(samples),
            changes,
        );
    });

    for _ in 0..100 {
        if hub.is_connected("node-q") {
            break;
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    assert!(hub.is_connected("node-q"));

    let remote = QuicRemote {
        host: "node-q".into(),
        hub: Arc::clone(&hub),
    };
    assert!(!remote.disconnected());
    let reply = remote
        .call(&RunnerRequest::new("runner-info", "info"))
        .unwrap();
    assert_eq!(reply.host.as_deref(), Some("node-q"));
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
    let inbox = remote.load_stream().unwrap();
    for busy in [12.0, 60.0] {
        let end = std::time::Instant::now()
            .checked_sub(Duration::from_secs(1))
            .unwrap();
        loads
            .send(Arc::new(([(0, [busy, 9.0])].into(), Some(end))))
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let reading = loop {
            if let Some(reading) = inbox.lock().unwrap().reading.take() {
                break reading;
            }
            assert!(std::time::Instant::now() < deadline, "missing load update");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        };
        assert_eq!(reading.loads[&0], [busy, 9.0]);
        assert!(reading.requested.checked_sub(reading.age).unwrap() <= end);
    }

    // Dynamic self-registration syncs connected runners into an empty pool with no pool.toml.
    let dyn_root = dir.path().join("dyn-coord");
    std::fs::create_dir_all(&dyn_root).unwrap();
    let dyn_store = crate::SqliteStore::open(&dyn_root.join("state.sqlite")).unwrap();
    let mut dynamic_coord =
        crate::Manager::open_pool(dyn_store, dyn_root, wrq_core::Pool::empty(100), 1000).unwrap();
    let mut dynamic_remotes = crate::runner_transport::Runners::new();
    let mut epoch = 0u64;
    crate::pool_service::sync_hub_if_present(
        None,
        &mut dynamic_coord,
        &mut dynamic_remotes,
        &mut epoch,
    )
    .unwrap();
    crate::pool_service::sync_hub_if_present(
        Some(&hub),
        &mut dynamic_coord,
        &mut dynamic_remotes,
        &mut epoch,
    )
    .unwrap();
    assert!(dynamic_coord
        .state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .contains_key("node-q"));
    assert!(dynamic_remotes.contains_key("node-q"));
    // Second call at same epoch is a no-op.
    assert_eq!(
        crate::pool_service::sync_registered_runners(
            &mut dynamic_coord,
            &mut dynamic_remotes,
            &hub,
            &mut epoch,
        )
        .unwrap(),
        0
    );
    // Re-syncing after resetting epoch updates the existing host in place.
    epoch = 0;
    assert_eq!(
        crate::pool_service::sync_registered_runners(
            &mut dynamic_coord,
            &mut dynamic_remotes,
            &hub,
            &mut epoch,
        )
        .unwrap(),
        1
    );

    // build_remotes wraps hosts with QUIC hub when present.
    let pool = wrq_core::Pool::new(
        vec![wrq_core::PoolHost {
            name: "node-q".to_owned(),
            context: "ctx".to_owned(),
            container: "cnt".to_owned(),
            platform: "linux/amd64".to_owned(),
            kinds: vec![wrq_core::JobKind::Container],
            accept: None,
            ledger: wrq_core::Ledger::new(host_cfg),
            volumes: std::collections::BTreeSet::new(),
            available: true,
        }],
        0,
    )
    .unwrap();
    let configured = build_remotes(&pool, Some(&hub));
    assert!(!build_remotes(&pool, None)["node-q"].disconnected());

    // run_quic_bridge handles missing socket and rejected connect backoff before stopping.
    let (stop_retry, stop_retry_bg) = tokio::sync::oneshot::channel();
    let missing_sock = dir.path().join("not-yet.sock");
    let retry_opts = QuicRunnerOptions {
        manager_addr: Some(hub.local_addr()),
        iroh: None,
        auth_token: "wrong-token".into(),
        expected_cert_sha256: None,
        host_config: None,
        platform: String::new(),
        kinds: Vec::new(),
    };
    let event_log = RunnerEventLog::open(&event_path).unwrap();
    let retry_thread = std::thread::spawn(move || {
        run_quic_bridge(
            &missing_sock,
            "node-r",
            &retry_opts,
            stop_retry_bg,
            event_log,
            None,
            tokio::sync::watch::channel(()).1,
        );
    });
    wrq_runner::clock::sleep_blocking(Duration::from_millis(120));
    std::fs::write(dir.path().join("not-yet.sock"), b"").unwrap();
    wrq_runner::clock::sleep_blocking(Duration::from_millis(120));
    stop_retry.send(()).unwrap();
    retry_thread.join().unwrap();

    // serve_runner_with_quic and serve_pool wrappers return cleanly when already stopped.
    let stopped = AtomicBool::new(true);
    let runner_root = dir.path().join("runner-root");
    let _ = crate::serve_runner_with_quic(
        &runner_root,
        wrq_runner::RunnerConfig::default(),
        crate::ArchiveLimits::default(),
        Some(QuicRunnerOptions {
            manager_addr: Some(hub.local_addr()),
            iroh: None,
            auth_token: "wrong-token".into(),
            expected_cert_sha256: None,
            host_config: None,
            platform: String::new(),
            kinds: Vec::new(),
        }),
        crate::ServiceShutdown::flag_only(&stopped),
    );

    stop_bridge.send(()).unwrap();
    bridge_thread.join().unwrap();
    stop.store(true, Ordering::Relaxed);
    hub.shutdown();
    let _ = sock_thread.join();

    for client in [&configured["node-q"], &dynamic_remotes["node-q"]] {
        assert!(client.disconnected());
        let error = client
            .call(&RunnerRequest::new("runner-info", "info"))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "runner `node-q` is not connected over QUIC"
        );
    }

    // TLS 1.2 signature verification is explicitly rejected during an in-memory TLS 1.2 handshake.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let (cert, key, _fp) = crate::runner_quic::generate_ed25519_cert().unwrap();
    let server_cfg = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .unwrap(),
    );
    let verifier = Arc::new(crate::runner_quic::PinnedOrSelfSignedVerifier {
        expected_sha256: None,
        provider: Arc::clone(&provider),
    });
    let client_cfg = Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth(),
    );
    let mut client = rustls::ClientConnection::new(
        client_cfg,
        rustls_pki_types::ServerName::try_from("wrq-manager").unwrap(),
    )
    .unwrap();
    let mut server = rustls::ServerConnection::new(server_cfg).unwrap();
    let mut tls12_err = None;
    for _ in 0..4 {
        let mut c2s = Vec::new();
        let _ = client.write_tls(&mut c2s);
        if !c2s.is_empty() {
            let _ = server.read_tls(&mut &c2s[..]);
            let _ = server.process_new_packets();
        }
        let mut s2c = Vec::new();
        let _ = server.write_tls(&mut s2c);
        if !s2c.is_empty() {
            let _ = client.read_tls(&mut &s2c[..]);
            if let Err(err) = client.process_new_packets() {
                tls12_err = Some(err);
                break;
            }
        }
    }
    assert!(tls12_err.is_some(), "expected TLS 1.2 handshake rejection");

    let pool_root = dir.path().join("pool-root");
    let _ = crate::serve_pool(
        &pool_root,
        pool,
        1000,
        crate::ArchiveLimits::default(),
        &stopped,
    );

    // Exercise 2-byte DER length encoding and unexpected reply decode paths.
    let long_tlv = crate::runner_quic::der_tlv(0x04, &[0u8; 300]);
    assert_eq!(long_tlv.len(), 304);
    assert!(crate::runner_quic::decode_ping_reply(
        "h",
        1,
        crate::RunnerMsg::V1(crate::RunnerEventV1::Pong(2)),
    )
    .is_err());
    assert!(crate::runner_quic::decode_exec_reply(
        "h",
        crate::RunnerMsg::V1(crate::RunnerEventV1::Pong(1)),
    )
    .is_err());
}

// r[verify cluster.runner-telemetry-replay]
#[tokio::test]
async fn runner_event_log_replays_telemetry_over_quic_and_resumes_from_ack_cursor() {
    use crate::{RunnerEventLog, TelemetryPayloadV1};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    // Ring-buffer cap evicts oldest rows cleanly.
    let mut capped = RunnerEventLog::open_with_cap(&dir.path().join("capped.sqlite"), 2).unwrap();
    for i in 0..4u32 {
        capped
            .append(
                1000 + u64::from(i),
                &TelemetryPayloadV1::Heartbeat {
                    active_attempts: i,
                    load_general_tenths: 500,
                    load_lent_tenths: 0,
                },
            )
            .unwrap();
    }
    let kept = capped.after(0, 10).unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[0].seq, 3);
    assert_eq!(kept[1].seq, 4);
    assert_eq!(kept[1].recorded_at.as_millis(), 1003);
    let db = rusqlite::Connection::open(dir.path().join("capped.sqlite")).unwrap();
    let stored: i64 = db
        .query_row("SELECT ts_ms FROM runner_events WHERE seq = 4", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(stored, 1003);
    assert_eq!(
        serde_json::to_value(&kept[1]).unwrap()["recorded_at"],
        "1970-01-01T00:00:01.003Z"
    );

    // Offline runner buffers 3 events, connects, replays all 3, disconnects, buffers 1 more,
    // reconnects with welcome.ack_event_seq == 3, and replays only event 4.
    let mut log = RunnerEventLog::open(&dir.path().join("sub/runner-events.sqlite")).unwrap();
    assert_eq!(
        log.append(
            100,
            &TelemetryPayloadV1::Heartbeat {
                active_attempts: 1,
                load_general_tenths: 750,
                load_lent_tenths: 200,
            },
        )
        .unwrap(),
        1
    );
    assert_eq!(
        log.append(
            101,
            &TelemetryPayloadV1::AttemptState {
                job_id: "j1".into(),
                phase: "Running".into(),
            },
        )
        .unwrap(),
        2
    );
    assert_eq!(
        log.append(
            102,
            &TelemetryPayloadV1::LogChunk {
                job_id: "j1".into(),
                cursor: 1,
                lines: vec!["hello".into()],
            },
        )
        .unwrap(),
        3
    );

    let hub =
        QuicRunnerHub::bind("127.0.0.1:0".parse().unwrap(), "mgr-t".into(), "tok".into()).unwrap();
    let addr = hub.local_addr();
    let fp = hub.cert_sha256();
    assert_eq!(hub.ack_seq("node-t"), 0);

    let (c1, w1) = QuicRunnerClient::connect(addr, hello("node-t", "tok"), Some(fp))
        .await
        .unwrap();
    assert_eq!(w1.ack_event_seq, 0);
    assert_eq!(
        c1.replay_and_ack(&mut log, w1.ack_event_seq).await.unwrap(),
        3
    );
    // Second replay with no new events is a no-op.
    assert_eq!(c1.replay_and_ack(&mut log, 3).await.unwrap(), 3);
    assert_eq!(hub.ack_seq("node-t"), 3);
    let batch1 = hub.drain_telemetry();
    assert_eq!(batch1.len(), 3);
    assert_eq!(batch1[0].1.seq, 1);
    assert_eq!(batch1[2].1.seq, 3);
    c1.close();

    // Buffer a 4th event while disconnected, then reconnect and replay from welcome.ack_event_seq.
    assert_eq!(
        log.append(
            200,
            &TelemetryPayloadV1::AttemptState {
                job_id: "j1".into(),
                phase: "Ended".into(),
            },
        )
        .unwrap(),
        4
    );
    let (c2, w2) = QuicRunnerClient::connect(addr, hello("node-t", "tok"), Some(fp))
        .await
        .unwrap();
    assert_eq!(w2.ack_event_seq, 3);
    assert_eq!(
        c2.replay_and_ack(&mut log, w2.ack_event_seq).await.unwrap(),
        4
    );
    assert_eq!(hub.ack_seq("node-t"), 4);
    let batch2 = hub.drain_telemetry();
    assert_eq!(batch2.len(), 1);
    assert_eq!(batch2[0].1.seq, 4);

    c2.close();
    hub.shutdown();
}

#[tokio::test]
async fn quic_frame_limit_accepts_over_16_mib_and_rejects_over_96_mib() {
    let hub = Arc::new(
        QuicRunnerHub::bind(
            "127.0.0.1:0".parse().unwrap(),
            "mgr-big".to_owned(),
            "tok".to_owned(),
        )
        .unwrap(),
    );
    let addr = hub.local_addr();
    let fp = hub.cert_sha256();
    let (client, _) = QuicRunnerClient::connect(addr, hello("node-big", "tok"), Some(fp))
        .await
        .unwrap();
    let client = Arc::new(client);
    let client_loop = Arc::clone(&client);
    let task = tokio::spawn(async move {
        let handler = Arc::new(|req: Vec<u8>| Ok(req.len().to_string().into_bytes()));
        let _disconnected = client_loop.serve_loop(handler).await;
    });
    for _ in 0..50 {
        if hub.is_connected("node-big") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(hub.is_connected("node-big"));

    // 17 MiB exceeds the old 16 MiB frame cap and succeeds under the 96 MiB cap.
    let seventeen_mib = 17 * 1024 * 1024;
    let reply = hub
        .exchange("node-big", vec![0x5a_u8; seventeen_mib])
        .await
        .unwrap();
    assert_eq!(reply, seventeen_mib.to_string().into_bytes());

    // >96 MiB is rejected locally by write_frame before sending.
    let err = hub
        .exchange("node-big", vec![0_u8; 96 * 1024 * 1024 + 1])
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("frame exceeds max size"),
        "unexpected error: {err:#}"
    );

    client.close();
    let _ = task.await;
    hub.shutdown();
}

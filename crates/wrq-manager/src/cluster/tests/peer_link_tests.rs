use crate::{
    peer_link::{
        decode_policy_reply, decode_queue_sync_reply, encode_peer_frame, PeerHandler, PeerLink,
        PeerRpcReply, PeerRpcRequest, PEER_ALPN, PEER_CALL_FAILED, PEER_MAX_RPC_BYTES,
    },
    pool_config::IrohRelayConfig,
    runner_iroh::build_iroh_endpoint_with_alpns,
};
use anyhow::{bail, Result};
use iroh_base::{EndpointId, SecretKey};
use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use wrq_api::peer::types::{
    Kind as PeerKind, PolicySummary, QueueSyncAck, QueueSyncEntry, QueueSyncKind, QueueSyncPush,
};

struct StubPeerHandler {
    calls: AtomicUsize,
    fail_policy: bool,
    fail_sync: bool,
    received_snapshots: Mutex<Vec<(EndpointId, QueueSyncPush)>>,
}

impl StubPeerHandler {
    fn ok() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            fail_policy: false,
            fail_sync: false,
            received_snapshots: Mutex::new(Vec::new()),
        }
    }

    fn failing() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            fail_policy: true,
            fail_sync: true,
            received_snapshots: Mutex::new(Vec::new()),
        }
    }
}

impl PeerHandler for StubPeerHandler {
    fn policy(&self, _caller: EndpointId) -> Result<PolicySummary> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_policy {
            bail!("internal secret db path /var/lib/wrq/private.sqlite");
        }
        Ok(PolicySummary {
            kinds: vec![PeerKind::Container],
            platforms: vec!["linux/amd64".to_owned()],
            max_cpus: 4,
            max_memory_mib: 8192,
            forge_jobs: false,
            privileged: false,
        })
    }

    fn queue_sync(&self, caller: EndpointId, push: QueueSyncPush) -> Result<QueueSyncAck> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_sync {
            bail!("internal secret diagnostic");
        }
        let seq = push.seq;
        self.received_snapshots.lock().unwrap().push((caller, push));
        Ok(QueueSyncAck {
            applied_seq: seq,
            needs_snapshot: false,
        })
    }
}

// r[verify cluster.peer-auth]
#[tokio::test]
async fn peer_link_round_trips_policy_and_queue_sync_with_mutual_allowlist() {
    let key_a = SecretKey::generate();
    let key_b = SecretKey::generate();
    let id_a = key_a.public();
    let id_b = key_b.public();

    let handler_a = Arc::new(StubPeerHandler::ok());
    let handler_b = Arc::new(StubPeerHandler::ok());

    let peer_a = PeerLink::bind(
        key_a,
        IrohRelayConfig::Disabled,
        BTreeSet::from([id_b]),
        handler_a.clone(),
    )
    .await
    .unwrap();
    let peer_b = PeerLink::bind(
        key_b,
        IrohRelayConfig::Disabled,
        BTreeSet::from([id_a]),
        handler_b.clone(),
    )
    .await
    .unwrap();
    assert_eq!(peer_a.endpoint_id(), id_a);
    assert_eq!(peer_b.endpoint_id(), id_b);

    // 1. Policy round-trip A -> B.
    let policy = peer_a.call_policy(peer_b.addr()).await.unwrap();
    assert_eq!(policy.kinds, vec![PeerKind::Container]);
    assert_eq!(policy.platforms, vec!["linux/amd64"]);
    assert_eq!(policy.max_cpus, 4);
    assert_eq!(policy.max_memory_mib, 8192);
    assert!(!policy.forge_jobs);
    assert!(!policy.privileged);

    // 2. Owner-pushed queue_sync snapshot round-trip A -> B.
    let snapshot = QueueSyncPush {
        seq: 1,
        kind: QueueSyncKind::Snapshot,
        entries: vec![QueueSyncEntry {
            entry_id: "ent-001".to_owned(),
            project: "https://github.com/martynovs/wrq".to_owned(),
            job_name: "gate".to_owned(),
            branch: Some("main".to_owned()),
            kind: PeerKind::Container,
            platform: "linux/amd64".to_owned(),
            cpus: 4,
            memory_mib: 4096,
            timeout_secs: 600,
            wait_secs: 35,
        }],
        removed_entry_ids: Vec::new(),
    };
    let ack = peer_a
        .push_queue_sync(peer_b.addr(), snapshot.clone())
        .await
        .unwrap();
    assert_eq!(
        ack,
        QueueSyncAck {
            applied_seq: 1,
            needs_snapshot: false,
        }
    );
    let received = handler_b.received_snapshots.lock().unwrap();
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].0, id_a);
    assert_eq!(received[0].1, snapshot);
    drop(received);

    peer_a.shutdown().await;
    peer_b.shutdown().await;
}

// r[verify cluster.peer-auth]
// r[verify cluster.peer-framing]
// r[verify cluster.peer-errors]
#[tokio::test]
async fn peer_link_rejects_unallowlisted_wrong_alpn_and_sanitizes_failures() {
    let key_server = SecretKey::generate();
    let key_allowed = SecretKey::generate();
    let key_stranger = SecretKey::generate();

    // Server allows only key_allowed, and its handler returns internal errors to verify sanitization.
    let server_handler = Arc::new(StubPeerHandler::failing());
    let server = PeerLink::bind(
        key_server.clone(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([key_allowed.public()]),
        server_handler.clone(),
    )
    .await
    .unwrap();

    // 1. Unallowlisted peer connecting directly is rejected BEFORE handler is ever called.
    let stranger = PeerLink::bind(
        key_stranger.clone(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([key_server.public()]),
        Arc::new(StubPeerHandler::ok()),
    )
    .await
    .unwrap();
    assert!(stranger.call_policy(server.addr()).await.is_err());
    assert_eq!(
        server_handler.calls.load(Ordering::SeqCst),
        0,
        "unallowlisted peer must never invoke handler"
    );

    // 2. Outbound call to a peer absent from local allowlist is refused locally.
    assert!(server.call_policy(stranger.addr()).await.is_err());

    // 3. Incompatible ALPN is refused at the QUIC handshake before decoding any body.
    let wrong_alpn_ep =
        build_iroh_endpoint_with_alpns(key_allowed.clone(), IrohRelayConfig::Disabled, &[])
            .bind()
            .await
            .unwrap();
    assert!(wrong_alpn_ep
        .connect(server.addr(), b"wrq/peer/99")
        .await
        .is_err());
    assert!(wrong_alpn_ep
        .connect(server.addr(), crate::RUNNER_QUIC_ALPN)
        .await
        .is_err());
    wrong_alpn_ep.close().await;

    // 4. Handler errors are sanitized to exact "peer call failed" without leaking diagnostics.
    let allowed = PeerLink::bind(
        key_allowed.clone(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([key_server.public()]),
        Arc::new(StubPeerHandler::ok()),
    )
    .await
    .unwrap();
    let policy_err = allowed.call_policy(server.addr()).await.unwrap_err();
    assert_eq!(policy_err.to_string(), PEER_CALL_FAILED);

    let sync_err = allowed
        .push_queue_sync(
            server.addr(),
            QueueSyncPush {
                seq: 1,
                kind: QueueSyncKind::Snapshot,
                entries: Vec::new(),
                removed_entry_ids: Vec::new(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(sync_err.to_string(), PEER_CALL_FAILED);

    // 5. Inbound oversize frame header (> 16 MiB) is rejected before allocation and replies with sanitized error.
    let raw_ep = build_iroh_endpoint_with_alpns(key_allowed, IrohRelayConfig::Disabled, &[])
        .bind()
        .await
        .unwrap();
    let raw_conn = raw_ep.connect(server.addr(), PEER_ALPN).await.unwrap();
    let (mut send, mut recv) = raw_conn.open_bi().await.unwrap();
    let oversize_len = u32::try_from(PEER_MAX_RPC_BYTES + 1).unwrap();
    send.write_all(&oversize_len.to_be_bytes()).await.unwrap();
    send.finish().unwrap();
    let mut hdr = [0u8; 4];
    recv.read_exact(&mut hdr).await.unwrap();
    let reply_len = usize::try_from(u32::from_be_bytes(hdr)).unwrap();
    let mut body = vec![0u8; reply_len];
    recv.read_exact(&mut body).await.unwrap();
    let reply: PeerRpcReply = serde_json::from_slice(&body).unwrap();
    assert_eq!(reply, PeerRpcReply::Failed(PEER_CALL_FAILED.to_owned()));
    raw_conn.close(0u32.into(), b"done");
    raw_ep.close().await;

    // 6. Outbound frame cap rejects payloads exceeding 16 MiB, and reply decoders reject mismatched variants.
    let huge = PeerRpcRequest::QueueSync(QueueSyncPush {
        seq: 1,
        kind: QueueSyncKind::Snapshot,
        entries: vec![QueueSyncEntry {
            entry_id: "x".repeat(PEER_MAX_RPC_BYTES + 1),
            project: "p".into(),
            job_name: "j".into(),
            branch: None,
            kind: PeerKind::Container,
            platform: "linux/amd64".into(),
            cpus: 1,
            memory_mib: 512,
            timeout_secs: 60,
            wait_secs: 0,
        }],
        removed_entry_ids: Vec::new(),
    });
    assert!(encode_peer_frame(&huge).is_err());
    assert!(
        decode_policy_reply(PeerRpcReply::QueueSyncAck(QueueSyncAck {
            applied_seq: 1,
            needs_snapshot: false,
        }))
        .is_err()
    );
    assert!(decode_queue_sync_reply(PeerRpcReply::Policy(PolicySummary {
        kinds: Vec::new(),
        platforms: Vec::new(),
        max_cpus: 1,
        max_memory_mib: 512,
        forge_jobs: false,
        privileged: false,
    }))
    .is_err());
    assert_eq!(PEER_ALPN, b"wrq/peer/1");

    allowed.shutdown().await;
    stranger.shutdown().await;
    server.shutdown().await;
}

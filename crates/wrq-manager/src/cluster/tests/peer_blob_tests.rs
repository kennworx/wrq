//! Gate tests for bidirectional content-addressed peer blob transfer (`wrq/peer-blob/1`):
//! valid archive and log delivery, unauthorized-peer refusal in both directions, expiry and
//! revocation, symlink/directory refusal, hash-mismatch refusal, oversize refusal (server and
//! client), truncation refusal, and inbound unallowlisted peer rejection.

use crate::{
    peer_blob::{
        parse_sha256_digest, sha256_bytes, sha256_file, AuthorizedBlob, PeerBlobKind,
        PeerBlobLimits, PeerBlobRefusal, PeerBlobRegistry, PeerBlobRequest, PeerBlobStore,
        PEER_BLOB_ALPN,
    },
    peer_link::{PeerHandler, PeerLink},
    pool_config::IrohRelayConfig,
    runner_iroh::build_iroh_endpoint_with_alpns,
};
use anyhow::Result;
use iroh_base::{EndpointId, SecretKey};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    path::PathBuf,
    sync::Arc,
};
use tempfile::TempDir;
use wrq_api::peer::types::{Kind as PeerKind, PolicySummary, QueueSyncAck, QueueSyncPush};

struct NoopPeerHandler;

impl PeerHandler for NoopPeerHandler {
    fn policy(&self, _caller: EndpointId) -> Result<PolicySummary> {
        Ok(PolicySummary {
            kinds: vec![PeerKind::Container],
            platforms: vec!["linux/amd64".into()],
            max_cpus: 4,
            max_memory_mib: 4096,
            forge_jobs: false,
            privileged: false,
        })
    }

    fn queue_sync(&self, _caller: EndpointId, push: QueueSyncPush) -> Result<QueueSyncAck> {
        Ok(QueueSyncAck {
            applied_seq: push.seq,
            needs_snapshot: false,
        })
    }
}

struct TamperedBlobStore {
    path: PathBuf,
    declared_size: u64,
}

impl PeerBlobStore for TamperedBlobStore {
    fn open_authorized_blob(
        &self,
        _caller: EndpointId,
        _req: &PeerBlobRequest,
        _limits: PeerBlobLimits,
    ) -> std::result::Result<AuthorizedBlob, PeerBlobRefusal> {
        let file = File::open(&self.path).map_err(|_err| PeerBlobRefusal::NotFound)?;
        Ok(AuthorizedBlob {
            file,
            size_bytes: self.declared_size,
        })
    }
}

// r[verify cluster.peer-blob-access]
// r[verify cluster.peer-auth]
#[tokio::test]
async fn valid_archive_and_log_delivery_and_unauthorized_refusals_in_both_directions() {
    let dir = TempDir::new().unwrap();
    let owner_key = SecretKey::generate();
    let exec_key = SecretKey::generate();
    let third_key = SecretKey::generate();
    let owner_id = owner_key.public();
    let exec_id = exec_key.public();
    let third_id = third_key.public();

    let owner_registry = Arc::new(PeerBlobRegistry::new());
    owner_registry.set_clock_ms(Some(1_000));
    let exec_registry = Arc::new(PeerBlobRegistry::new());

    let owner_link = PeerLink::bind_with_blobs(
        owner_key,
        IrohRelayConfig::Disabled,
        BTreeSet::from([exec_id, third_id]),
        Arc::new(NoopPeerHandler),
        Some(Arc::clone(&owner_registry) as Arc<dyn PeerBlobStore>),
        PeerBlobLimits::default(),
    )
    .await
    .unwrap();
    let exec_link = PeerLink::bind_with_blobs(
        exec_key,
        IrohRelayConfig::Disabled,
        BTreeSet::from([owner_id, third_id]),
        Arc::new(NoopPeerHandler),
        Some(Arc::clone(&exec_registry) as Arc<dyn PeerBlobStore>),
        PeerBlobLimits::default(),
    )
    .await
    .unwrap();
    let third_link = PeerLink::bind_with_blobs(
        third_key,
        IrohRelayConfig::Disabled,
        BTreeSet::from([owner_id, exec_id]),
        Arc::new(NoopPeerHandler),
        None,
        PeerBlobLimits::default(),
    )
    .await
    .unwrap();

    // 1. Owner authorizes archive for exec_id (live until t=60_000).
    let archive_bytes = b"tar.gz-job-archive-payload-with-compose-and-dockerfile".repeat(2048);
    let archive_src = dir.path().join("archive.tar.gz");
    fs::write(&archive_src, &archive_bytes).unwrap();
    let (archive_hash, archive_len) = sha256_file(&archive_src).unwrap();
    assert_eq!(archive_hash, sha256_bytes(&archive_bytes));
    assert_eq!(archive_len, archive_bytes.len() as u64);

    assert!(owner_registry
        .authorize_archive(exec_id, "", &archive_hash, archive_src.clone(), 60_000)
        .is_err());
    owner_registry
        .authorize_archive(exec_id, "att-1", &archive_hash, archive_src.clone(), 60_000)
        .unwrap();

    // Authorized executor fetches and verifies the archive.
    let exec_dest = dir.path().join("exec-dest");
    let verified_arch = exec_link
        .fetch_archive(owner_link.addr(), "att-1", &archive_hash, &exec_dest)
        .await
        .unwrap();
    assert_eq!(verified_arch.size_bytes, archive_len);
    assert_eq!(verified_arch.content_hash, archive_hash);
    assert_eq!(fs::read(&verified_arch.path).unwrap(), archive_bytes);

    // Wrong allowlisted peer (third_id) is refused Unauthorized for the archive.
    let err = third_link
        .fetch_archive(owner_link.addr(), "att-1", &archive_hash, &exec_dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Unauthorized"), "got {err}");

    // Wrong content hash for authorized attempt is refused Unauthorized.
    let wrong_hash = sha256_bytes(b"different-bytes");
    let err = exec_link
        .fetch_archive(owner_link.addr(), "att-1", &wrong_hash, &exec_dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Unauthorized"), "got {err}");

    // Expired offer (clock >= expires_at_ms) is refused Unauthorized.
    owner_registry.set_clock_ms(Some(60_000));
    let err = exec_link
        .fetch_archive(owner_link.addr(), "att-1", &archive_hash, &exec_dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Unauthorized"), "got {err}");

    // System clock fallback (no clock override) also enforces expiry.
    owner_registry.set_clock_ms(None);
    let err = exec_link
        .fetch_archive(owner_link.addr(), "att-1", &archive_hash, &exec_dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Unauthorized"), "got {err}");

    // Revoked archive is refused Unauthorized even before expiry.
    owner_registry.set_clock_ms(Some(1_000));
    owner_registry.revoke_archive("att-1");
    let err = exec_link
        .fetch_archive(owner_link.addr(), "att-1", &archive_hash, &exec_dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Unauthorized"), "got {err}");

    // 2. Executor authorizes bounded final job log blob for owner_id.
    let log_bytes = b"[step 0 test: started]\nall 42 tests passed\n[step 0 test: passed in 3s]\n";
    let log_src = dir.path().join("final.log");
    fs::write(&log_src, log_bytes).unwrap();
    let log_hash = sha256_bytes(log_bytes);
    assert!(exec_registry
        .authorize_log(owner_id, "", &log_hash, log_src.clone())
        .is_err());
    exec_registry
        .authorize_log(owner_id, "att-1", &log_hash, log_src.clone())
        .unwrap();

    // Authorized owner fetches and verifies the final job log blob.
    let owner_dest = dir.path().join("owner-dest");
    let verified_log = owner_link
        .fetch_log_blob(exec_link.addr(), "att-1", &log_hash, &owner_dest)
        .await
        .unwrap();
    assert_eq!(verified_log.size_bytes, log_bytes.len() as u64);
    assert_eq!(verified_log.content_hash, log_hash);
    assert_eq!(fs::read(&verified_log.path).unwrap(), log_bytes);

    // Wrong allowlisted peer (third_id) is refused Unauthorized for the log blob.
    let err = third_link
        .fetch_log_blob(exec_link.addr(), "att-1", &log_hash, &owner_dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Unauthorized"), "got {err}");

    // Wrong content hash for authorized log attempt is refused Unauthorized.
    let err = owner_link
        .fetch_log_blob(exec_link.addr(), "att-1", &wrong_hash, &owner_dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Unauthorized"), "got {err}");

    // Missing file on disk returns NotFound without leaking local path.
    fs::remove_file(&log_src).unwrap();
    let err = owner_link
        .fetch_log_blob(exec_link.addr(), "att-1", &log_hash, &owner_dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("NotFound"), "got {err}");
    assert!(!err.contains("final.log"));

    // Revoked log is refused Unauthorized.
    exec_registry.revoke_log("att-1");
    let err = owner_link
        .fetch_log_blob(exec_link.addr(), "att-1", &log_hash, &owner_dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Unauthorized"), "got {err}");

    // Symlink and directory paths are refused via O_NOFOLLOW / is_file() checks.
    let link_path = dir.path().join("symlink.bin");
    std::os::unix::fs::symlink(&archive_src, &link_path).unwrap();
    exec_registry
        .authorize_log(owner_id, "att-sym", &archive_hash, link_path)
        .unwrap();
    assert_eq!(
        exec_registry
            .open_authorized_blob(
                owner_id,
                &PeerBlobRequest {
                    kind: PeerBlobKind::JobLog,
                    attempt_id: "att-sym".into(),
                    content_hash: archive_hash.clone(),
                },
                PeerBlobLimits::default(),
            )
            .unwrap_err(),
        PeerBlobRefusal::NotFound
    );
    exec_registry
        .authorize_log(owner_id, "att-dir", &archive_hash, dir.path().to_path_buf())
        .unwrap();
    assert_eq!(
        exec_registry
            .open_authorized_blob(
                owner_id,
                &PeerBlobRequest {
                    kind: PeerBlobKind::JobLog,
                    attempt_id: "att-dir".into(),
                    content_hash: archive_hash.clone(),
                },
                PeerBlobLimits::default(),
            )
            .unwrap_err(),
        PeerBlobRefusal::NotFound
    );
    assert_eq!(
        exec_registry
            .open_authorized_blob(
                owner_id,
                &PeerBlobRequest {
                    kind: PeerBlobKind::JobLog,
                    attempt_id: String::new(),
                    content_hash: archive_hash.clone(),
                },
                PeerBlobLimits::default(),
            )
            .unwrap_err(),
        PeerBlobRefusal::Unauthorized
    );

    // Inbound unallowlisted peer dialing PEER_BLOB_ALPN is rejected before header decode.
    let rogue_ep =
        build_iroh_endpoint_with_alpns(SecretKey::generate(), IrohRelayConfig::Disabled, &[])
            .bind()
            .await
            .unwrap();
    if let Ok(conn) = rogue_ep.connect(owner_link.addr(), PEER_BLOB_ALPN).await {
        if let Ok((mut s, mut r)) = conn.open_bi().await {
            drop(s.write_all(b"\x00\x00\x00\x02{}").await);
            drop(s.finish());
            let mut tmp = [0u8; 16];
            assert!(matches!(r.read(&mut tmp).await, Err(_) | Ok(None)));
        }
    }
    rogue_ep.close().await;

    owner_link.shutdown().await;
    exec_link.shutdown().await;
    third_link.shutdown().await;
}

// r[verify cluster.peer-blob-integrity]
#[tokio::test]
async fn hash_mismatch_oversize_malformed_and_truncation_refusals_leave_no_unverified_files() {
    let dir = TempDir::new().unwrap();
    let server_key = SecretKey::generate();
    let client_key = SecretKey::generate();
    let server_id = server_key.public();
    let client_id = client_key.public();

    // 1. Server-side oversize refusal via PeerBlobRegistry limits.
    let big_file = dir.path().join("big.bin");
    fs::write(&big_file, vec![0xAB; 2048]).unwrap();
    let big_hash = sha256_bytes(&vec![0xAB; 2048]);
    let registry = Arc::new(PeerBlobRegistry::new());
    registry
        .authorize_log(client_id, "att-big", &big_hash, big_file.clone())
        .unwrap();

    let server_small_cap = PeerLink::bind_with_blobs(
        server_key.clone(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([client_id]),
        Arc::new(NoopPeerHandler),
        Some(Arc::clone(&registry) as Arc<dyn PeerBlobStore>),
        PeerBlobLimits {
            max_archive_bytes: 1024,
            max_log_bytes: 1024,
        },
    )
    .await
    .unwrap();
    let client_small_cap = PeerLink::bind_with_blobs(
        client_key.clone(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([server_id]),
        Arc::new(NoopPeerHandler),
        None,
        PeerBlobLimits {
            max_archive_bytes: 512,
            max_log_bytes: 512,
        },
    )
    .await
    .unwrap();

    let dest = dir.path().join("clean-dest");
    let err = client_small_cap
        .fetch_log_blob(server_small_cap.addr(), "att-big", &big_hash, &dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("Oversize"),
        "expected server Oversize, got {err}"
    );

    // Malformed request header sent by an allowlisted peer returns Refused(Failed).
    let raw_client =
        build_iroh_endpoint_with_alpns(client_key.clone(), IrohRelayConfig::Disabled, &[])
            .bind()
            .await
            .unwrap();
    let conn = raw_client
        .connect(server_small_cap.addr(), PEER_BLOB_ALPN)
        .await
        .unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    let garbage = b"not-json";
    s.write_all(&(garbage.len() as u32).to_be_bytes())
        .await
        .unwrap();
    s.write_all(garbage).await.unwrap();
    s.finish().unwrap();
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).await.unwrap();
    let resp_len = u32::from_be_bytes(len_buf) as usize;
    let mut resp = vec![0u8; resp_len];
    r.read_exact(&mut resp).await.unwrap();
    assert!(String::from_utf8_lossy(&resp).contains("failed"));
    conn.close(0u32.into(), b"done");
    raw_client.close().await;
    server_small_cap.shutdown().await;

    // 2. Client-side oversize refusal (server cap allows 2048, client cap is 512).
    let server_large_cap = PeerLink::bind_with_blobs(
        SecretKey::generate(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([client_id]),
        Arc::new(NoopPeerHandler),
        Some(Arc::clone(&registry) as Arc<dyn PeerBlobStore>),
        PeerBlobLimits {
            max_archive_bytes: 4096,
            max_log_bytes: 4096,
        },
    )
    .await
    .unwrap();
    let client_strict = PeerLink::bind_with_blobs(
        client_key.clone(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([server_large_cap.endpoint_id()]),
        Arc::new(NoopPeerHandler),
        None,
        PeerBlobLimits {
            max_archive_bytes: 512,
            max_log_bytes: 512,
        },
    )
    .await
    .unwrap();
    let err = client_strict
        .fetch_log_blob(server_large_cap.addr(), "att-big", &big_hash, &dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("exceeds cap"),
        "expected client oversize, got {err}"
    );
    assert!(!dest.exists(), "client oversize must not create dest files");
    server_large_cap.shutdown().await;
    client_strict.shutdown().await;

    // 3. Defense-in-depth server cap check for custom PeerBlobStore returning oversized blob.
    let oversize_store_server = PeerLink::bind_with_blobs(
        SecretKey::generate(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([client_id]),
        Arc::new(NoopPeerHandler),
        Some(Arc::new(TamperedBlobStore {
            path: big_file.clone(),
            declared_size: 2048,
        })),
        PeerBlobLimits {
            max_archive_bytes: 512,
            max_log_bytes: 512,
        },
    )
    .await
    .unwrap();
    let client_over = PeerLink::bind_with_blobs(
        client_key.clone(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([oversize_store_server.endpoint_id()]),
        Arc::new(NoopPeerHandler),
        None,
        PeerBlobLimits::default(),
    )
    .await
    .unwrap();
    let err = client_over
        .fetch_archive(oversize_store_server.addr(), "att-over", &big_hash, &dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("Oversize"), "got {err}");
    oversize_store_server.shutdown().await;
    client_over.shutdown().await;

    // 4. Hash mismatch refusal: server serves tampered bytes, client rejects and cleans temp file.
    let tampered_file = dir.path().join("tampered.bin");
    fs::write(&tampered_file, b"corrupted-payload").unwrap();
    let expected_hash = sha256_bytes(b"original-valid-payload");
    let tampered_server = PeerLink::bind_with_blobs(
        SecretKey::generate(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([client_id]),
        Arc::new(NoopPeerHandler),
        Some(Arc::new(TamperedBlobStore {
            path: tampered_file.clone(),
            declared_size: 17,
        })),
        PeerBlobLimits::default(),
    )
    .await
    .unwrap();
    let client_ok = PeerLink::bind_with_blobs(
        client_key.clone(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([tampered_server.endpoint_id()]),
        Arc::new(NoopPeerHandler),
        None,
        PeerBlobLimits::default(),
    )
    .await
    .unwrap();
    let err = client_ok
        .fetch_archive(tampered_server.addr(), "att-bad", &expected_hash, &dest)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("content hash mismatch"), "got {err}");
    assert_eq!(
        fs::read_dir(&dest).unwrap().count(),
        0,
        "hash mismatch must leave zero unverified files"
    );
    tampered_server.shutdown().await;
    client_ok.shutdown().await;

    // 5. Truncated stream refusal: server declares 100 bytes but file only has 17 bytes -> resets stream.
    let trunc_server = PeerLink::bind_with_blobs(
        SecretKey::generate(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([client_id]),
        Arc::new(NoopPeerHandler),
        Some(Arc::new(TamperedBlobStore {
            path: tampered_file,
            declared_size: 100,
        })),
        PeerBlobLimits::default(),
    )
    .await
    .unwrap();
    let client_trunc = PeerLink::bind_with_blobs(
        client_key,
        IrohRelayConfig::Disabled,
        BTreeSet::from([trunc_server.endpoint_id()]),
        Arc::new(NoopPeerHandler),
        None,
        PeerBlobLimits::default(),
    )
    .await
    .unwrap();
    assert!(client_trunc
        .fetch_archive(trunc_server.addr(), "att-trunc", &expected_hash, &dest)
        .await
        .is_err());
    assert_eq!(
        fs::read_dir(&dest).unwrap().count(),
        0,
        "truncated transfer must leave zero partial files"
    );

    // 6. Digest format validation & unallowlisted peer / empty attempt_id rejection before dial.
    assert!(parse_sha256_digest("md5:abc").is_err());
    assert!(parse_sha256_digest("sha256:short").is_err());
    assert!(parse_sha256_digest(&format!("sha256:{}", "A".repeat(64))).is_err());
    assert!(client_trunc
        .fetch_archive(trunc_server.addr(), "", &expected_hash, &dest)
        .await
        .is_err());
    assert!(client_trunc
        .fetch_archive(
            SecretKey::generate().public(),
            "att-x",
            &expected_hash,
            &dest
        )
        .await
        .is_err());

    trunc_server.shutdown().await;
    client_trunc.shutdown().await;
    client_small_cap.shutdown().await;
}

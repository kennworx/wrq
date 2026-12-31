struct DefaultPeerHandler;

impl PeerHandler for DefaultPeerHandler {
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

struct FailingPeerHandler;

impl PeerHandler for FailingPeerHandler {
    fn policy(&self, _caller: EndpointId) -> Result<PolicySummary> {
        bail!("secret policy path")
    }
    fn queue_sync(&self, _caller: EndpointId, _push: QueueSyncPush) -> Result<QueueSyncAck> {
        bail!("secret sync path")
    }
    fn claim(&self, _caller: EndpointId, _req: ClaimRequest) -> Result<ClaimReply> {
        bail!("secret claim path")
    }
    fn offer(
        &self,
        _caller: EndpointId,
        _offer: Offer,
    ) -> Result<std::result::Result<Accepted, RefusalDetail>> {
        bail!("secret offer path")
    }
    fn renew(
        &self,
        _caller: EndpointId,
        _renew: Renew,
    ) -> Result<std::result::Result<Grant, RefusalDetail>> {
        bail!("secret renew path")
    }
    fn status(
        &self,
        _caller: EndpointId,
        _attempt: Attempt,
    ) -> Result<std::result::Result<PeerStatus, RefusalDetail>> {
        bail!("secret status path")
    }
    fn cancel(
        &self,
        _caller: EndpointId,
        _attempt: Attempt,
    ) -> Result<std::result::Result<PeerStatus, RefusalDetail>> {
        bail!("secret cancel path")
    }
    fn complete(&self, _caller: EndpointId, _req: CompleteRequest) -> Result<CompleteReply> {
        bail!("secret complete path")
    }
}

struct LiveExecutorPeerHandler {
    executor: Arc<Mutex<PeerExecutorState>>,
    now_ms: u64,
}

impl PeerHandler for LiveExecutorPeerHandler {
    fn policy(&self, _caller: EndpointId) -> Result<PolicySummary> {
        DefaultPeerHandler.policy(_caller)
    }
    fn queue_sync(&self, caller: EndpointId, push: QueueSyncPush) -> Result<QueueSyncAck> {
        DefaultPeerHandler.queue_sync(caller, push)
    }
    fn claim(&self, _caller: EndpointId, req: ClaimRequest) -> Result<ClaimReply> {
        if req.entry_id == "e1" {
            Ok(ClaimReply {
                granted: true,
                claim_id: Some("claim-live-1".into()),
                refusal: None,
            })
        } else {
            Ok(ClaimReply {
                granted: false,
                claim_id: None,
                refusal: Some(ClaimRefusalReason::Taken),
            })
        }
    }
    fn offer(
        &self,
        caller: EndpointId,
        offer: Offer,
    ) -> Result<std::result::Result<Accepted, RefusalDetail>> {
        Ok(self
            .executor
            .lock()
            .unwrap()
            .handle_offer(caller, &offer, self.now_ms))
    }
    fn renew(
        &self,
        caller: EndpointId,
        renew: Renew,
    ) -> Result<std::result::Result<Grant, RefusalDetail>> {
        Ok(self
            .executor
            .lock()
            .unwrap()
            .handle_renew(caller, &renew, self.now_ms))
    }
    fn status(
        &self,
        caller: EndpointId,
        attempt: Attempt,
    ) -> Result<std::result::Result<PeerStatus, RefusalDetail>> {
        Ok(self
            .executor
            .lock()
            .unwrap()
            .handle_status(caller, &attempt, self.now_ms))
    }
    fn cancel(
        &self,
        caller: EndpointId,
        attempt: Attempt,
    ) -> Result<std::result::Result<PeerStatus, RefusalDetail>> {
        Ok(self
            .executor
            .lock()
            .unwrap()
            .handle_cancel(caller, &attempt, self.now_ms))
    }
    fn complete(&self, _caller: EndpointId, _req: CompleteRequest) -> Result<CompleteReply> {
        Ok(CompleteReply {
            status: CompleteStatus::Accepted,
        })
    }
}

// r[verify cluster.peer-steal]
#[tokio::test]
async fn peer_link_round_trips_self_sufficient_archive_status_endpoint_and_sanitized_failures() {
    let dir = TempDir::new().unwrap();
    let owner_key = SecretKey::generate();
    let exec_key = SecretKey::generate();
    let owner_id = owner_key.public();
    let exec_id = exec_key.public();

    // Exercise default PeerHandler trait methods directly.
    let def = DefaultPeerHandler;
    let dummy_att = Attempt {
        attempt_id: "a".into(),
        lease_id: "l".into(),
    };
    let dummy_hash = sha256_bytes(b"x");
    assert!(
        !def.claim(
            owner_id,
            ClaimRequest {
                entry_id: "e".into(),
                placeholder_id: "p".into()
            }
        )
        .unwrap()
        .granted
    );
    assert!(def
        .offer(
            owner_id,
            sample_offer(None, "a", "l", 1, 60_000, &dummy_hash)
        )
        .unwrap()
        .is_err());
    assert!(def
        .renew(
            owner_id,
            Renew {
                attempt: dummy_att.clone(),
                grant: Grant {
                    sequence: 1,
                    expires_at: wrq_core::UnixMillis::from_millis(60_000)
                        .to_utc_text()
                        .unwrap()
                }
            }
        )
        .unwrap()
        .is_err());
    assert!(def.status(owner_id, dummy_att.clone()).unwrap().is_err());
    assert!(def.cancel(owner_id, dummy_att.clone()).unwrap().is_err());
    assert_eq!(
        def.complete(
            owner_id,
            CompleteRequest {
                attempt: dummy_att.clone(),
                grant: Grant {
                    sequence: 1,
                    expires_at: wrq_core::UnixMillis::from_millis(60_000)
                        .to_utc_text()
                        .unwrap()
                },
                outcome: PeerOutcome::Passed,
                exit_code: Some(0),
                log_blob_hash: None,
                log_blob_bytes: None,
            }
        )
        .unwrap()
        .status,
        CompleteStatus::Rejected
    );

    // End-to-end loopback iroh steal + self-sufficient tar.gz archive unpack + log blob return.
    let owner_exec_state = Arc::new(Mutex::new(PeerExecutorState::new(owner_id.to_string())));
    let exec_state = Arc::new(Mutex::new(PeerExecutorState::new(exec_id.to_string())));
    let owner_blobs = Arc::new(PeerBlobRegistry::new());
    owner_blobs.set_clock_ms(Some(10_000));
    let exec_blobs = Arc::new(PeerBlobRegistry::new());

    let owner_link = PeerLink::bind_with_blobs(
        owner_key,
        IrohRelayConfig::Disabled,
        BTreeSet::from([exec_id]),
        Arc::new(LiveExecutorPeerHandler {
            executor: Arc::clone(&owner_exec_state),
            now_ms: 10_000,
        }),
        Some(Arc::clone(&owner_blobs) as Arc<dyn PeerBlobStore>),
        PeerBlobLimits::default(),
    )
    .await
    .unwrap();
    let exec_link = PeerLink::bind_with_blobs(
        exec_key,
        IrohRelayConfig::Disabled,
        BTreeSet::from([owner_id]),
        Arc::new(LiveExecutorPeerHandler {
            executor: Arc::clone(&exec_state),
            now_ms: 10_000,
        }),
        Some(Arc::clone(&exec_blobs) as Arc<dyn PeerBlobStore>),
        PeerBlobLimits::default(),
    )
    .await
    .unwrap();

    let mut pool = local_pool_4cpu();
    let cfg = StealConfig::default();
    let view = PeerQueueView {
        peer_id: owner_id.to_string(),
        peer_name: "owner".into(),
        stale: false,
        last_fresh_ms: 10_000,
        entries: vec![entry(
            "e1",
            "https://github.com/martynovs/wrq",
            2,
            2048,
            600,
        )],
    };
    let cand =
        select_steal_candidate(&pool, &[view], &cfg, &exec_state.lock().unwrap(), 0).unwrap();
    exec_state
        .lock()
        .unwrap()
        .reserve_placeholder(&mut pool, &cfg, &cand, "ph-live")
        .unwrap();

    let claim_reply = exec_link
        .call_claim(
            owner_link.addr(),
            ClaimRequest {
                entry_id: "e1".into(),
                placeholder_id: "ph-live".into(),
            },
        )
        .await
        .unwrap();
    assert!(claim_reply.granted);
    let claim_id = claim_reply.claim_id.unwrap();
    exec_state
        .lock()
        .unwrap()
        .mark_claimed("ph-live", &claim_id, 10_000)
        .unwrap();

    let tar_gz = build_self_sufficient_tar_gz();
    let archive_path = dir.path().join("job.tar.gz");
    fs::write(&archive_path, &tar_gz).unwrap();
    let archive_hash = sha256_bytes(&tar_gz);
    owner_blobs
        .authorize_archive(exec_id, "att-live", &archive_hash, archive_path, 60_000)
        .unwrap();

    let offer = sample_offer(
        Some(&claim_id),
        "att-live",
        "lease-1",
        1,
        60_000,
        &archive_hash,
    );
    let accepted = owner_link
        .call_offer(exec_link.addr(), offer.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(accepted.grant.sequence, 1);

    exec_state
        .lock()
        .unwrap()
        .begin_fetching(owner_id, &offer.attempt, 11_000)
        .unwrap();
    let fetched = exec_link
        .fetch_archive(
            owner_link.addr(),
            "att-live",
            &archive_hash,
            &dir.path().join("dl"),
        )
        .await
        .unwrap();
    let unpacked_tree = PeerExecutorState::unpack_verified_archive(
        &dir.path().join("exec-root"),
        &fetched,
        ArchiveLimits::default(),
    )
    .unwrap();
    assert!(unpacked_tree.join("docker-compose.yml").is_file());
    assert!(unpacked_tree.join("Dockerfile").is_file());

    exec_state
        .lock()
        .unwrap()
        .begin_running(owner_id, &offer.attempt, 12_000)
        .unwrap();

    // Verify GET /api/v1/status exposes active steal_placeholders on both snapshot and HTTP server.
    let store = SqliteStore::open(&dir.path().join("coord.sqlite")).unwrap();
    let mut coord =
        Manager::open_pool(store, dir.path().join("coord"), local_pool_4cpu(), 30_000).unwrap();
    coord.state.peer_executor = exec_state.lock().unwrap().clone();
    let snaps = crate::http::ListSnapshots::shared("local-1");
    crate::http::publish_list_snapshot(&snaps, &mut coord);
    let snap = snaps.lock().unwrap().snapshot.load_full().unwrap();
    assert_eq!(snap.steal_placeholders.len(), 1);
    assert_eq!(snap.steal_placeholders[0].stage, "running");
    let mut http =
        crate::http::HttpServer::bind("127.0.0.1:0", &dir.path().join("coord"), "local-1").unwrap();
    http.poll(&mut coord).unwrap();
    let status_url = format!("http://{}/api/v1/status", http.address());
    let raw = ureq::get(&status_url)
        .call()
        .unwrap()
        .into_string()
        .unwrap();
    let status_body: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(status_body["steal_placeholders"][0]["stage"], "running");
    assert_eq!(status_body["steal_placeholders"][0]["peer_name"], "owner");
    drop(http);

    let renewed = owner_link
        .call_renew(
            exec_link.addr(),
            Renew {
                attempt: offer.attempt.clone(),
                grant: Grant {
                    sequence: 2,
                    expires_at: wrq_core::UnixMillis::from_millis(65_000)
                        .to_utc_text()
                        .unwrap(),
                },
            },
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(renewed.sequence, 2);

    let st = owner_link
        .call_status(exec_link.addr(), offer.attempt.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(st.state, PeerState::Running);

    let log_path = dir.path().join("final.log");
    fs::write(&log_path, b"all tests passed\n").unwrap();
    let comp = exec_state
        .lock()
        .unwrap()
        .finish_and_retain(
            &mut pool,
            &exec_blobs,
            owner_id,
            &offer.attempt,
            PeerOutcome::Passed,
            Some(0),
            Some(&log_path),
            15_000,
        )
        .unwrap();
    let log_hash = comp.log_blob_hash.clone().unwrap();
    let owner_log = owner_link
        .fetch_log_blob(
            exec_link.addr(),
            "att-live",
            &log_hash,
            &dir.path().join("logs"),
        )
        .await
        .unwrap();
    assert_eq!(fs::read(&owner_log.path).unwrap(), b"all tests passed\n");

    let comp_reply = exec_link
        .call_complete(owner_link.addr(), comp.clone())
        .await
        .unwrap();
    assert_eq!(comp_reply.status, CompleteStatus::Accepted);

    let cancel_after = owner_link
        .call_cancel(exec_link.addr(), offer.attempt.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancel_after.state, PeerState::Finished);
    assert_eq!(cancel_after.outcome, Some(PeerOutcome::Passed));

    // Verify PEER_CALL_FAILED sanitization across all 6 new RPCs on handler errors.
    let c2_key = SecretKey::generate();
    let f2_key = SecretKey::generate();
    let fail_srv = PeerLink::bind(
        f2_key.clone(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([c2_key.public()]),
        Arc::new(FailingPeerHandler),
    )
    .await
    .unwrap();
    let fail_cli = PeerLink::bind(
        c2_key,
        IrohRelayConfig::Disabled,
        BTreeSet::from([f2_key.public()]),
        Arc::new(DefaultPeerHandler),
    )
    .await
    .unwrap();
    for err in [
        fail_cli
            .call_claim(
                fail_srv.addr(),
                ClaimRequest {
                    entry_id: "e1".into(),
                    placeholder_id: "p1".into(),
                },
            )
            .await
            .unwrap_err()
            .to_string(),
        fail_cli
            .call_offer(fail_srv.addr(), offer.clone())
            .await
            .unwrap_err()
            .to_string(),
        fail_cli
            .call_renew(
                fail_srv.addr(),
                Renew {
                    attempt: offer.attempt.clone(),
                    grant: offer.grant.clone(),
                },
            )
            .await
            .unwrap_err()
            .to_string(),
        fail_cli
            .call_status(fail_srv.addr(), offer.attempt.clone())
            .await
            .unwrap_err()
            .to_string(),
        fail_cli
            .call_cancel(fail_srv.addr(), offer.attempt.clone())
            .await
            .unwrap_err()
            .to_string(),
        fail_cli
            .call_complete(fail_srv.addr(), comp)
            .await
            .unwrap_err()
            .to_string(),
    ] {
        assert_eq!(err, PEER_CALL_FAILED);
    }

    fail_srv.shutdown().await;
    fail_cli.shutdown().await;
    owner_link.shutdown().await;
    exec_link.shutdown().await;
}

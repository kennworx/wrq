// r[verify cluster.peer-offer]
// r[verify cluster.peer-expiry]
// r[verify cluster.peer-decision]
#[test]
fn executor_intake_enforces_all_contract_transitions_fencing_and_restart_log_reauth() {
    let dir = TempDir::new().unwrap();
    let mut pool = local_pool_4cpu();
    let cfg = StealConfig::default();
    let owner = SecretKey::generate().public();
    let archive_hash = sha256_bytes(b"self-sufficient-compose-archive");
    let view = PeerQueueView {
        peer_id: owner.to_string(),
        peer_name: "friend".into(),
        stale: false,
        last_fresh_ms: 1000,
        entries: vec![entry(
            "e1",
            "https://github.com/martynovs/wrq",
            2,
            2048,
            600,
        )],
    };
    let mut exec = PeerExecutorState::new("local-mgr");
    let cand = select_steal_candidate(&pool, &[view], &cfg, &exec, 0).unwrap();

    // 1. Unsolicited Offer without claim_id or unknown claim_id refused (no decision_grant).
    let unsolicited = sample_offer(None, "att-0", "l0", 1, 50_000, &archive_hash);
    assert_eq!(
        exec.handle_offer(owner, &unsolicited, 10_000)
            .unwrap_err()
            .decision_grant,
        None
    );
    let wrong_claim = sample_offer(Some("nope"), "att-0b", "l0", 1, 50_000, &archive_hash);
    assert_eq!(
        exec.handle_offer(owner, &wrong_claim, 10_000)
            .unwrap_err()
            .reason,
        PeerReason::Policy
    );

    // 2. Reserve + Claim; StaleLease on initial Offer must NOT store DefinitiveRefusal / decision_grant.
    let _ = exec
        .reserve_placeholder(&mut pool, &cfg, &cand, "ph-1")
        .unwrap();
    exec.mark_claimed("ph-1", "claim-1", 10_000).unwrap();
    let too_far = sample_offer(
        Some("claim-1"),
        "att-far",
        "l-far",
        1,
        80_000,
        &archive_hash,
    );
    let stale_err = exec.handle_offer(owner, &too_far, 10_000).unwrap_err();
    assert_eq!(stale_err.reason, PeerReason::StaleLease);
    assert!(stale_err.decision_grant.is_none());
    assert!(exec.refusals.is_empty());

    // 3. Unsupported kind & Policy violation store DefinitiveRefusal with decision_grant.
    let mut bad_kind = sample_offer(
        Some("claim-1"),
        "att-tla",
        "l-tla",
        1,
        50_000,
        &archive_hash,
    );
    bad_kind.kind = PeerKind::Tla;
    let mut malformed = bad_kind.clone();
    malformed.grant.expires_at = "not a timestamp".into();
    let refusal = exec.handle_offer(owner, &malformed, 10_000).unwrap_err();
    assert_eq!(refusal.reason, PeerReason::StaleLease);
    assert!(refusal.decision_grant.is_none());
    assert!(exec.refusals.is_empty());

    assert_eq!(
        exec.handle_offer(owner, &bad_kind, 10_000)
            .unwrap_err()
            .reason,
        PeerReason::Unsupported
    );

    let mut bad_offer = sample_offer(
        Some("claim-1"),
        "att-bad",
        "l-bad",
        1,
        50_000,
        &archive_hash,
    );
    bad_offer.source.privileged = true;
    let refusal = exec.handle_offer(owner, &bad_offer, 10_000).unwrap_err();
    assert_eq!(refusal.reason, PeerReason::Policy);
    assert_eq!(refusal.decision_grant.as_ref().unwrap().sequence, 1);
    // Replay with newer grant returns original decision_grant; mutated facts return Conflict.
    let mut bad_replay = bad_offer.clone();
    bad_replay.grant = Grant {
        sequence: 2,
        expires_at: wrq_core::UnixMillis::from_millis(60_000)
            .to_utc_text()
            .unwrap(),
    };
    assert_eq!(
        exec.handle_offer(owner, &bad_replay, 15_000)
            .unwrap_err()
            .decision_grant
            .unwrap()
            .sequence,
        1
    );
    let mut bad_mutated = bad_offer;
    bad_mutated.cpus = 4;
    assert_eq!(
        exec.handle_offer(owner, &bad_mutated, 15_000)
            .unwrap_err()
            .reason,
        PeerReason::Conflict
    );

    // 4. Valid Offer accepted; stage ordering enforced (cannot begin_running before begin_fetching).
    let offer = sample_offer(Some("claim-1"), "att-1", "l1", 1, 60_000, &archive_hash);
    let accepted = exec.handle_offer(owner, &offer, 10_000).unwrap();
    assert!(!accepted.host_id.contains("local-1"));
    assert!(exec.begin_running(owner, &offer.attempt, 11_000).is_err());
    assert!(!exec.release_unaccepted(&mut pool, "ph-1"));

    // Idempotent repeat, conflict repeat, unknown renew/status/cancel.
    assert_eq!(exec.handle_offer(owner, &offer, 12_000).unwrap(), accepted);
    let mut conflict = offer.clone();
    conflict.cpus = 4;
    assert_eq!(
        exec.handle_offer(owner, &conflict, 12_000)
            .unwrap_err()
            .reason,
        PeerReason::Conflict
    );
    let unknown = Attempt {
        attempt_id: "nope".into(),
        lease_id: "nope".into(),
    };
    assert_eq!(
        exec.handle_renew(
            owner,
            &Renew {
                attempt: unknown.clone(),
                grant: offer.grant.clone()
            },
            12_000
        )
        .unwrap_err()
        .reason,
        PeerReason::UnknownAttempt
    );
    assert_eq!(
        exec.handle_status(owner, &unknown, 12_000)
            .unwrap_err()
            .reason,
        PeerReason::UnknownAttempt
    );
    assert_eq!(
        exec.handle_cancel(owner, &unknown, 12_000)
            .unwrap_err()
            .reason,
        PeerReason::UnknownAttempt
    );

    // Fetching -> Running -> Renew (idempotent + valid + conflict) -> Finish within 5 s bound.
    exec.begin_fetching(owner, &offer.attempt, 12_000).unwrap();
    assert!(exec.begin_fetching(owner, &offer.attempt, 12_500).is_err());
    exec.begin_running(owner, &offer.attempt, 13_000).unwrap();
    assert_eq!(
        exec.handle_renew(
            owner,
            &Renew {
                attempt: offer.attempt.clone(),
                grant: offer.grant.clone(),
            },
            14_000
        )
        .unwrap(),
        offer.grant
    );
    let renewed = exec
        .handle_renew(
            owner,
            &Renew {
                attempt: offer.attempt.clone(),
                grant: Grant {
                    sequence: 2,
                    expires_at: wrq_core::UnixMillis::from_millis(75_000)
                        .to_utc_text()
                        .unwrap(),
                },
            },
            20_000,
        )
        .unwrap();
    assert_eq!(renewed.sequence, 2);
    // Renewal exceeding 60 s horizon returns Conflict.
    assert_eq!(
        exec.handle_renew(
            owner,
            &Renew {
                attempt: offer.attempt.clone(),
                grant: Grant {
                    sequence: 3,
                    expires_at: wrq_core::UnixMillis::from_millis(95_000)
                        .to_utc_text()
                        .unwrap(),
                },
            },
            20_000,
        )
        .unwrap_err()
        .reason,
        PeerReason::Conflict
    );
    // 5 s bound enforced on finish_and_retain: at 70_000 (75_000 - 5_000) refused!
    let log_path = dir.path().join("att-1.log");
    fs::write(&log_path, b"container job passed\n").unwrap();
    let blob_reg = PeerBlobRegistry::new();
    assert!(exec
        .finish_and_retain(
            &mut pool,
            &blob_reg,
            owner,
            &offer.attempt,
            PeerOutcome::Passed,
            Some(0),
            Some(&log_path),
            70_000,
        )
        .is_err());

    let comp_req = exec
        .finish_and_retain(
            &mut pool,
            &blob_reg,
            owner,
            &offer.attempt,
            PeerOutcome::Passed,
            Some(0),
            Some(&log_path),
            30_000,
        )
        .unwrap();
    assert_eq!(exec.active_steal_cpus(), 0);
    assert_eq!(exec.pending_completions_for(owner).len(), 1);
    assert_eq!(
        exec.handle_cancel(owner, &offer.attempt, 31_000)
            .unwrap()
            .state,
        PeerState::Finished
    );
    assert_eq!(
        exec.handle_renew(
            owner,
            &Renew {
                attempt: offer.attempt.clone(),
                grant: Grant {
                    sequence: 3,
                    expires_at: wrq_core::UnixMillis::from_millis(85_000)
                        .to_utc_text()
                        .unwrap(),
                },
            },
            31_000,
        )
        .unwrap_err()
        .reason,
        PeerReason::Terminal
    );

    // Restart recovery re-authorizes retained log blobs on a fresh PeerBlobRegistry!
    let saved = serde_json::to_vec(&exec).unwrap();
    let mut restored: PeerExecutorState = serde_json::from_slice(&saved).unwrap();
    let fresh_blobs = PeerBlobRegistry::new();
    let _ = restored.recover_after_restart(&mut pool, Some(&fresh_blobs));
    assert!(fresh_blobs
        .open_authorized_blob(
            owner,
            &crate::peer_blob::PeerBlobRequest {
                kind: crate::peer_blob::PeerBlobKind::JobLog,
                attempt_id: "att-1".into(),
                content_hash: comp_req.log_blob_hash.unwrap(),
            },
            PeerBlobLimits::default(),
        )
        .is_ok());
    assert!(restored.acknowledge_completion(
        &fresh_blobs,
        owner,
        "att-1",
        &CompleteReply {
            status: CompleteStatus::Accepted,
        },
    ));

    // 5. Cancel + lease expiry (5 s bound) + confirm_stop_and_release path.
    let cand2 = select_steal_candidate(
        &pool,
        &[PeerQueueView {
            peer_id: owner.to_string(),
            peer_name: "friend".into(),
            stale: false,
            last_fresh_ms: 1000,
            entries: vec![entry(
                "e2",
                "https://github.com/martynovs/wrq",
                2,
                2048,
                600,
            )],
        }],
        &cfg,
        &restored,
        0,
    )
    .unwrap();
    restored
        .reserve_placeholder(&mut pool, &cfg, &cand2, "ph-exp")
        .unwrap();
    restored.mark_claimed("ph-exp", "claim-2", 10_000).unwrap();
    let offer2 = sample_offer(Some("claim-2"), "att-2", "l2", 1, 50_000, &archive_hash);
    restored.handle_offer(owner, &offer2, 10_000).unwrap();
    assert_eq!(
        restored
            .handle_cancel(owner, &offer2.attempt, 20_000)
            .unwrap()
            .state,
        PeerState::Cancelling
    );
    // At 45_000 (50_000 - 5_000), lease expires -> Lost, and confirm_stop_and_release frees CPUs.
    assert_eq!(
        restored
            .handle_status(owner, &offer2.attempt, 45_000)
            .unwrap()
            .state,
        PeerState::Lost
    );
    assert_eq!(
        restored
            .handle_renew(
                owner,
                &Renew {
                    attempt: offer2.attempt.clone(),
                    grant: Grant {
                        sequence: 2,
                        expires_at: wrq_core::UnixMillis::from_millis(80_000)
                            .to_utc_text()
                            .unwrap()
                    }
                },
                45_000
            )
            .unwrap_err()
            .reason,
        PeerReason::StaleLease
    );
    assert!(restored.confirm_stop_and_release(&mut pool, owner, &offer2.attempt));
    assert!(!restored.confirm_stop_and_release(&mut pool, owner, &unknown));
    assert_eq!(restored.active_steal_cpus(), 0);
}

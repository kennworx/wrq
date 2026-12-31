fn restore_owner(owner: &PeerOwnerState, expiry_ms: u64) -> PeerOwnerState {
    let fields = crate::db_records::to_value(owner).unwrap();
    let phase = &fields["jobs"]["j1"]["phase"];
    assert_eq!(phase["offer"]["grant"]["expires_at_ms"], expiry_ms);
    assert_eq!(phase["issued_grants"][0]["expires_at_ms"], expiry_ms);
    let restored: PeerOwnerState = crate::db_records::from_value(fields).unwrap();
    assert_eq!(&restored, owner);
    restored
}

#[test]
fn invalid_peer_records_cannot_restore_an_unusable_lease() {
    use crate::db_records::{from_value, to_value};
    use serde_json::json;
    use wrq_api::peer::types::Grant;

    let error = from_value::<PeerOwnerState>(json!({"jobs": false})).unwrap_err();
    assert!(error.to_string().contains("a map of database records"));

    let fields = json!({"sequence": 1, "expires_at_ms": u64::MAX});
    let error = from_value::<Grant>(fields).unwrap_err();
    assert!(error.to_string().contains("peer grant expiry outside UTC text range"));

    let grant = Grant {
        sequence: 1,
        expires_at: "1970-01-01T00:01:10.0009Z".into(),
    };
    let error = to_value(&grant).unwrap_err();
    assert!(error.to_string().contains("invalid peer grant expiry"));
}

// r[verify cluster.peer-steal]
// r[verify cluster.peer-renewal]
// r[verify cluster.peer-decision]
// r[verify cluster.peer-take-back]
// r[verify cluster.peer-failures]
// r[verify cluster.peer-completion]
#[test]
fn double_claim_fencing_renewals_timeout_failure_cap_and_healthy_peer_resteal() {
    let dir = TempDir::new().unwrap();
    let archive_path = dir.path().join("job.tar.gz");
    fs::write(&archive_path, b"tar-gz-bytes").unwrap();
    let archive_hash = sha256_bytes(b"tar-gz-bytes");

    let peer_a = SecretKey::generate().public();
    let peer_b = SecretKey::generate().public();
    let mut publisher = PeerQueuePublisher::new(PeerQueueSyncConfig::default());
    let blobs = PeerBlobRegistry::new();
    let mut owner = PeerOwnerState::new();
    let meta = vec![claimable("j1", archive_path, archive_hash)];

    // Unknown entry_id returns Expired.
    let (unk, off) = owner
        .handle_claim(
            &publisher,
            &blobs,
            peer_a,
            &ClaimRequest {
                entry_id: "missing".into(),
                placeholder_id: "ph-0".into(),
            },
            &meta,
            10_000,
        )
        .unwrap();
    assert!(!unk.granted);
    assert_eq!(unk.refusal, Some(ClaimRefusalReason::Expired));
    assert!(off.is_none());

    // 1. Double-claim race: peer_a wins; peer_b gets Taken.
    let (reply_a, offer_a) = owner
        .handle_claim(
            &publisher,
            &blobs,
            peer_a,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_a, "j1"),
                placeholder_id: "ph-a".into(),
            },
            &meta,
            10_000,
        )
        .unwrap();
    assert!(reply_a.granted);
    let offer_a = offer_a.unwrap();
    assert_eq!(
        offer_a.grant.expires_at,
        wrq_core::UnixMillis::from_millis(70_000)
            .to_utc_text()
            .unwrap()
    );
    assert!(owner.is_peer_working("j1"));
    let OwnerJobSyncPhase::Offered(active) = &owner.jobs["j1"].phase else {
        panic!("expected a durable offered attempt");
    };
    assert_eq!(active.last_issued_deadline_ms.as_millis(), 70_000);
    assert_eq!(active.next_renew_ms.as_millis(), 25_000);
    owner = restore_owner(&owner, 70_000);

    let (reply_b, offer_b) = owner
        .handle_claim(
            &publisher,
            &blobs,
            peer_b,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_b, "j1"),
                placeholder_id: "ph-b".into(),
            },
            &meta,
            10_001,
        )
        .unwrap();
    assert!(!reply_b.granted);
    assert_eq!(reply_b.refusal, Some(ClaimRefusalReason::Taken));
    assert!(offer_b.is_none());

    // 2. deadline - 5 s fencing: acceptance at 65_000 (70_000 - 5_000) is ignored!
    assert!(!owner.apply_offer_reply(
        &blobs,
        "j1",
        &Ok(Accepted {
            host_id: "h1".into(),
            grant: offer_a.grant.clone(),
        }),
        65_000,
    ));
    assert!(matches!(
        owner.jobs["j1"].phase,
        OwnerJobSyncPhase::Offered(_)
    ));

    // Non-definitive refusal (decision_grant = None) does not settle the offer.
    assert!(!owner.apply_offer_reply(
        &blobs,
        "j1",
        &Err(RefusalDetail {
            reason: PeerReason::Conflict,
            decision_grant: None,
        }),
        15_000,
    ));

    // Definitive refusal with valid decision_grant before deadline - 5 s returns to Queued
    // without incrementing peer_a's failure count!
    assert!(owner.apply_offer_reply(
        &blobs,
        "j1",
        &Err(RefusalDetail {
            reason: PeerReason::Policy,
            decision_grant: Some(offer_a.grant.clone()),
        }),
        15_000,
    ));
    assert_eq!(owner.jobs["j1"].phase, OwnerJobSyncPhase::Queued);
    assert!(publisher.peer_can_steal_job("j1", peer_a));

    // 3. Re-claim by peer_a, test 15 s ResendOffer renewal, then unconfirmed-offer 90 s timeout.
    let (_, offer_a2) = owner
        .handle_claim(
            &publisher,
            &blobs,
            peer_a,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_a, "j1"),
                placeholder_id: "ph-a2".into(),
            },
            &meta,
            20_000,
        )
        .unwrap();
    let offer_a2 = offer_a2.unwrap();
    assert_eq!(
        offer_a2.grant.expires_at,
        wrq_core::UnixMillis::from_millis(80_000)
            .to_utc_text()
            .unwrap()
    );
    assert!(owner.due_renewals(&blobs, 34_999).unwrap().is_empty());
    let renews = owner.due_renewals(&blobs, 35_000).unwrap();
    assert!(matches!(
        renews.as_slice(),
        [OwnerRenewalAction::ResendOffer { peer_id, .. }] if *peer_id == peer_a
    ));
    // Last issued deadline is now 35_000 + 60_000 = 95_000; 90 s grace expires at 185_000.
    assert!(owner
        .expire_timed_out_steals(&mut publisher, &blobs, 184_999)
        .is_empty());
    assert_eq!(
        owner.expire_timed_out_steals(&mut publisher, &blobs, 185_000),
        vec!["j1".to_owned()]
    );
    assert_eq!(owner.jobs["j1"].phase, OwnerJobSyncPhase::Queued);
    assert!(!publisher.peer_can_steal_job("j1", peer_a));
    assert!(publisher.peer_can_steal_job("j1", peer_b));

    // peer_a is now blocked by max_steal_failures_per_peer (1) -> Policy refusal.
    let (blocked, _) = owner
        .handle_claim(
            &publisher,
            &blobs,
            peer_a,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_a, "j1"),
                placeholder_id: "ph-a3".into(),
            },
            &meta,
            190_000,
        )
        .unwrap();
    assert_eq!(blocked.refusal, Some(ClaimRefusalReason::Policy));

    // Healthy peer_b CAN still steal j1, accept it, receive SendRenew, and complete it!
    let (ok_b, offer_b2) = owner
        .handle_claim(
            &publisher,
            &blobs,
            peer_b,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_b, "j1"),
                placeholder_id: "ph-b2".into(),
            },
            &meta,
            190_000,
        )
        .unwrap();
    assert!(ok_b.granted);
    let offer_b2 = offer_b2.unwrap();
    assert!(owner.apply_offer_reply(
        &blobs,
        "j1",
        &Ok(Accepted {
            host_id: "h-b".into(),
            grant: offer_b2.grant.clone(),
        }),
        191_000,
    ));
    assert!(matches!(
        owner.jobs["j1"].phase,
        OwnerJobSyncPhase::Stolen(_)
    ));
    let renews_b = owner.due_renewals(&blobs, 205_000).unwrap();
    assert!(matches!(
        renews_b.as_slice(),
        [OwnerRenewalAction::SendRenew { peer_id, .. }] if *peer_id == peer_b
    ));
    let OwnerRenewalAction::SendRenew { renew, .. } = &renews_b[0] else {
        panic!("expected SendRenew");
    };
    owner = restore_owner(&owner, 250_000);
    assert!(owner.apply_renew_reply("j1", &Ok(renew.grant.clone())));
    assert!(!owner.apply_renew_reply(
        "j1",
        &Ok(wrq_api::peer::types::Grant {
            sequence: 999,
            expires_at: wrq_core::UnixMillis::from_millis(999_999)
                .to_utc_text()
                .unwrap(),
        })
    ));
    assert!(!owner.apply_renew_reply(
        "j1",
        &Err(RefusalDetail {
            reason: PeerReason::UnknownAttempt,
            decision_grant: None,
        })
    ));
    assert!(!owner.apply_renew_reply("missing", &Ok(renew.grant.clone())));
    assert_eq!(
        owner.cancel_attempt("j1"),
        Some((peer_b, offer_b2.attempt.clone()))
    );
    // Cancel stops further 15 s renewals immediately.
    assert!(owner.due_renewals(&blobs, 225_000).unwrap().is_empty());
    assert!(owner.cancel_attempt("missing").is_none());

    // Late complete from timed-out peer_a while peer_b holds Stolen is Rejected!
    let (late_rej, _) = owner.handle_complete(
        &blobs,
        peer_a,
        &CompleteRequest {
            attempt: offer_a2.attempt,
            grant: offer_a2.grant,
            outcome: PeerOutcome::Passed,
            exit_code: Some(0),
            log_blob_hash: None,
            log_blob_bytes: None,
        },
    );
    assert_eq!(late_rej.status, CompleteStatus::Rejected);

    // Active peer_b pushes complete -> Accepted!
    let (acc_b, settled_id) = owner.handle_complete(
        &blobs,
        peer_b,
        &CompleteRequest {
            attempt: offer_b2.attempt,
            grant: offer_b2.grant,
            outcome: PeerOutcome::Passed,
            exit_code: Some(0),
            log_blob_hash: None,
            log_blob_bytes: None,
        },
    );
    assert_eq!(acc_b.status, CompleteStatus::Accepted);
    assert_eq!(settled_id.as_deref(), Some("j1"));
}

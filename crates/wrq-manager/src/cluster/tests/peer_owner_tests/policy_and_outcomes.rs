#[test]
fn edge_cases_policy_renewals_two_phase_complete_outcomes_and_config_validation() {
    let dir = TempDir::new().unwrap();
    let archive_path = dir.path().join("job.tar.gz");
    fs::write(&archive_path, b"tar-gz-bytes").unwrap();
    let archive_hash = sha256_bytes(b"tar-gz-bytes");
    let peer = SecretKey::generate().public();
    let publisher = PeerQueuePublisher::new(PeerQueueSyncConfig::default());
    let blobs = PeerBlobRegistry::new();
    let mut owner = PeerOwnerState::new();

    // Policy rejections (non-container, wait_secs < peer_after_secs, short timeout <= 5 s)
    // must NOT mutate owner.jobs.
    let mut non_container = claimable("j-tla", archive_path.clone(), archive_hash.clone());
    non_container.candidate.kind = PeerKind::Tla;
    let mut young = claimable("j-young", archive_path.clone(), archive_hash.clone());
    young.candidate.wait_secs = 5;
    let mut short_timeout = claimable("j-short", archive_path.clone(), archive_hash.clone());
    short_timeout.candidate.timeout_secs = 5;
    let policy_meta = vec![non_container, young, short_timeout];
    for id in ["j-tla", "j-young", "j-short"] {
        let (reply, offer) = owner
            .handle_claim(
                &publisher,
                &blobs,
                peer,
                &ClaimRequest {
                    entry_id: opaque_entry_id(peer, id),
                    placeholder_id: "ph".into(),
                },
                &policy_meta,
                10_000,
            )
            .unwrap();
        assert!(!reply.granted);
        assert_eq!(reply.refusal, Some(ClaimRefusalReason::Policy));
        assert!(offer.is_none());
        assert!(!owner.jobs.contains_key(id));
    }

    // mark_started_locally on a fresh job ID.
    owner.mark_started_locally("j-fresh");
    assert_eq!(owner.jobs["j-fresh"].phase, OwnerJobSyncPhase::RunningOwn);
    assert!(!owner.is_peer_working("j-fresh"));
    assert!(!owner.apply_renew_reply(
        "j-fresh",
        &Ok(wrq_api::peer::types::Grant {
            sequence: 1,
            expires_at: wrq_core::UnixMillis::from_millis(1000).to_utc_text().unwrap(),
        })
    ));
    assert!(owner.cancel_attempt("j-fresh").is_none());

    // apply_offer_reply on unknown job, non-Offered job, and late decision_grant.
    let mut short_ok = claimable("j-40s", archive_path, archive_hash);
    short_ok.candidate.timeout_secs = 40;
    let short_meta = vec![short_ok];
    let (_, offer_40) = owner
        .handle_claim(
            &publisher,
            &blobs,
            peer,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer, "j-40s"),
                placeholder_id: "ph-40".into(),
            },
            &short_meta,
            10_000,
        )
        .unwrap();
    let offer_40 = offer_40.unwrap();
    assert_eq!(offer_40.grant.expires_at, wrq_core::UnixMillis::from_millis(50_000).to_utc_text().unwrap());

    // Unconfirmed Offer with timeout <= 60 s still resends Offer with last grant at 15 s cadence.
    let resent = owner.due_renewals(&blobs, 25_000).unwrap();
    assert!(matches!(
        resent.as_slice(),
        [OwnerRenewalAction::ResendOffer { offer, .. }] if offer.grant == offer_40.grant
    ));
    // Once past last_issued_deadline_ms, due_renewals emits nothing.
    assert!(owner.due_renewals(&blobs, 50_000).unwrap().is_empty());

    // Complete while still Offered is rejected.
    let comp_req = CompleteRequest {
        attempt: offer_40.attempt.clone(),
        grant: offer_40.grant.clone(),
        outcome: PeerOutcome::Passed,
        exit_code: Some(0),
        log_blob_hash: None,
        log_blob_bytes: None,
    };
    assert!(owner.match_complete(peer, &comp_req).is_none());

    // Late decision_grant at deadline - 5 s (45_000) is ignored.
    assert!(!owner.apply_offer_reply(
        &blobs,
        "j-40s",
        &Err(RefusalDetail {
            reason: PeerReason::Policy,
            decision_grant: Some(offer_40.grant.clone()),
        }),
        45_000,
    ));
    assert!(!owner.apply_offer_reply(
        &blobs,
        "unknown-job",
        &Ok(Accepted {
            host_id: "h".into(),
            grant: offer_40.grant.clone(),
        }),
        15_000,
    ));
    assert!(!owner.apply_offer_reply(
        &blobs,
        "j-fresh",
        &Ok(Accepted {
            host_id: "h".into(),
            grant: offer_40.grant.clone(),
        }),
        15_000,
    ));

    // Accept j-40s -> Stolen -> due_renewals at cap does not emit SendRenew.
    assert!(owner.apply_offer_reply(
        &blobs,
        "j-40s",
        &Ok(Accepted {
            host_id: "h".into(),
            grant: offer_40.grant.clone(),
        }),
        20_000,
    ));
    assert!(owner.due_renewals(&blobs, 41_000).unwrap().is_empty());

    // Two-phase match_complete + commit_complete + repeat complete on Finished rejected.
    assert_eq!(
        owner.match_complete(peer, &comp_req).as_deref(),
        Some("j-40s")
    );
    let (acc, id) = owner.commit_complete(&blobs, peer, &comp_req);
    assert_eq!(acc.status, CompleteStatus::Accepted);
    assert_eq!(id.as_deref(), Some("j-40s"));
    let (dup, _) = owner.commit_complete(&blobs, peer, &comp_req);
    assert_eq!(dup.status, CompleteStatus::Rejected);

    // settle_stolen_job_on_owner rejects unsafe/unknown job_id without writing files,
    // and maps all 8 PeerOutcome variants accurately.
    let cfg = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let host = PoolHost {
        name: "host1".into(),
        context: "local".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(cfg),
        volumes: BTreeSet::new(),
        available: true,
    };
    let store = SqliteStore::open(&dir.path().join("state2.sqlite")).unwrap();
    let mut coord = Manager::open_pool(
        store,
        dir.path().join("root2"),
        Pool::new(vec![host], 100).unwrap(),
        30_000,
    )
    .unwrap();
    assert!(
        settle_stolen_job_on_owner(&mut coord, "../escape", &comp_req, Some(b"bad"), 1000).is_err()
    );
    assert!(
        settle_stolen_job_on_owner(&mut coord, "no-such-job", &comp_req, Some(b"bad"), 1000)
            .is_err()
    );
    assert!(!dir.path().join("root2/peer-logs").exists());

    let cases = [
        ("o-passed", PeerOutcome::Passed, Some(0), Outcome::Passed),
        ("o-failed", PeerOutcome::Failed, None, Outcome::Failed(1)),
        ("o-oom", PeerOutcome::Oom, None, Outcome::Oom),
        ("o-timeout", PeerOutcome::Timeout, None, Outcome::Timeout),
        (
            "o-cancelled",
            PeerOutcome::Cancelled,
            None,
            Outcome::Cancelled,
        ),
        (
            "o-error",
            PeerOutcome::Error,
            None,
            Outcome::Error("peer execution error".into()),
        ),
        (
            "o-paused",
            PeerOutcome::Paused,
            None,
            Outcome::Paused(wrq_runner::Pause::new(
                wrq_runner::PauseKind::Requested,
                "paused on peer",
            )),
        ),
        (
            "o-unexpected",
            PeerOutcome::Unexpected,
            None,
            Outcome::Unexpected,
        ),
    ];
    for (id, peer_outcome, exit_code, expected) in cases {
        let job: Job = serde_json::from_value(serde_json::json!({
            "id": id,
            "source": Source {
                project: "wrq".into(),
                worktree: "/tmp/wt".into(),
                agent: None,
                branch: None,
                repository: None,
                owner: None,
            },
            "name": "gate",
            "job_file": "",
            "args": [],
            "tree": "/tmp/wt",
            "phase": Phase::Queued,
            "outcome": null,
            "submitted_at":"1970-01-01T00:00:01.000Z",
            "cpu_ids": [],
            "attempt": null,
            "fault": null,
            "host": null,
            "lease_until":"1970-01-01T00:00:00.000Z"
        }))
        .unwrap();
        coord.state.jobs.insert(id.into(), job);
        let req = CompleteRequest {
            attempt: offer_40.attempt.clone(),
            grant: offer_40.grant.clone(),
            outcome: peer_outcome,
            exit_code,
            log_blob_hash: None,
            log_blob_bytes: None,
        };
        settle_stolen_job_on_owner(&mut coord, id, &req, None, 2000).unwrap();
        assert_eq!(coord.state.jobs[id].outcome, Some(expected));
    }

    // Config validation: empty spill_order, zero peer_queue_stale_secs, zero max_steal_failures_per_peer.
    // Also verify atomic accept_peer_complete validates log hash/bytes and persists peer_owner.
    let atomic_job: Job = serde_json::from_value(serde_json::json!({
        "id": "j-atomic",
        "source": Source {
            project: "wrq".into(),
            worktree: "/tmp/wt".into(),
            agent: None,
            branch: None,
            repository: None,
            owner: None,
        },
        "name": "gate",
        "job_file": "",
        "args": [],
        "tree": "/tmp/wt",
        "phase": Phase::Queued,
        "outcome": null,
        "submitted_at":"1970-01-01T00:00:01.000Z",
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until":"1970-01-01T00:00:00.000Z"
    }))
    .unwrap();
    coord.state.jobs.insert("j-atomic".into(), atomic_job);
    let atomic_archive = dir.path().join("atomic.tar.gz");
    fs::write(&atomic_archive, b"atomic-archive").unwrap();
    let atomic_meta = vec![claimable(
        "j-atomic",
        atomic_archive,
        sha256_bytes(b"atomic-archive"),
    )];
    let (_, atomic_offer) = coord
        .state
        .peer_owner
        .handle_claim(
            &publisher,
            &blobs,
            peer,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer, "j-atomic"),
                placeholder_id: "ph-at".into(),
            },
            &atomic_meta,
            10_000,
        )
        .unwrap();
    let atomic_offer = atomic_offer.unwrap();
    assert!(coord.state.peer_owner.apply_offer_reply(
        &blobs,
        "j-atomic",
        &Ok(Accepted {
            host_id: "h".into(),
            grant: atomic_offer.grant.clone(),
        }),
        11_000,
    ));
    let log_payload = b"verified peer log\n";
    let bad_hash_req = CompleteRequest {
        attempt: atomic_offer.attempt.clone(),
        grant: atomic_offer.grant.clone(),
        outcome: PeerOutcome::Passed,
        exit_code: Some(0),
        log_blob_hash: Some(sha256_bytes(b"other")),
        log_blob_bytes: Some(log_payload.len() as u64),
    };
    assert!(accept_peer_complete(
        &mut coord,
        &blobs,
        peer,
        &bad_hash_req,
        Some(log_payload),
        12_000
    )
    .is_err());
    assert!(accept_peer_complete(&mut coord, &blobs, peer, &bad_hash_req, None, 12_000).is_err());
    let bad_len_req = CompleteRequest {
        attempt: atomic_offer.attempt.clone(),
        grant: atomic_offer.grant.clone(),
        outcome: PeerOutcome::Passed,
        exit_code: Some(0),
        log_blob_hash: Some(sha256_bytes(log_payload)),
        log_blob_bytes: Some(999),
    };
    assert!(accept_peer_complete(
        &mut coord,
        &blobs,
        peer,
        &bad_len_req,
        Some(log_payload),
        12_000
    )
    .is_err());
    // Still Stolen after rejected log verification.
    assert!(matches!(
        coord.state.peer_owner.jobs["j-atomic"].phase,
        OwnerJobSyncPhase::Stolen(_)
    ));

    let good_req = CompleteRequest {
        attempt: atomic_offer.attempt,
        grant: atomic_offer.grant,
        outcome: PeerOutcome::Passed,
        exit_code: Some(0),
        log_blob_hash: Some(sha256_bytes(log_payload)),
        log_blob_bytes: Some(log_payload.len() as u64),
    };
    let reply = accept_peer_complete(
        &mut coord,
        &blobs,
        peer,
        &good_req,
        Some(log_payload),
        12_000,
    )
    .unwrap();
    assert_eq!(reply.status, CompleteStatus::Accepted);
    assert!(matches!(
        coord.state.peer_owner.jobs["j-atomic"].phase,
        OwnerJobSyncPhase::Finished { .. }
    ));
    // Repeat complete is Rejected.
    let dup_reply = accept_peer_complete(
        &mut coord,
        &blobs,
        peer,
        &good_req,
        Some(log_payload),
        12_001,
    )
    .unwrap();
    assert_eq!(dup_reply.status, CompleteStatus::Rejected);

    // Reload from SQLite and verify BOTH peer_owner and jobs persisted atomically.
    let reloaded =
        crate::Store::load(&SqliteStore::open(&dir.path().join("state2.sqlite")).unwrap())
            .unwrap()
            .unwrap();
    assert!(matches!(
        reloaded.peer_owner.jobs["j-atomic"].phase,
        OwnerJobSyncPhase::Finished { .. }
    ));
    assert_eq!(reloaded.jobs["j-atomic"].phase, Phase::Ended);

    fs::write(
        dir.path().join("h.toml"),
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let pool_path = dir.path().join("bad-pool.toml");
    for bad_line in [
        "spill_order = []\n",
        "peer_queue_stale_secs = 0\n",
        "max_steal_failures_per_peer = 0\n",
    ] {
        fs::write(
            &pool_path,
            format!(
                "{bad_line}[[hosts]]\nname = \"h1\"\ncontext = \"local\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"h.toml\"\n"
            ),
        )
        .unwrap();
        assert!(
            load_configured_pool(&pool_path).is_err(),
            "expected err for {bad_line}"
        );
    }
}

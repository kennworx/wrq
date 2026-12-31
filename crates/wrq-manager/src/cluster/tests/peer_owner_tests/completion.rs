// r[verify cluster.peer-completion]
#[test]
fn reconnect_complete_accepts_when_queued_rejects_when_started_locally_and_stores_logs() {
    let dir = TempDir::new().unwrap();
    let archive_path = dir.path().join("job.tar.gz");
    fs::write(&archive_path, b"tar-gz-bytes").unwrap();
    let archive_hash = sha256_bytes(b"tar-gz-bytes");

    let peer_a = SecretKey::generate().public();
    let mut publisher = PeerQueuePublisher::new(PeerQueueSyncConfig::default());
    let blobs = PeerBlobRegistry::new();
    let mut owner = PeerOwnerState::new();
    let meta = vec![
        claimable("j-late-ok", archive_path.clone(), archive_hash.clone()),
        claimable("j-late-rej", archive_path, archive_hash),
    ];

    // j-late-ok: stolen by peer_a -> times out -> returns to Queued -> peer_a reconnects and
    // pushes complete while still Queued -> Accepted and stored on owner Manager!
    let (_, offer1) = owner
        .handle_claim(
            &publisher,
            &blobs,
            peer_a,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_a, "j-late-ok"),
                placeholder_id: "ph-1".into(),
            },
            &meta,
            10_000,
        )
        .unwrap();
    let offer1 = offer1.unwrap();
    assert!(owner.apply_offer_reply(
        &blobs,
        "j-late-ok",
        &Ok(Accepted {
            host_id: "h-a".into(),
            grant: offer1.grant.clone(),
        }),
        11_000,
    ));
    assert_eq!(
        owner.expire_timed_out_steals(&mut publisher, &blobs, 160_000),
        vec!["j-late-ok".to_owned()]
    );
    let comp_ok = CompleteRequest {
        attempt: offer1.attempt,
        grant: offer1.grant,
        outcome: PeerOutcome::Failed,
        exit_code: Some(42),
        log_blob_hash: None,
        log_blob_bytes: None,
    };
    let (reply_ok, job_id) = owner.handle_complete(&blobs, peer_a, &comp_ok);
    assert_eq!(reply_ok.status, CompleteStatus::Accepted);
    assert_eq!(job_id.as_deref(), Some("j-late-ok"));

    // Verify settle_stolen_job_on_owner stores full outcome + log blob on owner Manager.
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
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coord = Manager::open_pool(
        store,
        dir.path().join("root"),
        Pool::new(vec![host], 100).unwrap(),
        30_000,
    )
    .unwrap();
    let job: Job = serde_json::from_value(serde_json::json!({
        "id": "j-late-ok",
        "source": Source {
            project: "wrq".into(),
            worktree: "/tmp/wt".into(),
            agent: None,
            branch: Some("main".into()),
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
    coord.state.jobs.insert("j-late-ok".into(), job);
    settle_stolen_job_on_owner(
        &mut coord,
        "j-late-ok",
        &comp_ok,
        Some(b"test failed with exit 42\n"),
        165_000,
    )
    .unwrap();
    assert_eq!(coord.state.jobs["j-late-ok"].phase, Phase::Ended);
    assert_eq!(
        coord.state.jobs["j-late-ok"].outcome,
        Some(Outcome::Failed(42))
    );
    assert_eq!(
        fs::read(dir.path().join("root/peer-logs/j-late-ok.log")).unwrap(),
        b"test failed with exit 42\n"
    );

    // j-late-rej: stolen by peer_a -> times out -> starts locally (RunningOwn) -> late complete Rejected!
    let (_, offer2) = owner
        .handle_claim(
            &publisher,
            &blobs,
            peer_a,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_a, "j-late-rej"),
                placeholder_id: "ph-2".into(),
            },
            &meta,
            10_000,
        )
        .unwrap();
    let offer2 = offer2.unwrap();
    assert_eq!(
        owner.expire_timed_out_steals(&mut publisher, &blobs, 160_000),
        vec!["j-late-rej".to_owned()]
    );
    owner.mark_started_locally("j-late-rej");
    let (claim_after_local, _) = owner
        .handle_claim(
            &publisher,
            &blobs,
            peer_a,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_a, "j-late-rej"),
                placeholder_id: "ph-3".into(),
            },
            &meta,
            165_000,
        )
        .unwrap();
    assert_eq!(claim_after_local.refusal, Some(ClaimRefusalReason::Started));
    let (reply_rej, _) = owner.handle_complete(
        &blobs,
        peer_a,
        &CompleteRequest {
            attempt: offer2.attempt,
            grant: offer2.grant,
            outcome: PeerOutcome::Passed,
            exit_code: Some(0),
            log_blob_hash: None,
            log_blob_bytes: None,
        },
    );
    assert_eq!(reply_rej.status, CompleteStatus::Rejected);
}

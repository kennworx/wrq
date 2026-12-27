//! Gate tests for P5 owner hand-over, stolen-job sync, double-claim races, 15 s renewals,
//! `deadline - 5 s` fencing, 90 s connectivity-loss timeout, per-peer failure cap, reconnect
//! `complete` accept-vs-reject reconciliation, owner-site outcome/log storage, and `spill_order`.

use crate::{
    peer_blob::{sha256_bytes, PeerBlobRegistry},
    peer_owner::{
        accept_peer_complete, settle_stolen_job_on_owner, ClaimableJobMeta, OwnerJobSyncPhase,
        OwnerRenewalAction, PeerOwnerState,
    },
    peer_queue_sync::{
        opaque_entry_id, OwnerQueueCandidate, PeerQueuePublisher, PeerQueueSyncConfig,
    },
    pool_config::{load_configured_pool, ElasticGroupConfig, SpillDestination},
    Coordinator, Job, Source, SqliteStore,
};
use iroh_base::SecretKey;
use std::{collections::BTreeSet, fs, path::PathBuf};
use tempfile::TempDir;
use wrq_api::peer::types::{
    Accepted, ClaimRefusalReason, ClaimRequest, CompleteRequest, CompleteStatus, Kind as PeerKind,
    Outcome as PeerOutcome, Reason as PeerReason, RefusalDetail,
};
use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger, Pool, PoolHost, PoolJob};
use wrq_runner::{Outcome, Phase};

fn claimable(job_id: &str, archive_path: PathBuf, archive_hash: String) -> ClaimableJobMeta {
    ClaimableJobMeta {
        candidate: OwnerQueueCandidate {
            job_id: job_id.into(),
            project: "https://github.com/martynovs/wrq".into(),
            job_name: "gate".into(),
            branch: Some("main".into()),
            kind: PeerKind::Container,
            platform: "linux/amd64".into(),
            cpus: 2,
            memory_mib: 2048,
            timeout_secs: 600,
            wait_secs: 40,
            is_forge: false,
            privileged: false,
            requires_host_local: false,
            pinned: false,
            held: false,
        },
        archive_hash,
        archive_path,
        project_selector: "sel-p".into(),
        job_selector: "sel-j".into(),
    }
}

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
    assert_eq!(offer_a.grant.expires_at_ms, 70_000);
    assert!(owner.is_peer_working("j1"));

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
    assert_eq!(offer_a2.grant.expires_at_ms, 80_000);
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
    assert!(owner.apply_renew_reply("j1", &Ok(renew.grant.clone())));
    assert!(!owner.apply_renew_reply(
        "j1",
        &Ok(wrq_api::peer::types::Grant {
            sequence: 999,
            expires_at_ms: 999_999,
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
    // pushes complete while still Queued -> Accepted and stored on owner Coordinator!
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

    // Verify settle_stolen_job_on_owner stores full outcome + log blob on owner Coordinator.
    let cfg = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let host = PoolHost {
        name: "pve".into(),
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
    let mut coord = Coordinator::open_pool(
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
        "submitted_ms": 1_000,
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until": 0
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

#[test]
fn spill_order_parses_validates_and_controls_elastic_demand() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("h.toml"),
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let pool_path = dir.path().join("pool.toml");
    fs::write(
        &pool_path,
        concat!(
            "spill_order = [\"local\", \"peers\"]\n",
            "peer_after_secs = 20\n",
            "peer_queue_stale_secs = 45\n",
            "max_steal_failures_per_peer = 2\n",
            "[[hosts]]\n",
            "name = \"h1\"\n",
            "context = \"local\"\n",
            "platform = \"linux/amd64\"\n",
            "kinds = [\"container\"]\n",
            "config = \"h.toml\"\n",
        ),
    )
    .unwrap();
    let loaded = load_configured_pool(&pool_path).unwrap();
    assert_eq!(
        loaded.spill_order,
        vec![SpillDestination::Local, SpillDestination::Peers]
    );
    assert_eq!(loaded.peer_sync.peer_after_secs, 20);
    assert_eq!(loaded.peer_sync.peer_queue_stale_secs, 45);
    assert_eq!(loaded.peer_sync.max_steal_failures_per_peer, 2);

    // Duplicate spill_order rejected.
    fs::write(
        &pool_path,
        concat!(
            "spill_order = [\"local\", \"local\"]\n",
            "[[hosts]]\n",
            "name = \"h1\"\n",
            "context = \"local\"\n",
            "platform = \"linux/amd64\"\n",
            "kinds = [\"container\"]\n",
            "config = \"h.toml\"\n",
        ),
    )
    .unwrap();
    assert!(load_configured_pool(&pool_path).is_err());

    // When spill_order omits Elastic, waiting jobs do NOT trigger elastic scale-out.
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coord =
        Coordinator::open_pool(store, dir.path().join("root"), loaded.pool, 30_000).unwrap();
    let tpl = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    coord.set_elastic_groups(vec![ElasticGroupConfig {
        name: "gcp".into(),
        provider: "fake".into(),
        project: "p".into(),
        zone: "z".into(),
        zones: vec!["z".into()],
        instance_group: "mig".into(),
        instance_template: None,
        provisioning_strategy: crate::pool_config::ProvisioningStrategy::TrySpotThenStd,
        platform: "linux/amd64".into(),
        host_template: tpl,
        kinds: vec![JobKind::Container],
        min_hosts: 0,
        max_hosts: 2,
        scale_out_after_secs: 60,
        idle_secs: 300,
        max_host_hours_per_day: 24,
        credentials_file: None,
    }]);
    coord
        .state
        .pool
        .as_mut()
        .unwrap()
        .submit(PoolJob {
            request: JobRequest {
                id: JobId::new("j-spill"),
                kind: JobKind::Container,
                size: None,
                cpus: Some(2),
                memory_mib: Some(1024),
                priority: None,
            },
            name: Some("gate".into()),
            source: None,
            platforms: Some(vec!["linux/amd64".into()]),
            volumes: BTreeSet::new(),
            pinned: None,
            requires_privileged: false,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            ci: false,
        })
        .unwrap();
    let job: Job = serde_json::from_value(serde_json::json!({
        "id": "j-spill",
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
        "submitted_ms": 0,
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until": 0
    }))
    .unwrap();
    coord.state.jobs.insert("j-spill".into(), job);

    // Without Elastic in spill_order: unmet_jobs = 0, desired = 0.
    coord.set_spill_order(vec![SpillDestination::Local, SpillDestination::Peers]);
    let targets = coord.evaluate_elastic_dry_run(100_000);
    assert_eq!(targets[0].unmet_jobs, 0);
    assert_eq!(targets[0].desired_hosts, 0);

    // With Elastic in spill_order: unmet_jobs = 1, desired = 1.
    coord.set_spill_order(vec![
        SpillDestination::Local,
        SpillDestination::Peers,
        SpillDestination::Elastic,
    ]);
    let targets = coord.evaluate_elastic_dry_run(100_000);
    assert_eq!(targets[0].unmet_jobs, 1);
    assert_eq!(targets[0].desired_hosts, 1);

    // Once j-spill is Offered/Stolen on a peer, elastic unmet demand drops back to 0.
    let archive_path = dir.path().join("spill.tar.gz");
    fs::write(&archive_path, b"spill").unwrap();
    let meta = vec![claimable("j-spill", archive_path, sha256_bytes(b"spill"))];
    let peer = SecretKey::generate().public();
    let publisher = PeerQueuePublisher::new(PeerQueueSyncConfig::default());
    let blobs = PeerBlobRegistry::new();
    let (granted, _) = coord
        .state
        .peer_owner
        .handle_claim(
            &publisher,
            &blobs,
            peer,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer, "j-spill"),
                placeholder_id: "ph-s".into(),
            },
            &meta,
            100_000,
        )
        .unwrap();
    assert!(granted.granted);
    let targets = coord.evaluate_elastic_dry_run(100_000);
    assert_eq!(targets[0].unmet_jobs, 0);
    assert_eq!(targets[0].desired_hosts, 0);
}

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
            expires_at_ms: 1000,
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
    assert_eq!(offer_40.grant.expires_at_ms, 50_000);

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
        name: "pve".into(),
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
    let mut coord = Coordinator::open_pool(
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
            "submitted_ms": 1_000,
            "cpu_ids": [],
            "attempt": null,
            "fault": null,
            "host": null,
            "lease_until": 0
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
        "submitted_ms": 1_000,
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until": 0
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

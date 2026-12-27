//! Gate tests for P4 steal placeholders, priority-tiered random-order entry selection,
//! local ledger reservation respect, executor intake contract rules (`docs/peer-contract.md`),
//! self-sufficient archive unpack & execution, durable completion retention + restart recovery,
//! `/api/v1/status` display, and end-to-end `PeerLink` RPC + blob transfer round trips.

use crate::{
    archive::ArchiveLimits,
    peer_blob::{sha256_bytes, PeerBlobLimits, PeerBlobRegistry, PeerBlobStore},
    peer_executor::{select_steal_candidate, PeerExecutorState, StealPlaceholderStage},
    peer_link::{PeerHandler, PeerLink, PEER_CALL_FAILED},
    pool_config::{load_configured_pool, IrohRelayConfig, StealConfig},
    Coordinator, SqliteStore,
};
use anyhow::{bail, Result};
use flate2::{write::GzEncoder, Compression};
use iroh_base::{EndpointId, SecretKey};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use wrq_api::{
    peer::types::{
        Accepted, Attempt, ClaimRefusalReason, ClaimReply, ClaimRequest, CompleteReply,
        CompleteRequest, CompleteStatus, Grant, Kind as PeerKind, Offer, Outcome as PeerOutcome,
        PolicySummary, QueueSyncAck, QueueSyncPush, Reason as PeerReason, RefusalDetail, Renew,
        SourceFacts, State as PeerState, Status as PeerStatus,
    },
    types::{PeerQueueEntry, PeerQueueView},
};
use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger, Pool, PoolHost, PoolJob};

fn local_pool_4cpu() -> Pool {
    let cfg = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let host = PoolHost {
        name: "local-1".into(),
        context: "local".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(cfg),
        volumes: BTreeSet::new(),
        available: true,
    };
    Pool::new(vec![host], 100).unwrap()
}

fn entry(id: &str, project: &str, cpus: u32, memory_mib: u64, timeout_secs: u64) -> PeerQueueEntry {
    PeerQueueEntry {
        entry_id: id.into(),
        project: project.into(),
        job_name: format!("job-{id}"),
        branch: Some("main".into()),
        kind: "container".into(),
        platform: "linux/amd64".into(),
        cpus,
        memory_mib,
        timeout_secs,
        wait_secs: 20,
    }
}

fn sample_offer(
    claim_id: Option<&str>,
    attempt_id: &str,
    lease_id: &str,
    seq: u64,
    expires_at_ms: u64,
    archive_hash: &str,
) -> Offer {
    Offer {
        attempt: Attempt {
            attempt_id: attempt_id.into(),
            lease_id: lease_id.into(),
        },
        grant: Grant {
            sequence: seq,
            expires_at_ms,
        },
        claim_id: claim_id.map(str::to_owned),
        kind: PeerKind::Container,
        size: None,
        platform: "linux/amd64".into(),
        cpus: 2,
        memory_mib: 2048,
        source: SourceFacts {
            project_selector: "sel-p".into(),
            job_selector: "sel-j".into(),
            privileged: false,
            forge: None,
        },
        archive_hash: archive_hash.into(),
    }
}

fn build_self_sufficient_tar_gz() -> Vec<u8> {
    let enc = GzEncoder::new(Vec::new(), Compression::default());
    let mut tar = tar::Builder::new(enc);
    for (name, body) in [
        (
            "docker-compose.yml",
            b"services:\n  app:\n    build: .\n    command: [\"echo\", \"ok\"]\n".as_slice(),
        ),
        (
            "Dockerfile",
            b"FROM mirror.gcr.io/library/debian:bookworm-slim\n".as_slice(),
        ),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, body).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

#[test]
fn pool_config_parses_steal_limits_and_rejects_zero_claim_timeout() {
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
            "steal_max_cpus = 6\n",
            "steal_max_timeout_secs = 900\n",
            "steal_claim_timeout_secs = 45\n",
            "[steal_priority]\n",
            "\"https://github.com/martynovs/wrq\" = 10\n",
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
    assert_eq!(loaded.steal.max_cpus, 6);
    assert_eq!(loaded.steal.max_timeout_secs, 900);
    assert_eq!(loaded.steal.claim_timeout_secs, 45);
    assert_eq!(
        loaded
            .steal
            .priority
            .get("https://github.com/martynovs/wrq"),
        Some(&10)
    );

    fs::write(
        &pool_path,
        concat!(
            "steal_claim_timeout_secs = 0\n",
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
}

#[test]
fn priority_selector_ranks_fresh_views_ties_randomly_skips_active_and_respects_local_jobs() {
    let mut pool = local_pool_4cpu();
    let mut cfg = StealConfig::default();
    cfg.max_cpus = 4;
    cfg.max_timeout_secs = 1800;
    cfg.priority
        .insert("https://github.com/martynovs/wrq".into(), 10);
    cfg.priority
        .insert("https://github.com/martynovs/other".into(), 10);

    let views = vec![
        PeerQueueView {
            peer_id: "peer-stale".into(),
            peer_name: "stale-friend".into(),
            stale: true,
            last_fresh_ms: 0,
            entries: vec![entry(
                "s1",
                "https://github.com/martynovs/wrq",
                2,
                1024,
                600,
            )],
        },
        PeerQueueView {
            peer_id: "peer-fresh".into(),
            peer_name: "fresh-friend".into(),
            stale: false,
            last_fresh_ms: 1000,
            entries: vec![
                entry("low", "https://github.com/someone/low", 2, 1024, 600),
                entry("hi-a", "https://github.com/martynovs/wrq", 2, 1024, 600),
                entry("hi-b", "https://github.com/martynovs/other", 2, 1024, 600),
                entry(
                    "too-long",
                    "https://github.com/martynovs/wrq",
                    2,
                    1024,
                    3600,
                ),
            ],
        },
    ];

    let mut exec = PeerExecutorState::new("local-mgr");
    let pick0 = select_steal_candidate(&pool, &views, &cfg, &exec, 0).unwrap();
    let pick1 = select_steal_candidate(&pool, &views, &cfg, &exec, 1).unwrap();
    assert_eq!(pick0.peer_id, "peer-fresh");
    assert_eq!(pick0.priority, 10);
    assert_eq!(pick0.entry.entry_id, "hi-a");
    assert_eq!(pick1.entry.entry_id, "hi-b");

    // Once hi-a has a live placeholder, selector must not re-select hi-a; it picks hi-b.
    exec.reserve_placeholder(&mut pool, &cfg, &pick0, "ph-a")
        .unwrap();
    let next = select_steal_candidate(&pool, &views, &cfg, &exec, 0).unwrap();
    assert_eq!(next.entry.entry_id, "hi-b");

    // With 4 CPUs reserved (max_cpus = 4), no further entry is selected.
    exec.reserve_placeholder(&mut pool, &cfg, &next, "ph-b")
        .unwrap();
    assert!(select_steal_candidate(&pool, &views, &cfg, &exec, 0).is_none());

    // Release both and verify waiting local job blocks stealing.
    assert!(exec.release_unaccepted(&mut pool, "ph-a"));
    assert!(exec.release_unaccepted(&mut pool, "ph-b"));
    assert!(!exec.release_unaccepted(&mut pool, "missing"));
    assert!(!pool.release_steal_placeholder("unknown-host", "ph-a"));

    let local_job = PoolJob {
        request: JobRequest {
            id: JobId::new("local-j1"),
            kind: JobKind::Container,
            size: None,
            cpus: Some(2),
            memory_mib: Some(1024),
            priority: None,
        },
        name: Some("local".into()),
        source: None,
        platforms: Some(vec!["linux/amd64".into()]),
        volumes: BTreeSet::new(),
        pinned: None,
        requires_privileged: false,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        ci: false,
    };
    pool.submit(local_job).unwrap();
    assert!(select_steal_candidate(&pool, &views, &cfg, &exec, 0).is_none());

    // Cover has_waiting_local_for_host and reserve_steal_placeholder edge cases.
    assert!(pool.has_waiting_local_for_host("nonexistent-host"));
    assert!(pool
        .reserve_steal_placeholder(
            "local-1",
            "ph-bad-plat",
            JobKind::Container,
            "linux/arm64",
            1,
            512
        )
        .is_none());
    pool.hold_queue(wrq_core::QueueHold {
        since_ms: 1,
        reason: "maint".into(),
    });
    assert!(pool.has_waiting_local_for_host("local-1"));
    let _ = pool.release_queue();
    let _ = pool.withdraw(&JobId::new("local-j1"));
    assert!(pool
        .reserve_steal_placeholder(
            "local-1",
            "ph-arm",
            JobKind::Container,
            "linux/arm64",
            1,
            512
        )
        .is_none());
    assert!(pool
        .reserve_steal_placeholder(
            "local-1",
            "ph-oom",
            JobKind::Container,
            "linux/amd64",
            1,
            999_999
        )
        .is_none());
}

#[test]
fn placeholder_reserves_local_ledger_blocks_overcommit_and_enforces_timeouts_and_restart() {
    let mut pool = local_pool_4cpu();
    let cfg = StealConfig {
        max_cpus: 4,
        max_timeout_secs: 1800,
        claim_timeout_secs: 30,
        priority: BTreeMap::new(),
        allow_model_checks: false,
    };
    let owner = SecretKey::generate().public();
    let view = PeerQueueView {
        peer_id: owner.to_string(),
        peer_name: "friend".into(),
        stale: false,
        last_fresh_ms: 1000,
        entries: vec![entry(
            "e1",
            "https://github.com/martynovs/wrq",
            3,
            2048,
            600,
        )],
    };
    let mut exec = PeerExecutorState::new("local-mgr");
    let cand = select_steal_candidate(&pool, &[view], &cfg, &exec, 0).unwrap();

    let ph = exec
        .reserve_placeholder(&mut pool, &cfg, &cand, "ph-1")
        .expect("reserve 3 CPUs");
    assert_eq!(ph.stage, StealPlaceholderStage::Reserved);
    assert_eq!(ph.cpus, 3);
    assert_eq!(exec.active_steal_cpus(), 3);
    // Duplicate placeholder id is refused.
    assert!(exec
        .reserve_placeholder(&mut pool, &cfg, &cand, "ph-1")
        .is_none());

    // Local job needing 2 CPUs cannot overcommit while placeholder holds 3 of 4 CPUs.
    let local_job = PoolJob {
        request: JobRequest {
            id: JobId::new("local-2c"),
            kind: JobKind::Container,
            size: None,
            cpus: Some(2),
            memory_mib: Some(1024),
            priority: None,
        },
        name: Some("local".into()),
        source: None,
        platforms: Some(vec!["linux/amd64".into()]),
        volumes: BTreeSet::new(),
        pinned: None,
        requires_privileged: false,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        ci: false,
    };
    pool.submit(local_job).unwrap();
    assert!(pool.admit_next(|_| true).is_none());

    // Claim timeout (30 s) releases Claimed placeholder and frees CPUs so local job admits.
    exec.mark_claimed("ph-1", "claim-1", 10_000).unwrap();
    assert_eq!(exec.placeholder_views()[0].stage, "claimed");
    assert!(exec.expire_claim_timeouts(&mut pool, 30, 39_999).is_empty());
    assert_eq!(
        exec.expire_claim_timeouts(&mut pool, 30, 40_000),
        vec!["ph-1".to_owned()]
    );
    assert_eq!(exec.active_steal_cpus(), 0);
    assert!(exec.placeholder_views().is_empty());
    assert!(pool.admit_next(|_| true).is_some());

    // Restart releases unaccepted Reserved placeholders automatically.
    assert!(pool.finish(&JobId::new("local-2c")));
    let _ = exec
        .reserve_placeholder(&mut pool, &cfg, &cand, "ph-2")
        .unwrap();
    assert_eq!(
        exec.recover_after_restart(&mut pool, None),
        vec!["ph-2".to_owned()]
    );
    assert_eq!(exec.active_steal_cpus(), 0);

    // Cover all StealPlaceholderStage::as_str variants.
    assert_eq!(StealPlaceholderStage::Reserved.as_str(), "reserved");
    assert_eq!(StealPlaceholderStage::Claimed.as_str(), "claimed");
    assert_eq!(StealPlaceholderStage::Accepted.as_str(), "accepted");
    assert_eq!(StealPlaceholderStage::Fetching.as_str(), "fetching");
    assert_eq!(StealPlaceholderStage::Running.as_str(), "running");
    assert_eq!(StealPlaceholderStage::Finished.as_str(), "finished");
    assert_eq!(StealPlaceholderStage::Released.as_str(), "released");
}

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
        expires_at_ms: 60_000,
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
                    expires_at_ms: 75_000,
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
                    expires_at_ms: 95_000,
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
                    expires_at_ms: 85_000,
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
                        expires_at_ms: 80_000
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
                    expires_at_ms: 60_000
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
                    expires_at_ms: 60_000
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
        Coordinator::open_pool(store, dir.path().join("coord"), local_pool_4cpu(), 30_000).unwrap();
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
                    expires_at_ms: 65_000,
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

//! Gate tests for P7 model checks (`tla` and `quint`) on peer sites: opt-in stealing,
//! checkpoint pinning to the stealing site's executing host, resume routing back to that site,
//! and refusal to migrate an unported checkpoint to another site or local host.

use crate::{
    peer_blob::{sha256_bytes, PeerBlobRegistry},
    peer_executor::{
        select_steal_candidate, select_steal_candidate_for_sandbox, PeerExecutorState,
    },
    peer_owner::{accept_peer_complete, ClaimableJobMeta, OwnerJobSyncPhase, PeerOwnerState},
    peer_queue_sync::{
        opaque_entry_id, OwnerQueueCandidate, PeerQueueCache, PeerQueuePublisher,
        PeerQueueSyncConfig,
    },
    pool_config::{load_configured_pool, StealConfig},
    Job, Manager, Source, SqliteStore,
};
use iroh_base::SecretKey;
use std::{collections::BTreeSet, fs, path::PathBuf};
use tempfile::TempDir;
use wrq_api::peer::types::{
    ClaimRefusalReason, ClaimRequest, CompleteStatus, Kind as PeerKind, Outcome as PeerOutcome,
    PolicySummary,
};
use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger, Pool, PoolHost};
use wrq_runner::Phase;

fn tla_host(name: &str, context: &str) -> PoolHost {
    let cfg = HostConfig::parse(
        "[cpus]\ntla=[0,1]\ngeneral=[2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    PoolHost {
        name: name.into(),
        context: context.into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container, JobKind::Tla, JobKind::Quint],
        accept: None,
        ledger: Ledger::new(cfg),
        volumes: BTreeSet::new(),
        available: true,
    }
}

fn model_policy() -> PolicySummary {
    PolicySummary {
        kinds: vec![PeerKind::Container, PeerKind::Tla, PeerKind::Quint],
        platforms: vec!["linux/amd64".into()],
        max_cpus: 4,
        max_memory_mib: 8192,
        forge_jobs: false,
        privileged: false,
    }
}

fn model_claimable(
    job_id: &str,
    kind: PeerKind,
    archive_path: PathBuf,
    archive_hash: String,
) -> ClaimableJobMeta {
    ClaimableJobMeta {
        candidate: OwnerQueueCandidate {
            job_id: job_id.into(),
            project: "https://github.com/martynovs/wrq".into(),
            job_name: "model-check".into(),
            branch: Some("main".into()),
            kind,
            platform: "linux/amd64".into(),
            cpus: 2,
            memory_mib: 2048,
            timeout_secs: 600,
            wait_secs: 45,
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

fn dummy_job(id: &str) -> Job {
    serde_json::from_value(serde_json::json!({
        "id": id,
        "source": Source {
            project: "wrq".into(),
            worktree: "/tmp/wt".into(),
            agent: None,
            branch: Some("main".into()),
            repository: None,
            owner: None,
        },
        "name": "model-check",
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
    .unwrap()
}

#[test]
fn tla_and_quint_pause_pins_checkpoint_routes_resume_back_and_refuses_migration() {
    let dir = TempDir::new().unwrap();
    let archive_path = dir.path().join("model.tar.gz");
    fs::write(&archive_path, b"tla-spec-archive").unwrap();
    let archive_hash = sha256_bytes(b"tla-spec-archive");

    let peer_a = SecretKey::generate().public();
    let peer_b = SecretKey::generate().public();
    let owner_id = SecretKey::generate().public();

    // Owner coordinator with SQLite store.
    let store = SqliteStore::open(&dir.path().join("owner.sqlite")).unwrap();
    let mut coord = Manager::open_pool(
        store,
        dir.path().join("owner-root"),
        Pool::new(vec![tla_host("owner-h1", "c0")], 100).unwrap(),
        30_000,
    )
    .unwrap();
    coord.state.jobs.insert("j-tla".into(), dummy_job("j-tla"));
    coord
        .state
        .jobs
        .insert("j-quint".into(), dummy_job("j-quint"));

    let mut publisher = PeerQueuePublisher::new(PeerQueueSyncConfig {
        allow_model_checks: true,
        ..PeerQueueSyncConfig::default()
    });
    assert!(publisher.allows_kind(&PeerKind::Tla));
    assert!(publisher.allows_kind(&PeerKind::Quint));
    publisher.set_peer_policy(peer_a, model_policy());
    publisher.set_peer_policy(peer_b, model_policy());

    let owner_blobs = PeerBlobRegistry::new();
    let exec_blobs = PeerBlobRegistry::new();
    let meta = vec![
        model_claimable(
            "j-tla",
            PeerKind::Tla,
            archive_path.clone(),
            archive_hash.clone(),
        ),
        model_claimable("j-quint", PeerKind::Quint, archive_path, archive_hash),
    ];
    let candidates: Vec<_> = meta.iter().map(|m| m.candidate.clone()).collect();

    // Initial push exposes both tla and quint to peer_a and peer_b.
    let push_a1 = publisher.build_push(peer_a, &candidates, false).unwrap();
    assert_eq!(push_a1.entries.len(), 2);
    let push_b1 = publisher.build_push(peer_b, &candidates, false).unwrap();
    assert_eq!(push_b1.entries.len(), 2);

    // Executor on peer_a has two TLA hosts: tla-1 and tla-2.
    let mut exec_pool_a = Pool::new(
        vec![tla_host("tla-1", "ca1"), tla_host("tla-2", "ca2")],
        100,
    )
    .unwrap();
    let mut exec_a = PeerExecutorState::new("mgr-a");
    let steal_cfg = StealConfig {
        allow_model_checks: true,
        ..StealConfig::default()
    };

    let mut cache_a = PeerQueueCache::default();
    cache_a.apply_push(owner_id, "owner", push_a1, 10_000);
    let views_a = cache_a.views(10_000, 30);

    // Select and reserve j-tla on peer_a (deterministic seed 0 picks first entry -> tla-1).
    let cand1 = select_steal_candidate(&exec_pool_a, &views_a, &steal_cfg, &exec_a, 0).unwrap();
    assert_eq!(cand1.host, "tla-1");
    let chosen_entry = cand1.entry.entry_id.clone();
    let chosen_job_id = if chosen_entry == opaque_entry_id(peer_a, "j-tla") {
        "j-tla"
    } else {
        "j-quint"
    };
    exec_a
        .reserve_placeholder(&mut exec_pool_a, &steal_cfg, &cand1, "ph-1")
        .unwrap();

    // Owner grants claim and sends Offer.
    let (claim_reply, offer1) = coord
        .state
        .peer_owner
        .handle_claim(
            &publisher,
            &owner_blobs,
            peer_a,
            &ClaimRequest {
                entry_id: chosen_entry.clone(),
                placeholder_id: "ph-1".into(),
            },
            &meta,
            10_000,
        )
        .unwrap();
    assert!(claim_reply.granted);
    let offer1 = offer1.unwrap();
    exec_a
        .mark_claimed("ph-1", claim_reply.claim_id.unwrap(), 10_000)
        .unwrap();

    // Executor accepts Offer, fetches, runs, and PAUSES (creating a checkpoint on tla-1).
    let accepted1 = exec_a.handle_offer(owner_id, &offer1, 10_000).unwrap();
    assert!(coord.state.peer_owner.apply_offer_reply(
        &owner_blobs,
        chosen_job_id,
        &Ok(accepted1),
        10_500,
    ));
    assert!(!coord.state.peer_owner.can_start_locally(chosen_job_id));
    exec_a
        .begin_fetching(owner_id, &offer1.attempt, 11_000)
        .unwrap();
    exec_a
        .begin_running(owner_id, &offer1.attempt, 12_000)
        .unwrap();
    let pause_req = exec_a
        .finish_and_retain(
            &mut exec_pool_a,
            &exec_blobs,
            owner_id,
            &offer1.attempt,
            PeerOutcome::Paused,
            None,
            None,
            15_000,
        )
        .unwrap();

    // Executor pinned (owner_id, chosen_entry) to tla-1!
    assert_eq!(
        exec_a.checkpoint_host_for(&owner_id.to_string(), &chosen_entry),
        Some("tla-1")
    );

    // Owner accepts Paused completion and records checkpoint_pin durably.
    let pause_reply =
        accept_peer_complete(&mut coord, &owner_blobs, peer_a, &pause_req, None, 15_500).unwrap();
    assert_eq!(pause_reply.status, CompleteStatus::Accepted);
    assert_eq!(
        coord.state.peer_owner.jobs[chosen_job_id]
            .checkpoint_pin
            .as_ref()
            .map(|p| p.peer_id.as_str()),
        Some(peer_a.to_string().as_str())
    );

    // Resume on owner routes back to peer_a ONLY!
    let pinned_peer = coord
        .state
        .peer_owner
        .resume_pinned_peer_job(&mut publisher, chosen_job_id)
        .unwrap();
    assert_eq!(pinned_peer, peer_a);
    assert_eq!(publisher.pinned_peer(chosen_job_id), Some(peer_a));

    // Owner refuses to start the peer-pinned checkpoint locally.
    assert!(!coord.state.peer_owner.can_start_locally(chosen_job_id));
    assert!(coord
        .state
        .peer_owner
        .try_mark_started_locally(chosen_job_id)
        .is_err());

    // Queue sync omits the pinned job for peer_b, while still exposing it to peer_a.
    let push_b2 = publisher.build_push(peer_b, &candidates, false).unwrap();
    assert!(push_b2
        .removed_entry_ids
        .contains(&opaque_entry_id(peer_b, chosen_job_id)));
    assert!(!push_b2
        .entries
        .iter()
        .any(|e| e.entry_id == opaque_entry_id(peer_b, chosen_job_id)));

    // Competing claim from peer_b MUST be refused with Policy (never migrate unported checkpoint!).
    let (mig_reply, mig_offer) = coord
        .state
        .peer_owner
        .handle_claim(
            &publisher,
            &owner_blobs,
            peer_b,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_b, chosen_job_id),
                placeholder_id: "ph-b".into(),
            },
            &meta,
            20_000,
        )
        .unwrap();
    assert!(!mig_reply.granted);
    assert_eq!(mig_reply.refusal, Some(ClaimRefusalReason::Policy));
    assert!(mig_offer.is_none());

    // On peer_a, if tla-1's TLA CPUs are busy (even though tla-2 is idle), the pinned resume
    // MUST NOT migrate to tla-2!
    let mut single_view = cache_a.views(20_000, 30);
    single_view[0]
        .entries
        .retain(|e| e.entry_id == chosen_entry);
    // Occupy tla-1's TLA CPUs with a local TLA job.
    {
        let h1 = exec_pool_a.hosts.get_mut("tla-1").unwrap();
        h1.ledger
            .submit(JobRequest {
                id: JobId::new("local-tla"),
                kind: JobKind::Tla,
                size: Some(wrq_core::Size::Small),
                cpus: Some(2),
                memory_mib: Some(1024),
                priority: None,
            })
            .unwrap();
        assert!(h1.ledger.admit_next().is_some());
    }
    assert!(select_steal_candidate(&exec_pool_a, &single_view, &steal_cfg, &exec_a, 0).is_none());
    // Attempting to reserve directly on tla-2 for the pinned entry is also refused!
    let mut wrong_host_cand = cand1.clone();
    wrong_host_cand.host = "tla-2".into();
    assert!(exec_a
        .reserve_placeholder(&mut exec_pool_a, &steal_cfg, &wrong_host_cand, "ph-bad")
        .is_none());

    // Once tla-1 is free again, peer_a selects tla-1, re-claims, runs, and finishes Passed!
    exec_pool_a
        .hosts
        .get_mut("tla-1")
        .unwrap()
        .ledger
        .finish(&JobId::new("local-tla"));
    let resume_cand =
        select_steal_candidate(&exec_pool_a, &single_view, &steal_cfg, &exec_a, 0).unwrap();
    assert_eq!(resume_cand.host, "tla-1");
    exec_a
        .reserve_placeholder(&mut exec_pool_a, &steal_cfg, &resume_cand, "ph-2")
        .unwrap();

    let (claim2, offer2) = coord
        .state
        .peer_owner
        .handle_claim(
            &publisher,
            &owner_blobs,
            peer_a,
            &ClaimRequest {
                entry_id: chosen_entry.clone(),
                placeholder_id: "ph-2".into(),
            },
            &meta,
            25_000,
        )
        .unwrap();
    assert!(claim2.granted);
    let offer2 = offer2.unwrap();
    exec_a
        .mark_claimed("ph-2", claim2.claim_id.unwrap(), 25_000)
        .unwrap();
    let accepted2 = exec_a.handle_offer(owner_id, &offer2, 25_000).unwrap();
    assert!(coord.state.peer_owner.apply_offer_reply(
        &owner_blobs,
        chosen_job_id,
        &Ok(accepted2),
        25_500,
    ));
    exec_a
        .begin_fetching(owner_id, &offer2.attempt, 26_000)
        .unwrap();
    exec_a
        .begin_running(owner_id, &offer2.attempt, 27_000)
        .unwrap();
    let pass_req = exec_a
        .finish_and_retain(
            &mut exec_pool_a,
            &exec_blobs,
            owner_id,
            &offer2.attempt,
            PeerOutcome::Passed,
            Some(0),
            None,
            30_000,
        )
        .unwrap();
    // Terminal Passed clears checkpoint host pin on executor and checkpoint_pin on owner!
    assert!(exec_a
        .checkpoint_host_for(&owner_id.to_string(), &chosen_entry)
        .is_none());
    let pass_reply =
        accept_peer_complete(&mut coord, &owner_blobs, peer_a, &pass_req, None, 30_500).unwrap();
    assert_eq!(pass_reply.status, CompleteStatus::Accepted);
    assert!(coord.state.peer_owner.jobs[chosen_job_id]
        .checkpoint_pin
        .is_none());
    assert!(coord.state.peer_owner.can_start_locally(chosen_job_id));
    publisher.unpin_job(chosen_job_id);
    assert!(publisher.pinned_peer(chosen_job_id).is_none());
    assert!(matches!(
        coord.state.peer_owner.jobs[chosen_job_id].phase,
        OwnerJobSyncPhase::Finished {
            outcome: PeerOutcome::Passed,
            ..
        }
    ));

    // resume_pinned_peer_job fails for unknown or non-pinned jobs.
    assert!(coord
        .state
        .peer_owner
        .resume_pinned_peer_job(&mut publisher, "missing")
        .is_err());
    assert!(coord
        .state
        .peer_owner
        .resume_pinned_peer_job(&mut publisher, chosen_job_id)
        .is_err());
    // try_mark_started_locally succeeds for an unpinned job.
    let mut fresh_owner = PeerOwnerState::new();
    fresh_owner.try_mark_started_locally("j-local").unwrap();
    assert_eq!(
        fresh_owner.jobs["j-local"].phase,
        OwnerJobSyncPhase::RunningOwn
    );

    // Late reconnect Paused completion after connectivity timeout still preserves checkpoint_pin,
    // and pinned resume bypasses wait_secs and prior failure count for the pinned peer.
    let late_job = if chosen_job_id == "j-tla" {
        "j-quint"
    } else {
        "j-tla"
    };
    let (c_late, off_late) = coord
        .state
        .peer_owner
        .handle_claim(
            &publisher,
            &owner_blobs,
            peer_a,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_a, late_job),
                placeholder_id: "ph-late".into(),
            },
            &meta,
            40_000,
        )
        .unwrap();
    assert!(c_late.granted);
    let off_late = off_late.unwrap();
    assert!(coord.state.peer_owner.apply_offer_reply(
        &owner_blobs,
        late_job,
        &Ok(wrq_api::peer::types::Accepted {
            host_id: "h-a-late".into(),
            grant: off_late.grant.clone(),
        }),
        41_000,
    ));
    // Connectivity loss times out the attempt and records a failure for peer_a.
    assert_eq!(
        coord
            .state
            .peer_owner
            .expire_timed_out_steals(&mut publisher, &owner_blobs, 200_000),
        vec![late_job.to_owned()]
    );
    assert!(!publisher.peer_can_steal_job(late_job, peer_a));
    // Peer A reconnects with pre-expiry Paused completion -> accepted and checkpoint pinned!
    let late_pause_req = wrq_api::peer::types::CompleteRequest {
        attempt: off_late.attempt,
        grant: off_late.grant,
        outcome: PeerOutcome::Paused,
        exit_code: None,
        log_blob_hash: None,
        log_blob_bytes: None,
    };
    let late_reply = accept_peer_complete(
        &mut coord,
        &owner_blobs,
        peer_a,
        &late_pause_req,
        None,
        201_000,
    )
    .unwrap();
    assert_eq!(late_reply.status, CompleteStatus::Accepted);
    let resumed_peer = coord
        .state
        .peer_owner
        .resume_pinned_peer_job(&mut publisher, late_job)
        .unwrap();
    assert_eq!(resumed_peer, peer_a);
    // Even with wait_secs = 0 and prior failure on peer_a, pinned resume is exposed & claimable by peer_a!
    let mut immediate_meta = meta;
    for m in &mut immediate_meta {
        if m.candidate.job_id == late_job {
            m.candidate.wait_secs = 0;
        }
    }
    let immediate_cands: Vec<_> = immediate_meta.iter().map(|m| m.candidate.clone()).collect();
    publisher.request_snapshot(peer_a);
    let push_imm = publisher
        .build_push(peer_a, &immediate_cands, false)
        .unwrap();
    assert!(push_imm
        .entries
        .iter()
        .any(|e| e.entry_id == opaque_entry_id(peer_a, late_job)));
    let (resumed_claim, _) = coord
        .state
        .peer_owner
        .handle_claim(
            &publisher,
            &owner_blobs,
            peer_a,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_a, late_job),
                placeholder_id: "ph-late-2".into(),
            },
            &immediate_meta,
            202_000,
        )
        .unwrap();
    assert!(resumed_claim.granted);

    // Legacy TimedOutPeerAttempt JSON without `kind` / `host_id` deserializes with Container default.
    let legacy: crate::peer_owner::TimedOutPeerAttempt =
        serde_json::from_value(serde_json::json!({
            "peer_id": peer_a.to_string(),
            "attempt": { "attempt_id": "a1", "lease_id": "l1" },
            "issued_grants": []
        }))
        .unwrap();
    assert_eq!(legacy.kind, PeerKind::Container);
    assert!(legacy.host_id.is_none());
}

#[test]
fn pool_config_parses_peer_allow_model_checks_and_rejects_model_checks_by_default() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("h.toml"),
        "[cpus]\ntla=[0,1]\ngeneral=[2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let pool_path = dir.path().join("pool.toml");
    fs::write(
        &pool_path,
        concat!(
            "peer_allow_model_checks = true\n",
            "[[hosts]]\n",
            "name = \"h1\"\n",
            "context = \"local\"\n",
            "platform = \"linux/amd64\"\n",
            "kinds = [\"container\", \"tla\", \"quint\"]\n",
            "config = \"h.toml\"\n",
        ),
    )
    .unwrap();
    let loaded = load_configured_pool(&pool_path).unwrap();
    assert!(loaded.steal.allow_model_checks);
    assert!(loaded.peer_sync.allow_model_checks);

    // By default (allow_model_checks = false), tla and quint are NOT selected.
    let mut pool = loaded.pool;
    let exec = PeerExecutorState::new("mgr");
    let default_cfg = StealConfig::default();
    let view = wrq_api::types::PeerQueueView {
        peer_id: SecretKey::generate().public().to_string(),
        peer_name: "p".into(),
        stale: false,
        last_fresh_ms: 1000,
        entries: vec![wrq_api::types::PeerQueueEntry {
            entry_id: "e-q".into(),
            project: "https://github.com/martynovs/wrq".into(),
            job_name: "q".into(),
            branch: None,
            kind: "quint".into(),
            platform: "linux/amd64".into(),
            cpus: 2,
            memory_mib: 1024,
            timeout_secs: 300,
            wait_secs: 45,
        }],
    };
    assert!(select_steal_candidate(&pool, &[view.clone()], &default_cfg, &exec, 0).is_none());
    // Restricted sandbox selector remains container-only even when allow_model_checks = true.
    let sandbox_hosts = BTreeSet::from(["h1".to_owned()]);
    assert!(select_steal_candidate_for_sandbox(
        &pool,
        &[view.clone()],
        &loaded.steal,
        &exec,
        &sandbox_hosts,
        0,
    )
    .is_none());
    let cand = select_steal_candidate(&pool, &[view], &loaded.steal, &exec, 0).unwrap();
    assert_eq!(cand.entry.kind, "quint");
    let mut exec = exec;
    let ph = exec
        .reserve_placeholder(&mut pool, &loaded.steal, &cand, "ph-q")
        .unwrap();
    assert_eq!(ph.kind, PeerKind::Quint);
}

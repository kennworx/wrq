use crate::{
    peer_link::PeerLink,
    peer_queue_sync::{
        canonical_project_display, opaque_entry_id, OwnerQueueCandidate, PeerQueueCache,
        PeerQueuePublisher, PeerQueueSyncConfig, ReadOnlyPeerHandler,
    },
    pool_config::IrohRelayConfig,
};
use iroh_base::SecretKey;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};
use wrq_api::peer::types::{Kind as PeerKind, PolicySummary, QueueSyncKind};

fn sample_candidate(job_id: &str) -> OwnerQueueCandidate {
    OwnerQueueCandidate {
        job_id: job_id.to_owned(),
        project: canonical_project_display(
            Some("https://user:secret@github.com/"),
            Some("martynovs/wrq.git"),
            "wrq",
        ),
        job_name: "gate".to_owned(),
        branch: Some("main".to_owned()),
        kind: PeerKind::Container,
        platform: "linux/amd64".to_owned(),
        cpus: 4,
        memory_mib: 4096,
        timeout_secs: 1800,
        wait_secs: 35,
        is_forge: false,
        privileged: false,
        requires_host_local: false,
        pinned: false,
        held: false,
    }
}

fn peer_policy() -> PolicySummary {
    PolicySummary {
        kinds: vec![PeerKind::Container],
        platforms: vec!["linux/amd64".to_owned()],
        max_cpus: 4,
        max_memory_mib: 8192,
        forge_jobs: false,
        privileged: false,
    }
}

// r[verify cluster.peer-privacy]
#[test]
fn canonical_project_strips_credentials_and_falls_back_cleanly() {
    assert_eq!(
        canonical_project_display(
            Some("https://tok:sec@github.com/?foo=bar#frag"),
            Some("/martynovs/wrq.git"),
            "local-wrq"
        ),
        "https://github.com/martynovs/wrq"
    );
    assert_eq!(
        canonical_project_display(None, None, "bare-project"),
        "bare-project"
    );
    assert_eq!(
        canonical_project_display(Some("not-a-url"), Some("a/b"), "bare-project"),
        "bare-project"
    );
    assert_eq!(
        canonical_project_display(Some("https://github.com"), Some(" / "), "bare-project"),
        "bare-project"
    );
    // Trailing `/.git` and non-HTTP(S) schemes like `file://` are handled safely.
    assert_eq!(
        canonical_project_display(
            Some("https://github.com"),
            Some("martynovs/wrq/.git"),
            "bare-project"
        ),
        "https://github.com/martynovs/wrq"
    );
    assert_eq!(
        canonical_project_display(
            Some("file:///Users/sergey/secret"),
            Some("wrq"),
            "/Users/sergey/Projects/bare-project"
        ),
        "bare-project"
    );
}

// r[verify cluster.peer-filter]
// r[verify cluster.peer-sync]
// r[verify cluster.peer-freshness]
// r[verify cluster.peer-failures]
// r[verify cluster.peer-privacy]
#[test]
fn leave_policy_filters_per_peer_failures_deltas_sequence_gaps_and_staleness() {
    let peer_a = SecretKey::generate().public();
    let peer_b = SecretKey::generate().public();

    // Opaque entry IDs are deterministic per peer+job and distinct across peers.
    let id_a = opaque_entry_id(peer_a, "job-secret-1");
    let id_b = opaque_entry_id(peer_b, "job-secret-1");
    assert_eq!(id_a.len(), 16);
    assert_ne!(id_a, id_b);
    assert!(!id_a.contains("job-secret-1"));

    let mut publisher = PeerQueuePublisher::new(PeerQueueSyncConfig::default());
    // Before policy exchange, build_push returns None.
    assert!(publisher
        .build_push(peer_a, &[sample_candidate("j1")], false)
        .is_none());

    publisher.set_peer_policy(peer_a, peer_policy());
    publisher.set_peer_policy(peer_b, peer_policy());

    // Construct candidates exercising every v1 leave-policy and peer-policy filter.
    let eligible = sample_candidate("j-ok");
    let mut young = sample_candidate("j-young");
    young.wait_secs = 29; // < 30s peer_after_secs
    let mut tla = sample_candidate("j-tla");
    tla.kind = PeerKind::Tla;
    let mut quint = sample_candidate("j-quint");
    quint.kind = PeerKind::Quint;
    let mut priv_job = sample_candidate("j-priv");
    priv_job.privileged = true;
    let mut host_local = sample_candidate("j-local");
    host_local.requires_host_local = true;
    let mut pinned = sample_candidate("j-pinned");
    pinned.pinned = true;
    let mut held = sample_candidate("j-held");
    held.held = true;
    let mut wrong_plat = sample_candidate("j-arm");
    wrong_plat.platform = "linux/arm64".to_owned();
    let mut too_big_cpu = sample_candidate("j-cpu");
    too_big_cpu.cpus = 8;
    let mut too_big_mem = sample_candidate("j-mem");
    too_big_mem.memory_mib = 16_384;
    let mut forge_job = sample_candidate("j-forge");
    forge_job.is_forge = true;

    let all = vec![
        eligible.clone(),
        young,
        tla,
        quint,
        priv_job,
        host_local,
        pinned,
        held,
        wrong_plat,
        too_big_cpu,
        too_big_mem,
        forge_job,
    ];

    // Queue hold suppresses all entries.
    let held_snap = publisher.build_push(peer_a, &all, true).unwrap();
    assert_eq!(held_snap.kind, QueueSyncKind::Snapshot);
    assert!(held_snap.entries.is_empty());

    // Request snapshot again (unheld): only j-ok passes all filters.
    publisher.request_snapshot(peer_a);
    let snap = publisher.build_push(peer_a, &all, false).unwrap();
    assert_eq!(snap.kind, QueueSyncKind::Snapshot);
    assert_eq!(snap.entries.len(), 1);
    assert_eq!(snap.entries[0].project, "https://github.com/martynovs/wrq");
    assert_eq!(snap.entries[0].job_name, "gate");
    assert_eq!(snap.entries[0].branch.as_deref(), Some("main"));

    // Per-peer failure cap blocks peer_a while leaving peer_b eligible.
    publisher.record_peer_failure("j-ok", peer_a);
    let delta_fail = publisher.build_push(peer_a, &all, false).unwrap();
    assert_eq!(delta_fail.kind, QueueSyncKind::Delta);
    assert!(delta_fail.entries.is_empty());
    assert_eq!(
        delta_fail.removed_entry_ids,
        vec![opaque_entry_id(peer_a, "j-ok")]
    );
    let snap_b = publisher.build_push(peer_b, &all, false).unwrap();
    assert_eq!(snap_b.entries.len(), 1);

    // Clearing job failures re-admits peer_a cleanly.
    publisher.clear_job_failures("j-ok");
    let re_admitted = publisher.build_push(peer_a, &all, false).unwrap();
    assert_eq!(re_admitted.kind, QueueSyncKind::Delta);
    assert_eq!(re_admitted.entries.len(), 1);

    // Unchanged queue (even with wait_secs advancing) emits a Heartbeat (no long-poll).
    let mut aged_all = all.clone();
    aged_all[0].wait_secs = 40;
    let hb = publisher.build_push(peer_b, &aged_all, false).unwrap();
    assert_eq!(hb.kind, QueueSyncKind::Heartbeat);
    assert!(hb.entries.is_empty());
    assert!(hb.removed_entry_ids.is_empty());

    // Adding a second eligible job emits a Delta with non-empty entries.
    let eligible_2 = sample_candidate("j-ok-2");
    let delta_add = publisher
        .build_push(peer_b, &[eligible.clone(), eligible_2], false)
        .unwrap();
    assert_eq!(delta_add.kind, QueueSyncKind::Delta);
    assert_eq!(delta_add.entries.len(), 1);
    assert!(delta_add.removed_entry_ids.is_empty());

    // Local start removes both -> Delta with removed_entry_ids.
    let local_started = publisher.build_push(peer_b, &[], false).unwrap();
    assert_eq!(local_started.kind, QueueSyncKind::Delta);
    assert_eq!(local_started.removed_entry_ids.len(), 2);

    // Receiver cache: rejects seq == 0 snapshot, then applies snapshot, heartbeat, add-delta,
    // sequence-gap resync, staleness, backward clock jump, multi-peer sort, and disconnect.
    let mut cache = PeerQueueCache::default();
    let bad_zero = cache.apply_push(
        peer_b,
        "friend-site",
        wrq_api::peer::types::QueueSyncPush {
            seq: 0,
            kind: QueueSyncKind::Snapshot,
            entries: Vec::new(),
            removed_entry_ids: Vec::new(),
        },
        10_000,
    );
    assert!(bad_zero.needs_snapshot);
    assert!(cache.views(10_000, 30)[0].stale);

    let ack1 = cache.apply_push(peer_b, "friend-site", snap_b, 10_000);
    assert!(!ack1.needs_snapshot);
    assert_eq!(ack1.applied_seq, 1);

    let ack2 = cache.apply_push(peer_b, "friend-site", hb, 20_000);
    assert!(!ack2.needs_snapshot);
    assert_eq!(ack2.applied_seq, 2);

    let ack3 = cache.apply_push(peer_b, "friend-site", delta_add, 22_000);
    assert!(!ack3.needs_snapshot);
    assert_eq!(ack3.applied_seq, 3);
    assert_eq!(cache.views(22_000, 30)[0].entries.len(), 2);

    // Out-of-order delayed Snapshot(seq=1) arriving while fresh is ignored without rollback.
    let stale_replay = cache.apply_push(
        peer_b,
        "friend-site",
        wrq_api::peer::types::QueueSyncPush {
            seq: 1,
            kind: QueueSyncKind::Snapshot,
            entries: Vec::new(),
            removed_entry_ids: Vec::new(),
        },
        23_000,
    );
    assert!(!stale_replay.needs_snapshot);
    assert_eq!(stale_replay.applied_seq, 3);
    let view = &cache.views(23_000, 30)[0];
    assert_eq!(view.entries.len(), 2);
    assert_eq!(view.last_fresh_ms, 22_000);

    // apply_ack with applied_seq mismatch schedules a snapshot even when needs_snapshot is false.
    publisher.apply_ack(
        peer_a,
        &wrq_api::peer::types::QueueSyncAck {
            applied_seq: 0,
            needs_snapshot: false,
        },
    );
    let resync_a = publisher.build_push(peer_a, &[], false).unwrap();
    assert_eq!(resync_a.kind, QueueSyncKind::Snapshot);

    // Sequence gap on Delta (skip seq 4, send seq 6) triggers needs_snapshot and marks stale.
    let mut gapped = local_started.clone();
    gapped.seq = 6;
    let gap_ack = cache.apply_push(peer_b, "friend-site", gapped, 25_000);
    assert!(gap_ack.needs_snapshot);
    assert_eq!(gap_ack.applied_seq, 3);
    assert!(cache.views(25_000, 30)[0].stale);

    // Heartbeat while stale also requests snapshot.
    let stale_hb = cache.apply_push(
        peer_b,
        "friend-site",
        wrq_api::peer::types::QueueSyncPush {
            seq: 4,
            kind: QueueSyncKind::Heartbeat,
            entries: Vec::new(),
            removed_entry_ids: Vec::new(),
        },
        26_000,
    );
    assert!(stale_hb.needs_snapshot);

    // Owner processes ack -> next push is a fresh Snapshot restoring freshness.
    publisher.apply_ack(peer_b, &gap_ack);
    let resync = publisher.build_push(peer_b, &[eligible], false).unwrap();
    assert_eq!(resync.kind, QueueSyncKind::Snapshot);
    let ack_resync = cache.apply_push(peer_b, "friend-site", resync, 30_000);
    assert!(!ack_resync.needs_snapshot);
    assert!(!cache.views(40_000, 30)[0].stale);

    // Backward clock jump (now_ms < last_fresh_ms) marks cached queue stale immediately.
    assert!(cache.views(25_000, 30)[0].stale);

    // Silence expires the cached view at exactly peer_queue_stale_secs (30s).
    cache.expire_stale(59_999, 30);
    assert!(!cache.views(59_999, 30)[0].stale);
    assert!(cache.views(60_000, 30)[0].stale);
    cache.expire_stale(60_000, 30);
    assert!(cache.views(59_999, 30)[0].stale);

    // Multi-peer views sorting (by peer_name, tie-broken by peer_id) + Tla/Quint kind strings.
    let peer_c = SecretKey::generate().public();
    let _ = cache.apply_push(
        peer_a,
        "alpha-site",
        wrq_api::peer::types::QueueSyncPush {
            seq: 1,
            kind: QueueSyncKind::Snapshot,
            entries: vec![
                wrq_api::peer::types::QueueSyncEntry {
                    entry_id: "t1".into(),
                    project: "wrq".into(),
                    job_name: "model-tla".into(),
                    branch: None,
                    kind: PeerKind::Tla,
                    platform: "linux/amd64".into(),
                    cpus: 2,
                    memory_mib: 2048,
                    timeout_secs: 600,
                    wait_secs: 35,
                },
                wrq_api::peer::types::QueueSyncEntry {
                    entry_id: "q1".into(),
                    project: "wrq".into(),
                    job_name: "model-quint".into(),
                    branch: None,
                    kind: PeerKind::Quint,
                    platform: "linux/amd64".into(),
                    cpus: 2,
                    memory_mib: 2048,
                    timeout_secs: 600,
                    wait_secs: 35,
                },
            ],
            removed_entry_ids: Vec::new(),
        },
        65_000,
    );
    let _ = cache.apply_push(
        peer_c,
        "alpha-site",
        wrq_api::peer::types::QueueSyncPush {
            seq: 1,
            kind: QueueSyncKind::Snapshot,
            entries: Vec::new(),
            removed_entry_ids: Vec::new(),
        },
        65_000,
    );
    let sorted = cache.views(66_000, 30);
    assert_eq!(sorted.len(), 3);
    assert_eq!(sorted[0].peer_name, "alpha-site");
    assert_eq!(sorted[1].peer_name, "alpha-site");
    assert!(sorted[0].peer_id < sorted[1].peer_id);
    assert_eq!(sorted[2].peer_name, "friend-site");
    let kinds: Vec<&str> = sorted
        .iter()
        .flat_map(|v| v.entries.iter().map(|e| e.kind.as_str()))
        .collect();
    assert!(kinds.contains(&"tla") && kinds.contains(&"quint"));

    // Reconnect snapshot restores freshness, then disconnect immediately marks stale.
    publisher.request_snapshot(peer_b);
    let reconn = publisher.build_push(peer_b, &[], false).unwrap();
    let _ = cache.apply_push(peer_b, "friend-site", reconn, 70_000);
    assert!(!cache.views(71_000, 30)[2].stale);
    cache.mark_disconnected(peer_b);
    assert!(cache.views(71_000, 30)[2].stale);
}

#[test]
fn queue_staleness_saturates_at_maximum_timestamp_age() {
    let mut cache = PeerQueueCache::default();
    let ack = cache.apply_push(
        SecretKey::generate().public(),
        "friend-site",
        wrq_api::peer::types::QueueSyncPush {
            seq: 1,
            kind: QueueSyncKind::Snapshot,
            entries: Vec::new(),
            removed_entry_ids: Vec::new(),
        },
        0,
    );
    assert!(!ack.needs_snapshot);
    assert!(!cache.views(u64::MAX - 1, u64::MAX)[0].stale);
    assert!(cache.views(u64::MAX, u64::MAX)[0].stale);
    cache.expire_stale(u64::MAX, u64::MAX);
    assert!(cache.views(u64::MAX - 1, u64::MAX)[0].stale);
}

// r[verify cluster.peer-privacy]
#[tokio::test]
async fn live_iroh_peer_link_syncs_read_only_queue_without_leaking_local_metadata() {
    let key_owner = SecretKey::generate();
    let key_peer = SecretKey::generate();
    let id_owner = key_owner.public();
    let id_peer = key_peer.public();

    let clock = Arc::new(AtomicU64::new(100_000));
    let clock_for_handler = Arc::clone(&clock);
    let peer_cache = Arc::new(Mutex::new(PeerQueueCache::default()));
    let peer_handler = Arc::new(ReadOnlyPeerHandler::new(
        BTreeMap::from([(id_owner, peer_policy())]),
        BTreeMap::from([(id_owner, "owner-site".to_owned())]),
        Arc::clone(&peer_cache),
        Arc::new(move || clock_for_handler.load(Ordering::SeqCst)),
    ));
    let owner_handler = Arc::new(ReadOnlyPeerHandler::new(
        BTreeMap::new(),
        BTreeMap::new(),
        Arc::new(Mutex::new(PeerQueueCache::default())),
        Arc::new(|| 100_000),
    ));

    let owner_link = PeerLink::bind(
        key_owner,
        IrohRelayConfig::Disabled,
        BTreeSet::from([id_peer]),
        owner_handler,
    )
    .await
    .unwrap();
    let peer_link = PeerLink::bind(
        key_peer.clone(),
        IrohRelayConfig::Disabled,
        BTreeSet::from([id_owner]),
        peer_handler,
    )
    .await
    .unwrap();

    // 1. Exchange read-only policy owner -> peer (and verify unconfigured policy fails cleanly).
    let policy = owner_link.call_policy(peer_link.addr()).await.unwrap();
    assert_eq!(policy, peer_policy());
    assert!(peer_link.call_policy(owner_link.addr()).await.is_err());

    // 2. Owner pushes filtered Snapshot, then local-start removal Delta over iroh.
    let mut publisher = PeerQueuePublisher::new(PeerQueueSyncConfig::default());
    publisher.set_peer_policy(id_peer, policy);
    let snap = publisher
        .build_push(id_peer, &[sample_candidate("secret-local-id")], false)
        .unwrap();
    let ack1 = owner_link
        .push_queue_sync(peer_link.addr(), snap)
        .await
        .unwrap();
    assert!(!ack1.needs_snapshot);

    let views = peer_cache.lock().unwrap().views(105_000, 30);
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].peer_name, "owner-site");
    assert!(!views[0].stale);
    assert_eq!(views[0].entries.len(), 1);
    let entry = &views[0].entries[0];
    assert_eq!(entry.project, "https://github.com/martynovs/wrq");
    assert_eq!(entry.job_name, "gate");
    assert_eq!(entry.branch.as_deref(), Some("main"));
    // Verify no local worktree path or raw job ID leaked into serialized wire view.
    let json = serde_json::to_string(&views[0]).unwrap();
    assert!(!json.contains("secret-local-id"));
    assert!(!json.contains("/Users/"));

    // Local start removes the entry via Delta.
    clock.store(110_000, Ordering::SeqCst);
    let delta = publisher.build_push(id_peer, &[], false).unwrap();
    let ack2 = owner_link
        .push_queue_sync(peer_link.addr(), delta)
        .await
        .unwrap();
    assert!(!ack2.needs_snapshot);
    assert!(peer_cache.lock().unwrap().views(115_000, 30)[0]
        .entries
        .is_empty());

    // Unconfigured peer pushing queue_sync to owner_link is rejected.
    assert!(peer_link
        .push_queue_sync(
            owner_link.addr(),
            wrq_api::peer::types::QueueSyncPush {
                seq: 1,
                kind: QueueSyncKind::Snapshot,
                entries: Vec::new(),
                removed_entry_ids: Vec::new(),
            },
        )
        .await
        .is_err());

    // Configured peer with no display name in peer_names falls back to caller ID string.
    let key_nameless = SecretKey::generate();
    let id_nameless = key_nameless.public();
    let nameless_cache = Arc::new(Mutex::new(PeerQueueCache::default()));
    let nameless_handler = ReadOnlyPeerHandler::new(
        BTreeMap::from([(id_nameless, peer_policy())]),
        BTreeMap::new(),
        Arc::clone(&nameless_cache),
        Arc::new(|| 120_000),
    );
    let ack_nameless = crate::peer_link::PeerHandler::queue_sync(
        &nameless_handler,
        id_nameless,
        wrq_api::peer::types::QueueSyncPush {
            seq: 1,
            kind: QueueSyncKind::Snapshot,
            entries: Vec::new(),
            removed_entry_ids: Vec::new(),
        },
    )
    .unwrap();
    assert!(!ack_nameless.needs_snapshot);
    assert_eq!(
        nameless_cache.lock().unwrap().views(120_000, 30)[0].peer_name,
        id_nameless.to_string()
    );

    // Peer restart: cached connection is evicted and caller transparently reconnects.
    peer_link.shutdown().await;
    let peer_handler_restarted = Arc::new(ReadOnlyPeerHandler::new(
        BTreeMap::from([(id_owner, peer_policy())]),
        BTreeMap::from([(id_owner, "owner-site".to_owned())]),
        Arc::clone(&peer_cache),
        Arc::new({
            let c = Arc::clone(&clock);
            move || c.load(Ordering::SeqCst)
        }),
    ));
    let peer_link_restarted = PeerLink::bind(
        key_peer,
        IrohRelayConfig::Disabled,
        BTreeSet::from([id_owner]),
        peer_handler_restarted,
    )
    .await
    .unwrap();
    let restarted_policy = owner_link
        .call_policy(peer_link_restarted.addr())
        .await
        .unwrap();
    assert_eq!(restarted_policy.max_cpus, 4);

    owner_link.shutdown().await;
    peer_link_restarted.shutdown().await;
}

#[test]
fn status_endpoint_serves_peer_queues_and_elastic_targets() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.sqlite");
    let cfg = wrq_core::HostConfig::parse(
        "[cpus]\ntla = [0]\ngeneral = [1]\n[memory]\ntotal = \"4GiB\"\nreserve = \"1GiB\"\n",
    )
    .unwrap();
    let mut coord = crate::Manager::open(
        crate::SqliteStore::open(&db).unwrap(),
        tmp.path().to_path_buf(),
        cfg,
        1000,
    )
    .unwrap();
    coord.state.peer_queues = vec![wrq_api::types::PeerQueueView {
        peer_id: "peer-1".into(),
        peer_name: "owner-site".into(),
        stale: false,
        last_fresh_ms: 100_000,
        entries: vec![wrq_api::types::PeerQueueEntry {
            entry_id: "e1".into(),
            project: "https://github.com/martynovs/wrq".into(),
            job_name: "gate".into(),
            branch: Some("main".into()),
            kind: "container".into(),
            platform: "linux/amd64".into(),
            cpus: 4,
            memory_mib: 4096,
            timeout_secs: 1800,
            wait_secs: 35,
        }],
    }];
    coord.state.elastic_targets = vec![wrq_api::types::ElasticGroupTarget {
        group: "gcp-small".into(),
        serving_hosts: 0,
        draining_hosts: 0,
        desired_hosts: 1,
        min_hosts: 0,
        max_hosts: 2,
        unmet_jobs: 1,
        host_hours_used_today: 0.0,
        max_host_hours_per_day: 24,
        spending_cap_reached: false,
        dry_run: true,
        reason: "unmet_demand".into(),
    }];
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", tmp.path(), "fixture").unwrap();
    http.poll(&mut coord).unwrap();
    let url = format!("http://{}/api/v1/status", http.address());
    let raw = ureq::get(&url).call().unwrap().into_string().unwrap();
    let body: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(body["peer_queues"][0]["peer_name"], "owner-site");
    assert_eq!(body["elastic_targets"][0]["group"], "gcp-small");
}

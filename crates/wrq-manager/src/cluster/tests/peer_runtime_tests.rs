//! Gate tests for the live coordinator peer runtime (`PeerRuntime`): two-coordinator `policy`
//! and `queue_sync` mirroring into `Manager.state.peer_queues`, failure/disconnect handling,
//! owner candidate collection, claim/connectivity timeout expiry, and `serve_pool_with_options`.

use crate::{
    peer_blob::PeerBlobRegistry,
    peer_executor::StealCandidate,
    peer_owner::ClaimableJobMeta,
    peer_queue_sync::{opaque_entry_id, PeerQueuePublisher, PeerQueueSyncConfig},
    peer_runtime::{collect_owner_candidates, PeerRuntime, PeerRuntimeConfig, PeerRuntimeEntry},
    pool_config::{load_configured_pool, IrohRelayConfig, SpillDestination, StealConfig},
    serve_pool_with_options, ArchiveLimits, IrohPoolOptions, Job, Manager, QuicPoolOptions, Source,
    SqliteStore,
};
use iroh_base::SecretKey;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tempfile::TempDir;
use wrq_api::{
    peer::types::{ClaimRequest, Kind as PeerKind, PolicySummary},
    types::PeerQueueEntry,
};
use wrq_core::{
    HostConfig, JobId, JobKind, JobRequest, Ledger, Pool, PoolHost, PoolJob, UnixMillis,
};
use wrq_runner::Phase;

fn host_config() -> HostConfig {
    HostConfig::parse(
        "[cpus]\ntla=[0,1,2,3]\ngeneral=[4,5]\n[memory]\ntotal='32GiB'\nreserve='1GiB'\n",
    )
    .unwrap()
}

fn make_pool(name: &str, platform: &str) -> Pool {
    let host = PoolHost {
        name: name.into(),
        context: "local".into(),
        container: "wrq-runner".into(),
        platform: platform.into(),
        kinds: vec![JobKind::Container, JobKind::Tla, JobKind::Quint],
        accept: None,
        ledger: Ledger::new(host_config()),
        volumes: BTreeSet::new(),
        available: true,
    };
    Pool::new(vec![host], 100).unwrap()
}

fn make_coord(dir: &TempDir, name: &str) -> Manager<SqliteStore> {
    let store = SqliteStore::open(&dir.path().join(format!("{name}.sqlite"))).unwrap();
    Manager::open_pool(
        store,
        dir.path().join(format!("{name}-root")),
        make_pool(name, "linux/amd64"),
        30_000,
    )
    .unwrap()
}

fn make_job(
    id: &str,
    name: &str,
    repository: Option<&str>,
    forge: Option<(&str, &str)>,
    job_file: &str,
) -> Job {
    let forgejo = forge.map(|(url, proj)| {
        serde_json::json!({
            "forge": url,
            "repo_id": 1,
            "run_id": 2,
            "project": proj,
            "resolved_repository": false
        })
    });
    serde_json::from_value(serde_json::json!({
        "id": id,
        "source": Source {
            project: "wrq".into(),
            worktree: "/tmp/wt".into(),
            agent: None,
            branch: Some("main".into()),
            repository: repository.map(str::to_owned),
            owner: None,
        },
        "forgejo": forgejo,
        "name": name,
        "job_file": job_file,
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

fn container_policy() -> PolicySummary {
    PolicySummary {
        kinds: vec![PeerKind::Container],
        platforms: vec!["linux/amd64".into()],
        max_cpus: 4,
        max_memory_mib: 8192,
        forge_jobs: false,
        privileged: false,
    }
}

// r[verify cluster.peer-sync]
// r[verify cluster.peer-freshness]
#[tokio::test(start_paused = true)]
async fn peer_runtime_syncs_two_coordinators_and_handles_disconnect() {
    let dir = TempDir::new().unwrap();
    let mut coord_a = make_coord(&dir, "site-a");
    let mut coord_b = make_coord(&dir, "site-b");

    coord_a
        .state
        .pool
        .as_mut()
        .unwrap()
        .submit(PoolJob {
            request: JobRequest {
                id: JobId::new("j-rt-1"),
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
    coord_a.state.jobs.insert(
        "j-rt-1".into(),
        make_job(
            "j-rt-1",
            "gate",
            Some("https://github.com/martynovs/wrq.git"),
            None,
            "",
        ),
    );

    let key_a = SecretKey::generate();
    let id_a = key_a.public();
    let key_b = SecretKey::generate();
    let id_b = key_b.public();

    let clock = Arc::new(AtomicU64::new(50_000));
    let clock_b = Arc::clone(&clock);
    let mut rt_b = PeerRuntime::start_with_clock(
        PeerRuntimeConfig {
            secret_key: key_b,
            relay: IrohRelayConfig::Disabled,
            peers: vec![PeerRuntimeEntry {
                id: id_a,
                name: "site-a".into(),
                policy: container_policy(),
                explicit_addr: None,
            }],
            sync: PeerQueueSyncConfig::default(),
            steal: StealConfig::default(),
            spill_order: vec![SpillDestination::Local],
        },
        Arc::new(move || clock_b.load(Ordering::Relaxed)),
    )
    .unwrap();

    let clock_a = Arc::clone(&clock);
    let mut rt_a = PeerRuntime::start_with_clock(
        PeerRuntimeConfig {
            secret_key: key_a,
            relay: IrohRelayConfig::Disabled,
            peers: vec![PeerRuntimeEntry {
                id: id_b,
                name: "site-b".into(),
                policy: container_policy(),
                explicit_addr: Some(rt_b.addr()),
            }],
            sync: PeerQueueSyncConfig::default(),
            steal: StealConfig::default(),
            spill_order: vec![SpillDestination::Local, SpillDestination::Peers],
        },
        Arc::new(move || clock_a.load(Ordering::Relaxed)),
    )
    .unwrap();

    let mut synced = false;
    let mut now = 50_000u64;
    for _ in 0..40 {
        clock.store(now, Ordering::Relaxed);
        rt_a.tick(&mut coord_a, now);
        rt_b.tick(&mut coord_b, now);
        if coord_b
            .state
            .peer_queues
            .first()
            .is_some_and(|q| q.peer_name == "site-a" && !q.entries.is_empty())
        {
            synced = true;
            break;
        }
        now += 5_000;
        tokio::time::advance(Duration::from_secs(5)).await;
        wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    }
    assert!(synced, "expected site-b to receive site-a's queue_sync");
    assert!(!coord_b.state.peer_queues[0].stale);
    assert_eq!(
        coord_b.state.peer_queues[0].entries[0].project,
        "https://github.com/martynovs/wrq"
    );
    assert_eq!(coord_b.state.peer_queues[0].entries[0].job_name, "gate");
    assert_eq!(
        coord_b.state.peer_queues[0].entries[0].branch.as_deref(),
        Some("main")
    );

    // Wait until site-a drains the QueueSyncAcked event before shutting down site-b.
    let mut acked = false;
    for _ in 0..40 {
        now += 500;
        clock.store(now, Ordering::Relaxed);
        rt_a.tick(&mut coord_a, now);
        if !rt_a.has_in_flight_sync(id_b) {
            acked = true;
            break;
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(25));
    }
    assert!(acked, "QueueSyncAcked should drain before shutdown");

    // PolicyFailed retry path: unreachable peer (no explicit addr, relay disabled) fails fast.
    let unreachable_id = SecretKey::generate().public();
    let mut rt_unreach = PeerRuntime::start(PeerRuntimeConfig {
        secret_key: SecretKey::generate(),
        relay: IrohRelayConfig::Disabled,
        peers: vec![PeerRuntimeEntry {
            id: unreachable_id,
            name: "ghost".into(),
            policy: container_policy(),
            explicit_addr: None,
        }],
        sync: PeerQueueSyncConfig::default(),
        steal: StealConfig::default(),
        spill_order: vec![SpillDestination::Local, SpillDestination::Peers],
    })
    .unwrap();
    rt_unreach.tick(&mut coord_a, 50_000);
    assert!(rt_unreach.has_in_flight_policy(unreachable_id));
    let mut policy_cleared = false;
    for step in 1..=40u64 {
        wrq_runner::clock::sleep_blocking(Duration::from_millis(25));
        rt_unreach.tick(&mut coord_a, 50_000 + step * 500);
        if !rt_unreach.has_in_flight_policy(unreachable_id) {
            policy_cleared = true;
            break;
        }
    }
    assert!(policy_cleared, "PolicyFailed should clear in_flight_policy");

    // QueueSyncFailed path: once policy is known for an unreachable peer, push fails fast and clears in_flight_sync.
    rt_unreach.seed_policy_for_test(unreachable_id, container_policy());
    tokio::time::advance(Duration::from_millis(4_999)).await;
    rt_unreach.tick(&mut coord_a, 80_000);
    assert!(!rt_unreach.has_in_flight_sync(unreachable_id));
    tokio::time::advance(Duration::from_millis(1)).await;
    rt_unreach.tick(&mut coord_a, 49_000);
    assert!(
        rt_unreach.has_in_flight_sync(unreachable_id),
        "push to unreachable peer must be in flight"
    );
    let mut sync_cleared = false;
    for step in 1..=40u64 {
        wrq_runner::clock::sleep_blocking(Duration::from_millis(25));
        rt_unreach.tick(&mut coord_a, 80_000 + step * 500);
        if !rt_unreach.has_in_flight_sync(unreachable_id) {
            sync_cleared = true;
            break;
        }
    }
    assert!(sync_cleared, "QueueSyncFailed should clear in_flight_sync");

    rt_b.shutdown();
    rt_a.shutdown();
}

#[test]
fn collect_owner_candidates_and_expire_timeouts_cover_all_paths() {
    let dir = TempDir::new().unwrap();
    let mut coord = make_coord(&dir, "site-c");

    // Pool-less coordinator yields empty candidates.
    let store = SqliteStore::open(&dir.path().join("single.sqlite")).unwrap();
    let single =
        Manager::open(store, dir.path().join("single-root"), host_config(), 30_000).unwrap();
    assert!(collect_owner_candidates(&single, UnixMillis::from_millis(50_000)).is_empty());

    // Submit Container (with scratch + forgejo), Tla (with memory_mib), Quint (with memory_mib),
    // and an unsized Tla (memory_mib: None, should be skipped).
    let scratch_toml = "[jobs.gate]\nkind = \"container\"\ncompose = \"compose.yml\"\nservice = \"app\"\ncpus = 1\nmemory = \"512MiB\"\ntimeout = \"10m\"\nscratch = true\n";
    let jobs_to_add = vec![
        (
            "j-c",
            JobKind::Container,
            Some(1),
            Some(512),
            None,
            make_job(
                "j-c",
                "gate",
                Some("org/repo"),
                Some(("https://forge.example.com", "org/repo")),
                scratch_toml,
            ),
        ),
        (
            "j-tla",
            JobKind::Tla,
            Some(1),
            Some(1024),
            Some(vec!["linux/amd64".into()]),
            make_job("j-tla", "spec", None, None, ""),
        ),
        (
            "j-qnt",
            JobKind::Quint,
            Some(1),
            Some(1024),
            None,
            make_job("j-qnt", "qspec", None, None, ""),
        ),
        (
            "j-unsized",
            JobKind::Tla,
            None,
            None,
            None,
            make_job("j-unsized", "big", None, None, ""),
        ),
    ];
    for (id, kind, cpus, mem, platforms, job) in jobs_to_add {
        coord
            .state
            .pool
            .as_mut()
            .unwrap()
            .submit(PoolJob {
                request: JobRequest {
                    id: JobId::new(id),
                    kind,
                    size: matches!(kind, JobKind::Tla | JobKind::Quint)
                        .then_some(wrq_core::Size::Small),
                    cpus,
                    memory_mib: mem,
                    priority: None,
                },
                name: Some(job.name.clone()),
                source: None,
                platforms,
                volumes: BTreeSet::new(),
                pinned: None,
                requires_privileged: false,
                tmpfs_mib: 0,
                log_reserve_mib: 0,
                ci: false,
            })
            .unwrap();
        coord.state.jobs.insert(id.into(), job);
    }

    // Mark j-qnt as peer-working via handle_claim so it is excluded; j-c and j-tla remain.
    let peer_id = SecretKey::generate().public();
    let initial_cands = collect_owner_candidates(&coord, UnixMillis::from_millis(50_000));
    let qnt_cand = initial_cands
        .iter()
        .find(|c| c.job_id == "j-qnt")
        .unwrap()
        .clone();
    assert_eq!(qnt_cand.kind, PeerKind::Quint);

    let mut pub_for_claim = PeerQueuePublisher::new(PeerQueueSyncConfig {
        allow_model_checks: true,
        ..PeerQueueSyncConfig::default()
    });
    pub_for_claim.set_peer_policy(
        peer_id,
        PolicySummary {
            kinds: vec![PeerKind::Container, PeerKind::Tla, PeerKind::Quint],
            platforms: vec!["linux/amd64".into()],
            max_cpus: 4,
            max_memory_mib: 8192,
            forge_jobs: false,
            privileged: false,
        },
    );
    let blob_reg = PeerBlobRegistry::new();
    let claim_meta = ClaimableJobMeta {
        candidate: qnt_cand,
        archive_hash: format!("sha256:{}", "a".repeat(64)),
        archive_path: PathBuf::from("/tmp/fake.tar.gz"),
        project_selector: "wrq".into(),
        job_selector: "qspec".into(),
    };
    let (reply, offer) = coord
        .state
        .peer_owner
        .handle_claim(
            &pub_for_claim,
            &blob_reg,
            peer_id,
            &ClaimRequest {
                entry_id: opaque_entry_id(peer_id, "j-qnt"),
                placeholder_id: "ph-qnt".into(),
            },
            &[claim_meta],
            1_000,
        )
        .unwrap();
    assert!(reply.granted);
    assert!(offer.is_some());

    let cands = collect_owner_candidates(&coord, UnixMillis::from_millis(50_000));
    assert_eq!(cands.len(), 2);
    let c_cand = cands.iter().find(|c| c.job_id == "j-c").unwrap();
    assert_eq!(c_cand.project, "https://forge.example.com/org/repo");
    assert_eq!(c_cand.timeout_secs, 600);
    assert_eq!(c_cand.wait_secs, 49);
    assert!(
        collect_owner_candidates(&coord, UnixMillis::from_millis(999))
            .iter()
            .all(|c| c.wait_secs == 0)
    );
    assert!(c_cand.requires_host_local);
    assert_eq!(c_cand.platform, "linux/amd64");
    let tla_cand = cands.iter().find(|c| c.job_id == "j-tla").unwrap();
    assert_eq!(tla_cand.kind, PeerKind::Tla);
    assert_eq!(tla_cand.platform, "linux/amd64");

    // Reserve a steal placeholder on an idle executor coordinator so expire_timeouts expires
    // BOTH executor claim timeouts (on coord_exec) and owner stolen timeouts (on coord).
    let mut coord_exec = make_coord(&dir, "site-exec");
    let candidate = StealCandidate {
        peer_id: peer_id.to_string(),
        peer_name: "friend".into(),
        entry: PeerQueueEntry {
            entry_id: "ent-exec".into(),
            project: "wrq".into(),
            job_name: "gate".into(),
            branch: None,
            kind: "container".into(),
            platform: "linux/amd64".into(),
            cpus: 1,
            memory_mib: 512,
            timeout_secs: 600,
            wait_secs: 10,
        },
        host: "site-exec".into(),
        priority: 0,
    };
    let placeholder = coord_exec
        .state
        .peer_executor
        .reserve_placeholder(
            coord_exec.state.pool.as_mut().unwrap(),
            &StealConfig::default(),
            &candidate,
            "ph-exec",
        )
        .expect("placeholder reserved");
    coord_exec
        .state
        .peer_executor
        .mark_claimed(&placeholder.placeholder_id, "cl-exec", 1_000)
        .unwrap();
    coord.unsaved = false;
    coord_exec.unsaved = false;
    let mut rt = PeerRuntime::start(PeerRuntimeConfig {
        secret_key: SecretKey::generate(),
        relay: IrohRelayConfig::Disabled,
        peers: Vec::new(),
        sync: PeerQueueSyncConfig::default(),
        steal: StealConfig::default(),
        spill_order: vec![SpillDestination::Local],
    })
    .unwrap();
    // Advance past both 30 s claim timeout and 90 s stolen connectivity timeout.
    rt.tick(&mut coord, 200_000);
    rt.tick(&mut coord_exec, 200_000);
    assert!(coord.unsaved);
    assert!(coord_exec.unsaved);
}

// r[verify cluster.peer-transport]
#[test]
fn serve_pool_with_options_runs_peer_runtime_and_rejects_iroh_conflict() {
    let dir = TempDir::new().unwrap();
    let pool = make_pool("h1", "linux/amd64");
    let peer_cfg = PeerRuntimeConfig {
        secret_key: SecretKey::generate(),
        relay: IrohRelayConfig::Disabled,
        peers: Vec::new(),
        sync: PeerQueueSyncConfig::default(),
        steal: StealConfig::default(),
        spill_order: vec![SpillDestination::Local],
    };

    // Combining iroh runner hub + PeerRuntime is rejected immediately.
    let conflict = serve_pool_with_options(
        dir.path(),
        pool.clone(),
        30_000,
        ArchiveLimits::default(),
        Some(QuicPoolOptions {
            listen_addr: None,
            iroh: Some(IrohPoolOptions {
                secret_key: SecretKey::generate(),
                relay: IrohRelayConfig::Disabled,
                host_identities: BTreeMap::new(),
                enrollment: None,
            }),
            auth_token: "tok".into(),
        }),
        Some(peer_cfg.clone()),
        crate::ServiceShutdown::flag_only(&AtomicBool::new(true)),
    );
    let err = conflict.expect_err("iroh runner + peer runtime must fail");
    assert!(err.to_string().contains("iroh runner hub"), "err: {err}");

    // Exercise serve_inner_with_peer with a live PeerRuntime so sync_and_tick drives peer.tick().
    let loop_dir = TempDir::new().unwrap();
    let loop_shutdown = Arc::new(AtomicBool::new(false));
    let trigger = Arc::clone(&loop_shutdown);
    wrq_runner::io_runtime().spawn(async move {
        wrq_runner::clock::sleep(Duration::from_millis(60)).await;
        trigger.store(true, Ordering::Relaxed);
    });
    let mut rt = PeerRuntime::start(peer_cfg.clone()).unwrap();
    let remotes: crate::runner_transport::Runners = BTreeMap::new();
    crate::pool_service::serve_inner_with_peer(
        loop_dir.path(),
        crate::pool_service::claim_pool(loop_dir.path()).unwrap(),
        pool.clone(),
        30_000,
        ArchiveLimits::default(),
        &loop_shutdown,
        None,
        &remotes,
        None,
        Some(&mut rt),
    )
    .unwrap();
    rt.shutdown();

    // Starting serve_pool_with_options with non-iroh QUIC hub + peer_cfg exercises HubGuard::drop
    // and PeerRuntime startup/shutdown cleanly.
    let shutdown = AtomicBool::new(true);
    let _ = serve_pool_with_options(
        dir.path(),
        pool,
        30_000,
        ArchiveLimits::default(),
        Some(QuicPoolOptions {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            iroh: None,
            auth_token: "tok".into(),
        }),
        Some(peer_cfg),
        crate::ServiceShutdown::flag_only(&shutdown),
    );
}

#[test]
fn peer_runtime_config_builds_from_loaded_pool() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("h.toml"),
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let peer_id = SecretKey::generate().public();
    let pool_path = dir.path().join("pool.toml");
    fs::write(
        &pool_path,
        format!(
            "[mgr]\nkey_file = \"mgr.key\"\n\
             [[hosts]]\nname = \"h1\"\ncontext = \"local\"\nplatform = \"linux/amd64\"\n\
             kinds = [\"container\", \"tla\", \"quint\"]\nconfig = \"h.toml\"\n\
             [[elastic]]\nname = \"cloud\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\n\
             instance_group = \"mig\"\nplatform = \"linux/arm64\"\nhost_template = \"h.toml\"\n\
             min_hosts = 0\nmax_hosts = 2\n\
             [[peers]]\nname = \"friend\"\nid = \"{peer_id}\"\n\
             max_cpus = 4\nmax_memory = \"4GiB\"\nkinds = [\"container\", \"tla\", \"quint\"]\n\
             [peers.accept]\nprojects = [\"wrq\"]\njobs = [\"gate\"]\n"
        ),
    )
    .unwrap();
    let loaded = load_configured_pool(&pool_path).unwrap();
    let key = crate::load_mgr_secret_key(&pool_path, false)
        .unwrap()
        .unwrap();
    let cfg = PeerRuntimeConfig::from_configured_pool(key, &loaded);
    assert_eq!(cfg.peers.len(), 1);
    assert_eq!(cfg.peers[0].name, "friend");
    assert_eq!(cfg.peers[0].policy.max_cpus, 4);
    assert_eq!(cfg.peers[0].policy.max_memory_mib, 4096);
    assert_eq!(cfg.peers[0].policy.kinds.len(), 3);
    assert_eq!(
        cfg.peers[0].policy.platforms,
        vec!["linux/amd64".to_owned(), "linux/arm64".to_owned()]
    );
}

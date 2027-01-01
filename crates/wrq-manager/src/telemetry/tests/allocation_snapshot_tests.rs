use crate::allocation_recorder::Writer;
use crate::allocation_snapshot::capture;
use std::collections::BTreeSet;
use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger, Pool, PoolHost, PoolJob};

fn config() -> HostConfig {
    HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'")
        .unwrap()
}

fn request(id: &str, cpus: u32) -> JobRequest {
    JobRequest {
        id: JobId::new(id),
        kind: JobKind::Container,
        priority: None,
        cpus: Some(cpus),
        memory_mib: Some(512),
        size: None,
    }
}

#[test]
fn slow_recording_does_not_hold_snapshot_publication() {
    use std::{
        sync::{mpsc, Arc},
        time::Duration,
    };
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger = Ledger::new(config());
    let snapshots = crate::http::ListSnapshots::shared("host");
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let (entered, ready) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let mut published = Some(Arc::clone(&snapshots.lock().unwrap().snapshot));
    let path = dir.path().join("shutdown.sqlite");
    let idle = Arc::clone(&snapshots.lock().unwrap().idle);
    let mut writer = Writer::new(path.clone(), Arc::clone(&idle));
    let recorder = crate::allocation_recorder::spawn(Duration::ZERO, move || {
        if let Some(published) = published.take() {
            writer.tick(&published.load_full().unwrap(), "host", 5_000);
            entered.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(2)).unwrap();
        }
    });
    ready.recv_timeout(Duration::from_secs(1)).unwrap();
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    assert!(!path.exists());
    release.send(()).unwrap();
    drop(recorder);
    assert!(!path.exists(), "shutdown must not flush idle readings");
    assert_eq!(idle.allocations(5_000, 5_000).1.len(), 2);
}

#[test]
fn recording_thread_reads_published_snapshot() {
    use crate::sample_store::SampleStore;
    use std::{
        sync::{mpsc, Arc},
        time::Duration,
    };
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger = Ledger::new(config());
    let snapshots = crate::http::ListSnapshots::shared("host");
    coordinator
        .state
        .ledger
        .submit(request("queued", 1))
        .unwrap();
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let path = dir.path().join("thread.sqlite");
    let store = crate::sample_store::SqliteSampleStore::open(&path).unwrap();
    let locked = snapshots.lock().unwrap();
    let recorder = crate::allocation_recorder::start_with_interval(
        path,
        "host".into(),
        Arc::clone(&locked.snapshot),
        Arc::clone(&locked.idle),
        Duration::from_millis(10),
    );
    drop(locked);
    let (_send, wait) = mpsc::channel::<()>();
    let mut rows = Vec::new();
    for _ in 0..50 {
        let _timeout = wait.recv_timeout(Duration::from_millis(20));
        rows = store.read_allocations(0, i64::MAX).unwrap();
        if rows.len() >= 2 {
            break;
        }
    }
    drop(recorder);
    assert!(rows
        .iter()
        .any(|row| row.host_name == "host" && row.scope == "host"));
    assert!(rows
        .iter()
        .any(|row| row.host_name == "host" && row.scope == "pool"));
}

#[test]
fn recorder_recovers_after_failed_open_and_duplicate_sample() {
    use crate::sample_store::SampleStore;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.admit_all();
    let snapshot = crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "host");
    let path = dir.path().join("missing/metrics.sqlite");
    let mut writer = Writer::new(path.clone(), std::sync::Arc::default());
    writer.tick(&snapshot, "host", 5_000);
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    for time in [10_000, 10_000, 15_000] {
        writer.tick(&snapshot, "host", time);
    }
    let store = crate::sample_store::SqliteSampleStore::open(&path).unwrap();
    let rows = store.read_allocations(0, 15_000).unwrap();
    let times: Vec<_> = rows
        .iter()
        .filter(|r| r.scope == "host")
        .map(|r| r.ts_ms)
        .collect();
    assert_eq!(times, [10_000, 15_000]);
}

#[test]
fn queued_running_and_frozen_jobs_and_the_first_idle_tick_are_durable() {
    use crate::sample_store::{SampleStore, SqliteSampleStore};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = crate::fixtures::basic(dir.path()).unwrap();
    c.state.ledger = Ledger::new(config());
    let path = dir.path().join("active.sqlite");
    let store = SqliteSampleStore::open(&path).unwrap();
    let idle = std::sync::Arc::<super::idle::History>::default();
    let mut writer = Writer::new(path, idle.clone());
    let mut cache = crate::jobs::ListViewCache::default();
    writer.tick(&cache.publish(&mut c.state, "host"), "host", 5_000);
    assert_eq!(store.read_allocations(0, 5_000).unwrap(), []);

    c.state.ledger.submit(request("job-1", 1)).unwrap();
    writer.tick(&cache.publish(&mut c.state, "host"), "host", 10_000);
    assert_eq!(store.read_allocations(0, 10_000).unwrap().len(), 2);
    c.state.ledger.admit_all();
    writer.tick(&cache.publish(&mut c.state, "host"), "host", 15_000);
    let running = store.read_allocations(15_000, 15_000).unwrap();
    assert_eq!(running[0].figures.declared_cpus, 1);
    assert!(c.state.ledger.freeze(&JobId::new("job-1")));
    writer.tick(&cache.publish(&mut c.state, "host"), "host", 20_000);
    let frozen = store.read_allocations(20_000, 20_000).unwrap();
    assert_eq!(frozen[0].figures.declared_cpus, 0);
    assert_eq!(frozen[0].figures.declared_memory_mib, 512);

    c.state.ledger = Ledger::new(config());
    let empty = cache.publish(&mut c.state, "host");
    for tick in 5..=18 {
        writer.tick(&empty, "host", tick * 5_000);
    }
    let saved = store.read_allocations(25_000, 90_000).unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0].ts_ms, 25_000);
    assert_eq!(saved[0].figures.declared_memory_mib, 0);
    let stats = |history| {
        let mut result = serde_json::json!({});
        crate::stats_metrics::apply(&store, history, &mut result, 0, 90_000).unwrap();
        result["metrics"].clone()
    };
    let live = stats(&idle);
    assert_eq!(live["allocations"][0]["declared_cpus"]["mean"], 1.0 / 18.0);
    assert_eq!(live["allocations_since"], "1970-01-01T00:00:05.000Z");
    let restarted = stats(&super::idle::History::default());
    assert_eq!(restarted["allocations"][0]["declared_cpus"]["mean"], 0.25);
    assert_eq!(restarted["allocations_since"], "1970-01-01T00:00:10.000Z");
}

#[test]
fn idle_stats_preserve_each_host_and_pool_without_periodic_commits() {
    use crate::sample_store::SampleStore;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let host = |name: &str| PoolHost {
        name: name.into(),
        context: "default".into(),
        container: "runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(config()),
        volumes: BTreeSet::new(),
        available: true,
    };
    coordinator.state.pool = Some(Pool::new(vec![host("a"), host("b")], 0).unwrap());
    let snapshot = crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "local");
    let path = dir.path().join("allocation.sqlite");
    let store = crate::sample_store::SqliteSampleStore::open(&path).unwrap();
    let observer = rusqlite::Connection::open(&path).unwrap();
    let version = || {
        observer
            .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    let idle = std::sync::Arc::<super::idle::History>::default();
    let mut writer = Writer::new(path, idle.clone());
    for tick in 1..=36 {
        writer.tick(&snapshot, "local", tick * 5_000);
        if tick % 12 == 0 {
            store
                .retain(i64::try_from(tick * 5_000).unwrap(), 60_000, 120_000)
                .unwrap();
        }
    }
    assert_eq!(version(), before);
    assert_eq!(store.read_allocations(0, 180_000).unwrap(), []);
    let (since, rows) = idle.allocations(5_001, 60_000);
    assert_eq!(since, Some(5_000));
    assert_eq!(rows.len(), 4);
    for host in ["a", "b"] {
        for scope in ["host", "pool"] {
            let (row, count) = rows
                .iter()
                .find(|(row, _)| row.host_name == host && row.scope == scope)
                .unwrap();
            assert_eq!((row.ts_ms, *count), (10_000, 11));
        }
    }
    let later = 180_000 + 14 * 86_400_000;
    writer.tick(&snapshot, "local", later);
    assert_eq!(idle.allocations(0, later).0, Some(180_000));
}

#[test]
fn reloaded_tests_pool_does_not_supply_load_for_its_old_cpuset() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = crate::fixtures::basic(dir.path()).unwrap();
    let config = "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n";
    c.state.ledger.reload(HostConfig::parse(config).unwrap());
    assert_eq!(c.state.ledger.admit_all().len(), 1);
    let path = dir.path().join("host.toml");
    std::fs::write(&path, config.replace("[0,1]", "[0,1,2,3]")).unwrap();
    c.config_path = Some(path);
    c.reload_config().unwrap();
    assert_eq!(
        c.state.ledger.running()[0].tests_pool.as_ref().unwrap().ids,
        [0, 1]
    );
    c.state.ledger.cpu_loads = Some((
        wrq_core::UnixMillis::from_millis(5_000),
        [0, 1, 2, 3]
            .map(|id| (id, [if id < 2 { 95.0 } else { 5.0 }; 2]))
            .into(),
    ));
    let loads = capture(&c.state, "host", 5_000)
        .remove(0)
        .host
        .pool_loads
        .unwrap();
    assert_eq!(loads.tests.unwrap().avg10.to_bits(), 50.0_f64.to_bits());
    assert!(!loads.members.contains_key("job-1"));
}

#[test]
fn contention_attribution_follows_lent_borrowers() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = crate::fixtures::basic(dir.path()).unwrap();
    c.state.ledger.reload(HostConfig::parse("lend_tla_as_pool=true\n[cpus]\ntla=[8,9]\ngeneral=[0]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n").unwrap());
    crate::fixtures::submit(
        &mut c,
        crate::fixtures::container_submission("job-2").unwrap(),
        1000,
    )
    .unwrap();
    c.state.ledger.admit_all();
    c.state.ledger.cpu_loads = Some((
        wrq_core::UnixMillis::from_millis(5_000),
        [(0, [35.0; 2]), (8, [95.0; 2]), (9, [95.0; 2])].into(),
    ));
    let loads = |state: &crate::State| {
        capture(state, "host", 5_000)
            .remove(0)
            .host
            .pool_loads
            .unwrap()
    };
    assert!(!loads(&c.state).members["job-1"].lent);
    assert!(loads(&c.state).members["job-2"].lent);

    let borrower = c.state.jobs.get_mut("job-2").unwrap();
    borrower.lent_launch_cpus = Some(vec![0]);
    assert!(!loads(&c.state).members["job-2"].lent);

    // One borrower has moved successfully, but the ledger has not applied reclaim yet.
    let borrower = c.state.jobs.get_mut("job-2").unwrap();
    borrower.lent_move = Some(crate::model::LentMove {
        at_ms: 4_000,
        cpu_ids: vec![0],
    });
    let member = loads(&c.state).members["job-2"];
    assert_eq!(
        member,
        crate::allocation_snapshot::PoolMember {
            lent: false,
            since_ms: 4_000
        }
    );
}

#[test]
fn published_snapshot_captures_each_host_and_pool() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let host = |name: &str| PoolHost {
        name: name.into(),
        context: "default".into(),
        container: "runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(config()),
        volumes: BTreeSet::new(),
        available: true,
    };
    coordinator.state.pool = Some(Pool::new(vec![host("a"), host("b")], 0).unwrap());
    let snapshot = crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "local");
    assert_eq!(snapshot.running_count(), 0);
    let allocations = crate::allocation_snapshot::capture_snapshot(&snapshot, "local", 5_000);
    assert_eq!(allocations.len(), 2);
    for host in ["a", "b"] {
        let item = allocations
            .iter()
            .find(|item| item.host_name == host)
            .unwrap();
        assert_eq!(item.ts_ms, 5_000);
        assert!(item.pool.is_some());
    }
}

#[test]
fn snapshot_ratios_with_and_without_tests_pool() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    for pool in [false, true] {
        let mut saved = serde_json::to_value(config()).unwrap();
        if !pool {
            saved.as_object_mut().unwrap().remove("tests_pool");
        }
        coordinator.state.ledger = Ledger::new(serde_json::from_value(saved).unwrap());
        let empty = capture(&coordinator.state, "host", 1);
        assert_eq!(empty[0].host.ratio, Some(0.0));
        coordinator
            .state
            .ledger
            .submit(request("job-1", 1))
            .unwrap();
        coordinator.state.ledger.admit_all();
        let snapshots = capture(&coordinator.state, "host", 2);
        assert_eq!(snapshots[0].host.ratio, Some(0.5));
        assert_eq!(snapshots[0].host.declared_cpus, 1);
        assert_eq!(snapshots[0].pool.is_some(), pool);
        if let Some(pool) = &snapshots[0].pool {
            assert_eq!(pool.ratio, Some(0.5));
        }
    }
}

#[test]
fn snapshot_sums_use_and_declared_figures_for_the_host_and_pool() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger = Ledger::new(config());
    coordinator
        .state
        .ledger
        .submit(request("job-1", 1))
        .unwrap();
    coordinator.state.ledger.admit_all();
    coordinator.state.jobs.get_mut("job-1").unwrap().attempt = Some(crate::AttemptStatus {
        level_series: vec![],
        level_sequence: 0,
        facts: None,
        host: "host".into(),
        scratch_dir: None,
        started_ms: 1,
        timeout_ms: None,
        ended_ms: None,
        memory_limit: 512 << 20,
        usage: wrq_runner::ResourceUse {
            cpu_millis: 750,
            memory: 12345,
            ..Default::default()
        },
        last_output_at: None,
        steps: vec![],
        diagnostics: vec![],
        series: vec![],
        cpu_history: crate::model::CpuHistory::default(),
        frozen: false,
        overload_freeze: None,
        runner_instance: None,
        pause_requested: false,
        oom_reason: None,
        log_lines: None,
    });
    let snapshot = capture(&coordinator.state, "host", 50).remove(0);
    let published = crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "host");
    assert_eq!(
        crate::allocation_snapshot::capture_snapshot(&published, "host", 50),
        vec![snapshot.clone()]
    );
    assert_eq!(snapshot.ts_ms, 50);
    assert_eq!(snapshot.host_name, "host");
    for figures in [&snapshot.host, snapshot.pool.as_ref().unwrap()] {
        assert_eq!(figures.declared_cpus, 1);
        assert_eq!(figures.declared_memory_mib, 512);
        assert_eq!(figures.used_cpu_millis, 750);
        assert_eq!(figures.used_memory, 12345);
        assert_eq!(
            (figures.reclaims, figures.freezes, figures.frozen_usec),
            (0, 0, 0)
        );
    }
    assert!(coordinator.state.ledger.freeze(&JobId::new("job-1")));
    let frozen = capture(&coordinator.state, "host", 55).remove(0);
    for figures in [&frozen.host, frozen.pool.as_ref().unwrap()] {
        assert_eq!(figures.declared_cpus, 0);
        assert_eq!(figures.used_cpu_millis, 0);
        assert_eq!(figures.declared_memory_mib, 512);
        assert_eq!(figures.used_memory, 12345);
    }
}

#[test]
fn frozen_job_keeps_memory_but_releases_cpus() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.admit_all();
    assert!(coordinator.state.ledger.freeze(&JobId::new("job-1")));
    let snapshot = capture(&coordinator.state, "host", 2).remove(0);
    assert_eq!(snapshot.host.declared_cpus, 0);
    assert_eq!(snapshot.host.declared_memory_mib, 128);
    assert_eq!(snapshot.host.ratio, Some(0.0));
}

#[test]
fn host_ratio_includes_admissions_outside_the_tests_pool() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[2]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'\n").unwrap();
    let mut ledger = Ledger::new(config);
    ledger.submit(request("job-1", 1)).unwrap();
    ledger
        .submit(JobRequest {
            id: JobId::new("model"),
            kind: JobKind::Tla,
            priority: None,
            cpus: None,
            memory_mib: None,
            size: Some(wrq_core::Size::Small),
        })
        .unwrap();
    assert_eq!(ledger.admit_all().len(), 2);
    coordinator.state.ledger = ledger;
    let snapshot = capture(&coordinator.state, "host", 1).remove(0);
    assert_eq!(snapshot.host.declared_cpus, 2);
    assert_eq!(snapshot.host.ratio, Some(1.0));
    assert_eq!(snapshot.pool.unwrap().ratio, Some(0.5));
}

#[test]
fn waiting_candidates_are_per_host_not_pool() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let host = |name: &str| PoolHost {
        name: name.into(),
        context: "default".into(),
        container: "runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(config()),
        volumes: BTreeSet::new(),
        available: true,
    };
    let mut unavailable = host("c");
    unavailable.available = false;
    let mut pool = Pool::new(vec![host("a"), host("b"), unavailable], 0).unwrap();
    for h in pool.hosts.values_mut() {
        h.ledger.submit(request("running", 2)).unwrap();
        h.ledger.admit_all();
    }
    pool.submit(PoolJob {
        source: None,
        name: None,
        request: request("waiting", 1),
        platforms: None,
        volumes: BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    let mut memory = request("memory", 1);
    memory.memory_mib = Some(768);
    pool.submit(PoolJob {
        source: None,
        name: None,
        request: memory,
        platforms: None,
        volumes: BTreeSet::new(),
        pinned: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        requires_privileged: false,
        ci: false,
    })
    .unwrap();
    coordinator.state.pool = Some(pool);
    let snapshots = capture(&coordinator.state, "local", 1);
    let published = crate::jobs::ListViewCache::default().publish(&mut coordinator.state, "local");
    assert_eq!(
        crate::allocation_snapshot::capture_snapshot(&published, "local", 1),
        snapshots
    );
    assert_eq!(snapshots.len(), 3);
    for snapshot in snapshots {
        let count = usize::from(snapshot.host_name != "c");
        assert_eq!(snapshot.cpu_waiting, count);
        assert_eq!(snapshot.memory_waiting, count);
        assert!(snapshot.pool.is_some());
    }

    // Cover error branch of allocation_recorder::start_with_interval (open directory as sqlite file).
    let dir = tempfile::tempdir().unwrap();
    let snaps = std::sync::Arc::new(arc_swap::ArcSwapOption::new(Some(std::sync::Arc::new(
        published,
    ))));
    let recorder = crate::allocation_recorder::start_with_interval(
        dir.path().to_path_buf(),
        "local".into(),
        snaps,
        std::sync::Arc::default(),
        std::time::Duration::from_millis(10),
    );
    wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(40));
    drop(recorder);
}

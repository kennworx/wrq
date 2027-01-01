use super::*;
use crate::sample_store::{SampleStore, SqliteSampleStore};
use crate::thread_cpu::{CpuTime, ThreadCpu};
use rusqlite::Connection;

fn report(process: u64, groups: &[(&str, u64)]) -> ThreadCpuReport {
    let cpu = |cpu_millis| CpuTime {
        cpu_millis,
        minute_cpu_millis: None,
    };
    ThreadCpuReport {
        process: cpu(process),
        threads: groups
            .iter()
            .map(|&(name, ms)| ThreadCpu {
                name: name.into(),
                cpu: cpu(ms),
            })
            .collect(),
    }
}

#[test]
fn runner_usage_reconciles_exits_and_procfs_read_skew() {
    let previous = report(1000, &[("tick", 400), ("gone", 200)]);
    let current = report(1100, &[("tick", 420), ("gone", 230), ("new", 10)]);
    let counts = BTreeMap::from([("tick".into(), 1), ("new".into(), 1)]);
    let (process, rows) = reconcile(&previous, &current, &counts);
    assert_eq!(process, 100);
    assert_eq!(rows.values().map(|&(cpu, _)| cpu).sum::<u64>(), process);
    assert_eq!(rows["gone"], (30, 0));
    assert_eq!(rows["exited"], (40, 0));
    let (process, rows) = reconcile(
        &previous,
        &report(
            1011,
            &[("tick", 420), ("new", 13), ("exited", 7), ("gone", 200)],
        ),
        &counts,
    );
    assert!(rows.contains_key("exited (task)"));
    assert!(!rows.contains_key("gone"));
    assert_eq!(rows.values().map(|&(cpu, _)| cpu).sum::<u64>(), process);
    assert_eq!(rows["exited"], (0, 0));
}

fn record_test_minutes(samples: &[(u64, i64)]) -> Vec<(i64, i64)> {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let mut recorder = Recorder::new(dir.path(), &snapshots.lock().unwrap());
    let _store = SqliteSampleStore::open(&recorder.path).unwrap();
    let start = Instant::now();
    for &(elapsed, wall_ms) in samples {
        let now = start + Duration::from_secs(elapsed);
        if recorder.due(wall_ms) {
            recorder
                .observe(now, wall_ms, &report(elapsed * 5, &[]), &BTreeMap::new())
                .unwrap();
        }
    }
    let db = Connection::open(&recorder.path).unwrap();
    let mut query = db
        .prepare("SELECT ts_ms, process_cpu_ms FROM runner_usage ORDER BY ts_ms")
        .unwrap();
    query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn runner_usage_idle_minutes_are_live_but_only_minutes_with_work_survive_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = crate::fixtures::basic(dir.path()).unwrap();
    let empty = wrq_core::Ledger::new(c.state.ledger.config().clone());
    let queued = std::mem::replace(&mut c.state.ledger, empty);
    let snapshots = crate::http::ListSnapshots::shared("host");
    crate::http::publish_list_snapshot(&snapshots, &mut c);
    let mut recorder = Recorder::new(dir.path(), &snapshots.lock().unwrap());
    let idle = Arc::clone(&recorder.idle);
    let store = SqliteSampleStore::open(&recorder.path).unwrap();
    let db = Connection::open(&recorder.path).unwrap();
    let version = || {
        db.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let start = Instant::now();
    let mut sample = |minute: u64| {
        recorder
            .observe(
                start + Duration::from_secs(minute * 60),
                i64::try_from(minute * 60_000).unwrap(),
                &report(minute * 50, &[("tick", minute * 40)]),
                &BTreeMap::from([("tick".into(), 1)]),
            )
            .unwrap();
    };
    let before = version();
    for minute in 0..=3 {
        sample(minute);
    }
    assert_eq!(version(), before);
    let latest = idle.latest().unwrap();
    assert_eq!(latest.sampled_at, "1970-01-01T00:02:00.000Z");
    assert_eq!(latest.queue_running, Some(0));
    assert_eq!(latest.thread_groups[0].cpu_ms, 40);
    let empty = std::mem::replace(&mut c.state.ledger, queued);
    crate::http::publish_list_snapshot(&snapshots, &mut c);
    c.state.ledger = empty;
    crate::http::publish_list_snapshot(&snapshots, &mut c);
    sample(4);
    let after_work = version();
    assert_ne!(before, after_work);
    sample(5);
    assert_eq!(version(), after_work);
    let stats = store.runner_usage_stats(300_000, &idle).unwrap().unwrap();
    assert_eq!(
        (
            stats.hour.minutes,
            stats.hour.process_cpu_ms,
            stats.hour.exited_cpu_ms
        ),
        (4, 200, 40)
    );
    let restarted = store
        .runner_usage_stats(300_000, &crate::telemetry::idle::History::default())
        .unwrap()
        .unwrap();
    assert_eq!(
        (restarted.day.minutes, restarted.day.process_cpu_ms),
        (1, 50)
    );
    assert_eq!(
        crate::runner_usage_read::latest(dir.path())
            .unwrap()
            .unwrap()
            .sampled_at,
        "1970-01-01T00:03:00.000Z"
    );
    sample(1444);
    sample(1445);
    assert_eq!(idle.minutes(0, 300_000), []);
}

#[test]
fn runner_usage_boundary_discards_an_initial_55_second_fragment() {
    assert_eq!(
        record_test_minutes(&[(0, 8_000), (55, 63_000), (115, 123_000)]),
        [(60_000, 300)]
    );
}

#[test]
fn runner_usage_boundary_discards_a_wall_clock_step() {
    // Arm at 12:00:00, then jump +8 seconds after the 12:00:50 observation.
    assert_eq!(
        record_test_minutes(&[
            (0, 3_595_000),
            (5, 3_600_000),
            (55, 3_650_000),
            (60, 3_663_000),
            (120, 3_723_000)
        ]),
        [(3_660_000, 300)]
    );
}

fn test_minute<'a>(
    ts_ms: i64,
    build: &'a str,
    process_cpu_ms: u64,
    threads: &'a Rows,
) -> UsageMinute<'a> {
    UsageMinute {
        ts_ms,
        build,
        process_cpu_ms,
        gauges: Gauges::default(),
        threads,
        paths: &[],
    }
}

fn retain_at(store: &SqliteSampleStore, now: i64) {
    store
        .retain(DAY_MS + now - 60_000, 0, DAY_MS + 10_800_000)
        .unwrap();
}

#[test]
fn runner_path_usage_records_only_active_minute_deltas_and_retains_them() {
    use crate::http_route_costs::Measurement;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let mut recorder = Recorder::new(dir.path(), &snapshots.lock().unwrap());
    let store = SqliteSampleStore::open(&recorder.path).unwrap();
    let start = Instant::now();
    let mut sample = |seconds: u64| {
        recorder
            .observe(
                start + Duration::from_secs(seconds),
                i64::try_from(seconds * 1000).unwrap(),
                &report(seconds, &[]),
                &BTreeMap::new(),
            )
            .unwrap();
    };
    let record = |path, status, bytes| {
        Measurement::start(Instant::now()).finish(path, status, bytes);
    };
    let job = "/api/v1/jobs/private-id?token=private-token";
    sample(55);
    record(job, 200, 999);
    sample(60);
    for _ in 0..3 {
        record(job, 200, 5);
    }
    record(job, 404, 6);
    record("/api/v1/status", 200, 7);
    record("/api/v1/hosts", 402, 8);
    let stream =
        Measurement::start(Instant::now()).finish("/api/v1/jobs/private-id/log/raw", 200, 0);
    sample(120);
    stream.add(87);
    record(job, 201, 31);
    sample(180);
    sample(240);

    let db = Connection::open(dir.path().join(crate::sample_store::FILE)).unwrap();
    let read = |sql| {
        db.prepare(sql)
            .unwrap()
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let entry = |ts, path: &str, status: &str, count, bytes| {
        (ts, path.to_owned(), status.to_owned(), count, bytes)
    };
    assert_eq!(
        read("SELECT ts_ms, path, status, requests, bytes FROM runner_path_usage ORDER BY 1,2,3"),
        [
            entry(60_000, "/api/v1/hosts", "4xx", 1, 8),
            entry(60_000, "/api/v1/jobs/{id}", "2xx", 3, 15),
            entry(60_000, "/api/v1/jobs/{id}", "4xx", 1, 6),
            entry(60_000, "/api/v1/jobs/{id}/log/raw", "2xx", 1, 0),
            entry(60_000, "/api/v1/status", "2xx", 1, 7),
            entry(120_000, "/api/v1/jobs/{id}", "2xx", 1, 31),
            entry(120_000, "/api/v1/jobs/{id}/log/raw", "2xx", 0, 87),
        ]
    );
    let bytes_only: (i64, i64, i64) = db
        .query_row(
            "SELECT cpu_us, p50_us, p99_us FROM runner_path_usage WHERE requests = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(bytes_only, (0, 0, 0));
    for now in [120_000, 180_000, 240_000] {
        retain_at(&store, now);
    }
    let empty: [(i64, String, String, i64, i64); 0] = [];
    assert_eq!(
        read("SELECT ts_ms, path, status, requests, bytes FROM runner_path_usage"),
        empty
    );
    assert_eq!(read("SELECT hour_ms, path, status, requests, bytes FROM runner_path_usage_rollups ORDER BY 1,2,3"), [
        entry(0, "/api/v1/hosts", "4xx", 1, 8), entry(0, "/api/v1/jobs/{id}", "2xx", 4, 46),
        entry(0, "/api/v1/jobs/{id}", "4xx", 1, 6), entry(0, "/api/v1/jobs/{id}/log/raw", "2xx", 1, 87),
        entry(0, "/api/v1/status", "2xx", 1, 7),
    ]);
    retain_at(&store, 14_460_000);
    assert_eq!(
        read("SELECT hour_ms, path, status, requests, bytes FROM runner_path_usage_rollups"),
        empty,
    );
}

#[test]
fn runner_usage_stats_keeps_exact_windows_when_job_raw_retention_is_zero() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join(crate::sample_store::FILE);
    let store = SqliteSampleStore::open(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    let now = 2 * DAY_MS + 41 * 60_000;
    db.execute(
        "WITH RECURSIVE minutes(ts) AS (VALUES (?1 - 86_460_000) UNION ALL
             SELECT ts + 60_000 FROM minutes WHERE ts + 60_000 < ?1)
         INSERT INTO runner_usage SELECT ts, 'fixture', 20, NULL, 1, NULL, NULL, NULL FROM minutes",
        [now],
    )
    .unwrap();
    db.execute_batch("INSERT INTO runner_thread_usage SELECT ts_ms, 'exited', 5, 0 FROM runner_usage;
                      INSERT INTO runner_thread_usage SELECT ts_ms, 'tick', 15, 1 FROM runner_usage;
                      INSERT INTO runner_path_usage SELECT ts_ms, '/api/v1/jobs', '2xx', 1, 100, 7, 3, 3 FROM runner_usage;").unwrap();
    store.retain(now, 0, 3 * DAY_MS).unwrap();
    let stats = store
        .runner_usage_stats(
            u64::try_from(now).unwrap(),
            &crate::telemetry::idle::History::default(),
        )
        .unwrap()
        .unwrap();
    for (window, minutes) in [(stats.hour, 60), (stats.day, 1440)] {
        assert_eq!(window.minutes, minutes);
        assert_eq!(window.process_cpu_ms, 20 * minutes);
        assert_eq!(window.exited_cpu_ms, 5 * minutes);
        assert_eq!(window.thread_groups.first().unwrap().cpu_ms, 15 * minutes);
        assert_eq!(window.top_paths.first().unwrap().cpu_us, 100 * minutes);
    }
}

#[test]
fn runner_usage_retains_with_its_own_watermark() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join(crate::sample_store::FILE);
    let store = SqliteSampleStore::open(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    let rows = BTreeMap::from([("exited".into(), (5, 0)), ("tick".into(), (15, 1))]);
    for ts in [0, 60_000, 120_000] {
        store
            .write_runner_usage(&test_minute(ts, "test", 20, &rows))
            .unwrap();
    }
    retain_at(&store, 120_000);
    retain_at(&store, 180_000);
    store
        .write_runner_usage(&test_minute(60_000, "test", 20, &rows))
        .unwrap();
    retain_at(&store, 180_000);
    let scalar = |sql| {
        db.query_row::<i64, _, _>(sql, [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(scalar("SELECT sum(process_cpu_ms) FROM runner_usage"), 20);
    assert_eq!(scalar("SELECT count(*) FROM runner_thread_usage"), 2);
    assert_eq!(
        scalar("SELECT sum(process_cpu_ms) FROM runner_usage_rollups"),
        40
    );
    assert_eq!(
        scalar("SELECT sum(cpu_ms) FROM runner_thread_usage_rollups"),
        40
    );
    retain_at(&store, 14_460_000);
    assert_eq!(scalar("SELECT count(*) FROM runner_usage_rollups"), 0);
    assert_eq!(
        scalar("SELECT count(*) FROM runner_thread_usage_rollups"),
        0
    );
}

#[test]
fn runner_usage_minute_is_atomic_and_does_not_replace_a_duplicate() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join(crate::sample_store::FILE);
    let store = SqliteSampleStore::open(&path).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER reject BEFORE INSERT ON runner_thread_usage BEGIN SELECT RAISE(ABORT, 'no'); END;").unwrap();
    let rows = BTreeMap::from([("exited".into(), (10, 0))]);
    let at = 1_700_000_060_123;
    let minute = test_minute(at, "first", 10, &rows);
    store.write_runner_usage(&minute).unwrap_err();
    assert!(!db
        .prepare("SELECT 1 FROM runner_usage")
        .unwrap()
        .exists([])
        .unwrap());
    db.execute_batch("DROP TRIGGER reject").unwrap();
    store.write_runner_usage(&minute).unwrap();
    store
        .write_runner_usage(&test_minute(at, "second", 20, &Rows::new()))
        .unwrap();
    let stored: (i64, i64) = db
        .query_row(
            "SELECT ts_ms, process_cpu_ms FROM runner_usage",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored, (at, 10));
    let latest = crate::runner_usage_read::latest(dir.path())
        .unwrap()
        .unwrap();
    assert_eq!(latest.sampled_at, "2023-11-14T22:14:20.123Z");
    assert_eq!(latest.build, "first");
}

#[test]
fn latest_runner_usage_refuses_legacy_samples_even_if_usage_tables_match() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join(crate::sample_store::FILE);
    let at = 1_700_000_060_123;
    SqliteSampleStore::open(&path)
        .unwrap()
        .write_runner_usage(&test_minute(at, "old", 10, &Rows::new()))
        .unwrap();
    let db = Connection::open(&path).unwrap();
    db.pragma_update(None, "user_version", 0).unwrap();
    drop(db);
    let before = fs::read(&path).unwrap();

    let error = crate::runner_usage_read::latest(dir.path()).unwrap_err();
    assert!(error
        .to_string()
        .contains("use a fresh samples.sqlite database"));
    assert_eq!(fs::read(path).unwrap(), before);
}

#[cfg(target_os = "linux")]
#[test]
fn runner_usage_samples_without_state_lock_on_an_84_thread_fixture() {
    use crate::thread_cpu::{parse, sample, History};
    use std::sync::Barrier;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let locked = snapshots.lock().unwrap();
    let mut recorder = Recorder::new(dir.path(), &locked);
    let mut history = History::default();
    let ready = Arc::new(Barrier::new(83));
    let stop = Arc::new(Barrier::new(83));
    let threads: Vec<_> = (0..82)
        .map(|_| {
            let (ready, stop) = (Arc::clone(&ready), Arc::clone(&stop));
            std::thread::Builder::new()
                .name("fixture".into())
                .spawn(move || {
                    ready.wait();
                    stop.wait();
                })
                .unwrap()
        })
        .collect();
    ready.wait();
    let cpu_ticks = || {
        parse(&fs::read_to_string("/proc/thread-self/stat").unwrap())
            .unwrap()
            .2
    };
    let start = Instant::now();
    assert!(sample(&mut history, Some(&mut recorder), start, 55_000).is_some());
    let before = cpu_ticks();
    for second in (0..=8 * 60).step_by(5) {
        // Exercise both classes on the sampled routes, not an empty HTTP counter.
        for path in [
            "/api/v1/jobs",
            "/api/v1/hosts",
            "/api/v1/status",
            "/api/v1/client/version",
        ] {
            for status in [200, 404] {
                crate::http_route_costs::Measurement::start(Instant::now())
                    .finish(path, status, 80);
            }
        }
        assert!(sample(
            &mut history,
            Some(&mut recorder),
            start + Duration::from_secs(second + 5),
            60_000 + second * 1000
        )
        .is_some());
    }
    let elapsed = (cpu_ticks() - before + 1) * 10;
    stop.wait();
    for thread in threads {
        thread.join().unwrap();
    }
    let db = Connection::open(&recorder.path).unwrap();
    let rows: i64 = db.query_row("SELECT count(*) FROM runner_usage WHERE threads >= 84 AND rss_mib > 0 AND open_connections >= 0 AND queue_running IS NOT NULL AND queue_waiting IS NOT NULL", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 8);
    let paths: i64 = db
        .query_row("SELECT count(*) FROM runner_path_usage", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(paths, 8 * 8);
    let drift: i64 = db.query_row("SELECT count(*) FROM runner_usage p WHERE p.process_cpu_ms != (SELECT sum(cpu_ms) FROM runner_thread_usage t WHERE t.ts_ms = p.ts_ms)", [], |row| row.get(0)).unwrap();
    assert_eq!(drift, 0);
    drop(locked);
    println!("sampler thread CPU at 5 s cadence with process, thread and path minute writes: <= {elapsed} ms per 480 s");
    assert!(elapsed < 2400);
}

#[cfg(target_os = "linux")]
#[test]
fn runner_usage_skips_partial_minutes_and_keeps_live_report_when_sqlite_fails() {
    use crate::thread_cpu::{sample, History};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let mut recorder = Recorder::new(dir.path(), &snapshots.lock().unwrap());
    fs::create_dir(&recorder.path).unwrap();
    let mut history = History::default();
    let start = Instant::now();
    for (elapsed, ts) in [(0, 55_000), (5, 60_000), (65, 120_000), (125, 300_000)] {
        assert!(sample(
            &mut history,
            Some(&mut recorder),
            start + Duration::from_secs(elapsed),
            ts
        )
        .is_some());
    }
    fs::remove_dir(&recorder.path).unwrap();
    assert!(sample(
        &mut history,
        Some(&mut recorder),
        start + Duration::from_secs(185),
        360_000
    )
    .is_some());
    let db = Connection::open(&recorder.path).unwrap();
    let ts: i64 = db
        .query_row("SELECT ts_ms FROM runner_usage", [], |row| row.get(0))
        .unwrap();
    assert_eq!(ts, 300_000);
}

#[cfg(target_os = "linux")]
#[test]
fn runner_usage_counts_connected_tcp_descriptors_but_not_listeners() {
    use std::net::{TcpListener, TcpStream};
    let before = open_connections().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    assert_eq!(open_connections(), Some(before));
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, _) = listener.accept().unwrap();
    assert_eq!(open_connections(), Some(before + 2));
    drop((client, server));
}

#[test]
fn runner_usage_pages_for_seven_days() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join(crate::sample_store::FILE);
    let _store = SqliteSampleStore::open(&path).unwrap();
    let db = Connection::open(path).unwrap();
    let pragma = |name| {
        db.pragma_query_value(None, name, |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = pragma("page_count");
    db.execute_batch("WITH RECURSIVE minutes(n) AS (VALUES (0) UNION ALL SELECT n+1 FROM minutes WHERE n < 10079)
                      INSERT INTO runner_usage SELECT n*60000, 'fixture', 18500, 375, 84, 40, 8, 3 FROM minutes;
                      WITH RECURSIVE groups(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM groups WHERE n < 24)
                      INSERT INTO runner_thread_usage SELECT ts_ms, printf('thread-group-%02d', n), 750, 3 FROM runner_usage CROSS JOIN groups;
                      INSERT INTO runner_thread_usage SELECT ts_ms, 'exited', 500, 0 FROM runner_usage;
                      WITH routes(path) AS (VALUES ('/api/v1/jobs/{id}'), ('/api/v1/jobs/{id}/log/raw'), ('/api/v1/status'), ('/api/v1/hosts'),
                          ('/api/v1/client/replay'), ('/api/v1/client/submit'), ('/api/v1/client/version'), ('/api/v1/stats')),
                          classes(status) AS (VALUES ('2xx'), ('4xx'))
                      INSERT INTO runner_path_usage SELECT ts_ms, path, status, 80, 217_500, 912_000, 255, 8191 FROM runner_usage
                          CROSS JOIN routes CROSS JOIN classes;").unwrap();
    let bytes = (pragma("page_count") - before) * pragma("page_size");
    println!("7 days of process, 25 thread-group and 16 path/class rows per minute: {bytes} SQLite bytes");
    assert!(bytes < 20 * 1024 * 1024);
}

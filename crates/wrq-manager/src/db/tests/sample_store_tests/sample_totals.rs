fn sample(container: &str, total: Option<u64>) -> Sample {
    Sample {
        container: ContainerId {
            container_id: container.into(),
            job_id: "job".into(),
        },
        ts_ms: 100,
        cpu_usage: 1.25,
        memory_usage: 42,
        interval_ms: None,
        reading_count: None,
        cpu_max: None,
        memory_max: None,
        job_name: None,
        source_project: None,
        kind: None,
        host: None,
        pool: None,
        service: None,
        cpu_throttled_usec: None,
        cpu_pressure_usec: None,
        host_cpu_pressure: Vec::new(),
        memory_peak: None,
        final_cpu_usec: total,
        final_sample: false,
    }
}

#[test]
fn stats_snapshot_keeps_pool_and_host_totals_consistent_across_a_writer_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("samples.sqlite");
    let reader = SqliteSampleStore::open(&path).unwrap();
    let writer = SqliteSampleStore::open(&path).unwrap();
    let mut entry = sample("ci", None);
    entry.host = Some("host1".into());
    entry.pool = Some("tests".into());
    entry.ts_ms = 1;
    writer.write(&entry).unwrap();
    let (host, pool) = reader
        .read_snapshot(|store| {
            let host = store.window_totals(1, 2)?;
            entry.ts_ms = 2;
            writer.write(&entry)?;
            Ok((host, store.grouped_window_totals(1, 2, true)?))
        })
        .unwrap();
    assert!((host[0].cpu_hours - pool[0].cpu_hours).abs() < 1e-9);
    assert!(reader.window_totals(1, 2).unwrap()[0].cpu_hours > host[0].cpu_hours);
}

#[test]
fn pool_window_totals_keep_lent_tests_and_unattributed_use_separate() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let values = [
        ("host1", Some("lent"), 1_u32, 1),
        ("host1", Some("tests"), 2, 3),
        ("host1", None, 4, 7),
        ("remote", Some("tests"), 8, 1),
    ];
    for (index, (host, pool, usage, counter)) in values.into_iter().enumerate() {
        let mut entry = sample(if host == "host1" { "same" } else { "remote" }, None);
        entry.ts_ms = 60_000 + i64::try_from(index).unwrap() * 5_000;
        entry.host = Some(host.into());
        entry.pool = pool.map(str::to_owned);
        entry.cpu_usage = f64::from(usage);
        entry.memory_usage = u64::from(usage) << 30;
        entry.cpu_throttled_usec = Some(counter * 1_000_000);
        store.write(&entry).unwrap();
        assert_eq!(
            store
                .read(&entry.container, entry.ts_ms, entry.ts_ms)
                .unwrap(),
            [entry]
        );
    }
    let raw = store.grouped_window_totals(60_000, 119_999, true).unwrap();
    assert_eq!(raw.len(), 3);
    for (total, (host, pool, usage, seconds)) in raw.iter().zip([
        ("host1", "lent", 1, 1.0),
        ("host1", "tests", 2, 2.0),
        ("remote", "tests", 8, 1.0),
    ]) {
        assert_eq!(total.host.as_deref(), Some(host));
        assert_eq!(total.pool.as_deref(), Some(pool));
        assert!((total.cpu_hours * 720.0 - f64::from(usage)).abs() < 1e-9);
        assert!((total.memory_gib_hours * 720.0 - f64::from(usage)).abs() < 1e-9);
        assert!((total.throttled_seconds - seconds).abs() < 1e-9);
        assert!(!total.throttled_incomplete);
    }
    let host = store.window_totals(60_000, 119_999).unwrap();
    assert_eq!(host.len(), 2);
    assert!((host[0].cpu_hours * 720.0 - 7.0).abs() < 1e-9);
    assert!((host[0].throttled_seconds - 7.0).abs() < 1e-9);
    store.retain(180_000, 60_000, 180_000).unwrap();
    let rolled = store.grouped_window_totals(60_000, 119_999, true).unwrap();
    assert_eq!(rolled.len(), raw.len());
    for (total, raw) in rolled.iter().zip(raw) {
        assert_eq!(total.host, raw.host);
        assert_eq!(total.pool, raw.pool);
        assert!((total.cpu_hours - raw.cpu_hours).abs() < 1e-9);
        assert!((total.memory_gib_hours - raw.memory_gib_hours).abs() < 1e-9);
        assert!(total.throttled_incomplete);
    }
}

#[test]
fn pool_throttling_does_not_bridge_missing_boundary_counter() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    for (ts, pool, counter) in [
        (1, Some("lent"), Some(0)),
        (2, None, None),
        (3, Some("tests"), Some(3_000_000)),
        (4, Some("tests"), Some(4_000_000)),
    ] {
        let mut entry = sample("ci", None);
        entry.ts_ms = ts;
        entry.host = Some("host1".into());
        entry.pool = pool.map(str::to_owned);
        entry.cpu_throttled_usec = counter;
        store.write(&entry).unwrap();
    }
    let host = store.window_totals(1, 4).unwrap();
    assert!((host[0].throttled_seconds - 4.0).abs() < 1e-9);
    for from in [1, 3] {
        let pool = store.grouped_window_totals(from, 4, true).unwrap();
        let tests = pool
            .iter()
            .find(|row| row.pool.as_deref() == Some("tests"))
            .unwrap();
        assert!((tests.throttled_seconds - 1.0).abs() < 1e-9);
        assert!(tests.throttled_incomplete);
    }
}

#[test]
fn mixed_sample_intervals_weight_window_totals_and_rollups() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut first = sample("c", None);
    first.ts_ms = 60_000;
    first.cpu_usage = 1.0;
    first.memory_usage = 1 << 30;
    let mut second = first.clone();
    second.ts_ms = 70_000;
    second.cpu_usage = 3.0;
    second.memory_usage = 3 << 30;
    second.cpu_max = Some(8.0);
    second.memory_max = Some(8 << 30);
    second.interval_ms = Some(10_000);
    store.write_batch(&[first.clone(), second.clone()]).unwrap();
    assert_eq!(
        store.read(&first.container, 0, 100_000).unwrap(),
        vec![first.clone(), second]
    );
    let expected = 35.0 / 3600.0;
    assert!((store.window_totals(60_000, 70_000).unwrap()[0].cpu_hours - expected).abs() < 1e-9);
    assert!(
        (store.window_totals(60_000, 70_000).unwrap()[0].memory_gib_hours - expected).abs() < 1e-9
    );
    store.retain(180_000, 60_000, 240_000).unwrap();
    assert!((store.window_totals(60_000, 70_000).unwrap()[0].cpu_hours - expected).abs() < 1e-9);
    let rollup = store
        .read_rollups(&first.container, 60_000, 70_000)
        .unwrap()
        .remove(0);
    assert!((rollup.cpu_mean - 7.0 / 3.0).abs() < 1e-9);
    assert_eq!((rollup.cpu_max, rollup.memory_max), (8.0, 8 << 30));
}

#[test]
fn sample_host_starts_include_overlapping_rollups_and_unknown_hosts() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut old = sample("old", None);
    old.ts_ms = 60_001;
    old.host = Some("first".into());
    let mut recent = sample("recent", None);
    recent.ts_ms = 180_000;
    store.write_batch(&[old, recent]).unwrap();
    store.retain(180_000, 60_000, 240_000).unwrap();
    assert_eq!(
        store.sample_host_starts(90_000, 180_000).unwrap(),
        vec![(None, 180_000), (Some("first".into()), 60_000)]
    );
    assert_eq!(
        store.sample_host_starts(120_000, 180_000).unwrap(),
        vec![(None, 180_000)]
    );
}

#[test]
fn window_throttling_groups_container_job_and_host_and_ignores_nulls() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut rows = Vec::new();
    for (job, container, host, time, throttle) in [
        ("a", "same", "one", 100, Some(1_000_000)),
        ("a", "same", "one", 200, Some(4_000_000)),
        ("a", "same", "one", 150, None),
        ("b", "same", "one", 100, Some(2_000_000)),
        ("b", "same", "one", 200, Some(3_000_000)),
        ("c", "other", "two", 100, Some(8_000_000)),
        ("c", "other", "two", 200, None),
        ("d", "other", "two", 200, None),
    ] {
        let mut row = sample(container, None);
        row.container.job_id = job.into();
        row.host = Some(host.into());
        row.ts_ms = time;
        row.cpu_throttled_usec = throttle;
        rows.push(row);
    }
    store.write_batch(&rows).unwrap();
    let totals = store.window_totals(100, 200).unwrap();
    assert_eq!(totals[0].throttled_seconds, 7.0);
    assert_eq!(totals[1].throttled_seconds, 8.0);
    assert_eq!(store.window_totals(201, 300).unwrap(), []);
    assert_eq!(
        store.window_totals(150, 200).unwrap()[0].throttled_seconds,
        4.0
    );
}

#[test]
fn window_throttling_does_not_duplicate_baseline_when_host_changes() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut old = sample("container", None);
    old.ts_ms = 100;
    old.cpu_throttled_usec = Some(20_000_000);
    let mut new = old.clone();
    new.ts_ms = 200;
    new.host = Some("host1".into());
    new.cpu_throttled_usec = Some(30_000_000);
    store.write_batch(&[old, new]).unwrap();
    let totals = store.window_totals(100, 200).unwrap();
    assert_eq!(totals.len(), 2);
    assert_eq!(totals[0].throttled_seconds, 20.0);
    assert_eq!(totals[1].throttled_seconds, 10.0);
    assert_eq!(
        totals.iter().map(|row| row.throttled_seconds).sum::<f64>(),
        30.0
    );
    let mut previous = sample("container", None);
    previous.ts_ms = 90;
    previous.cpu_throttled_usec = Some(5_000_000);
    let mut last = previous.clone();
    last.ts_ms = 250;
    last.cpu_throttled_usec = Some(40_000_000);
    store.write_batch(&[previous, last]).unwrap();
    let totals = store.window_totals(100, 250).unwrap();
    assert_eq!(totals[0].throttled_seconds, 25.0);
    assert_eq!(totals[1].throttled_seconds, 10.0);
}

#[test]
fn throttling_uses_previous_counter_or_earlier_trace_baseline() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    // An earlier trace kept only as a rollup; with no watermark yet it adds no use.
    store
        .0
        .execute_batch(
            "INSERT INTO sample_rollups (job_id, container_id, minute_ms, host, host_known, cpu_mean, cpu_max, cpu_count, memory_mean, memory_max, memory_count) VALUES ('job', 'pruned', 0, 'c', 1, 0, 0, 0, 0, 0, 0);",
        )
        .unwrap();
    let mut batch = Vec::new();
    for (container, host, ts_ms, counter) in [
        ("short", "a", 150, Some(3_000_000)),
        ("long", "b", 90, Some(2_000_000)),
        ("long", "b", 99, Some(4_000_000)),
        ("long", "b", 150, Some(7_000_000)),
        ("pruned", "c", 110, Some(5_000_000)),
        ("pruned", "c", 150, Some(9_000_000)),
        ("null", "d", 90, None),
        ("null", "d", 110, Some(4_000_000)),
        ("null", "d", 150, Some(6_000_000)),
    ] {
        let mut row = sample(container, None);
        row.host = Some(host.into());
        row.ts_ms = ts_ms;
        row.cpu_throttled_usec = counter;
        batch.push(row);
    }
    store.write_batch(&batch).unwrap();
    let totals = store.window_totals(100, 200).unwrap();
    assert_eq!(
        totals
            .iter()
            .map(|total| total.throttled_seconds)
            .collect::<Vec<_>>(),
        vec![3.0, 3.0, 4.0, 2.0]
    );
}

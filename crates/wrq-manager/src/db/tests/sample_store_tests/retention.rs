// r[verify storage.sample-rollup]
// r[verify storage.metric-windows]
#[test]
fn retention_rolls_complete_minutes_atomically_and_reads_mixed_ranges() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut first = sample("one", None);
    first.ts_ms = 60_000;
    first.cpu_usage = 1.0;
    first.memory_usage = 10;
    let mut second = first.clone();
    second.ts_ms = 90_000;
    second.cpu_usage = 3.0;
    second.memory_usage = 30;
    let mut recent = first.clone();
    recent.ts_ms = 120_000;
    store
        .write_batch(&[first.clone(), second, recent.clone()])
        .unwrap();
    store.0.execute_batch("CREATE TRIGGER interrupt BEFORE DELETE ON samples BEGIN SELECT RAISE(ABORT, 'interrupted'); END;").unwrap();
    assert!(store.retain(180_000, 60_000, 300_000).is_err());
    assert_eq!(
        store
            .read_rollups(&first.container, 60_000, 119_999)
            .unwrap(),
        []
    );
    assert_eq!(store.read(&first.container, 0, 200_000).unwrap().len(), 3);
    store.0.execute_batch("DROP TRIGGER interrupt;").unwrap();
    store.retain(180_000, 60_000, 300_000).unwrap();
    let rollups = store
        .read_rollups(&first.container, 119_999, 120_000)
        .unwrap();
    assert_eq!(rollups.len(), 1);
    assert_eq!(
        (
            rollups[0].minute_start_ms,
            rollups[0].cpu_mean,
            rollups[0].cpu_max,
            rollups[0].cpu_count
        ),
        (60_000, 2.0, 3.0, 2)
    );
    assert_eq!(
        (
            rollups[0].memory_mean,
            rollups[0].memory_max,
            rollups[0].memory_count
        ),
        (20.0, 30, 2)
    );
    assert_eq!(
        store.read(&first.container, 120_000, 200_000).unwrap(),
        vec![recent]
    );
    store.retain(180_000, 60_000, 300_000).unwrap();
    assert_eq!(
        store
            .read_rollups(&first.container, 0, 119_999)
            .unwrap()
            .len(),
        1
    );
    store.retain(420_000, 60_000, 300_000).unwrap();
    assert_eq!(
        store.read_rollups(&first.container, 0, 119_999).unwrap(),
        []
    );
}

#[test]
fn retention_does_not_write_between_expirations() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("samples.sqlite");
    let store = SqliteSampleStore::open(&path).unwrap();
    let mut old = sample("old", None);
    old.ts_ms = 60_000;
    store.write(&old).unwrap();
    store
        .0
        .execute(
            "INSERT INTO runner_usage VALUES (60000,'test',42,NULL,1,NULL,0,1)",
            [],
        )
        .unwrap();
    let day = crate::runner_usage::DAY_MS;
    store.retain(day + 120_000, day, 2 * day).unwrap();
    let observer = rusqlite::Connection::open(&path).unwrap();
    let version = || {
        observer
            .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = version();
    for tick in 3..=5 {
        SqliteSampleStore::open(&path)
            .unwrap()
            .retain(day + tick * 60_000, day, 2 * day)
            .unwrap();
    }
    assert_eq!(version(), before);
    assert_eq!(store.read_rollups(&old.container, 0, day).unwrap().len(), 1);
    store.retain(3 * day, day, 2 * day).unwrap();
    assert_ne!(version(), before);
    assert_eq!(store.read_rollups(&old.container, 0, day).unwrap(), []);
}

#[test]
fn retention_keeps_signed_cutoffs_and_pre_epoch_minutes() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut before_cutoff = sample("one", None);
    before_cutoff.ts_ms = -60_001;
    let mut at_cutoff = before_cutoff.clone();
    at_cutoff.ts_ms = -60_000;
    store
        .write_batch(&[before_cutoff.clone(), at_cutoff.clone()])
        .unwrap();

    store
        .retain_ages(
            wrq_core::UnixMillis::from_millis(1),
            std::time::Duration::from_millis(2),
            std::time::Duration::from_mins(2),
        )
        .unwrap();
    let id = &before_cutoff.container;
    assert_eq!(store.read(id, -120_000, 0).unwrap(), [at_cutoff]);
    let rollups = store.read_rollups(id, -60_001, -60_001).unwrap();
    assert_eq!(rollups.len(), 1);
    assert_eq!(rollups[0].minute_start_ms, -120_000);

    // The existing signed adapter also accepts negative offsets.
    store.retain(-1, -1, 120_000).unwrap();
    assert_eq!(store.read(id, -120_000, 0).unwrap(), []);
    let rollups = store.read_rollups(id, -60_000, -1).unwrap();
    assert_eq!(rollups.len(), 1);
    assert_eq!(rollups[0].minute_start_ms, -60_000);
}

#[test]
fn a_retention_pass_committed_between_the_two_reads_of_a_snapshot_loses_no_minute() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("samples.sqlite");
    let reader = SqliteSampleStore::open(&path).unwrap();
    let maintainer = SqliteSampleStore::open(&path).unwrap();
    let mut value = sample("one", None);
    value.ts_ms = 60_000;
    let mut later = value.clone();
    later.ts_ms = 90_000;
    reader.write_batch(&[value.clone(), later]).unwrap();
    let (samples, rollups) = reader
        .snapshot(&value.container, 0, 200_000, || {
            maintainer.retain(180_000, 60_000, 300_000)
        })
        .unwrap();
    assert_eq!((samples.len(), rollups.len()), (2, 0), "the minute, once");
    assert_eq!(
        reader.read(&value.container, 0, 200_000).unwrap(),
        [],
        "the pass did commit: a read on its own after it finds no raw rows"
    );
    let (samples, rollups) = reader
        .read_with_rollups(&value.container, 0, 200_000)
        .unwrap();
    assert_eq!((samples.len(), rollups.len()), (0, 1));
    assert_eq!(rollups[0].cpu_count, 2);
}

// r[verify storage.sample-rollup]
#[test]
fn late_samples_merge_into_persisted_rollups_and_pruning_uses_indexes() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("samples.sqlite");
    let mut value = sample("one", None);
    value.ts_ms = 60_000;
    value.cpu_usage = 1.0;
    let store = SqliteSampleStore::open(&path).unwrap();
    store.write(&value).unwrap();
    store.retain(180_000, 60_000, 300_000).unwrap();
    drop(store);
    let store = SqliteSampleStore::open(&path).unwrap();
    value.cpu_usage = 3.0;
    store.write(&value).unwrap();
    store.retain(180_000, 60_000, 300_000).unwrap();
    let rows = store
        .read_rollups(&value.container, 60_000, 60_000)
        .unwrap();
    assert_eq!(
        (rows[0].cpu_mean, rows[0].cpu_max, rows[0].cpu_count),
        (2.0, 3.0, 2)
    );
    assert_eq!(
        store
            .read_rollups(&value.container, 120_000, 180_000)
            .unwrap(),
        []
    );
    assert_eq!(store.read_rollups(&value.container, 2, 1).unwrap(), []);
    for (table, column) in [("samples", "ts_ms"), ("sample_rollups", "minute_ms")] {
        let plan: String = store
            .0
            .query_row(
                &format!("EXPLAIN QUERY PLAN DELETE FROM {table} WHERE {column} < 100"),
                [],
                |row| row.get(3),
            )
            .unwrap();
        assert!(plan.contains("INDEX"), "{plan}");
    }
}

#[test]
fn retention_is_scheduled_without_waiting_for_a_database_writer() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join(super::FILE);
    let store = SqliteSampleStore::open(&path).unwrap();
    store.0.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut task = None;
    let mut last = wrq_core::UnixMillis::from_millis(0);
    super::maintenance_tick(
        dir.path(),
        wrq_core::UnixMillis::from_millis(120_000),
        std::time::Duration::ZERO,
        std::time::Duration::from_hours(24),
        &mut last,
        &mut task,
    );
    assert!(task.is_some());
    store.0.execute_batch("ROLLBACK").unwrap();
    task.take().unwrap().join().unwrap();

    let next = wrq_core::UnixMillis::from_millis(180_000);
    super::maintenance_tick(
        dir.path(),
        next,
        std::time::Duration::ZERO,
        std::time::Duration::from_hours(24),
        &mut last,
        &mut task,
    );
    assert_eq!(last, next);
    task.take().unwrap().join().unwrap();
}

#[test]
fn window_totals_cover_lagged_rollups_and_late_samples_by_host() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut old = sample("old", None);
    old.ts_ms = 60_000;
    old.host = Some("a".into());
    old.cpu_usage = 2.0;
    let now = 20 * 86_400_000;
    let mut recent = sample("new", None);
    recent.ts_ms = now - 60_000;
    recent.host = Some("b".into());
    recent.cpu_usage = 4.0;
    store.write_batch(&[old.clone(), recent.clone()]).unwrap();
    let totals = store.window_totals(0, now).unwrap();
    assert_eq!(totals.len(), 2);
    assert_eq!(totals[0].cpu_hours, 2.0 * 5.0 / 3600.0);
    store.0.execute_batch("CREATE TRIGGER interrupt_rollup BEFORE INSERT ON sample_rollups BEGIN SELECT RAISE(ABORT, 'failed'); END;").unwrap();
    assert!(store
        .retain(now, 14 * 86_400_000, 365 * 86_400_000)
        .is_err());
    assert_eq!(store.window_totals(0, now).unwrap(), totals);
    store
        .0
        .execute_batch("DROP TRIGGER interrupt_rollup;")
        .unwrap();
    store
        .retain(now, 14 * 86_400_000, 365 * 86_400_000)
        .unwrap();
    let mut retained = totals.clone();
    retained[0].throttled_incomplete = true;
    assert_eq!(store.window_totals(0, now).unwrap(), retained);
    assert_eq!(
        store.window_totals(60_000, 119_999).unwrap(),
        vec![retained[0].clone()]
    );
    assert_eq!(
        store.window_totals(now - 60_000, now).unwrap(),
        vec![totals[1].clone()]
    );
    store.write(&old).unwrap();
    let late = store.window_totals(0, now).unwrap();
    assert_eq!(late[0].cpu_hours, 4.0 * 5.0 / 3600.0);
    store
        .retain(now, 14 * 86_400_000, 365 * 86_400_000)
        .unwrap();
    assert_eq!(store.window_totals(0, now).unwrap(), late);
}

#[test]
fn retention_waits_until_a_minute_has_elapsed() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut task = None;
    let mut last = wrq_core::UnixMillis::from_millis(120_000);
    super::maintenance_tick(
        dir.path(),
        wrq_core::UnixMillis::from_millis(179_999),
        std::time::Duration::from_hours(14 * 24),
        std::time::Duration::from_hours(365 * 24),
        &mut last,
        &mut task,
    );
    assert!(task.is_none());
    assert_eq!(last.as_millis(), 120_000);
}

#[test]
fn retention_resumes_after_a_panicked_worker() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let store = SqliteSampleStore::open(&dir.path().join(super::FILE)).unwrap();
    let value = sample("one", None);
    store.write(&value).unwrap();
    let mut task = Some(std::thread::spawn(|| panic!("previous retention failed")));
    while !task.as_ref().unwrap().is_finished() {
        std::thread::yield_now();
    }

    let mut last = wrq_core::UnixMillis::from_millis(60_000);
    super::maintenance_tick(
        dir.path(),
        wrq_core::UnixMillis::from_millis(120_000),
        std::time::Duration::ZERO,
        std::time::Duration::from_hours(24),
        &mut last,
        &mut task,
    );
    task.unwrap().join().unwrap();
    assert_eq!(store.read(&value.container, 0, 1000).unwrap(), []);
    assert_eq!(
        store.read_rollups(&value.container, 0, 1000).unwrap().len(),
        1
    );
}

#[test]
fn retention_reports_an_unavailable_store() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut task = None;
    let mut last = wrq_core::UnixMillis::from_millis(0);
    super::maintenance_tick(
        &dir.path().join("missing"),
        wrq_core::UnixMillis::from_millis(120_000),
        std::time::Duration::from_hours(14 * 24),
        std::time::Duration::from_hours(365 * 24),
        &mut last,
        &mut task,
    );
    task.take().unwrap().join().unwrap();
    assert_eq!(last.as_millis(), 120_000);
}

// r[verify storage.metric-windows]
#[test]
fn scheduled_retention_uses_current_host_policy() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[metrics]\nraw_retention='0s'\nrollup_retention='1d'").unwrap();
    let coordinator = crate::Manager::open(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        1000,
    )
    .unwrap();
    let value = sample("one", None);
    coordinator
        .samples
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .write(&value)
        .unwrap();
    let epoch = wrq_core::UnixMillis::default();
    let mut last = epoch;
    let mut task = None;
    let at = wrq_core::UnixMillis::from_millis;
    super::maintain(&coordinator, at(59_999), &mut last, &mut task);
    assert_eq!(last, epoch);
    super::maintain(&coordinator, at(120_000), &mut last, &mut task);
    task.take().unwrap().join().unwrap();
    let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
    assert_eq!(store.read(&value.container, 0, 1000).unwrap(), []);
    assert_eq!(
        store.read_rollups(&value.container, 0, 1000).unwrap().len(),
        1
    );
    drop(store);
    super::maintain(&coordinator, at(120_001), &mut last, &mut task);
    assert_eq!(last, at(120_000));
}

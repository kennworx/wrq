#[test]
fn stored_profiles_select_recent_eligible_attempts_and_percentiles() {
    use crate::run_figures::FiguresKey;
    use wrq_core::CpuPercentile;
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let key = FiguresKey::Container {
        project: "p".into(),
        job: "test".into(),
    };
    let figures = crate::run_figures::figures(&[sample("c", None)]).unwrap();
    for (job, end, outcome, profile) in [
        ("a", 1, "passed", vec![Some(1.0), Some(8.0)]),
        ("b", 2, "failed", vec![Some(3.0)]),
        ("c", 3, "oom", vec![Some(2.0), Some(2.0)]),
        ("d", 4, "cancelled", vec![Some(9.0)]),
    ] {
        store
            .save_figures(job, 0, Some(&key), outcome, end, &figures)
            .unwrap();
        store.store_profile(job, 0, &profile).unwrap();
    }
    assert_eq!(
        store
            .last_profile(&key, 3, 3, CpuPercentile::Median, 4.0)
            .unwrap(),
        // Median of 8 and 2 is 5, then capped at 4 (not median of 4 and 2).
        Some(vec![Some(2.0), Some(4.0)])
    );
    assert_eq!(
        store
            .last_profile(&key, 2, 3, CpuPercentile::Median, 4.0)
            .unwrap(),
        None
    );
    assert_eq!(
        store
            .last_profile(&key, 3, 3, CpuPercentile::Peak, 4.0)
            .unwrap(),
        Some(vec![Some(3.0), Some(4.0)])
    );
}

#[test]
fn stored_profiles_handle_missing_attempts_gaps_and_errors() {
    use crate::run_figures::FiguresKey;
    use wrq_core::CpuPercentile;
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let key = FiguresKey::Container {
        project: "p".into(),
        job: "test".into(),
    };
    let figures = crate::run_figures::figures(&[sample("c", None)]).unwrap();
    store
        .save_figures("old", 0, Some(&key), "passed", 1, &figures)
        .unwrap();
    store
        .save_figures("new", 0, Some(&key), "passed", 2, &figures)
        .unwrap();
    store.store_profile("new", 0, &[None, Some(2.0)]).unwrap();
    store.store_profile("new", 0, &[Some(9.0)]).unwrap();
    assert_eq!(
        store
            .last_profile(&key, 2, 2, CpuPercentile::P90, 4.0)
            .unwrap(),
        None
    );
    assert_eq!(
        store
            .last_profile(&key, 2, 1, CpuPercentile::P90, 4.0)
            .unwrap(),
        Some(vec![None, Some(2.0)])
    );
    assert_eq!(
        store
            .last_profile(&key, 0, 0, CpuPercentile::P90, 4.0)
            .unwrap(),
        None
    );
    store
        .0
        .execute("UPDATE attempt_profiles SET buckets = 'bad'", [])
        .unwrap();
    assert!(store
        .last_profile(&key, 2, 1, CpuPercentile::Median, 4.0)
        .is_err());
    assert!(store.store_profile("x", u64::MAX, &[]).is_err());
    store.0.execute("DROP TABLE attempt_profiles", []).unwrap();
    assert!(store
        .last_profile(&key, 2, 1, CpuPercentile::Median, 4.0)
        .is_err());
    assert!(store.store_profile("x", 0, &[]).is_err());
}

#[test]
fn allocation_write_is_atomic_and_rejects_invalid_values() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut snapshot = AllocationSnapshot {
        ts_ms: 1,
        host_name: "host".into(),
        host: AllocationFigures::default(),
        pool: Some(AllocationFigures {
            used_memory: u64::MAX,
            ..Default::default()
        }),
        cpu_waiting: 0,
        memory_waiting: 0,
    };
    store.record_allocation(&snapshot).unwrap_err();
    assert_eq!(store.read_allocations(0, 2).unwrap(), []);
    snapshot.pool = None;
    store.record_allocation(&snapshot).unwrap();
    store.record_allocation(&snapshot).unwrap_err();
    for column in [
        "ts_ms",
        "declared_cpus",
        "declared_memory_mib",
        "cpu_waiting",
    ] {
        store
            .0
            .execute(&format!("UPDATE allocation_samples SET {column} = -1"), [])
            .unwrap();
        store.read_allocations(-1, 2).unwrap_err();
        store
            .0
            .execute(&format!("UPDATE allocation_samples SET {column} = 0"), [])
            .unwrap();
    }
}

#[test]
fn allocation_retention_uses_the_raw_window() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let mut snapshot = AllocationSnapshot {
        ts_ms: 59_999,
        host_name: "host".into(),
        host: AllocationFigures::default(),
        pool: Some(AllocationFigures::default()),
        cpu_waiting: 2,
        memory_waiting: 1,
    };
    for timestamp in [59_999, 60_000, 180_000] {
        snapshot.ts_ms = timestamp;
        store.record_allocation(&snapshot).unwrap();
    }
    // The raw window begins at 120 seconds, independent of rollup retention.
    store.retain(180_000, 60_000, 120_000).unwrap();
    let records = store.read_allocations(0, 180_000).unwrap();
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|record| record.ts_ms >= 120_000));
    assert_eq!(store.read_allocations(60_000, 60_000).unwrap().len(), 0);
    assert_eq!(store.read_allocations(60_001, 179_999).unwrap().len(), 0);
    store.retain(180_000, 60_000, 120_000).unwrap();
    assert_eq!(store.read_allocations(0, 180_000).unwrap(), records);
}

#[test]
fn allocation_pool_load_migration_preserves_old_rows() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("metrics.sqlite");
    let store = SqliteSampleStore::open(&path).unwrap();
    store
        .0
        .execute_batch(
            "ALTER TABLE allocation_samples DROP COLUMN pool_loads;
        INSERT INTO allocation_samples (ts_ms, host_name, scope, declared_cpus, declared_memory_mib,
            used_cpu_millis, used_memory, frozen_usec, reclaims, freezes)
        VALUES (42, 'host', 'host', 3, 0, 0, 0, 0, 0, 0);",
        )
        .unwrap();
    drop(store);
    let store = SqliteSampleStore::open(&path).unwrap();
    let rows = store.read_allocations(0, 42).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].figures.declared_cpus, 3);
    assert_eq!(rows[0].figures.pool_loads, None);
}

#[test]
fn allocation_read_rejects_malformed_pool_load() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    store.0.execute_batch("INSERT INTO allocation_samples (ts_ms, host_name, scope, declared_cpus,
        declared_memory_mib, used_cpu_millis, used_memory, frozen_usec, reclaims, freezes, pool_loads)
        VALUES (42, 'host', 'host', 3, 0, 0, 0, 0, 0, 0, 'not JSON');").unwrap();
    let error = store.read_allocations(0, 42).unwrap_err();
    let Some(rusqlite::Error::FromSqlConversionFailure(column, kind, cause)) =
        error.downcast_ref::<rusqlite::Error>()
    else {
        panic!("expected a pool load conversion error, got {error:#}");
    };
    assert_eq!((*column, *kind), (18, rusqlite::types::Type::Text));
    assert_eq!(
        cause
            .downcast_ref::<serde_json::Error>()
            .unwrap()
            .classify(),
        serde_json::error::Category::Syntax
    );
}

#[test]
fn allocation_records_round_trip_and_filter() {
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let has_throttled: bool = store.0.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('allocation_samples') WHERE name = 'throttled_usec')",
        [], |row| row.get(0),
    ).unwrap();
    assert!(!has_throttled);
    let figures = AllocationFigures {
        declared_cpus: 3,
        declared_memory_mib: 512,
        used_cpu_millis: 750,
        used_memory: 12345,
        ratio: Some(1.5),
        frozen_usec: 4,
        reclaims: 5,
        failed_reclaims: 2,
        freezes: 6,
        brake_held_ms: 1900,
        brake_held_admissions: 2,
        overbooked_ms: 2400,
        overbooked_admissions: 3,
        pool_loads: Some(crate::allocation_snapshot::PoolLoads {
            members: Default::default(),
            tests: Some(wrq_core::PoolLoad {
                avg10: 20.0,
                avg60: 30.0,
                max_cpu_avg10: 45.0,
            }),
            lent: Some(wrq_core::PoolLoad {
                avg10: 50.0,
                avg60: 55.0,
                max_cpu_avg10: 80.0,
            }),
        }),
    };
    let snapshot = AllocationSnapshot {
        ts_ms: 100,
        host_name: "host".into(),
        host: figures.clone(),
        pool: Some(AllocationFigures {
            ratio: Some(0.75),
            ..figures.clone()
        }),
        cpu_waiting: 2,
        memory_waiting: 1,
    };
    store.record_allocation(&snapshot).unwrap();
    let mut later = snapshot.clone();
    later.ts_ms = 200;
    later.pool = None;
    store.record_allocation(&later).unwrap();
    let records = store.read_allocations(100, 100).unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].figures, figures);
    assert_eq!(
        (records[0].cpu_waiting, records[0].memory_waiting),
        (Some(2), Some(1))
    );
    assert_eq!(records[1].figures.ratio, Some(0.75));
    assert_eq!(
        (records[1].cpu_waiting, records[1].memory_waiting),
        (None, None)
    );
    let records = store.read_allocations(101, 200).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].figures.ratio, Some(1.5));
    assert_eq!(store.read_allocations(201, 300).unwrap(), []);
}

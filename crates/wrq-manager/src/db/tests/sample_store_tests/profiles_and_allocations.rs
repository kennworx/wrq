// r[verify sched.profile-history]
#[test]
fn stored_profiles_select_recent_eligible_attempts_and_percentiles() {
    use crate::run_figures::FiguresKey;
    use wrq_core::CpuPercentile;
    let store = SqliteSampleStore::open(std::path::Path::new(":memory:")).unwrap();
    let key = FiguresKey::Container {
        project: "p".into(),
        job: "test".into(),
    };
    let mut figures = crate::run_figures::figures(&[sample("c", None)]).unwrap();
    for (job, end, outcome, profile, share) in [
        ("a", 1, "passed", vec![Some(1.0), Some(8.0)], Some(0.1)),
        ("b", 2, "failed", vec![Some(3.0)], Some(0.3)),
        ("c", 3, "oom", vec![Some(2.0), Some(2.0)], None),
        ("d", 4, "cancelled", vec![Some(9.0)], Some(0.1)),
    ] {
        figures.contended_share = share;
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
    assert_eq!(
        store
            .profile_below_contention(&key, 1, 1, CpuPercentile::Peak, 4.0, Some(0.3))
            .unwrap(),
        Some(vec![Some(1.0), Some(4.0)])
    );
}

// r[verify sched.profile-history]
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
    store.store_profile("old", 0, &[]).unwrap();
    assert_eq!(
        store
            .last_profile(&key, 2, 2, CpuPercentile::P90, 4.0)
            .unwrap(),
        Some(vec![None, Some(2.0)])
    );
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
    let mut invalid_host = snapshot.clone();
    invalid_host.host_name = "other".into();
    snapshot.pool = None;
    store
        .record_allocation(&[snapshot.clone(), invalid_host])
        .unwrap_err();
    assert_eq!(store.read_allocations(0, 2).unwrap(), []);
    store
        .record_allocation(std::slice::from_ref(&snapshot))
        .unwrap();
    store.record_allocation(&[snapshot]).unwrap_err();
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
        host: AllocationFigures {
            pool_loads: Some(crate::allocation_snapshot::PoolLoads {
                tests: None,
                lent: None,
                members: [(
                    "job-1".into(),
                    crate::allocation_snapshot::PoolMember {
                        lent: true,
                        since_ms: 10,
                    },
                )]
                .into(),
            }),
            ..Default::default()
        },
        pool: Some(AllocationFigures::default()),
        cpu_waiting: 2,
        memory_waiting: 1,
    };
    for timestamp in [59_999, 60_000, 180_000] {
        snapshot.ts_ms = timestamp;
        store
            .record_allocation(std::slice::from_ref(&snapshot))
            .unwrap();
    }
    // The raw window begins at 120 seconds, independent of rollup retention.
    store.retain(180_000, 60_000, 120_000).unwrap();
    let records = store.read_allocations(0, 180_000).unwrap();
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|record| record.ts_ms >= 120_000));
    assert_eq!(records[0].figures.pool_loads, snapshot.host.pool_loads);
    let members: i64 = store
        .0
        .query_row("SELECT count(*) FROM allocation_pool_members", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(members, 1);
    assert_eq!(store.read_allocations(60_000, 60_000).unwrap().len(), 0);
    assert_eq!(store.read_allocations(60_001, 179_999).unwrap().len(), 0);
    store.retain(180_000, 60_000, 120_000).unwrap();
    assert_eq!(store.read_allocations(0, 180_000).unwrap(), records);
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
            members: [
                (
                    "attempt-a".into(),
                    crate::allocation_snapshot::PoolMember {
                        lent: true,
                        since_ms: 83,
                    },
                ),
                (
                    "attempt-b".into(),
                    crate::allocation_snapshot::PoolMember {
                        lent: false,
                        since_ms: 79,
                    },
                ),
            ]
            .into(),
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
    let mut later = snapshot.clone();
    later.ts_ms = 200;
    later.pool = None;
    store.record_allocation(&[snapshot, later]).unwrap();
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

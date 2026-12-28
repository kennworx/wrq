#[test]
fn ledger_open_reports_migration_before_vacuum() {
    let mut steps = Vec::new();
    SqliteStore::open_with_steps(std::path::Path::new(":memory:"), |step, count| {
        steps.push((step, count));
    })
    .unwrap();
    assert_eq!(
        steps,
        [
            ("migration", Some(0)),
            ("migration", Some(1)),
            ("migration", Some(2)),
            ("ledger vacuum", None)
        ]
    );
}

#[test]
fn startup_store_open_error_names_database_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let missing = dir.path().join("missing/state.sqlite");
    let corrupt = dir.path().join("corrupt.sqlite");
    std::fs::write(&corrupt, b"not a sqlite database").unwrap();
    for path in [&missing, &corrupt] {
        let error = SqliteStore::open(path).err().unwrap().to_string();
        assert!(error.contains("open the ledger database"), "{error}");
        assert!(error.contains(&path.display().to_string()), "{error}");
    }
}

#[test]
fn startup_coordinator_load_error_names_step_and_root() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("INSERT INTO state (id, json) VALUES (1, 'not json')", [])
        .unwrap();
    let error = crate::Manager::open(store, dir.path().into(), wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap(), 0)
        .err().unwrap().to_string();
    assert!(error.contains("load the ledger"), "{error}");
    assert!(error.contains(&dir.path().display().to_string()), "{error}");
    assert!(error.contains("expected ident"), "{error}");
}

#[test]
fn saved_load_settings_decode_with_the_previous_runners_strict_schema() {
    #[derive(serde::Deserialize)]
    #[serde(default, deny_unknown_fields)]
    struct PreviousAdmitByLoad {
        enabled: bool,
        hold_pressure_pct: u32,
        resume_pressure_pct: u32,
        overbook_cap: f64,
        settle_secs: u32,
    }
    impl Default for PreviousAdmitByLoad {
        fn default() -> Self {
            Self {
                enabled: false,
                hold_pressure_pct: 10,
                resume_pressure_pct: 5,
                overbook_cap: 1.0,
                settle_secs: 30,
            }
        }
    }
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut store = SqliteStore::open(&path).unwrap();
    let mut value = state();
    let mut config = value.ledger.config().clone();
    config.history.max_disk_mib = 1_u64 << 63;
    config.admit_by_load.admit_below_load_pct = 60;
    config.admit_by_load.target_load_pct = 80;
    config.admit_by_load.contention_max_share = 0.05;
    config.admit_by_load.ramp_max_secs = 180;
    config.admit_by_load.reserve_after_secs = 45;
    let expected = config.admit_by_load.clone();
    value.ledger.reload(config.clone());
    store.save(&value).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let json: String = db
        .query_row("SELECT json FROM state", [], |row| row.get(0))
        .unwrap();
    let mut saved: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(
        saved
            .pointer("/ledger/config/history/max_disk_mib")
            .unwrap()
            .as_u64(),
        Some(1_u64 << 63)
    );
    assert_eq!(
        store
            .load()
            .unwrap()
            .unwrap()
            .ledger
            .config()
            .history
            .max_disk_mib,
        1_u64 << 63
    );
    let previous: PreviousAdmitByLoad = serde_json::from_value(
        saved
            .pointer("/ledger/config/admit_by_load")
            .unwrap()
            .clone(),
    )
    .unwrap();
    assert_eq!(previous.enabled, expected.enabled);
    assert_eq!(previous.hold_pressure_pct, expected.hold_pressure_pct);
    assert_eq!(previous.resume_pressure_pct, expected.resume_pressure_pct);
    assert!((previous.overbook_cap - 1.0).abs() < f64::EPSILON);
    assert_eq!(previous.settle_secs, expected.settle_secs);
    // The immediate predecessor merges the policy extension before reading its strict type.
    let mut predecessor = saved["ledger"]["config"]["admit_by_load"]
        .as_object()
        .unwrap()
        .clone();
    let policy = saved["ledger"]["config"]["saved_load_policy"]
        .as_object()
        .unwrap();
    predecessor.extend(policy.clone());
    let mut strict = serde_json::to_value(&expected).unwrap();
    strict.as_object_mut().unwrap().remove("ramp_max_secs");
    assert_eq!(serde_json::Value::Object(predecessor), strict);
    assert_eq!(
        store.load().unwrap().unwrap().ledger.config().admit_by_load,
        expected
    );
    // Older JSON ledgers have no policy extension at all.
    let fields = saved["ledger"]["config"].as_object_mut().unwrap();
    assert!(fields.remove("saved_load_policy").is_some());
    fields.remove("saved_ramp_max_secs");
    fields.remove("saved_reserve_after_secs");
    db.execute("UPDATE state SET json=?1", [saved.to_string()])
        .unwrap();
    assert_eq!(
        store
            .load()
            .unwrap()
            .unwrap()
            .ledger
            .config()
            .history
            .max_disk_mib,
        1_u64 << 63
    );
    let reopened = crate::Manager::open(store, dir.path().into(), config, 0).unwrap();
    assert_eq!(reopened.state.ledger.config().admit_by_load, expected);
}

#[test]
fn sqlite_unchanged_save_does_not_write() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut store = SqliteStore::open(&path).unwrap();
    let value = state();
    store.save(&value).unwrap();
    let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
    let before = wal.metadata().unwrap().len();
    store.save(&value).unwrap();
    assert_eq!(wal.metadata().unwrap().len(), before);
}

#[test]
fn sqlite_save_tracks_equivalent_ended_jobs_and_active_attempts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    let end = wrq_runner::AttemptEnd {
        started_at: None,
        ended_at: None,
        waited_s: None,
        attempt: 0,
        exit_code: Some(0),
        signal: wrq_runner::Signal::None,
        oom_killed: false,
        error: None,
        reason: wrq_runner::EndReason::Exited,
        ran_s: 10,
    };
    let active = value.jobs.get_mut("job-1").unwrap();
    active.attempts.push(end.clone());
    let mut ended = active.clone();
    ended.id = "ended".into();
    ended.phase = wrq_runner::Phase::Ended;
    value.jobs.insert(ended.id.clone(), ended);

    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&value).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM attempt_ends WHERE job='job-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    db.execute_batch("CREATE TRIGGER no_state_update BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT, 'transaction wrote state'); END;").unwrap();
    let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
    let before = wal.metadata().unwrap().len();
    let _ = value.jobs.get_mut("ended");
    store.save(&value).unwrap();
    assert_eq!(wal.metadata().unwrap().len(), before);
    db.execute_batch("DROP TRIGGER no_state_update").unwrap();

    value.jobs.get_mut("ended").unwrap().attempts[0].ran_s = 11;
    store.save(&value).unwrap();
    drop(store);
    let mut store = SqliteStore::open(&path).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.jobs["ended"].attempts[0].ran_s, 11);
    assert_eq!(loaded.jobs["job-1"].attempts[0].ran_s, 10);
    store.save(&value).unwrap();

    value.jobs.get_mut("job-1").unwrap().attempts[0].ran_s = 12;
    store.save(&value).unwrap();
    drop(store);
    let reopened = SqliteStore::open(&path).unwrap().load().unwrap().unwrap();
    assert_eq!(reopened.jobs["ended"].attempts[0].ran_s, 11);
    assert_eq!(reopened.jobs["job-1"].attempts[0].ran_s, 12);
}

#[test]
fn sqlite_save_does_not_update_unchanged_ended_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    value.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&value).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER no_unchanged_update BEFORE UPDATE ON ended_jobs WHEN old.json = new.json BEGIN SELECT RAISE(ABORT, 'unchanged ended job'); END;").unwrap();
    // Mutable access can replace an Arc even when its serialized contents do not change.
    let _ = value.jobs.get_mut("job-1");
    value.duration_history.record("gate", 1);
    store.save(&value).unwrap();
    assert_eq!(store.load().unwrap().unwrap().jobs.len(), 1);
}

#[test]
fn sqlite_vacuum_reports_skipped_free_fraction() {
    assert_eq!(
        crate::store::vacuum_skip_line(1, 5),
        "wrq: vacuum skipped, free pages 20%"
    );
    assert_eq!(
        crate::store::vacuum_skip_line(0, 0),
        "wrq: vacuum skipped, free pages 0%"
    );
}

#[test]
fn sqlite_reclaims_migration_pages_once() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE ended_jobs (id TEXT PRIMARY KEY, json TEXT NOT NULL); CREATE TABLE discarded (data TEXT);
        INSERT INTO discarded SELECT hex(zeroblob(2000000)); DELETE FROM discarded;").unwrap();
    let before: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    drop(db);
    drop(SqliteStore::open(&path).unwrap());
    let db = rusqlite::Connection::open(&path).unwrap();
    let after: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    assert!(after < before, "pages before {before}, after {after}");
    let marked: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key='vacuumed_at')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(marked);
    let mode: i64 = db
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, 2);
    db.execute_batch("PRAGMA auto_vacuum=NONE; VACUUM; INSERT INTO discarded SELECT hex(zeroblob(2000000)); DELETE FROM discarded;").unwrap();
    let before_second: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    drop(db);
    drop(SqliteStore::open(&path).unwrap());
    let db = rusqlite::Connection::open(&path).unwrap();
    let after_second: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    assert_eq!(before_second, after_second);
}

#[test]
fn sqlite_vacuum_busy_does_not_prevent_open() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    drop(SqliteStore::open(&path).unwrap());
    let reader = rusqlite::Connection::open(&path).unwrap();
    reader.execute_batch("CREATE TABLE payload (data TEXT); INSERT INTO payload VALUES(hex(zeroblob(2000000))); PRAGMA wal_checkpoint(TRUNCATE); BEGIN; SELECT count(*) FROM payload;").unwrap();
    let writer = rusqlite::Connection::open(&path).unwrap();
    writer.execute_batch("DELETE FROM payload").unwrap();
    let store = SqliteStore::open(&path).unwrap();
    let marked: bool = writer
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM meta WHERE key='vacuumed_at')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!marked);
    drop(store);
    reader.execute_batch("ROLLBACK").unwrap();
}

#[test]
fn sqlite_vacuum_preserves_migrated_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("legacy.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    let mut job = value.jobs.remove("job-1").unwrap();
    job.phase = wrq_runner::Phase::Ended;
    for n in 0..5000 {
        job.id = format!("ended-{n}");
        value.jobs.insert(job.id.clone(), job.clone());
    }
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE state (id INTEGER PRIMARY KEY CHECK(id=1), json TEXT NOT NULL)")
        .unwrap();
    db.execute(
        "INSERT INTO state VALUES(1,?1)",
        [serde_json::to_string(&value).unwrap()],
    )
    .unwrap();
    drop(db);
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&value).unwrap();
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    let free: i64 = db
        .query_row("PRAGMA freelist_count", [], |r| r.get(0))
        .unwrap();
    let before: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    assert!(free > before / 5);
    drop(db);
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store.load().unwrap().unwrap().jobs.len(),
        crate::store::MAX_IN_MEMORY_ENDED
    );
    let db = rusqlite::Connection::open(&path).unwrap();
    let total: i64 = db
        .query_row("SELECT COUNT(*) FROM ended_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 5000);
    let after: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    assert!(after < before);
}

#[test]
fn sqlite_defers_automatic_checkpoint_across_repeated_saves() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    let mut store = SqliteStore::open(&path).unwrap();
    for n in 0..8 {
        value.jobs.get_mut("job-1").unwrap().name = "x".repeat(1_500_000 + n);
        store.save(&value).unwrap();
    }
    let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
    assert!(wal.metadata().unwrap().len() > 8_000_000);
    assert_eq!(
        store.load().unwrap().unwrap().jobs["job-1"].name.len(),
        1_500_007
    );
}

#[test]
fn sqlite_maintenance_checkpoint_and_save() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&state()).unwrap();
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection.execute_batch("PRAGMA wal_autocheckpoint=0; CREATE TABLE payload (value BLOB); INSERT INTO payload VALUES (zeroblob(1000000));").unwrap();
    connection
        .execute_batch("BEGIN; SELECT count(*) FROM payload;")
        .unwrap();
    store.save(&state()).unwrap();
    let path2 = path.clone();
    let thread = std::thread::spawn(move || crate::store::maintain_sqlite(&path2));
    store.save(&state()).unwrap();
    thread.join().unwrap().unwrap();
    connection.execute_batch("ROLLBACK").unwrap();
    connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
    let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
    assert!(wal.metadata().unwrap().len() <= 32 * 1024 * 1024);
    assert!(store.load().unwrap().is_some());
}

#[test]
fn sqlite_maintenance_reclaims_incremental_pages() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let _store = SqliteStore::open(&path).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE payload (data BLOB); INSERT INTO payload VALUES(zeroblob(4000000)); DELETE FROM payload;").unwrap();
    let before: i64 = db
        .query_row("PRAGMA freelist_count", [], |r| r.get(0))
        .unwrap();
    crate::store::maintain_sqlite(&path).unwrap();
    let after: i64 = db
        .query_row("PRAGMA freelist_count", [], |r| r.get(0))
        .unwrap();
    assert!(after < before);
}

#[test]
fn sqlite_maintenance_truncates_oversized_wal() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let _store = SqliteStore::open(&path).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA wal_autocheckpoint=0; CREATE TABLE payload (data BLOB); INSERT INTO payload VALUES(zeroblob(68000000));").unwrap();
    let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
    assert!(wal.metadata().unwrap().len() > 64 * 1024 * 1024);
    crate::store::maintain_sqlite(&path).unwrap();
    assert!(wal.metadata().unwrap().len() <= 32 * 1024 * 1024);
}

#[test]
fn sqlite_new_database_uses_incremental_vacuum() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let _store = SqliteStore::open(&path).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let mode: i64 = db
        .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, 2);
}

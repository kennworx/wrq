use crate::{RunEntry, RunKey, SqliteStore, State, Store};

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
    let error = crate::Coordinator::open(store, dir.path().into(), wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap(), 0)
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
    let reopened = crate::Coordinator::open(store, dir.path().into(), config, 0).unwrap();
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

use std::{collections::BTreeMap, path::Path};
use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger};
use wrq_runner::{Counts, LevelRecord, LevelResources, Outcome};

pub(crate) fn state() -> State {
    State {
        duration_history: crate::duration_history::DurationHistory::default(),
        pool: None,
        ledger: Ledger::new(
            HostConfig::parse(
                "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
            )
            .unwrap(),
        ),
        jobs: crate::jobs::Jobs::default(),
        ci_handles: BTreeMap::new(),
        enrolled_hosts: Default::default(),
        elastic_targets: Vec::new(),
        peer_queues: Vec::new(),
        peer_executor: Default::default(),
        peer_owner: Default::default(),
        legacy_ci: crate::forge_adapter::LegacyCi::Unassigned,
        history: None,
        service_waits: Default::default(),
    }
}

#[test]
fn duration_history_is_bounded_and_old_state_loads_empty() {
    let mut value = state();
    for seconds in 1..=25 {
        value.duration_history.record("gate", seconds);
    }
    assert_eq!(
        value.recent_durations("gate"),
        (6..=25)
            .map(std::time::Duration::from_secs)
            .collect::<Vec<_>>()
    );
    let encoded = serde_json::to_value(&value).unwrap();
    let restored: State = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(
        restored.recent_durations("gate"),
        (6..=25)
            .map(std::time::Duration::from_secs)
            .collect::<Vec<_>>()
    );
    let mut legacy = encoded;
    legacy.as_object_mut().unwrap().remove("duration_history");
    let restored: State = serde_json::from_value(legacy).unwrap();
    assert!(restored.recent_durations("gate").is_empty());
}

#[test]
fn duration_history_evicts_least_recent_name_at_capacity() {
    let mut value = state();
    for n in 0..256 {
        value.duration_history.record(&format!("name-{n}"), 10);
    }
    value.duration_history.record("name-0", 20);
    value.duration_history.record("new", 30);
    assert_eq!(
        value.recent_durations("name-0"),
        [10, 20].map(std::time::Duration::from_secs)
    );
    assert!(value.recent_durations("name-1").is_empty());
    assert_eq!(
        value.recent_durations("new"),
        [std::time::Duration::from_secs(30)]
    );
}

/// Shared suite: every future store implementation runs these checks unchanged.
fn conformance(store: &mut impl Store) {
    assert!(store.load().unwrap().is_none());
    let mut value = state();
    value
        .ledger
        .submit(JobRequest {
            id: JobId::new("job"),
            kind: JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(128),
            size: None,
        })
        .unwrap();
    store.save(&value).unwrap();
    assert_eq!(store.load().unwrap().unwrap().ledger, value.ledger);
    value.ledger.admit_all();
    store.save(&value).unwrap();
    assert_eq!(store.load().unwrap().unwrap().ledger, value.ledger);
    store.save(&state()).unwrap();
    assert_eq!(store.load().unwrap().unwrap().ledger, state().ledger);
    let mut first = LevelRecord {
        kind: "level".into(),
        from_depth: 1,
        to_depth: 1,
        size: 10,
        counts: Counts::default(),
        level_baseline: Counts::default(),
        counts_known: true,
        running_ms: 100,
        resolution_ms: 10_000,
        coarse: false,
        merged: false,
        resumes: 0,
        wall_ms: 100,
        resources: LevelResources::default(),
    };
    store.append_level("run", 1, &first, 2).unwrap();
    store.append_level("run", 1, &first, 2).unwrap();
    first.from_depth = 2;
    first.to_depth = 2;
    store.append_level("run", 2, &first, 2).unwrap();
    first.from_depth = 3;
    first.to_depth = 3;
    store.append_level("run", 3, &first, 2).unwrap();
    let rows = store.levels("run").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].1.from_depth, rows[0].1.to_depth, rows[0].1.size),
        (1, 2, 20)
    );
    assert!(rows[0].1.merged);
    assert_eq!(store.acknowledged("run").unwrap(), 3, "merging keeps it");
    store.append_level("run", 1, &first, 2).unwrap();
    assert_eq!(store.levels("run").unwrap(), rows);
    assert!(store.merge_levels("run", 1, 3).is_err());
    store.merge_levels("run", 2, 3).unwrap();
    let merged = store.levels("run").unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].1.size, 30);
    assert!(store.merge_levels("run", 2, 3).is_err());
    assert_eq!(store.levels("other").unwrap(), Vec::new());
    assert_eq!(store.acknowledged("other").unwrap(), 0);
}

#[test]
fn failed_level_merge_rolls_back_append() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut store = SqliteStore::open(&path).unwrap();
    let record = LevelRecord {
        kind: "level".into(),
        from_depth: 1,
        to_depth: 1,
        size: 1,
        counts: Counts::default(),
        level_baseline: Counts::default(),
        counts_known: true,
        running_ms: 1,
        resolution_ms: 10_000,
        coarse: false,
        merged: false,
        resumes: 0,
        wall_ms: 1,
        resources: LevelResources::default(),
    };
    store.append_level("run", 1, &record, 1).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_merge BEFORE DELETE ON levels BEGIN SELECT RAISE(ABORT,'test fault'); END;").unwrap();
    assert!(store.append_level("run", 2, &record, 1).is_err());
    assert_eq!(store.levels("run").unwrap(), vec![(1, record.clone())]);
    db.execute_batch("DROP TRIGGER refuse_merge").unwrap();
    store.append_level("run", 2, &record, 1).unwrap();
    assert_eq!(store.levels("run").unwrap()[0].1.size, 2);
    assert!(store.append_level("run", 3, &record, 0).is_err());
}

#[test]
fn sqlite_conformance_and_reopen() {
    conformance(&mut SqliteStore::open(Path::new(":memory:")).unwrap());
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    conformance(&mut SqliteStore::open(&path).unwrap());
    assert_eq!(
        SqliteStore::open(&path)
            .unwrap()
            .load()
            .unwrap()
            .unwrap()
            .ledger,
        state().ledger
    );
}

#[test]
fn ended_rows_are_atomic_incremental_and_reassembled() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    let mut job = value.jobs.remove("job-1").unwrap();
    job.phase = wrq_runner::Phase::Ended;
    for n in 0..1000 {
        job.id = format!("ended-{n}");
        value.jobs.insert(job.id.clone(), job.clone());
    }
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&value).unwrap();
    let first_bytes = store.last_save_json_bytes();
    let db = rusqlite::Connection::open(&path).unwrap();
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM ended_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1000);
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.jobs.len(), crate::store::MAX_IN_MEMORY_ENDED);
    assert_eq!(
        serde_json::to_value(store.job_by_id("ended-0", None).unwrap().as_deref()).unwrap(),
        serde_json::to_value(value.jobs.get("ended-0")).unwrap()
    );
    db.execute_batch("CREATE TRIGGER no_update BEFORE UPDATE ON ended_jobs BEGIN SELECT RAISE(ABORT,'rewritten'); END;").unwrap();
    store.save(&value).unwrap();
    assert!(store.last_save_json_bytes() * 100 < first_bytes);
    value.jobs.remove("ended-0");
    value.jobs.get_mut("ended-1").unwrap().phase = wrq_runner::Phase::Running;
    store.save(&value).unwrap();
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM ended_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 998);
    let mut newly_ended = value.jobs["ended-1"].clone();
    newly_ended.id = "newly-ended".into();
    newly_ended.phase = wrq_runner::Phase::Ended;
    value.jobs.insert(newly_ended.id.clone(), newly_ended);
    store.save(&value).unwrap();
    store.save(&value).unwrap();
    db.execute_batch("DROP TRIGGER no_update").unwrap();
    value.jobs.get_mut("ended-2").unwrap().name = "changed reference".into();
    store.save(&value).unwrap();
    drop(store);
    let reopened = SqliteStore::open(&path).unwrap();
    let loaded = reopened.load().unwrap().unwrap();
    assert_eq!(loaded.jobs.len(), crate::store::MAX_IN_MEMORY_ENDED + 1);
    assert_eq!(loaded.jobs["ended-1"].phase, wrq_runner::Phase::Running);
    assert_eq!(
        reopened.job_by_id("ended-2", None).unwrap().unwrap().name,
        "changed reference"
    );
    assert!(reopened.job_by_id("newly-ended", None).unwrap().is_some());
    assert!(reopened.job_by_id("ended-0", None).unwrap().is_none());
}

fn timed_attempt(number: u32, start: u64, end: u64) -> wrq_runner::Attempt {
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.started_ms = start;
    attempt.ended_ms = Some(end);
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(wrq_runner::Outcome::Passed);
    attempt.end = Some(wrq_runner::AttemptEnd {
        attempt: number,
        exit_code: Some(0),
        signal: wrq_runner::Signal::None,
        oom_killed: false,
        error: None,
        reason: wrq_runner::EndReason::Exited,
        ran_s: (end - start) / 1000,
        started_at: None,
        ended_at: None,
        waited_s: None,
    });
    attempt
}

#[test]
fn an_attempt_row_records_start_and_end_times() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator
        .observed("job-1", Ok(timed_attempt(0, 1000, 11000)), false)
        .unwrap();
    let row = serde_json::to_value(&coordinator.state.jobs["job-1"].attempts[0]).unwrap();
    assert_eq!(row["started_at"], 1000);
    assert_eq!(row["ended_at"], 11000);
}

#[test]
fn an_old_attempt_row_without_times_reads_as_null() {
    let row = serde_json::json!({"attempt":0,"exit_code":0,"signal":"None","oom_killed":false,"error":null,"reason":"Exited","ran_s":10});
    let end: wrq_runner::AttemptEnd = serde_json::from_value(row).unwrap();
    let row = serde_json::to_value(end).unwrap();
    assert!(row
        .get("started_at")
        .is_some_and(serde_json::Value::is_null));
    assert!(row.get("ended_at").is_some_and(serde_json::Value::is_null));
    assert!(row.get("waited_s").is_some_and(serde_json::Value::is_null));
}

#[test]
fn waited_s_is_the_gap_to_the_next_attempt_start() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator
        .observed("job-1", Ok(timed_attempt(0, 1000, 11000)), false)
        .unwrap();
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt_number = 1;
    let mut next = timed_attempt(1, 21000, 31000);
    next.phase = wrq_runner::Phase::Running;
    next.end = None;
    next.ended_ms = None;
    coordinator
        .observed("job-1", Ok(next.clone()), false)
        .unwrap();
    coordinator.observed("job-1", Ok(next), false).unwrap();
    coordinator.save_when_due(true, 1).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let coordinator = crate::Coordinator::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let rows = serde_json::to_value(&coordinator.state.jobs["job-1"].attempts).unwrap();
    assert_eq!(rows[0]["waited_s"], 10);
}

#[test]
fn ended_job_contains_its_attempt_rows() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    let job = value.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Ended;
    job.attempts.push(wrq_runner::AttemptEnd {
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
    });
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&value).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let json: String = db
        .query_row("SELECT json FROM ended_jobs WHERE id='job-1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let record: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(record["attempts"].as_array().unwrap().len(), 1);
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM attempt_ends WHERE job='job-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
    assert_eq!(
        store.load().unwrap().unwrap().jobs["job-1"].attempts,
        value.jobs["job-1"].attempts
    );
}

#[test]
fn legacy_ended_attempt_rows_migrate_atomically() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    value.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&value).unwrap();
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    let end = wrq_runner::AttemptEnd {
        started_at: None,
        ended_at: None,
        waited_s: None,
        attempt: 3,
        exit_code: Some(0),
        signal: wrq_runner::Signal::None,
        oom_killed: false,
        error: None,
        reason: wrq_runner::EndReason::Exited,
        ran_s: 10,
    };
    db.execute(
        "INSERT INTO attempt_ends VALUES('job-1',3,?1)",
        [serde_json::to_string(&end).unwrap()],
    )
    .unwrap();
    let mut store = SqliteStore::open(&path).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.jobs["job-1"].attempts, vec![end.clone()]);
    db.execute(
        "INSERT INTO ended_jobs(id,json) VALUES('unrelated','broken')",
        [],
    )
    .unwrap();
    let keyed = store.job_by_id("job-1", None).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(keyed).unwrap(),
        serde_json::to_value(&loaded.jobs["job-1"]).unwrap()
    );
    db.execute("DELETE FROM ended_jobs WHERE id='unrelated'", [])
        .unwrap();
    db.execute_batch("CREATE TRIGGER fail_ended BEFORE UPDATE ON ended_jobs BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap();
    assert!(store.save(&loaded).is_err());
    let count: i64 = db
        .query_row("SELECT count(*) FROM attempt_ends", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
    db.execute_batch("DROP TRIGGER fail_ended").unwrap();
    store.save(&loaded).unwrap();
    drop(store);
    let reopened = SqliteStore::open(&path).unwrap().load().unwrap().unwrap();
    assert_eq!(reopened.jobs["job-1"].attempts, vec![end]);
    let count: i64 = db
        .query_row("SELECT count(*) FROM attempt_ends", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn attempt_end_rows_are_ordered_idempotent_and_survive_coordinator_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    for number in [2, 0, 1, 1] {
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.phase = wrq_runner::Phase::Ended;
        attempt.cleaned = true;
        attempt.outcome = Some(wrq_runner::Outcome::Passed);
        attempt.end = Some(wrq_runner::AttemptEnd {
            attempt: number,
            exit_code: Some(0),
            signal: wrq_runner::Signal::None,
            oom_killed: false,
            error: None,
            reason: wrq_runner::EndReason::Exited,
            ran_s: 10,
            started_at: None,
            ended_at: None,
            waited_s: None,
        });
        coordinator.observed("job-1", Ok(attempt), false).unwrap();
    }
    coordinator.save_when_due(true, 1).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let mut coordinator = crate::Coordinator::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let job = serde_json::to_value(&coordinator.state.jobs["job-1"]).unwrap();
    let rows = job["attempts"].as_array().expect("attempt rows");
    assert_eq!(
        rows.iter()
            .map(|row| row["attempt"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(rows[1]["exit_code"], 0);
    assert_eq!(rows[1]["signal"], "None");
    assert_eq!(rows[1]["reason"], "Exited");
    assert_eq!(rows[1]["oom_killed"], false);
    assert_eq!(rows[1]["ran_s"], 10);
    let view = crate::http_views::job(
        &coordinator.state,
        &coordinator.state.jobs["job-1"],
        "local",
        true,
    )
    .unwrap();
    assert_eq!(view["attempts"], job["attempts"]);
    coordinator.state.jobs.remove("job-1");
    coordinator.save_when_due(true, 2).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let rows: i64 = db
        .query_row("SELECT count(*) FROM attempt_ends", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn uncleaned_attempt_end_is_saved_before_cleanup_and_survives_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.admit_all();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.phase = wrq_runner::Phase::Running;
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    attempt.phase = wrq_runner::Phase::Ended;
    attempt.cleaned = false;
    attempt.outcome = Some(wrq_runner::Outcome::Passed);
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    attempt.end = Some(wrq_runner::AttemptEnd {
        attempt: 0,
        exit_code: Some(0),
        signal: wrq_runner::Signal::None,
        oom_killed: false,
        error: None,
        reason: wrq_runner::EndReason::Exited,
        ran_s: 10,
        started_at: None,
        ended_at: None,
        waited_s: None,
    });
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let mut coordinator = crate::Coordinator::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    let mut expected = attempt.end.clone().unwrap();
    expected.started_at = Some(attempt.started_ms);
    expected.ended_at = attempt.ended_ms;
    assert_eq!(coordinator.state.jobs["job-1"].attempts, vec![expected]);
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    attempt.cleaned = true;
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 0);
    assert_eq!(coordinator.state.jobs["job-1"].attempts.len(), 1);
}

#[test]
fn coordinator_reopen_does_not_rewrite_unchanged_ended_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Ended;
    job.attempt.as_mut().unwrap().log_lines = Some(1);
    coordinator.save_when_due(true, 1).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER no_rewrite BEFORE UPDATE ON ended_jobs BEGIN SELECT RAISE(ABORT,'rewritten'); END;").unwrap();
    let mut coordinator = crate::Coordinator::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config,
        100,
    )
    .unwrap();
    coordinator.save_when_due(true, 2).unwrap();
}

#[test]
fn ended_migration_rolls_back_and_missing_table_is_an_error() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("legacy.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    value.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
    let old = serde_json::to_string(&value).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE state (id INTEGER PRIMARY KEY CHECK(id=1), json TEXT NOT NULL);",
    )
    .unwrap();
    db.execute("INSERT INTO state VALUES(1,?1)", [&old])
        .unwrap();
    let mut store = SqliteStore::open(&path).unwrap();
    let loaded = store.load().unwrap().unwrap();
    db.execute_batch("CREATE TRIGGER fail_migration BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap();
    assert!(store.save(&loaded).is_err());
    let persisted: String = db
        .query_row("SELECT json FROM state", [], |r| r.get(0))
        .unwrap();
    assert_eq!(persisted, old);
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM ended_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
    db.execute_batch("DROP TRIGGER fail_migration").unwrap();
    store.save(&loaded).unwrap();
    assert_eq!(
        serde_json::to_value(store.load().unwrap().unwrap()).unwrap(),
        serde_json::to_value(&value).unwrap()
    );
    db.execute("UPDATE ended_jobs SET json='not json'", [])
        .unwrap();
    store.load().unwrap_err();
    drop(store);
    db.execute_batch("DROP TABLE ended_jobs").unwrap();
    assert!(SqliteStore::open(&path).is_err());
}

#[test]
fn failed_sqlite_save_preserves_last_commit() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&state()).unwrap();
    rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE TRIGGER refuse_update BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT,'test fault'); END;").unwrap();
    let mut next = state();
    next.ledger
        .submit(JobRequest {
            id: JobId::new("new"),
            kind: JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(128),
            size: None,
        })
        .unwrap();
    store.save(&next).unwrap_err();
    assert_eq!(store.load().unwrap().unwrap().ledger, state().ledger);
}

pub(crate) fn run(name: &str, configuration: &str, ended_ms: u64) -> RunEntry {
    RunEntry {
        run: name.into(),
        key: RunKey {
            project: "p".into(),
            job: "model".into(),
            configuration: configuration.into(),
        },
        job_id: "id".into(),
        engine: "tlx".into(),
        identity: "tlx abc".into(),
        spec_hash: Some("spec".into()),
        config_hash: None,
        size: Some(wrq_core::Size::Small),
        host: "h".into(),
        source: crate::Source {
            project: "p".into(),
            worktree: "/w".into(),
            agent: None,
            branch: None,
            repository: None,
            owner: None,
        },
        started_ms: ended_ms - 10,
        ended_ms,
        outcome: Outcome::Passed,
        complete: true,
        running_ms: 10,
        counts: Counts::default(),
        peak_memory: 1,
        peak_disk: 2,
        written_bytes: None,
        paused_ms: 0,
    }
}

pub(crate) fn level(depth: u64) -> LevelRecord {
    LevelRecord {
        kind: "level".into(),
        from_depth: depth,
        to_depth: depth,
        size: 1,
        counts: Counts::default(),
        level_baseline: Counts::default(),
        counts_known: true,
        running_ms: depth,
        resolution_ms: 10_000,
        coarse: false,
        merged: false,
        resumes: 0,
        wall_ms: depth,
        resources: LevelResources::default(),
    }
}

/// Shared suite for the run history: an entry per run id, newest first per key, its series apart.
fn history_conformance(store: &mut impl Store) {
    let key = run("a", "Spec.cfg", 100).key;
    assert_eq!(store.runs(&key).unwrap(), vec![]);
    assert_eq!(store.run_series("a").unwrap(), None);
    let (a, b, c) = (
        run("a", "Spec.cfg", 100),
        run("b", "Spec.cfg", 200),
        run("c", "Other.cfg", 300),
    );
    store.record_run(&a, &[level(1)]).unwrap();
    store.record_run(&b, &[]).unwrap();
    store.record_run(&c, &[level(3)]).unwrap();
    assert_eq!(store.runs(&key).unwrap(), vec![b.clone(), a.clone()]);
    assert_eq!(store.runs(&c.key).unwrap(), vec![c]);
    assert_eq!(store.run_series("b").unwrap(), Some(vec![]));
    let mut settled = a.clone();
    settled.outcome = Outcome::Timeout;
    settled.complete = false;
    store.record_run(&settled, &[level(1), level(2)]).unwrap();
    assert_eq!(
        store.runs(&key).unwrap(),
        vec![b, settled],
        "a run id is one entry"
    );
    assert_eq!(
        store.run_series("a").unwrap(),
        Some(vec![level(1), level(2)])
    );
    history_use_conformance(store);
}

/// The disk the history uses, and dropping series before entries.
fn history_use_conformance(store: &mut impl Store) {
    let used = store.history_use().unwrap();
    assert_eq!((used.runs, used.series), (3, 3));
    let stored = store.stored_runs().unwrap();
    assert_eq!(
        stored
            .iter()
            .map(|run| run.entry.run.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "c"],
        "oldest first"
    );
    let sum: u64 = stored
        .iter()
        .map(|run| run.entry_bytes + run.series_bytes.unwrap())
        .sum();
    assert_eq!(used.bytes, sum, "the use is the sum of the parts");
    assert!(stored.iter().all(|run| run.entry_bytes > 0));
    store.drop_series(&["a".into(), "unknown".into()]).unwrap();
    assert_eq!(store.run_series("a").unwrap(), None);
    assert_eq!(store.runs(&stored[0].entry.key).unwrap().len(), 2);
    let after = store.history_use().unwrap();
    assert_eq!((after.runs, after.series), (3, 2));
    assert!(after.bytes < used.bytes);
    assert_eq!(store.stored_runs().unwrap()[0].series_bytes, None);
    store.drop_runs(&["b".into(), "c".into()]).unwrap();
    assert_eq!(
        store.run_series("c").unwrap(),
        None,
        "the series goes with the entry"
    );
    let end = store.history_use().unwrap();
    assert_eq!((end.runs, end.series), (1, 0));
}

#[test]
fn sqlite_history_conformance() {
    history_conformance(&mut SqliteStore::open(Path::new(":memory:")).unwrap());
}

#[test]
fn the_migration_upgrades_an_existing_store() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch("PRAGMA journal_mode=WAL;
        CREATE TABLE state (id INTEGER PRIMARY KEY CHECK(id=1), json TEXT NOT NULL);
        CREATE TABLE level_seen (run TEXT NOT NULL, sequence INTEGER NOT NULL, PRIMARY KEY(run, sequence));
        CREATE TABLE levels (run TEXT NOT NULL, sequence INTEGER NOT NULL, json TEXT NOT NULL, PRIMARY KEY(run, sequence));").unwrap();
    old.execute(
        "INSERT INTO state(id,json) VALUES(1,?1)",
        [serde_json::to_string(&state()).unwrap()],
    )
    .unwrap();
    old.execute("INSERT INTO level_seen VALUES ('r', 1)", [])
        .unwrap();
    let version = |db: &rusqlite::Connection| {
        db.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(version(&old), 0, "an old store has no version");
    drop(old);
    let mut store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store.load().unwrap().unwrap().ledger,
        state().ledger,
        "the queue is kept"
    );
    assert_eq!(store.acknowledged("r").unwrap(), 1, "so are its level rows");
    history_conformance(&mut store);
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    let versions_table: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'runner_versions')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(versions_table, "the migration adds the version history");
    assert_eq!(version(&db), i64::from(crate::LEDGER_SCHEMA));
    drop(db);
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store.runs(&run("a", "Spec.cfg", 100).key).unwrap().len(),
        1,
        "a second open keeps the history"
    );
}

#[test]
fn version_history_imports_existing_directories_once() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let path = root.join("state.sqlite");
    let place = |version: &str| {
        let directory = root.join("versions").join(version);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("manifest.toml"),
            format!("version = {version:?}\nprotocol = 5\nledger_schema = 3\n"),
        )
        .unwrap();
    };
    place("0.1.0-100");
    place("0.1.0-50");
    let store = SqliteStore::open(&path).unwrap();
    store.import_versions(root, "0.1.0-100").unwrap();
    drop(store);
    place("0.1.0-200");
    SqliteStore::open(&path)
        .unwrap()
        .import_versions(root, "0.1.0-200")
        .unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let row: String = db
        .query_row(
            "SELECT json FROM runner_versions WHERE version = '0.1.0-100'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let record: serde_json::Value = serde_json::from_str(&row).unwrap();
    assert_eq!(record["version"], "0.1.0-100");
    assert_eq!(record["ledger_schema"], 3);
    assert_eq!(record["applied_outcome"], "applied");
    assert!(record["commit"].is_null());
    let rows: i64 = db
        .query_row("SELECT count(*) FROM runner_versions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 2);
    let store = SqliteStore::open(&path).unwrap();
    let prior = store.runner_version("0.1.0-50").unwrap().unwrap();
    assert!(matches!(
        prior.applied_outcome,
        crate::AppliedOutcome::Unknown
    ));
    assert!(prior.commit.is_none());
    assert!(store.runner_version("0.1.0-200").unwrap().is_none());
}

/// A ledger of a schema newer than this build reads is refused before anything in it is touched, so
/// a version rolled back to never half-reads what a later one wrote.
#[test]
fn a_ledger_of_a_newer_schema_is_refused_and_left_alone() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE later(x); PRAGMA user_version = 99;")
            .unwrap();
    }
    let error = SqliteStore::open(&path).err().unwrap();
    let message = format!("{error:#}");
    assert!(message.contains("schema 99"), "{message}");
    let db = rusqlite::Connection::open(&path).unwrap();
    let tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'state'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 0, "nothing was created in it");
}

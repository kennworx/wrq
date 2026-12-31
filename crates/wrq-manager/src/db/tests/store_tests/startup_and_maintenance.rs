#[test]
fn fresh_ledger_initializes_schema_before_vacuum() {
    let mut steps = Vec::new();
    SqliteStore::open_with_steps(std::path::Path::new(":memory:"), |step, count| {
        steps.push((step, count));
    })
    .unwrap();
    assert_eq!(
        steps,
        [("initialize schema", None), ("ledger vacuum", None)]
    );
}

#[test]
fn a_second_opener_can_finish_fresh_schema_initialization_first() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let store = SqliteStore::open_with_steps(&path, |step, _| {
        if step == "initialize schema" {
            let mut first = SqliteStore::open(&path).unwrap();
            let mut initial = state();
            initial.duration_history.record("gate", 17);
            first.save(&initial).unwrap();
        }
    })
    .unwrap();
    assert_eq!(
        store.load().unwrap().unwrap().recent_durations("gate"),
        [std::time::Duration::from_secs(17)]
    );
}

#[test]
fn competing_legacy_initialization_leaves_the_wal_uncheckpointed() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let wal = dir.path().join("state.sqlite-wal");
    let contents = || (std::fs::read(&path).unwrap(), std::fs::read(&wal).unwrap());
    let mut before = None;
    let result = SqliteStore::open_with_steps(&path, |step, _| {
        if step == "initialize schema" {
            let other = rusqlite::Connection::open(&path).unwrap();
            other
                .set_db_config(
                    rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                    true,
                )
                .unwrap();
            other
                .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE sqliteBackup(json TEXT);")
                .unwrap();
            drop(other);
            before = Some(contents());
        }
    });
    assert!(format!("{:#}", result.err().unwrap()).contains("use a fresh database"));
    assert_eq!(contents(), before.unwrap());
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
    db.execute("INSERT INTO ledger_state (record_id) VALUES ('1')", [])
        .unwrap();
    let error = crate::Manager::open(store, dir.path().into(), wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap(), 0)
        .err().unwrap().to_string();
    assert!(error.contains("load the ledger"), "{error}");
    assert!(error.contains(&dir.path().display().to_string()), "{error}");
}

#[test]
fn saved_load_settings_and_large_history_limit_survive_restart() {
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
    value.ledger.reload(config);
    store.save(&value).unwrap();
    drop(store);
    let reopened = SqliteStore::open(&path).unwrap().load().unwrap().unwrap();
    assert_eq!(reopened.ledger.config().history.max_disk_mib, 1_u64 << 63);
    assert_eq!(reopened.ledger.config().admit_by_load, expected);
}

fn registration_config(reuse: bool) -> HostConfig {
    HostConfig::parse(&format!(
        "[cpus]
         tla=[]
         general=[0,1]
         [memory]
         total='2GiB'
         reserve='1GiB'
         [forges.gh]
         kind='github'
         repositories=['owner/repo']
         token_file='/unused/github'
         job_label='wrq'
         image='runner'
         reuse_registration={reuse}
         [forges.gt]
         kind='gitea'
         api_url='https://gitea.invalid/api/v1'
         token_file='/unused/gitea'
         job_label='wrq'
         image='runner'
         job_image='job'
         reuse_registration={reuse}"
    ))
    .unwrap()
}

fn remove_registration_columns(path: &Path) {
    let db = rusqlite::Connection::open(path).unwrap();
    let columns = db
        .prepare(
            "SELECT t.name, c.name FROM sqlite_schema t, pragma_table_info(t.name) c
             WHERE t.type='table' AND c.name GLOB '*__reuse_registration'",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    for (table, column) in columns {
        db.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column}"))
            .unwrap();
    }
}

pub(crate) fn registration_migration<S: Store>(path: &Path, open: impl Fn() -> S) {
    use crate::{gitea::launch::GiteaCiRequest, github_launch::GithubCiRequest};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    let config = registration_config(true);
    let mut gitea = value.jobs["job-1"].clone();
    gitea.id = "job-2".into();
    gitea.gitea_ci = Some(GiteaCiRequest::from_waiting(
        config.forges["gt"].as_gitea().unwrap(),
        "owner/repo",
        2,
        3,
        vec!["wrq".into()],
        1,
        512,
    ));
    value.jobs.insert(gitea.id.clone(), gitea);
    value.jobs.get_mut("job-1").unwrap().github_ci = Some(
        GithubCiRequest::from_waiting(
            config.forges["gh"].as_github().unwrap(),
            "owner/repo",
            1,
            3,
            vec!["wrq".into()],
            1,
            512,
        )
        .unwrap(),
    );
    value.ledger.reload(config);
    let check = |saved: &State, reuse| {
        assert_eq!(saved.ledger.config().forges, registration_config(reuse).forges);
        let github = saved.jobs["job-1"].github_ci.as_ref().unwrap();
        let gitea = saved.jobs["job-2"].gitea_ci.as_ref().unwrap();
        assert_eq!(github.reuse_registration, reuse);
        assert_eq!(gitea.config.reuse_registration, reuse);
    };

    open().save(&value).unwrap();
    remove_registration_columns(path);
    let mut upgraded = open();
    let old = upgraded.load().unwrap().unwrap();
    check(&old, false);
    upgraded.save(&value).unwrap();
    check(&upgraded.load().unwrap().unwrap(), true);
    upgraded.save(&old).unwrap();
    drop(upgraded);
    check(&open().load().unwrap().unwrap(), false);
}

#[test]
fn sqlite_preserves_registration_modes_across_upgrade_and_reopen() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    registration_migration(&path, || SqliteStore::open(&path).unwrap());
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
    db.execute_batch("CREATE TRIGGER no_state_rewrite BEFORE DELETE ON ledger_state BEGIN SELECT RAISE(ABORT, 'transaction rewrote state'); END;").unwrap();
    let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
    let before = wal.metadata().unwrap().len();
    let _ = value.jobs.get_mut("ended");
    store.save(&value).unwrap();
    assert_eq!(wal.metadata().unwrap().len(), before);
    db.execute_batch("DROP TRIGGER no_state_rewrite").unwrap();

    value.jobs.get_mut("ended").unwrap().attempts[0].ran_s = 11;
    store.save(&value).unwrap();
    drop(store);
    let mut store = SqliteStore::open(&path).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.jobs["ended"].attempts[0].ran_s, 11);
    assert_eq!(loaded.jobs["job-1"].attempts.len(), 1);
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
fn sqlite_save_does_not_rewrite_unchanged_ended_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    value.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&value).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER no_job_rewrite BEFORE DELETE ON ledger_job WHEN old.record_id = 'job-1' BEGIN SELECT RAISE(ABORT, 'unchanged ended job'); END;").unwrap();
    // Mutable access can replace an Arc even when its serialized contents do not change.
    let _ = value.jobs.get_mut("job-1");
    value.duration_history.record("gate", 1);
    store.save(&value).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert!(loaded.jobs.contains_key("job-1"));
    assert_eq!(
        loaded.recent_durations("gate"),
        [std::time::Duration::from_secs(1)]
    );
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
fn sqlite_startup_vacuum_reclaims_pages_once_and_preserves_jobs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut store = SqliteStore::open(&path).unwrap();
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    value.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
    store.save(&value).unwrap();
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE discarded (data BLOB);
        INSERT INTO discarded VALUES (zeroblob(2000000)); DELETE FROM discarded;",
    )
    .unwrap();
    let before: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
    drop(db);
    let reopened = SqliteStore::open(&path).unwrap();
    assert_eq!(
        reopened.load().unwrap().unwrap().jobs["job-1"].phase,
        wrq_runner::Phase::Ended
    );
    drop(reopened);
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

// r[verify storage.fresh-ledger]
#[test]
fn sqlite_rejects_versioned_and_unversioned_legacy_ledgers_without_mutating_them() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    for version in [0, 21] {
        let path = dir.path().join(format!("legacy-{version}.sqlite"));
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE state (id INTEGER PRIMARY KEY CHECK(id=1), json TEXT NOT NULL);
             INSERT INTO state VALUES (1, '{}');",
        )
        .unwrap();
        db.pragma_update(None, "user_version", version).unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();

        let error = SqliteStore::open(&path).err().unwrap();
        let cause = format!("{error:#}");
        assert!(cause.contains("use a fresh database"), "{cause}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!path.with_extension("sqlite-wal").exists());
    }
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

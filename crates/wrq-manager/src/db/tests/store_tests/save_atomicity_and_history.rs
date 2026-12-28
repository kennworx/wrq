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

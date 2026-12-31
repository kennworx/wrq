// r[verify storage.ledger-commit]
#[test]
fn failed_sqlite_save_preserves_last_commit() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&state()).unwrap();
    rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE TRIGGER refuse_insert BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT,'test fault'); END;").unwrap();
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

#[test]
fn failed_active_job_delete_rolls_back_before_ended_projection() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut store = SqliteStore::open(&path).unwrap();
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    let active = value.jobs.get_mut("job-1").unwrap();
    active.phase = wrq_runner::Phase::Running;
    active.source.project = "projection".into();
    store.save(&value).unwrap();
    let ended = value.jobs.get_mut("job-1").unwrap();
    ended.phase = wrq_runner::Phase::Ended;
    ended.ended_ms = Some(42);
    let db = rusqlite::Connection::open(&path).unwrap();
    let filter = crate::EndedJobFilter::Project("projection");
    for table in ["active_jobs", "ledger_job"] {
        db.execute_batch(&format!(
            "CREATE TRIGGER refuse_delete BEFORE DELETE ON {table}
             BEGIN SELECT RAISE(ABORT,'blocked removal'); END;"
        ))
        .unwrap();
        assert!(store.save(&value).is_err());
        assert!(store.ended_summaries(filter, 0, 1).unwrap().is_empty());
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded.jobs["job-1"].phase, wrq_runner::Phase::Running);
        db.execute_batch("DROP TRIGGER refuse_delete").unwrap();
    }
    store.save(&value).unwrap();
    let summaries = store.ended_summaries(filter, 42, 1).unwrap();
    assert_eq!(summaries[0].id, "job-1");
    assert_eq!(summaries[0].ended_ms, 42);
    assert!(store.ended_summaries(filter, 43, 1).unwrap().is_empty());
}

#[test]
fn enrollment_reader_handles_each_stage_of_database_initialization() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let read = || SqliteStore::read_enrolled_hosts(&path).unwrap();
    assert!(read().is_empty());
    assert!(!path.exists());
    drop(rusqlite::Connection::open(&path).unwrap());
    assert!(read().is_empty());
    let mut store = SqliteStore::open(&path).unwrap();
    assert!(read().is_empty());
    let mut value = state();
    let host = crate::EnrolledHost {
        host: "worker".into(),
        group: "elastic".into(),
        endpoint_id: "endpoint".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        host_config: registration_config(true),
        enrolled_at_secs: 123,
        departed: false,
        phase: Default::default(),
    };
    value.enrolled_hosts.hosts.insert(host.host.clone(), host);
    store.save(&value).unwrap();
    assert_eq!(read(), value.enrolled_hosts);
    drop(store);
    remove_registration_columns(&path);
    value.enrolled_hosts.hosts.get_mut("worker").unwrap().host_config = registration_config(false);
    assert_eq!(read(), value.enrolled_hosts);
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.load().unwrap().unwrap().enrolled_hosts, value.enrolled_hosts);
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

// r[verify storage.run-history]
#[test]
fn sqlite_history_conformance() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    history_conformance(&mut SqliteStore::open(&path).unwrap());
    let mut store = SqliteStore::open(&path).unwrap();
    let entry = run("numeric", "numeric.cfg", 1234);
    store.record_run(&entry, &[]).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let (ends_at, running_ms): (i64, i64) = db
        .query_row(
            "SELECT ended_ms, running_ms FROM run_history WHERE run='numeric'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(ends_at, 1234);
    assert_eq!(u64::try_from(running_ms).unwrap(), entry.running_ms);
    drop(store);
    assert_eq!(
        SqliteStore::open(&path).unwrap().runs(&entry.key).unwrap(),
        vec![entry]
    );
}

// r[verify storage.fresh-ledger]
#[test]
fn rejects_blob_ledgers_without_touching_existing_contents() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    for version in [0, crate::LEDGER_SCHEMA - 1] {
        let path = dir.path().join(format!("legacy-{version}.sqlite"));
        let old = rusqlite::Connection::open(&path).unwrap();
        old.set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )
        .unwrap();
        old.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE state (id INTEGER PRIMARY KEY, json TEXT NOT NULL);
             INSERT INTO state VALUES(1, '{}');",
        )
        .unwrap();
        old.pragma_update(None, "user_version", version).unwrap();
        drop(old);
        let wal = dir.path().join(format!("legacy-{version}.sqlite-wal"));
        let before = std::fs::read(&path).unwrap();
        let before_wal = std::fs::read(&wal).unwrap();
        let err = SqliteStore::open(&path).err().unwrap();
        assert!(format!("{err:#}").contains("use a fresh database"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read(&wal).unwrap(), before_wal);
    }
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
    let record: (u32, String, Option<String>) = db
        .query_row(
            "SELECT ledger_schema, applied_outcome, commit_id
             FROM runner_versions WHERE version = '0.1.0-100'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(record, (3, "applied".into(), None));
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
// r[verify storage.fresh-ledger]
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

#[test]
fn ended_projection_migrates_schema_eight_without_backfilling_at_open() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let source = root.path().join("old.sqlite");
    let path = root.path().join("copy.sqlite");
    make_legacy(root.path(), &source);
    let before = checksums(&Connection::open(&source).unwrap());
    std::fs::copy(source, &path).unwrap();
    let store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    assert_eq!(projected(&db), 0, "open must not backfill ledger history");
    assert_eq!(checksums(&db), before);
    assert_eq!(
        store.load().unwrap().unwrap().jobs.len(),
        before.len().min(crate::store::MAX_IN_MEMORY_ENDED)
    );
    assert_eq!(backfill_batch(&mut db).unwrap(), 64);
    assert_eq!(projected(&db), 64);
    drop(db);
    drop(store);

    let store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    assert_eq!(projected(&db), 64, "completed work survives reopening");
    assert_eq!(backfill_batch(&mut db).unwrap(), 64);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    assert_eq!(projected(&db), 129);
    assert_eq!(checksums(&db), before, "all payloads survive byte for byte");

    let project = EndedJobFilter::Project("science");
    let outcome = EndedJobFilter::Outcome("passed");
    let rows = store.ended_summaries(project, 127, 10).unwrap();
    let row = &rows[0];
    assert_eq!(rows.len(), 2);
    assert_eq!(row.id, "ended-128");
    assert_eq!(rows[1].id, "ended-127");
    assert_eq!(row.project, "science");
    assert_eq!(row.name, "gate");
    assert_eq!(row.kind, "container");
    assert_eq!(row.outcome.as_deref(), Some("passed"));
    assert_eq!(row.ended_ms, 128);
    assert_eq!(row.host.as_deref(), Some("fixture"));
    assert_eq!(row.cpus, Some(1));
    assert_eq!(row.memory_bytes, Some(128 << 20));
    assert_eq!(row.branch.as_deref(), Some("topic"));
    assert_eq!(row.worktree, "/src/topic");
    assert_eq!(store.ended_summaries(outcome, 127, 1).unwrap(), rows[..1]);
    assert_eq!(rows[1].host.as_deref(), Some("attempt-host"));
    assert_eq!(rows[1].cpus, Some(2));
    assert_eq!(rows[1].memory_bytes, Some(64 << 20));
    let rows = store.ended_summaries(project, 126, 3).unwrap();
    assert_eq!(rows[2].id, "ended-126");
    assert_eq!(rows[2].cpus, Some(3));
    assert_eq!(rows[2].memory_bytes, Some(32 << 20));

    for (filter, index) in [
        (project, "ended_jobs_project_ended"),
        (outcome, "ended_jobs_outcome_ended"),
    ] {
        let (sql, value) = select(filter);
        let plan: String = db
            .query_row(
                &format!("EXPLAIN QUERY PLAN {sql}"),
                params![value, 0, 10],
                |row| row.get(3),
            )
            .unwrap();
        assert!(
            plan.contains(&format!("USING COVERING INDEX {index}")),
            "{plan}"
        );
    }
    db.execute(
        "UPDATE ended_jobs SET memory_bytes=-1 WHERE id='ended-128'",
        [],
    )
    .unwrap();
    let error = store.ended_summaries(project, 128, 1).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<rusqlite::Error>(),
        Some(rusqlite::Error::IntegralValueOutOfRange(8, -1))
    ));
}

#[test]
fn ended_projection_discards_an_in_flight_batch_row_after_a_legacy_edit() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    make_legacy(root.path(), &path);
    let store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    let passed = EndedJobFilter::Outcome("passed");
    assert_eq!(backfill_batch(&mut db).unwrap(), 64);
    assert_eq!(store.ended_summaries(passed, 0, 200).unwrap().len(), 64);

    edit_outcome(&db, "ended-001", &Outcome::Cancelled);
    assert_eq!(store.ended_summaries(passed, 0, 200).unwrap().len(), 63);
    let batch = pending(&db).unwrap();
    edit_outcome(&db, "ended-001", &Outcome::Oom);
    assert_eq!(write_batch(&mut db, &batch).unwrap(), 63);
    let cancelled = store
        .ended_summaries(EndedJobFilter::Outcome("cancelled"), 0, 200)
        .unwrap();
    assert_eq!(cancelled, [] as [crate::EndedJobSummary; 0]);
    backfill_batch(&mut db).unwrap();
    let oom = store
        .ended_summaries(EndedJobFilter::Outcome("oom"), 0, 200)
        .unwrap();
    assert_eq!(oom.len(), 1);
    assert_eq!(oom[0].id, "ended-001");
}

#[test]
fn ended_projection_backfill_runs_off_the_loop_and_retries_a_busy_ledger() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    drop(Backfill::start(root.path())); // Does not create a missing database.
    let path = root.path().join("state.sqlite");
    assert!(!path.exists());
    make_legacy(root.path(), &path);
    let _store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    let locked = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let mut separate = Connection::open(&path).unwrap();
    separate.busy_timeout(Duration::ZERO).unwrap();
    assert_eq!(next_batch(&mut separate), Duration::from_secs(1));
    let backfill = Backfill::start(root.path());
    assert_eq!(projected(&locked), 0);
    locked.commit().unwrap();
    for _ in 0..200 {
        if projected(&db) == 129 {
            drop(backfill);
            return;
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    panic!("backfill did not resume after the writer lock was released");
}

#[test]
fn ended_projection_does_not_abort_a_save_when_backfill_writes_first() {
    thread_local! {
        static WRITER: RefCell<Option<Connection>> = const { RefCell::new(None) };
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    make_legacy(root.path(), &path);
    let mut store = SqliteStore::open(&path).unwrap();
    let mut state = store.load().unwrap().unwrap();
    state.duration_history.record("gate", 12);
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "BEGIN IMMEDIATE; UPDATE ended_jobs SET kind='container' WHERE id='ended-000';",
    )
    .unwrap();
    WRITER.with(|writer| *writer.borrow_mut() = Some(db));
    let conn = store.version_build_db();
    conn.busy_handler(Some(|_| {
        WRITER.with(|writer| {
            writer
                .borrow_mut()
                .take()
                .is_some_and(|db| db.execute_batch("COMMIT").is_ok())
        })
    }))
    .unwrap();
    let saved = store.save(&state);
    assert!(
        WRITER.with(|writer| writer.borrow_mut().take()).is_none(),
        "save did not wait for the backfill writer"
    );
    saved.unwrap();
    assert_eq!(
        store.load().unwrap().unwrap().recent_durations("gate"),
        [Duration::from_secs(12)]
    );
    assert_eq!(projected(store.version_build_db()), 1);
}

#[test]
fn ended_projection_progresses_past_unsigned_legacy_values() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    make_legacy(root.path(), &path);
    let store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    let mut job = (*store.job_by_id("ended-000", None).unwrap().unwrap()).clone();
    job.ended_ms = Some(u64::MAX);
    let mut attempt =
        crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&job.id, 0, &[]));
    attempt.memory_limit = u64::MAX;
    job.attempt = Some(attempt);
    db.execute(
        "UPDATE ended_jobs SET json=?1 WHERE id=?2",
        params![serde_json::to_string(&job).unwrap(), job.id],
    )
    .unwrap();
    let before = checksums(&db);
    assert_eq!(backfill_batch(&mut db).unwrap(), 64);
    assert_eq!(backfill_batch(&mut db).unwrap(), 64);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(checksums(&db), before);
    let rows = store
        .ended_summaries(EndedJobFilter::Project("science"), 0, 200)
        .unwrap();
    assert_eq!(rows.len(), 129);
    assert_eq!(rows[0].id, "ended-000");
    assert_eq!(rows[0].ended_ms, i64::MAX.unsigned_abs());
    assert_eq!(rows[0].memory_bytes, Some(i64::MAX.unsigned_abs()));
}

#[test]
fn ended_projection_schema_ten_ddl_does_not_walk_history() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let migrate = |rows: u32| {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE ended_jobs(id TEXT PRIMARY KEY,json TEXT NOT NULL);
            CREATE TABLE attempt_ends(job TEXT,attempt INTEGER,json TEXT);",
        )
        .unwrap();
        db.execute_batch(include_str!("../../ended_jobs.sql"))
            .unwrap();
        db.execute("WITH RECURSIVE ids(n) AS (SELECT 1 WHERE ?1>0 UNION ALL SELECT n+1 FROM ids WHERE n<?1)
            INSERT INTO ended_jobs(id,json,kind) SELECT n,'legacy payload','container' FROM ids", [rows]).unwrap();
        let ticks = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&ticks);
        let _ = db.progress_handler(
            100,
            Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }),
        );
        super::migrate(&db, 9).unwrap();
        ticks.load(Ordering::Relaxed)
    };
    let empty = migrate(0);
    let filled = migrate(7000);
    assert!(
        filled <= empty + 2,
        "schema 10 used {filled} slices of 100 VM operations on history vs {empty} when empty"
    );
}

#[test]
fn ended_projection_preserves_cancelled_image_build_progress() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator.state.jobs.get_mut("job-1").unwrap().progress = Some(crate::Progress {
        waiting_for: Some("building image at step 3/6".into()),
        ..crate::Progress::default()
    });
    assert!(coordinator.cancel("job-1", 2000).unwrap());
    coordinator.save_now(2000, "fixture cancellation").unwrap();
    let mut db = Connection::open(root.path().join("state.sqlite")).unwrap();
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    db.query_row(
        "SELECT json,has_progress,progress_waiting_for FROM ended_jobs WHERE id='job-1'",
        [],
        |r| {
            let full: crate::Job = serde_json::from_str(&r.get::<_, String>(0)?).unwrap();
            assert_eq!(full.outcome, Some(Outcome::Cancelled));
            assert!(r.get::<_, bool>(1)?);
            assert_eq!(
                r.get::<_, Option<String>>(2)?,
                full.progress.unwrap().waiting_for
            );
            Ok(())
        },
    )
    .unwrap();
}

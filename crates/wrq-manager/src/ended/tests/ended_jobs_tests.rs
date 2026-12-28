use super::{backfill_batch, next_batch, pending, select, write_batch, Backfill, EndedJobFilter};
use crate::{SqliteStore, Store};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, collections::BTreeMap, path::Path, time::Duration};
use wrq_runner::{Outcome, Phase};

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
        db.execute_batch(include_str!("../ended_jobs.sql")).unwrap();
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

// Compare every field of the original 7,000 rows without making one test
// backfill and compare the whole history under the gate's 10 s limit.
#[test]
fn ended_projection_schema_ten_parity_first_quarter() {
    compare_schema_ten_projection(0..1_750);
}

#[test]
fn ended_projection_schema_ten_parity_second_quarter() {
    compare_schema_ten_projection(1_750..3_500);
}

#[test]
fn ended_projection_schema_ten_parity_third_quarter() {
    compare_schema_ten_projection(3_500..5_250);
}

#[test]
fn ended_projection_schema_ten_parity_fourth_quarter() {
    compare_schema_ten_projection(5_250..7_000);
}

fn compare_schema_ten_projection(ids: std::ops::Range<usize>) {
    let count = ids.len();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    make_legacy(root.path(), &path);
    let db = Connection::open(&path).unwrap();
    let job = db
        .query_row("SELECT json FROM ended_jobs LIMIT 1", [], |row| {
            row.get::<_, String>(0)
        })
        .map(|json| serde_json::from_str::<crate::Job>(&json).unwrap())
        .unwrap();
    db.execute_batch(include_str!("../ended_jobs.sql")).unwrap();
    db.execute_batch("DELETE FROM ended_jobs; PRAGMA user_version=9;")
        .unwrap();
    let outcomes = [
        None,
        Some(Outcome::Passed),
        Some(Outcome::Unexpected),
        Some(Outcome::Failed(17)),
        Some(Outcome::Oom),
        Some(Outcome::Timeout),
        Some(Outcome::Cancelled),
        Some(Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::Cap,
            "disk cap",
        ))),
        Some(Outcome::Error("lost contact".into())),
    ];
    let tx = db.unchecked_transaction().unwrap();
    for n in ids {
        let outcome = &outcomes[n % outcomes.len()];
        let record = history_job(&job, u64::try_from(n).unwrap(), outcome.as_ref());
        tx.execute(
            "INSERT INTO ended_jobs(id,json,kind) VALUES(?1,?2,'container')",
            params![record.id, serde_json::to_string(&record).unwrap()],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    let before = checksums(&db);
    drop(db);
    let store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    // This exercises commit and reopen, not power-loss durability of the synthetic fixture.
    db.pragma_update(None, "synchronous", "OFF").unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        super::SCHEMA
    );
    assert_eq!(
        db.query_row("SELECT count(projection_sha256) FROM ended_jobs", [], |r| r
            .get::<_, u32>(0))
            .unwrap(),
        0
    );
    assert_eq!(backfill_batch(&mut db).unwrap(), 64);
    drop(db);
    drop(store);
    let _store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    db.pragma_update(None, "synchronous", "OFF").unwrap();
    for _ in 1..count / 64 {
        assert_eq!(backfill_batch(&mut db).unwrap(), 64);
    }
    assert_eq!(backfill_batch(&mut db).unwrap(), count % 64);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    assert_schema_ten_rows(&db, count, &before);
}

fn assert_schema_ten_rows(
    db: &Connection,
    count: usize,
    before: &BTreeMap<String, sha2::digest::Output<Sha256>>,
) {
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM ended_jobs e JOIN ended_job_keys k ON k.job_id=e.id
        WHERE k.cursor_ms=e.cursor_ms AND k.worktree=e.worktree AND k.stats_end_ms=e.stats_end_ms
        AND k.counted_outcome IS e.counted_outcome",
            [],
            |r| r.get::<_, u32>(0)
        )
        .unwrap(),
        u32::try_from(count).unwrap()
    );
    let mut select = db.prepare("SELECT * FROM ended_jobs ORDER BY id").unwrap();
    let columns = select
        .column_names()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let mut rows = select.query([]).unwrap();
    let mut checked = 0;
    while let Some(row) = rows.next().unwrap() {
        let json: String = row.get("json").unwrap();
        let full: crate::Job = serde_json::from_str(&json).unwrap();
        let digest = Sha256::digest(json.as_bytes());
        assert_eq!(digest, before[&full.id]);
        for checksum in [
            "projection_sha256",
            "projection_v11_sha256",
            "projection_v12_sha256",
            "projection_v13_sha256",
            "projection_v14_sha256",
            "projection_v15_sha256",
            "projection_v16_sha256",
            "projection_v17_sha256",
            "projection_v18_sha256",
            "projection_v19_sha256",
            "projection_v20_sha256",
            "projection_v21_sha256",
        ] {
            assert_eq!(
                row.get_ref(checksum).unwrap().as_blob().unwrap(),
                &digest[..]
            );
        }
        checked += 1;
        let expected = parent_values(&full);
        for (index, column) in columns.iter().enumerate() {
            if !matches!(
                column.as_str(),
                "json"
                    | "projection_sha256"
                    | "projection_v11_sha256"
                    | "projection_v12_sha256"
                    | "projection_v13_sha256"
                    | "projection_v14_sha256"
                    | "projection_v15_sha256"
                    | "projection_v16_sha256"
                    | "projection_v17_sha256"
                    | "projection_v18_sha256"
                    | "projection_v19_sha256"
                    | "projection_v20_sha256"
                    | "projection_v21_sha256"
                    | "tree"
            ) {
                let value = expected
                    .get(column)
                    .unwrap_or_else(|| panic!("no parity expectation for {column}"));
                assert_eq!(
                    sql_value(row.get_ref(index).unwrap()),
                    *value,
                    "{}: {column}",
                    full.id
                );
            }
        }
        assert_children(db, &full);
    }
    assert_eq!(checked, count);
}

#[test]
fn ended_projection_legacy_attempt_edits_and_deletes_invalidate_children() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    make_legacy(root.path(), &path);
    let store = SqliteStore::open(&path).unwrap();
    let mut db = Connection::open(&path).unwrap();
    let id = "ended-000";
    let sql = "SELECT attempt,exit_code FROM ended_job_attempts WHERE job_id=? ORDER BY position";
    let ready = |db: &Connection| {
        db.query_row(
            "SELECT e.projection_sha256 IS NOT NULL AND k.cursor_ms IS NOT NULL
             FROM ended_jobs e JOIN ended_job_keys k ON e.id=k.job_id WHERE e.id=?",
            [id],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    };
    let mut end = serde_json::json!({"attempt":0,"exit_code":7,"signal":"None","oom_killed":false,"reason":"Exited","ran_s":2});
    let insert = "INSERT INTO attempt_ends(job,attempt,json) VALUES(?1,0,?2)";
    let staged = pending(&db).unwrap();
    db.execute(insert, params![id, end.to_string()]).unwrap();
    write_batch(&mut db, &staged).unwrap();
    assert!(ready(&db));
    assert_eq!(child_rows(&db, sql, id), [serde_json::json!([0, 7])]);
    assert_eq!(
        store.job_by_id(id, None).unwrap().unwrap().attempts[0].exit_code,
        Some(7)
    );
    end["exit_code"] = 8.into();
    db.execute(
        "UPDATE attempt_ends SET json=?2 WHERE job=?1",
        params![id, end.to_string()],
    )
    .unwrap();
    assert!(!ready(&db));
    assert!(child_rows(&db, sql, id).is_empty());
    backfill_batch(&mut db).unwrap();
    assert_eq!(child_rows(&db, sql, id), [serde_json::json!([0, 8])]);
    edit_outcome(&db, id, &Outcome::Oom);
    assert!(!ready(&db));
    assert!(child_rows(&db, sql, id).is_empty());
    backfill_batch(&mut db).unwrap();
    db.execute("DELETE FROM attempt_ends WHERE job=?", [id])
        .unwrap();
    assert!(!ready(&db));
    assert!(child_rows(&db, sql, id).is_empty());
    backfill_batch(&mut db).unwrap();
    db.execute(insert, params![id, end.to_string()]).unwrap();
    assert!(!ready(&db));
    backfill_batch(&mut db).unwrap();
    assert_eq!(child_rows(&db, sql, id), [serde_json::json!([0, 8])]);
    db.execute("DELETE FROM ended_jobs WHERE id=?", [id])
        .unwrap();
    assert!(child_rows(&db, sql, id).is_empty());
}

fn history_job(base: &crate::Job, n: u64, outcome: Option<&Outcome>) -> crate::Job {
    use serde_json::json;
    let mut job = base.clone();
    job.id = format!("history-{n:04}");
    job.submitted_ms = n;
    job.ended_ms = n.is_multiple_of(2).then_some(n + 2000);
    job.outcome = match outcome {
        Some(Outcome::Failed(_)) => Some(Outcome::Failed(-i32::try_from(n).unwrap())),
        other => other.cloned(),
    };
    if n % 4 == 1 {
        job.job_file =
            "[jobs.gate]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']\nsize='medium'\npriority=12"
                .into();
        job.expectation = Some(wrq_core::Expectation::Fail("deadlock".into()));
    } else if n % 4 == 3 {
        job.job_file = "[jobs.gate]\nkind='quint'\nmodel='Model.qnt'\nmodule='Model'\ninit='init'\nstep='step'\ninvariants=['safe']\nsize='big'\npriority=13".into();
    }
    if n == 1 {
        job.job_file.push_str("\nengine='tlc'");
        job.tla = Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "fixture".into(),
        });
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: job.id.clone(),
            recovery: wrq_runner::Recovery {
                cpus: 11,
                fingerprint: None,
            },
        });
    }
    if n <= 1 {
        job.ci = Some(serde_json::from_value(json!({"repository":"org/repo","image":"test:ci",
            "command":[],"working_dir":"/work","config_file":"config.yml","registration_file":"",
            "registration_secret":(n == 0).then_some("named-fixture"),"mounts":[],"cpus":2,"memory_mib":64,
            "priority":1,"timeout":{"secs":60,"nanos":0},"ci_cap_secs":50,"memory":"64MiB"})).unwrap());
    }
    job.source.agent = Some(format!("agent-{n}"));
    job.source.owner = Some(format!("owner-{n}"));
    job.source.repository = Some("source-repository".into());
    job.references = (0..2)
        .filter(|_| n % 13 < 2)
        .map(|i| crate::JobReference {
            source: crate::Source {
                worktree: "/other/tree".into(),
                ..job.source.clone()
            },
            name: format!("alias-{i}"),
            submitted_ms: (i != 0).then_some(n + i),
        })
        .collect();
    if n % 11 < 3 {
        job.privileged_services = vec!["prepare".into(), "run".into()];
    }
    job.written_bytes = Some(n + 33);
    job.log_bytes = Some(n + 38);
    job.meter.cpu_ms = n * 19;
    job.meter.mem_mib_ms = if n == 6 { u64::MAX } else { n * 23 };
    job.meter.used_at_ms = n;
    if n % 7 < 3 {
        job.meter.waits = vec![crate::meter::Wait {
            from_ms: n,
            to_ms: n + 11,
            memory: n.is_multiple_of(2),
        }];
    }
    if n % 13 < 2 {
        let mut a =
            crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&job.id, 0, &[]));
        a.started_ms = n + 500;
        a.ended_ms = Some(n + 1500);
        a.host = "attempt-host".into();
        a.scratch_dir = Some("/scratch/path".into());
        a.last_output_ms = Some(n + 520);
        a.usage.written_bytes = Some(n + 40);
        a.usage.peak_cpu_millis = n + 23;
        a.usage.peak_memory = n + 50;
        a.usage.container_count = Some(2);
        a.log_lines = Some(21);
        a.overload_freeze = (n == 0).then_some(wrq_runner::FreezeTime {
            total_ms: 17,
            ..wrq_runner::FreezeTime::default()
        });
        a.diagnostics = vec!["supervisor failure: detail".into()];
        a.series = vec![crate::ResourceSample {
            timestamp_ms: n + 540,
            cpu_millis: n + 15,
            memory: 15,
            containers: BTreeMap::new(),
        }];
        a.cpu_history.points = vec![(n + 510, 25), (n + 520, 30)];
        let mut level = crate::level_facts_tests::record("level", 1);
        level.resources.memory_peak = Some(n + 100);
        a.level_series.push(level);
        job.attempt = Some(a);
    }
    if n.is_multiple_of(11) {
        job.admitted = Some(serde_json::from_value(json!({"cpus":4,"memory_mib":32,"cap_secs":50,
            "disk_cap_mib":64,"cpu_rounded_from":3,"cpu_rounding":"whole cores","pool_size":8,"pool_lent":n.is_multiple_of(22)})).unwrap());
        job.cpu_ids = vec![3, 5];
        job.platforms = Some(vec!["linux/amd64".into()]);
        job.resume = Some(crate::Resume {
            size: None,
            timeout_secs: Some(43),
            memory_mib: Some(36),
        });
        job.attempt_number = 2;
        job.attempt_lines = Some(3);
        job.prior_running_ms = n + 14;
        job.attempts = ["Exited", "Cap", "Paused", "StoppedByWrq", "Cancelled", "Recovered"].iter().enumerate().map(|(i, reason)|
            serde_json::from_value(json!({"attempt":i,"exit_code":-1,"signal":match i { 0 => json!({"Named":"SIGTERM"}), 1 => json!("None"), _ => json!("Unknown") },
                "oom_killed":false,"error":"attempt error","reason":reason,"ran_s":30,"started_at":n,"ended_at":n+30,"waited_s":25})).unwrap()).collect();
    }
    if n.is_multiple_of(7) {
        job.forgejo = Some(serde_json::from_value(json!({"forge":"forgejo","forge_name":"ci-forge","repo_id":3,
            "run_id":4,"project":"owner/repo","commit":"abc","run":5,"ref":"topic","branch":"main","branch_checked":true,
            "run_url":"https://forge.invalid/run/4","title":"Run title","workflow_id":"workflow","actor":"actor","event":"push",
            "resolved_repository":true})).unwrap());
        job.priority = Some(-4);
        job.held = Some("held".into());
        job.frozen = true;
        job.pause_requested = true;
        job.contact = wrq_core::JobContact::LostContact { since_ms: n + 99 };
        job.grace_left_secs = Some(13);
        job.image_build_warning = Some("image warning".into());
        job.fault = Some("fault".into());
        job.manager_note = Some("manager note".into());
        job.lease_expired = true;
    } else if n % 7 == 1 {
        job.contact = wrq_core::JobContact::HostLost;
    }
    job
}

fn parent_values(job: &crate::Job) -> BTreeMap<String, serde_json::Value> {
    use serde_json::json;
    let full = json!(job);
    let attempt = job.attempt.as_ref();
    let stats_end = job
        .ended_ms
        .or_else(|| attempt.and_then(|a| a.ended_ms))
        .unwrap_or(job.submitted_ms);
    let (kind, memory, cpus, priority, model, size) = match job.submitted_ms % 4 {
        1 => ("tla", None, None, Some(12), Some("Spec"), Some("medium")),
        3 => ("quint", None, None, Some(13), Some("Model"), Some("big")),
        _ => ("container", Some(128_u64 << 20), Some(1), None, None, None),
    };
    let (outcome, counted, exit, error, pause_kind, pause_text) = match &job.outcome {
        Some(Outcome::Failed(code)) => (
            Some("failed"),
            Some("failed"),
            Some(*code),
            None,
            None,
            None,
        ),
        Some(Outcome::Paused(pause)) => (
            Some("paused"),
            Some("at_cap"),
            None,
            None,
            Some("cap"),
            Some(&pause.text),
        ),
        Some(Outcome::Error(error)) => {
            (Some("error"), Some("error"), None, Some(error), None, None)
        }
        other => {
            let text = match other {
                Some(Outcome::Passed) => Some("passed"),
                Some(Outcome::Cancelled) => Some("cancelled"),
                Some(Outcome::Unexpected) => Some("unexpected"),
                Some(Outcome::Oom) => Some("oom"),
                Some(Outcome::Timeout) => Some("timeout"),
                _ => None,
            };
            (text, text, None, None, None, None)
        }
    };
    let mut values: BTreeMap<String, _> = serde_json::from_value(json!({
        "id": job.id, "name": job.name, "kind": kind, "outcome": outcome, "counted_outcome": counted,
        "exit_code": exit, "outcome_error": error, "pause_kind": pause_kind, "pause_text": pause_text,
        "ended_ms": stats_end, "stats_end_ms": stats_end, "actual_ended_ms": job.ended_ms,
        "cursor_ms": job.ended_ms.unwrap_or(job.submitted_ms), "selected_host": job.host,
        "host": attempt.map(|_| "attempt-host").or(job.host.as_deref()),
        "cpus": job.admitted.as_ref().map(|_| 4).or(cpus),
        "memory_bytes": job.admitted.as_ref().map(|_| 32_u64 << 20).or(attempt.map(|_| 1024)).or(memory),
        "declared_memory_bytes": memory, "declared_cpus": cpus, "declared_priority": priority,
        "model_spec": model, "model_size": size, "checkpoint_cpus": job.checkpoint.as_ref().map(|c| c.recovery.cpus),
        "expected": (model == Some("Spec") && outcome == Some("passed")).then_some("a deadlock is reached"),
        "main_service": "", "has_platforms": i64::from(job.platforms.is_some()),
        "contact": match job.contact { wrq_core::JobContact::HostLost => "host_lost", wrq_core::JobContact::Running => "running", _ => "lost_contact" },
        "contact_since_ms": full.pointer("/contact/LostContact/since_ms"),
    })).unwrap();
    values.extend(serde_json::from_value::<BTreeMap<String, _>>(json!({
        "is_ci": i64::from(job.ci.is_some()),
        "ci_uses_registration_secret": i64::from(full.pointer("/ci/registration_secret").is_some_and(serde_json::Value::is_string)),
        "attempt_overload_freeze": i64::from(attempt.is_some_and(|a| a.overload_freeze.is_some())),
        "attempt_frozen": attempt.map(|a| i64::from(a.frozen)),
        "attempt_runner_instance": full.pointer("/attempt/runner_instance"),
        "attempt_pause_requested": attempt.map(|a| i64::from(a.pause_requested)),
        "attempt_oom_reason": full.pointer("/attempt/oom_reason"),
        "run_id": full.pointer("/run/id"),
        "run_started_ms": full.pointer("/run/started_ms"),
        "run_paused_ms": full.pointer("/run/paused_ms"),
        "run_spec_hash": full.pointer("/run/spec_hash"),
        "run_config_hash": full.pointer("/run/config_hash"),
        "checkpoint_attempt": full.pointer("/checkpoint/attempt"),
        "checkpoint_recovery_cpus": full.pointer("/checkpoint/recovery/cpus"),
        "checkpoint_fingerprint": full.pointer("/checkpoint/recovery/fingerprint"),
        "checkpoint_bytes": full.pointer("/checkpoint_bytes"),
        "has_resume": i64::from(job.resume.is_some()),
        "resume_size": job.resume.as_ref().and_then(|r| r.size).map(wrq_core::Size::name),
        "archive_sha256": job.archive_sha256,
        "source_tree_sha256": job.source_tree_sha256,
        "freeze_since_ms": full.pointer("/attempt/overload_freeze/since_ms"),
        "freeze_total_ms": full.pointer("/attempt/overload_freeze/total_ms"),
        "freeze_last_unfreeze_ms": full.pointer("/attempt/overload_freeze/last_unfreeze_ms"),
        "freeze_control_revision": full.pointer("/attempt/overload_freeze/control_revision"),
        "attempt_container_count": full.pointer("/attempt/usage/container_count"),
        "has_progress": i64::from(job.progress.is_some()),
        "progress_position": full.pointer("/progress/position"),
        "progress_waiting_for": full.pointer("/progress/waiting_for"),
        "pool_lent": job.admitted.as_ref().map(|grant| i64::from(grant.pool_lent)),
        "attempt_written_bytes": full.pointer("/attempt/usage/written_bytes"),
        "peak_memory_bytes": attempt.map(|_| job.submitted_ms + 100),
        "peak_cpu_millis": full.pointer("/attempt/usage/peak_cpu_millis"),
        "first_attempt": i64::from(job.attempt_number == 0), "metered": i64::from(job.submitted_ms > 0),
        "lease_expired": i64::from(job.lease_expired),
    })).unwrap());
    for name in [
        "submitted_ms",
        "priority",
        "held",
        "frozen",
        "pause_requested",
        "grace_left_secs",
        "image_build_warning",
        "fault",
        "manager_note",
        "written_bytes",
        "log_bytes",
        "attempt_number",
        "attempt_lines",
        "prior_running_ms",
    ] {
        values.insert(name.to_owned(), sql_json(&full[name]));
    }
    for (part, prefix, fields) in [
        ("source", "", "project worktree branch"),
        ("source", "source_", "agent owner repository"),
        ("forgejo", "forge_", "name repo_id run_id project commit run ref branch branch_checked run_url title workflow_id actor event resolved_repository"),
        ("admitted", "admitted_", "cpus memory_mib cap_secs disk_cap_mib"),
        ("admitted", "", "cpu_rounded_from cpu_rounding pool_size"),
        ("resume", "resume_", "memory_mib timeout_secs"),
        ("attempt", "attempt_", "host started_ms ended_ms timeout_ms last_output_ms scratch_dir memory_limit log_lines"),
        ("meter", "meter_", "cpu_ms mem_mib_ms used_at_ms noted_ms"),
    ] {
        for field in fields.split_whitespace() {
            let source = if part == "forgejo" && field == "name" { "forge_name" } else { field };
            values.insert(format!("{prefix}{field}"), sql_json(&full[part][source]));
        }
    }
    values.insert("forge".into(), full["forgejo"]["forge"].clone());
    values
}

fn sql_json(value: &serde_json::Value) -> serde_json::Value {
    value
        .as_bool()
        .map_or_else(|| value.clone(), |b| i64::from(b).into())
}

fn sql_value(value: rusqlite::types::ValueRef<'_>) -> serde_json::Value {
    use rusqlite::types::ValueRef;
    match value {
        ValueRef::Null => serde_json::Value::Null,
        ValueRef::Integer(n) => n.into(),
        ValueRef::Text(s) => std::str::from_utf8(s).unwrap().into(),
        ValueRef::Blob(bytes) => u64::from_be_bytes(bytes.try_into().unwrap()).into(),
        ValueRef::Real(n) => panic!("unexpected REAL {n}"),
    }
}

fn child_rows(db: &Connection, sql: &str, id: &str) -> Vec<serde_json::Value> {
    let mut query = db.prepare_cached(sql).unwrap();
    let n = query.column_count();
    query
        .query_map([id], |row| {
            Ok((0..n).map(|i| sql_value(row.get_ref(i).unwrap())).collect())
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn assert_children(db: &Connection, job: &crate::Job) {
    use serde_json::json;
    let id = &job.id;
    let actual = child_rows(db, "SELECT position,attempt,exit_code,signal,signal_name,oom_killed,error,reason,ran_s,started_ms,ended_ms,waited_s FROM ended_job_attempts WHERE job_id=? ORDER BY position", id);
    let expected = job
        .attempts
        .iter()
        .enumerate()
        .map(|(i, end)| {
            let signal = json!(end.signal);
            let tag = signal.as_str().unwrap_or("named").to_ascii_lowercase();
            let reason = [
                "exited",
                "cap",
                "paused",
                "stopped_by_wrq",
                "cancelled",
                "recovered",
            ][i];
            json!([
                i,
                end.attempt,
                end.exit_code,
                tag,
                signal["Named"],
                i64::from(end.oom_killed),
                end.error,
                reason,
                end.ran_s,
                end.started_at,
                end.ended_at,
                end.waited_s
            ])
        })
        .collect::<Vec<_>>();
    assert_eq!(actual, expected, "{id}: attempts");
    let actual = child_rows(db, "SELECT position,worktree,name,submitted_ms,project,agent,branch,repository,owner FROM ended_job_references WHERE job_id=? ORDER BY position", id);
    let expected = job
        .references
        .iter()
        .enumerate()
        .map(|(i, r)| {
            json!([
                i,
                r.source.worktree,
                r.name,
                r.submitted_ms,
                r.source.project,
                r.source.agent,
                r.source.branch,
                r.source.repository,
                r.source.owner
            ])
        })
        .collect::<Vec<_>>();
    assert_eq!(actual, expected, "{id}: references");
    let actual = child_rows(
        db,
        "SELECT position,cpu_id FROM ended_job_cpu_ids WHERE job_id=? ORDER BY position",
        id,
    );
    assert_eq!(
        actual,
        job.cpu_ids
            .iter()
            .enumerate()
            .map(|(i, cpu)| json!([i, cpu]))
            .collect::<Vec<_>>(),
        "{id}: cpu ids"
    );
    let actual = child_rows(db, "SELECT kind,position,timestamp_ms,cpu_millis FROM ended_job_cpu_series WHERE job_id=? ORDER BY kind,position", id);
    let mut expected = Vec::new();
    if let Some(a) = &job.attempt {
        expected.extend(
            a.series
                .iter()
                .enumerate()
                .map(|(i, s)| json!(["detail", i, s.timestamp_ms, s.cpu_millis])),
        );
        expected.extend(
            a.cpu_history
                .points
                .iter()
                .enumerate()
                .map(|(i, (ms, cpu))| json!(["history", i, ms, cpu])),
        );
    }
    assert_eq!(actual, expected, "{id}: cpu series");
    let actual = child_rows(db, "SELECT kind,position,value FROM ended_job_text_items WHERE job_id=? ORDER BY kind,position", id);
    let mut expected = Vec::new();
    for (kind, items) in [
        (
            "diagnostic",
            job.attempt.as_ref().map_or(&[][..], |a| &a.diagnostics),
        ),
        ("platform", job.platforms.as_deref().unwrap_or_default()),
        ("privileged_service", &job.privileged_services),
    ] {
        expected.extend(items.iter().enumerate().map(|(i, s)| json!([kind, i, s])));
    }
    assert_eq!(actual, expected, "{id}: text items");
    let actual = child_rows(db, "SELECT position,from_ms,to_ms,memory FROM ended_job_waits WHERE job_id=? ORDER BY position", id);
    assert_eq!(
        actual,
        job.meter
            .waits
            .iter()
            .enumerate()
            .map(|(i, w)| json!([i, w.from_ms, w.to_ms, i64::from(w.memory)]))
            .collect::<Vec<_>>(),
        "{id}: waits"
    );
}

fn make_legacy(root: &Path, path: &Path) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA user_version=8;
         CREATE TABLE state (id INTEGER PRIMARY KEY CHECK(id=1), json TEXT NOT NULL);
         CREATE TABLE ended_jobs (id TEXT PRIMARY KEY, json TEXT NOT NULL);",
    )
    .unwrap();
    let mut active = serde_json::to_value(crate::store_tests::state()).unwrap();
    active["ended_jobs_split"] = true.into();
    db.execute(
        "INSERT INTO state(id,json) VALUES(1,?1)",
        [active.to_string()],
    )
    .unwrap();
    let fixture_root = root.join("fixture");
    std::fs::create_dir(&fixture_root).unwrap();
    let fixture = crate::fixtures::basic(&fixture_root).unwrap();
    let mut job = fixture.state.jobs["job-1"].clone();
    job.phase = Phase::Ended;
    job.outcome = Some(Outcome::Passed);
    job.source.project = "science".into();
    job.source.branch = Some("topic".into());
    job.source.worktree = "/src/topic".into();
    job.host = Some("fixture".into());
    let tx = db.unchecked_transaction().unwrap();
    for n in 0..129 {
        let mut job = job.clone();
        job.id = format!("ended-{n:03}");
        job.ended_ms = Some(n);
        if n == 127 {
            let mut status = crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(
                &job.id,
                0,
                &[],
            ));
            status.host = "attempt-host".into();
            status.ended_ms = Some(n);
            status.memory_limit = 64 << 20;
            job.ended_ms = None;
            job.cpu_ids = vec![4, 5];
            job.attempt = Some(status);
        }
        if n == 126 {
            job.admitted = Some(crate::Admitted {
                cpus: 3,
                cpu_rounded_from: None,
                cpu_rounding: None,
                pool_size: None,
                pool_lent: false,
                memory_mib: 32,
                cap_secs: None,
                disk_cap_mib: None,
            });
            job.ended_ms = None;
            job.submitted_ms = n;
        }
        tx.execute(
            "INSERT INTO ended_jobs(id,json) VALUES(?1,?2)",
            params![job.id, serde_json::to_string(&job).unwrap()],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

fn projected(db: &Connection) -> u32 {
    db.query_row("SELECT count(kind) FROM ended_jobs", [], |row| row.get(0))
        .unwrap()
}

fn checksums(db: &Connection) -> BTreeMap<String, sha2::digest::Output<Sha256>> {
    // This is the legacy reader's exact SELECT, including after schema 9 and after backfill.
    let mut statement = db.prepare("SELECT id,json FROM ended_jobs").unwrap();
    statement
        .query_map([], |row| {
            let id: String = row.get(0)?;
            let json: String = row.get(1)?;
            Ok((id, Sha256::digest(json.as_bytes())))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn edit_outcome(db: &Connection, id: &str, outcome: &Outcome) {
    let json: String = db
        .query_row("SELECT json FROM ended_jobs WHERE id=?1", [id], |row| {
            row.get(0)
        })
        .unwrap();
    let mut job: crate::Job = serde_json::from_str(&json).unwrap();
    job.outcome = Some(outcome.clone());
    db.execute(
        "UPDATE ended_jobs SET json=?1 WHERE id=?2",
        params![serde_json::to_string(&job).unwrap(), id],
    )
    .unwrap();
}

#[test]
fn ended_source_receipt_upgrade_backfills_and_invalidates() {
    let mut db = schema_eighteen();
    db.execute_batch(include_str!("../../ended_checkpoint.sql"))
        .unwrap();
    db.execute_batch(include_str!("../../ended_resume.sql"))
        .unwrap();
    db.pragma_update(None, "user_version", 20).unwrap();
    let mut job = base_job();
    job.archive_sha256 = Some(format!("sha256:{}", "a".repeat(64)));
    job.source_tree_sha256 = Some(format!("sha256:{}", "b".repeat(64)));
    insert(&db, &job);
    db.execute_batch(
        "UPDATE ended_jobs SET cursor_ms=42,projection_sha256=zeroblob(32),
         projection_v11_sha256=zeroblob(32),projection_v12_sha256=zeroblob(32),
         projection_v13_sha256=zeroblob(32),projection_v14_sha256=zeroblob(32),
         projection_v15_sha256=zeroblob(32),projection_v16_sha256=zeroblob(32),
         projection_v17_sha256=zeroblob(32),projection_v18_sha256=zeroblob(32),
         projection_v19_sha256=zeroblob(32),projection_v20_sha256=zeroblob(32);
         UPDATE ended_job_scan SET after_id=(SELECT max(id) FROM ended_jobs),
                                   last_id=(SELECT max(id) FROM ended_jobs);",
    )
    .unwrap();

    migrate(&db, 20).unwrap();
    let receipt_values = |db: &Connection| -> (Value, Value, Value) {
        db.query_row(
            "SELECT archive_sha256,source_tree_sha256,projection_v21_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
    };
    let pending = (Value::Null, Value::Null, Value::Null);
    assert_eq!(receipt_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    assert_eq!(
        receipt_values(&db),
        (
            Value::Text(format!("sha256:{}", "a".repeat(64))),
            Value::Text(format!("sha256:{}", "b".repeat(64))),
            Value::Blob(Sha256::digest(payload(&job).as_bytes()).to_vec()),
        )
    );

    let mut edited = job.clone();
    edited.archive_sha256 = None;
    edited.source_tree_sha256 = None;
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&edited)],
    )
    .unwrap();
    assert_eq!(receipt_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(
        receipt_values(&db),
        (
            Value::Null,
            Value::Null,
            Value::Blob(Sha256::digest(payload(&edited).as_bytes()).to_vec()),
        )
    );
}

#[test]
fn ended_source_receipt_write_failure_rolls_back_the_projection_batch() {
    let mut db = schema_eleven();
    migrate(&db, 11).unwrap();
    let job = base_job();
    insert(&db, &job);
    db.execute_batch(
        "CREATE TRIGGER refuse_source_receipt BEFORE UPDATE OF projection_v21_sha256 ON ended_jobs
         WHEN NEW.projection_v21_sha256 IS NOT NULL BEGIN
             SELECT RAISE(ABORT,'source receipt write refused');
         END;",
    )
    .unwrap();
    let error = backfill_batch(&mut db).unwrap_err();
    assert!(format!("{error:#}").contains("source receipt write refused"));
    let ready: (Option<Vec<u8>>, Option<Vec<u8>>) = db
        .query_row(
            "SELECT projection_sha256,projection_v21_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(ready, (None, None));
}

#[test]
fn ended_attempt_status_write_failure_rolls_back_the_projection_batch() {
    let mut db = schema_eleven();
    migrate(&db, 11).unwrap();
    let job = base_job();
    insert(&db, &job);
    db.execute_batch(
        "CREATE TRIGGER refuse_attempt_status BEFORE UPDATE OF projection_v17_sha256 ON ended_jobs
         WHEN NEW.projection_v17_sha256 IS NOT NULL BEGIN
             SELECT RAISE(ABORT,'attempt status write refused');
         END;",
    )
    .unwrap();
    let error = backfill_batch(&mut db).unwrap_err();
    assert!(format!("{error:#}").contains("attempt status write refused"));
    let ready: (Option<Vec<u8>>, Option<Vec<u8>>) = db
        .query_row(
            "SELECT projection_sha256,projection_v17_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(ready, (None, None));
    db.execute_batch("DROP TRIGGER refuse_attempt_status")
        .unwrap();
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
}

#[test]
fn ended_checkpoint_write_failure_rolls_back_the_projection_batch() {
    let mut db = schema_eleven();
    migrate(&db, 11).unwrap();
    let job = base_job();
    insert(&db, &job);
    db.execute_batch(
        "CREATE TRIGGER refuse_checkpoint BEFORE UPDATE OF projection_v19_sha256 ON ended_jobs
         WHEN NEW.projection_v19_sha256 IS NOT NULL BEGIN
             SELECT RAISE(ABORT,'checkpoint write refused');
         END;",
    )
    .unwrap();
    let error = backfill_batch(&mut db).unwrap_err();
    assert!(format!("{error:#}").contains("checkpoint write refused"));
    let ready: (Option<Vec<u8>>, Option<Vec<u8>>) = db
        .query_row(
            "SELECT projection_sha256,projection_v19_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(ready, (None, None));
    db.execute_batch("DROP TRIGGER refuse_checkpoint").unwrap();
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
}

#[test]
fn ended_resume_write_failure_rolls_back_the_projection_batch() {
    let mut db = schema_eleven();
    migrate(&db, 11).unwrap();
    let job = base_job();
    insert(&db, &job);
    db.execute_batch(
        "CREATE TRIGGER refuse_resume BEFORE UPDATE OF projection_v20_sha256 ON ended_jobs
         WHEN NEW.projection_v20_sha256 IS NOT NULL BEGIN
             SELECT RAISE(ABORT,'resume options write refused');
         END;",
    )
    .unwrap();
    let error = backfill_batch(&mut db).unwrap_err();
    assert!(format!("{error:#}").contains("resume options write refused"));
    let ready: (Option<Vec<u8>>, Option<Vec<u8>>) = db
        .query_row(
            "SELECT projection_sha256,projection_v20_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(ready, (None, None));
    db.execute_batch("DROP TRIGGER refuse_resume").unwrap();
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
}

#[test]
fn ended_submission_parity_first_quarter() {
    schema_eleven_parity(0);
}
#[test]
fn ended_submission_parity_second_quarter() {
    schema_eleven_parity(1);
}
#[test]
fn ended_submission_parity_third_quarter() {
    schema_eleven_parity(2);
}
#[test]
fn ended_submission_parity_last_quarter() {
    schema_eleven_parity(3);
}

#[test]
fn ended_submission_invalidates_on_legacy_edits_and_delete() {
    let mut db = schema_ten();
    let mut job = base_job();
    job.args = vec!["old argument".into()];
    insert(&db, &job);
    migrate(&db, 10).unwrap();
    assert!(typed_tree(&db, &job.id).is_none());
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(typed_args(&db, &job.id), job.args);

    job.args.clear();
    job.tree = PathBuf::from("/changed tree");
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&job)],
    )
    .unwrap();
    assert!(typed_tree(&db, &job.id).is_none());
    assert_eq!(typed_args(&db, &job.id), [] as [String; 0]);
    let legacy = crate::ended_read::legacy(&db, &job.id).unwrap();
    assert_eq!(
        (legacy.args, legacy.tree),
        (job.args.clone(), job.tree.clone())
    );
    let staged = super::pending(&db).unwrap();
    job.args = vec!["changed argument".into()];
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&job)],
    )
    .unwrap();
    assert_eq!(super::write_batch(&mut db, &staged).unwrap(), 0);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(typed_tree(&db, &job.id).unwrap().0, job.tree);
    assert_eq!(typed_args(&db, &job.id), job.args);

    let end = r#"{"attempt":0,"exit_code":7,"signal":"None","oom_killed":false,"reason":"Exited","ran_s":2}"#;
    db.execute(
        "INSERT INTO attempt_ends VALUES(?,0,?)",
        params![job.id, end],
    )
    .unwrap();
    for sql in [
        "UPDATE attempt_ends SET attempt=1 WHERE job=?",
        "DELETE FROM attempt_ends WHERE job=?",
        "DELETE FROM ended_jobs WHERE id=?",
    ] {
        assert!(typed_tree(&db, &job.id).is_none());
        assert_eq!(typed_args(&db, &job.id), [] as [String; 0]);
        assert_eq!(backfill_batch(&mut db).unwrap(), 1);
        assert_eq!(typed_args(&db, &job.id), job.args);
        db.execute(sql, [&job.id]).unwrap();
    }
    assert!(typed_tree(&db, &job.id).is_none());
    assert_eq!(typed_args(&db, &job.id), [] as [String; 0]);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
}

#[test]
fn ended_submission_ddl_does_not_walk_schema_ten_history() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let measured = |len: u32| {
        let db = schema_ten();
        db.execute("WITH RECURSIVE ids(n) AS (SELECT 1 WHERE ?1>0 UNION ALL SELECT n+1 FROM ids WHERE n<?1)
                    INSERT INTO ended_jobs(id,json) SELECT n,'legacy payload' FROM ids", [len]).unwrap();
        db.execute_batch("UPDATE ended_jobs SET cursor_ms=42,projection_sha256=zeroblob(32)")
            .unwrap();
        let ticks = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&ticks);
        db.progress_handler(
            100,
            Some(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
        migrate(&db, 10).unwrap();
        ticks.load(Ordering::Relaxed)
    };
    let empty = measured(0);
    let filled = measured(7000);
    assert!(filled > 0, "SQLite did not call the progress handler");
    assert!(
        filled <= empty + 2,
        "migration used {filled} slices of 100 VM operations on history vs {empty} when empty"
    );
}

#[test]
fn ended_submission_rolls_back_ddl_on_late_error() {
    let db = schema_ten();
    let job = base_job();
    insert(&db, &job);
    db.execute_batch(
        "CREATE TRIGGER refuse_scan_reset BEFORE UPDATE ON ended_job_scan BEGIN
           SELECT RAISE(ABORT,'fixture: cannot reset scan');
         END;",
    )
    .unwrap();
    let error = migrate(&db, 10).unwrap_err();
    assert!(
        error.to_string().contains("fixture: cannot reset scan"),
        "{error:#}"
    );
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        10
    );
    db.prepare("SELECT projection_v11_sha256 FROM ended_jobs")
        .unwrap_err();
    db.prepare("SELECT tree FROM ended_jobs").unwrap_err();
    db.prepare("SELECT value FROM ended_job_args").unwrap_err();
    assert_eq!(
        db.query_row("SELECT json FROM ended_jobs WHERE id=?", [&job.id], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        payload(&job)
    );
    db.execute_batch("DROP TRIGGER refuse_scan_reset").unwrap();
    migrate(&db, 10).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        super::SCHEMA
    );
}

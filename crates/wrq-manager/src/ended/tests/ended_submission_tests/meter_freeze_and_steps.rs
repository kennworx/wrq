#[test]
fn ended_meter_upgrade_backfills_without_rewriting_ready_keys() {
    let mut db = schema_eleven();
    let mut job = base_job();
    job.meter.used_at_ms = u64::MAX;
    job.meter.noted_ms = 17;
    insert(&db, &job);
    db.execute(
        "UPDATE ended_jobs SET cursor_ms=42,tree='legacy-tree',
         projection_sha256=zeroblob(32),projection_v11_sha256=zeroblob(32) WHERE id=?",
        [&job.id],
    )
    .unwrap();
    db.execute(
        "INSERT INTO ended_job_args VALUES(?,0,'legacy-arg')",
        [&job.id],
    )
    .unwrap();
    db.execute_batch(
        "UPDATE ended_job_scan SET after_id=(SELECT max(id) FROM ended_jobs),
                      last_id=(SELECT max(id) FROM ended_jobs)",
    )
    .unwrap();
    migrate(&db, 11).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, u32>(0))
            .unwrap(),
        super::SCHEMA
    );
    let read_meter = |db: &Connection| {
        db.query_row(
            "SELECT meter_used_at_ms,meter_noted_ms,projection_v12_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |r| Ok((r.get::<_, Option<rusqlite::types::Value>>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, Option<Vec<u8>>>(2)?)),
        ).unwrap()
    };
    assert_eq!(read_meter(&db), (None, None, None));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    let old = db
        .query_row(
            "SELECT cursor_ms FROM ended_job_keys WHERE job_id=?",
            [&job.id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(old, 42);
    assert_eq!(
        typed_tree(&db, &job.id).unwrap().0,
        PathBuf::from("legacy-tree")
    );
    assert_eq!(typed_args(&db, &job.id), ["legacy-arg"]);
    assert_eq!(
        read_meter(&db),
        (
            Some(ended_projection::integer(u64::MAX)),
            Some(17),
            Some(Sha256::digest(payload(&job).as_bytes()).to_vec())
        )
    );
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);

    let end = r#"{"attempt":0,"exit_code":7,"signal":"None","oom_killed":false,"reason":"Exited","ran_s":2}"#;
    db.execute(
        "INSERT INTO attempt_ends VALUES(?,0,?)",
        params![job.id, end],
    )
    .unwrap();
    assert_eq!(read_meter(&db), (None, None, None));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    job.meter.noted_ms = 29;
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&job)],
    )
    .unwrap();
    assert_eq!(read_meter(&db), (None, None, None));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(read_meter(&db).1, Some(29));
}

#[test]
fn ended_freeze_upgrade_backfills_and_invalidates_without_rewriting_ready_keys() {
    let mut db = schema_eleven();
    db.execute_batch(include_str!("../../ended_meter.sql"))
        .unwrap();
    db.pragma_update(None, "user_version", 12).unwrap();
    let mut job = base_job();
    let mut attempt =
        crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&job.id, 1, &[]));
    attempt.overload_freeze = Some(wrq_runner::FreezeTime {
        total_ms: 31,
        ..Default::default()
    });
    job.attempt = Some(attempt);
    insert(&db, &job);
    db.execute(
        "UPDATE ended_jobs SET cursor_ms=42,attempt_overload_freeze=1,meter_used_at_ms=17,
         projection_sha256=zeroblob(32),projection_v11_sha256=zeroblob(32),
         projection_v12_sha256=zeroblob(32) WHERE id=?",
        [&job.id],
    )
    .unwrap();
    db.execute_batch(
        "UPDATE ended_job_scan SET after_id=(SELECT max(id) FROM ended_jobs),
                      last_id=(SELECT max(id) FROM ended_jobs)",
    )
    .unwrap();
    migrate(&db, 12).unwrap();
    let projected = |db: &Connection| {
        db.query_row(
            "SELECT freeze_total_ms,projection_v13_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<Vec<u8>>>(1)?)),
        )
        .unwrap()
    };
    assert_eq!(projected(&db), (None, None));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(
        projected(&db),
        (
            Some(31),
            Some(Sha256::digest(payload(&job).as_bytes()).to_vec())
        )
    );
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    let preserved = db
        .query_row(
            "SELECT k.cursor_ms,e.meter_used_at_ms,e.projection_v12_sha256
         FROM ended_job_keys k JOIN ended_jobs e ON e.id=k.job_id WHERE e.id=?",
            [&job.id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(preserved, (42, 17, vec![0; 32]));

    let end = r#"{"attempt":0,"exit_code":7,"signal":"None","oom_killed":false,"reason":"Exited","ran_s":2}"#;
    db.execute(
        "INSERT INTO attempt_ends VALUES(?,0,?)",
        params![job.id, end],
    )
    .unwrap();
    assert_eq!(projected(&db), (None, None));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(projected(&db).0, Some(31));

    job.attempt.as_mut().unwrap().overload_freeze = None;
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&job)],
    )
    .unwrap();
    assert_eq!(projected(&db), (None, None));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(
        projected(&db),
        (
            None,
            Some(Sha256::digest(payload(&job).as_bytes()).to_vec())
        )
    );
}

#[test]
fn ended_steps_upgrade_backfills_and_cleans_ordered_rows() {
    let mut db = schema_eleven();
    db.execute_batch(include_str!("../../ended_meter.sql"))
        .unwrap();
    db.execute_batch(include_str!("../../ended_freeze.sql"))
        .unwrap();
    db.pragma_update(None, "user_version", 13).unwrap();
    let mut job = base_job();
    let mut attempt =
        crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&job.id, 1, &[]));
    attempt.steps.push(wrq_runner::Step {
        timestamp_ms: 7,
        depth: 1,
        name: "retained step".into(),
        status: "started".into(),
    });
    job.attempt = Some(attempt);
    insert(&db, &job);
    db.execute(
        "UPDATE ended_jobs SET cursor_ms=42,projection_sha256=zeroblob(32),
         projection_v11_sha256=zeroblob(32),projection_v12_sha256=zeroblob(32),
         projection_v13_sha256=zeroblob(32) WHERE id=?",
        [&job.id],
    )
    .unwrap();
    db.execute_batch(
        "UPDATE ended_job_scan SET after_id=(SELECT max(id) FROM ended_jobs),
                       last_id=(SELECT max(id) FROM ended_jobs)",
    )
    .unwrap();
    migrate(&db, 13).unwrap();
    let steps = |db: &Connection| {
        db.query_row(
            "SELECT count(*) FROM ended_job_steps WHERE job_id=?",
            [&job.id],
            |row| row.get::<_, u32>(0),
        )
        .unwrap()
    };
    let readiness = |db: &Connection| {
        db.query_row(
            "SELECT projection_v14_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .unwrap()
    };
    assert_eq!((readiness(&db), steps(&db)), (None, 0));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(steps(&db), 1);
    assert_eq!(
        readiness(&db).unwrap(),
        Sha256::digest(payload(&job).as_bytes()).to_vec()
    );
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    let older = db
        .query_row(
            "SELECT k.cursor_ms,e.projection_v13_sha256
             FROM ended_job_keys k JOIN ended_jobs e ON e.id=k.job_id WHERE e.id=?",
            [&job.id],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .unwrap();
    assert_eq!(older, (42, vec![0; 32]));

    let end = r#"{"attempt":0,"exit_code":7,"signal":"None","oom_killed":false,"reason":"Exited","ran_s":2}"#;
    db.execute(
        "INSERT INTO attempt_ends VALUES(?,0,?)",
        params![job.id, end],
    )
    .unwrap();
    assert_eq!((readiness(&db), steps(&db)), (None, 0));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(steps(&db), 1);

    db.execute("DELETE FROM ended_jobs WHERE id=?", [&job.id])
        .unwrap();
    assert_eq!(steps(&db), 0);
    insert(&db, &job);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(steps(&db), 1);

    job.attempt.as_mut().unwrap().steps.clear();
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&job)],
    )
    .unwrap();
    assert_eq!((readiness(&db), steps(&db)), (None, 0));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(
        (readiness(&db), steps(&db)),
        (Some(Sha256::digest(payload(&job).as_bytes()).to_vec()), 0)
    );
}

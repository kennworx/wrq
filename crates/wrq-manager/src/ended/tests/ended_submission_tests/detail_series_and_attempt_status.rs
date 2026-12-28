#[test]
fn ended_series_memory_upgrade_backfills_and_invalidates_detail_rows() {
    let mut db = schema_eleven();
    for sql in [
        include_str!("../../ended_meter.sql"),
        include_str!("../../ended_freeze.sql"),
        include_str!("../../ended_steps.sql"),
    ] {
        db.execute_batch(sql).unwrap();
    }
    db.pragma_update(None, "user_version", 14).unwrap();
    let mut job = base_job();
    let mut attempt =
        crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&job.id, 1, &[]));
    attempt.cpu_history.points = vec![(13, 17)];
    attempt.series.push(crate::model::ResourceSample {
        timestamp_ms: 13,
        cpu_millis: 17,
        memory: u64::MAX,
        containers: std::collections::BTreeMap::new(),
    });
    job.attempt = Some(attempt);
    insert(&db, &job);
    db.execute(
        "UPDATE ended_jobs SET cursor_ms=42,projection_sha256=zeroblob(32),
         projection_v11_sha256=zeroblob(32),projection_v12_sha256=zeroblob(32),
         projection_v13_sha256=zeroblob(32),projection_v14_sha256=zeroblob(32) WHERE id=?",
        [&job.id],
    )
    .unwrap();
    db.execute(
        "INSERT INTO ended_job_cpu_series VALUES(?1,'detail',0,13,17), (?1,'history',0,13,17)",
        [&job.id],
    )
    .unwrap();
    db.execute_batch(
        "UPDATE ended_job_scan SET after_id=(SELECT max(id) FROM ended_jobs),
                       last_id=(SELECT max(id) FROM ended_jobs)",
    )
    .unwrap();
    migrate(&db, 14).unwrap();
    let readiness = |db: &Connection| {
        db.query_row(
            "SELECT projection_v15_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .unwrap()
    };
    let samples = |db: &Connection| {
        let mut stmt = db
            .prepare(
                "SELECT memory FROM ended_job_cpu_series WHERE job_id=? ORDER BY kind,position",
            )
            .unwrap();
        let rows = stmt
            .query_map([&job.id], |row| row.get::<_, Value>(0))
            .unwrap();
        rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
    };
    assert_eq!(readiness(&db), None);
    assert_eq!(samples(&db), [Value::Null, Value::Null]);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    assert_eq!(
        readiness(&db).unwrap(),
        Sha256::digest(payload(&job).as_bytes()).to_vec()
    );
    let key: i64 = db
        .query_row(
            "SELECT cursor_ms FROM ended_job_keys WHERE job_id=?",
            [&job.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(key, 42);
    assert_eq!(
        samples(&db),
        [Value::Blob(u64::MAX.to_be_bytes().to_vec()), Value::Null]
    );

    let end = r#"{"attempt":0,"exit_code":7,"signal":"None","oom_killed":false,"reason":"Exited","ran_s":2}"#;
    db.execute(
        "INSERT INTO attempt_ends VALUES(?,0,?)",
        params![job.id, end],
    )
    .unwrap();
    assert_eq!(readiness(&db), None);
    assert_eq!(samples(&db), []);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);

    job.attempt.as_mut().unwrap().series[0].memory = 0;
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&job)],
    )
    .unwrap();
    assert_eq!(readiness(&db), None);
    assert_eq!(samples(&db), []);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(samples(&db), [Value::Integer(0), Value::Null]);
    db.execute("DELETE FROM ended_jobs WHERE id=?", [&job.id])
        .unwrap();
    assert_eq!(samples(&db), []);
}

#[test]
fn ended_series_containers_upgrade_backfills_and_invalidates_detail_rows() {
    let mut db = schema_eleven();
    for sql in [
        include_str!("../../ended_meter.sql"),
        include_str!("../../ended_freeze.sql"),
        include_str!("../../ended_steps.sql"),
        include_str!("../../ended_series_memory.sql"),
    ] {
        db.execute_batch(sql).unwrap();
    }
    db.pragma_update(None, "user_version", 15).unwrap();
    let mut job = base_job();
    let mut attempt =
        crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&job.id, 1, &[]));
    attempt.series.push(crate::model::ResourceSample {
        timestamp_ms: 13,
        cpu_millis: 17,
        memory: 23,
        containers: std::collections::BTreeMap::from([(
            "db".into(),
            wrq_runner::ContainerMemory {
                current_mib: 29,
                ..Default::default()
            },
        )]),
    });
    job.attempt = Some(attempt);
    insert(&db, &job);
    db.execute(
        "UPDATE ended_jobs SET cursor_ms=42,projection_sha256=zeroblob(32),
         projection_v11_sha256=zeroblob(32),projection_v12_sha256=zeroblob(32),
         projection_v13_sha256=zeroblob(32),projection_v14_sha256=zeroblob(32),
         projection_v15_sha256=zeroblob(32) WHERE id=?",
        [&job.id],
    )
    .unwrap();
    db.execute(
        "INSERT INTO ended_job_cpu_series VALUES(?1,'detail',0,13,17,23)",
        [&job.id],
    )
    .unwrap();
    db.execute_batch("UPDATE ended_job_scan SET after_id=NULL,last_id=NULL")
        .unwrap();
    migrate(&db, 15).unwrap();
    let readiness = |db: &Connection| {
        db.query_row(
            "SELECT projection_v16_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        )
        .unwrap()
    };
    let count = |db: &Connection| {
        db.query_row(
            "SELECT count(*) FROM ended_job_series_containers WHERE job_id=?",
            [&job.id],
            |row| row.get::<_, u32>(0),
        )
        .unwrap()
    };
    assert_eq!((readiness(&db), count(&db)), (None, 0));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    assert_eq!(
        (readiness(&db), count(&db)),
        (Some(Sha256::digest(payload(&job).as_bytes()).to_vec()), 1)
    );
    let (key, old_digest): (i64, Vec<u8>) = db
        .query_row(
            "SELECT k.cursor_ms,e.projection_v15_sha256 FROM ended_job_keys k
         JOIN ended_jobs e ON e.id=k.job_id WHERE k.job_id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((key, old_digest), (42, vec![0; 32]));

    let end = r#"{"attempt":0,"exit_code":7,"signal":"None","oom_killed":false,"reason":"Exited","ran_s":2}"#;
    db.execute(
        "INSERT INTO attempt_ends VALUES(?,0,?)",
        params![job.id, end],
    )
    .unwrap();
    assert_eq!((readiness(&db), count(&db)), (None, 0));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(count(&db), 1);

    let mut explicit_empty = serde_json::to_value(&job).unwrap();
    explicit_empty["attempt"]["series"][0]["containers"] = serde_json::json!({});
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, explicit_empty.to_string()],
    )
    .unwrap();
    assert_eq!((readiness(&db), count(&db)), (None, 0));
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert!(readiness(&db).is_some());
    assert_eq!(count(&db), 0);

    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&job)],
    )
    .unwrap();
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(count(&db), 1);
    db.execute("DELETE FROM ended_jobs WHERE id=?", [&job.id])
        .unwrap();
    assert_eq!(count(&db), 0);
}

#[test]
fn ended_attempt_status_upgrade_backfills_and_invalidates_scalars() {
    let mut db = schema_eleven();
    for sql in [
        include_str!("../../ended_meter.sql"),
        include_str!("../../ended_freeze.sql"),
        include_str!("../../ended_steps.sql"),
        include_str!("../../ended_series_memory.sql"),
        include_str!("../../ended_series_containers.sql"),
    ] {
        db.execute_batch(sql).unwrap();
    }
    db.pragma_update(None, "user_version", 16).unwrap();
    let mut job = base_job();
    let mut attempt =
        crate::AttemptStatus::from(&crate::level_facts_tests::attempt_after(&job.id, 1, &[]));
    attempt.frozen = true;
    attempt.runner_instance = Some("retained-runner".into());
    attempt.pause_requested = true;
    attempt.oom_reason = Some("quota exceeded".into());
    job.attempt = Some(attempt);
    insert(&db, &job);
    db.execute(
        "UPDATE ended_jobs SET cursor_ms=42,projection_sha256=zeroblob(32),
         projection_v11_sha256=zeroblob(32),projection_v12_sha256=zeroblob(32),
         projection_v13_sha256=zeroblob(32),projection_v14_sha256=zeroblob(32),
         projection_v15_sha256=zeroblob(32),projection_v16_sha256=zeroblob(32) WHERE id=?",
        [&job.id],
    )
    .unwrap();
    db.execute_batch("UPDATE ended_job_scan SET after_id=NULL,last_id=NULL")
        .unwrap();

    migrate(&db, 16).unwrap();
    let status_values = |db: &Connection| -> [Value; 5] {
        db.query_row(
            "SELECT attempt_frozen,attempt_runner_instance,attempt_pause_requested,
             attempt_oom_reason,projection_v17_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| {
                Ok([
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ])
            },
        )
        .unwrap()
    };
    let pending = [const { Value::Null }; 5];
    assert_eq!(status_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    let stored = [
        Value::Integer(1),
        Value::Text("retained-runner".into()),
        Value::Integer(1),
        Value::Text("quota exceeded".into()),
        Value::Blob(Sha256::digest(payload(&job).as_bytes()).to_vec()),
    ];
    assert_eq!(status_values(&db), stored);
    let (cursor, earlier): (i64, Vec<u8>) = db
        .query_row(
            "SELECT k.cursor_ms,e.projection_v16_sha256 FROM ended_job_keys k
         JOIN ended_jobs e ON e.id=k.job_id WHERE k.job_id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((cursor, earlier), (42, vec![0; 32]));

    let end = r#"{"attempt":0,"exit_code":7,"signal":"None","oom_killed":false,"reason":"Exited","ran_s":2}"#;
    db.execute(
        "INSERT INTO attempt_ends VALUES(?,0,?)",
        params![job.id, end],
    )
    .unwrap();
    assert_eq!(status_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(status_values(&db), stored);

    job.attempt = None;
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&job)],
    )
    .unwrap();
    assert_eq!(status_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(&status_values(&db)[..4], &pending[..4]);
    assert!(matches!(status_values(&db)[4], Value::Blob(_)));
}

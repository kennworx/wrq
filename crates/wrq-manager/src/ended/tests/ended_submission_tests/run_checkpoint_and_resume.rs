#[test]
fn ended_run_upgrade_leaves_earlier_projections_ready_and_backfills() {
    let mut db = schema_eleven();
    for sql in [
        include_str!("../../ended_meter.sql"),
        include_str!("../../ended_freeze.sql"),
        include_str!("../../ended_steps.sql"),
        include_str!("../../ended_series_memory.sql"),
        include_str!("../../ended_series_containers.sql"),
        include_str!("../../ended_attempt_status.sql"),
    ] {
        db.execute_batch(sql).unwrap();
    }
    db.pragma_update(None, "user_version", 17).unwrap();
    let mut job = base_job();
    job.run.id = "earlier-attempt".into();
    job.run.started_ms = Some(5);
    job.run.paused_ms = 11;
    job.run.spec_hash = Some("spec-hash".into());
    job.run.config_hash = Some("config-hash".into());
    insert(&db, &job);
    db.execute_batch(
        "UPDATE ended_jobs SET cursor_ms=42,projection_sha256=zeroblob(32),
         projection_v11_sha256=zeroblob(32),projection_v12_sha256=zeroblob(32),
         projection_v13_sha256=zeroblob(32),projection_v14_sha256=zeroblob(32),
         projection_v15_sha256=zeroblob(32),projection_v16_sha256=zeroblob(32),
         projection_v17_sha256=zeroblob(32);
         UPDATE ended_job_scan SET after_id=(SELECT max(id) FROM ended_jobs),
                                   last_id=(SELECT max(id) FROM ended_jobs);",
    )
    .unwrap();

    migrate(&db, 17).unwrap();
    let run_values = |db: &Connection| -> [Value; 6] {
        db.query_row(
            "SELECT run_id,run_started_ms,run_paused_ms,run_spec_hash,run_config_hash,
             projection_v18_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| {
                Ok([
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ])
            },
        )
        .unwrap()
    };
    let pending = [const { Value::Null }; 6];
    assert_eq!(run_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    let stored = [
        Value::Text("earlier-attempt".into()),
        Value::Integer(5),
        Value::Integer(11),
        Value::Text("spec-hash".into()),
        Value::Text("config-hash".into()),
        Value::Blob(Sha256::digest(payload(&job).as_bytes()).to_vec()),
    ];
    assert_eq!(run_values(&db), stored);
    let (cursor, earlier): (i64, Vec<u8>) = db
        .query_row(
            "SELECT k.cursor_ms,e.projection_v17_sha256 FROM ended_job_keys k
             JOIN ended_jobs e ON e.id=k.job_id WHERE k.job_id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((cursor, earlier), (42, vec![0; 32]));

    db.execute(
        "INSERT INTO attempt_ends VALUES(?,0,?)",
        params![job.id, r#"{"attempt":0,"exit_code":7,"signal":"None","oom_killed":false,"reason":"Exited","ran_s":2}"#],
    )
    .unwrap();
    assert_eq!(run_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(run_values(&db), stored);
}

fn schema_eighteen() -> Connection {
    let db = schema_eleven();
    for sql in [
        include_str!("../../ended_meter.sql"),
        include_str!("../../ended_freeze.sql"),
        include_str!("../../ended_steps.sql"),
        include_str!("../../ended_series_memory.sql"),
        include_str!("../../ended_series_containers.sql"),
        include_str!("../../ended_attempt_status.sql"),
        include_str!("../../ended_run.sql"),
    ] {
        db.execute_batch(sql).unwrap();
    }
    db.pragma_update(None, "user_version", 18).unwrap();
    db
}

#[test]
fn ended_checkpoint_upgrade_keeps_earlier_readiness_and_refreshes_edited_facts() {
    let mut db = schema_eighteen();
    let mut job = base_job();
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: "retained".into(),
        recovery: wrq_runner::Recovery {
            cpus: 3,
            fingerprint: Some(5),
        },
    });
    job.checkpoint_bytes = Some(12);
    insert(&db, &job);
    db.execute_batch(
        "UPDATE ended_jobs SET cursor_ms=42,projection_sha256=zeroblob(32),
         projection_v11_sha256=zeroblob(32),projection_v12_sha256=zeroblob(32),
         projection_v13_sha256=zeroblob(32),projection_v14_sha256=zeroblob(32),
         projection_v15_sha256=zeroblob(32),projection_v16_sha256=zeroblob(32),
         projection_v17_sha256=zeroblob(32),projection_v18_sha256=zeroblob(32);
         UPDATE ended_job_scan SET after_id=(SELECT max(id) FROM ended_jobs),
                                   last_id=(SELECT max(id) FROM ended_jobs);",
    )
    .unwrap();

    migrate(&db, 18).unwrap();
    let checkpoint_values = |db: &Connection| -> [Value; 5] {
        db.query_row(
            "SELECT checkpoint_attempt,checkpoint_recovery_cpus,checkpoint_fingerprint,
             checkpoint_bytes,projection_v19_sha256 FROM ended_jobs WHERE id=?",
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
    assert_eq!(checkpoint_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    assert_eq!(
        checkpoint_values(&db),
        [
            Value::Text("retained".into()),
            Value::Integer(3),
            Value::Integer(5),
            Value::Integer(12),
            Value::Blob(Sha256::digest(payload(&job).as_bytes()).to_vec()),
        ]
    );
    let (cursor, earlier): (i64, Vec<u8>) = db
        .query_row(
            "SELECT k.cursor_ms,e.projection_v18_sha256 FROM ended_job_keys k
             JOIN ended_jobs e ON e.id=k.job_id WHERE k.job_id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((cursor, earlier), (42, vec![0; 32]));

    let mut edited = job.clone();
    edited.checkpoint = None;
    edited.checkpoint_bytes = Some(0);
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&edited)],
    )
    .unwrap();
    assert_eq!(checkpoint_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(
        checkpoint_values(&db),
        [
            Value::Null,
            Value::Null,
            Value::Null,
            Value::Integer(0),
            Value::Blob(Sha256::digest(payload(&edited).as_bytes()).to_vec()),
        ]
    );
}

#[test]
fn ended_resume_upgrade_keeps_earlier_readiness_and_refreshes_edited_facts() {
    use wrq_core::Size;

    let mut db = schema_eighteen();
    db.execute_batch(include_str!("../../ended_checkpoint.sql"))
        .unwrap();
    db.pragma_update(None, "user_version", 19).unwrap();
    let mut job = base_job();
    job.resume = Some(crate::Resume {
        size: Some(Size::Medium),
        timeout_secs: Some(31),
        memory_mib: Some(47),
    });
    insert(&db, &job);
    db.execute_batch(
        "UPDATE ended_jobs SET cursor_ms=42,projection_sha256=zeroblob(32),
         projection_v11_sha256=zeroblob(32),projection_v12_sha256=zeroblob(32),
         projection_v13_sha256=zeroblob(32),projection_v14_sha256=zeroblob(32),
         projection_v15_sha256=zeroblob(32),projection_v16_sha256=zeroblob(32),
         projection_v17_sha256=zeroblob(32),projection_v18_sha256=zeroblob(32),
         projection_v19_sha256=zeroblob(32),resume_timeout_secs=31,resume_memory_mib=47;
         UPDATE ended_job_scan SET after_id=(SELECT max(id) FROM ended_jobs),
                                   last_id=(SELECT max(id) FROM ended_jobs);",
    )
    .unwrap();

    migrate(&db, 19).unwrap();
    let resume_values = |db: &Connection| -> (Value, Value, Value) {
        db.query_row(
            "SELECT has_resume,resume_size,projection_v20_sha256 FROM ended_jobs WHERE id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
    };
    let pending = (Value::Null, Value::Null, Value::Null);
    assert_eq!(resume_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    assert_eq!(
        resume_values(&db),
        (
            Value::Integer(1),
            Value::Text("medium".into()),
            Value::Blob(Sha256::digest(payload(&job).as_bytes()).to_vec()),
        )
    );
    let earlier: (i64, Vec<u8>, i64, i64) = db
        .query_row(
            "SELECT k.cursor_ms,e.projection_v19_sha256,e.resume_timeout_secs,e.resume_memory_mib
             FROM ended_job_keys k JOIN ended_jobs e ON e.id=k.job_id WHERE k.job_id=?",
            [&job.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(earlier, (42, vec![0; 32], 31, 47));

    let mut edited = job.clone();
    edited.resume = None;
    db.execute(
        "UPDATE ended_jobs SET json=?2 WHERE id=?1",
        params![job.id, payload(&edited)],
    )
    .unwrap();
    assert_eq!(resume_values(&db), pending);
    assert_eq!(backfill_batch(&mut db).unwrap(), 1);
    assert_eq!(
        resume_values(&db),
        (
            Value::Integer(0),
            Value::Null,
            Value::Blob(Sha256::digest(payload(&edited).as_bytes()).to_vec()),
        )
    );
}

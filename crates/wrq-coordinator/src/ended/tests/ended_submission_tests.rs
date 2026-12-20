use super::{backfill_batch, migrate};
use crate::{ended_projection, Job};
use rusqlite::{params, types::Value, Connection, OptionalExtension};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use wrq_runner::Phase;

fn schema_ten() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE ended_jobs(id TEXT PRIMARY KEY,json TEXT NOT NULL);
         CREATE TABLE attempt_ends(job TEXT,attempt INTEGER,json TEXT,PRIMARY KEY(job,attempt));",
    )
    .unwrap();
    db.execute_batch(include_str!("../ended_jobs.sql")).unwrap();
    ended_projection::migrate(&db).unwrap();
    db.pragma_update(None, "user_version", 10).unwrap();
    db
}

fn schema_eleven() -> Connection {
    let db = schema_ten();
    db.execute_batch(include_str!("../ended_submission.sql"))
        .unwrap();
    db.pragma_update(None, "user_version", 11).unwrap();
    db
}

fn base_job() -> Job {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut job = crate::fixtures::basic(root.path()).unwrap().state.jobs["job-1"].clone();
    job.phase = Phase::Ended;
    job
}

fn payload(job: &Job) -> String {
    serde_json::to_string(job).unwrap()
}

fn typed_args(db: &Connection, id: &str) -> Vec<String> {
    let mut stmt = db
        .prepare_cached("SELECT value FROM ended_job_args WHERE job_id=? ORDER BY position")
        .unwrap();
    let rows = stmt.query_map([id], |row| row.get(0)).unwrap();
    rows.collect::<rusqlite::Result<_>>().unwrap()
}

fn typed_tree(db: &Connection, id: &str) -> Option<(PathBuf, Vec<u8>)> {
    db.query_row(
        "SELECT tree,projection_v11_sha256 FROM ended_jobs
         WHERE id=? AND projection_v11_sha256 IS NOT NULL",
        [id],
        |row| Ok((PathBuf::from(row.get::<_, String>(0)?), row.get(1)?)),
    )
    .optional()
    .unwrap()
}

fn insert(db: &Connection, job: &Job) {
    db.prepare_cached("INSERT INTO ended_jobs(id,json) VALUES(?,?)")
        .unwrap()
        .execute(params![job.id, payload(job)])
        .unwrap();
}

fn schema_eleven_parity(part: u32) {
    let mut job = base_job();
    let mut db = schema_ten();
    let tx = db.transaction().unwrap();
    let mut checksums = Vec::with_capacity(1750);
    for n in part * 1750..(part + 1) * 1750 {
        job.id = format!("ended-{n:04}");
        job.tree = match n % 4 {
            0 => PathBuf::new(),
            1 => PathBuf::from(format!("/work/雨 {n}/e\u{301}")),
            2 => PathBuf::from(format!("relative//dir {n}/../leaf/")),
            _ => PathBuf::from(format!("/work/tab\tand\nnewline {n}")),
        };
        job.args = match n % 32 {
            0 => (0..96)
                .rev()
                .map(|i| format!("arg {i} {n} {}", "ø".repeat(60)))
                .collect(),
            1..=15 => vec![],
            _ => vec![
                "--".into(),
                String::new(),
                "雨\n\0".into(),
                "--".into(),
                n.to_string(),
            ],
        };
        checksums.push(Sha256::digest(payload(&job).as_bytes()).to_vec());
        insert(&tx, &job);
    }
    // Simulate a partially completed schema-10 backfill without running two traversals.
    tx.execute_batch(
        "UPDATE ended_job_scan SET after_id=(SELECT max(id) FROM ended_jobs),
                                   last_id=(SELECT max(id) FROM ended_jobs);
         UPDATE ended_jobs SET cursor_ms=42,projection_sha256=zeroblob(32)
         WHERE id < (SELECT max(id) FROM ended_jobs);",
    )
    .unwrap();
    tx.commit().unwrap();
    migrate(&db, 10).unwrap();
    let ready: u32 = db
        .query_row(
            "SELECT count(projection_v11_sha256) FROM ended_jobs",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ready, 0);
    let older_ready: u32 = db
        .query_row(
            "SELECT count(*) FROM ended_job_keys WHERE cursor_ms IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        older_ready, 1749,
        "the schema-10 readers can still use these keys"
    );
    let mut remaining = 1750;
    while remaining > 0 {
        let batch = remaining.min(64);
        assert_eq!(backfill_batch(&mut db).unwrap(), batch);
        remaining -= batch;
    }
    assert_eq!(backfill_batch(&mut db).unwrap(), 0);
    let mut stmt = db
        .prepare("SELECT id,json FROM ended_jobs ORDER BY id")
        .unwrap();
    let mut rows = stmt.query([]).unwrap();
    let mut checked = 0;
    while let Some(row) = rows.next().unwrap() {
        let id: String = row.get(0).unwrap();
        let json: String = row.get(1).unwrap();
        let full: Job = serde_json::from_str(&json).unwrap();
        let (tree, sha) = typed_tree(&db, &id).unwrap();
        // Path equality alone would normalize away some spelling differences.
        assert_eq!(tree.as_os_str(), full.tree.as_os_str(), "{id}");
        assert_eq!(typed_args(&db, &id), full.args, "{id}");
        assert_eq!(sha, checksums[checked], "{id}");
        assert_eq!(sha, Sha256::digest(json.as_bytes()).to_vec(), "{id}");
        checked += 1;
    }
    assert_eq!(checked, 1750);
}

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
    db.execute_batch(include_str!("../ended_meter.sql"))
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
    db.execute_batch(include_str!("../ended_meter.sql"))
        .unwrap();
    db.execute_batch(include_str!("../ended_freeze.sql"))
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

#[test]
fn ended_series_memory_upgrade_backfills_and_invalidates_detail_rows() {
    let mut db = schema_eleven();
    for sql in [
        include_str!("../ended_meter.sql"),
        include_str!("../ended_freeze.sql"),
        include_str!("../ended_steps.sql"),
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
        include_str!("../ended_meter.sql"),
        include_str!("../ended_freeze.sql"),
        include_str!("../ended_steps.sql"),
        include_str!("../ended_series_memory.sql"),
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
        include_str!("../ended_meter.sql"),
        include_str!("../ended_freeze.sql"),
        include_str!("../ended_steps.sql"),
        include_str!("../ended_series_memory.sql"),
        include_str!("../ended_series_containers.sql"),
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

#[test]
fn ended_run_upgrade_leaves_earlier_projections_ready_and_backfills() {
    let mut db = schema_eleven();
    for sql in [
        include_str!("../ended_meter.sql"),
        include_str!("../ended_freeze.sql"),
        include_str!("../ended_steps.sql"),
        include_str!("../ended_series_memory.sql"),
        include_str!("../ended_series_containers.sql"),
        include_str!("../ended_attempt_status.sql"),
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
        include_str!("../ended_meter.sql"),
        include_str!("../ended_freeze.sql"),
        include_str!("../ended_steps.sql"),
        include_str!("../ended_series_memory.sql"),
        include_str!("../ended_series_containers.sql"),
        include_str!("../ended_attempt_status.sql"),
        include_str!("../ended_run.sql"),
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
    db.execute_batch(include_str!("../ended_checkpoint.sql"))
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

#[test]
fn ended_source_receipt_upgrade_backfills_and_invalidates() {
    let mut db = schema_eighteen();
    db.execute_batch(include_str!("../ended_checkpoint.sql"))
        .unwrap();
    db.execute_batch(include_str!("../ended_resume.sql"))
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

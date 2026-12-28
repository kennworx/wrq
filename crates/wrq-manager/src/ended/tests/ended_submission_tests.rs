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

include!("ended_submission_tests/meter_freeze_and_steps.rs");
include!("ended_submission_tests/detail_series_and_attempt_status.rs");
include!("ended_submission_tests/run_checkpoint_and_resume.rs");
include!("ended_submission_tests/receipts_and_atomicity.rs");

use super::{create_schema, project, query, EndedJobFilter};
use rusqlite::Connection;
use std::collections::BTreeMap;
use wrq_runner::{Outcome, Phase};

include!("ended_jobs_tests/schema_ten_parity.rs");
include!("ended_jobs_tests/projection_values.rs");

// r[verify storage.ended-projection]
#[test]
fn ended_projection_replaces_children_and_rolls_back_failed_replacement() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let fixture = crate::fixtures::basic(root.path()).unwrap();
    let mut job = fixture.state.jobs["job-1"].clone();
    job.phase = Phase::Ended;
    job.ended_ms = Some(42);
    job.outcome = Some(Outcome::Passed);
    job.args = vec!["old first".into(), "old last".into()];
    let db = Connection::open_in_memory().unwrap();
    create_schema(&db).unwrap();
    let tx = db.unchecked_transaction().unwrap();
    project(&tx, &job).unwrap();
    tx.commit().unwrap();
    let id = job.id.clone();
    let args = || {
        let mut stmt = db
            .prepare("SELECT value FROM ended_job_args WHERE job_id=? ORDER BY position")
            .unwrap();
        let rows = stmt
            .query_map([&id], |row| row.get::<_, String>(0))
            .unwrap();
        rows.collect::<rusqlite::Result<Vec<_>>>().unwrap()
    };
    db.execute_batch(
        "CREATE TRIGGER reject_args BEFORE INSERT ON ended_job_args
         WHEN NEW.value='rejected' BEGIN SELECT raise(ABORT, 'rejected argument'); END;",
    )
    .unwrap();
    job.outcome = Some(Outcome::Failed(1));
    job.args = vec!["new first".into(), "rejected".into()];
    let tx = db.unchecked_transaction().unwrap();
    let error = project(&tx, &job).unwrap_err();
    assert!(error.to_string().contains("rejected argument"));
    tx.rollback().unwrap();
    assert_eq!(args(), ["old first", "old last"]);
    let summaries = |outcome| query(&db, EndedJobFilter::Outcome(outcome), 42, 1).unwrap();
    assert_eq!(summaries("passed")[0].id, job.id);
    job.args.pop();
    let tx = db.unchecked_transaction().unwrap();
    project(&tx, &job).unwrap();
    tx.commit().unwrap();
    assert_eq!(args(), ["new first"]);
    assert!(summaries("passed").is_empty());
    assert_eq!(summaries("failed")[0].id, job.id);
    db.execute("DELETE FROM ended_jobs WHERE id=?1", [&job.id])
        .unwrap();
    assert!(args().is_empty());
}

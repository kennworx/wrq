use super::*;
use crate::{
    coordinator_tests::{submission, tla_submission},
    SqliteStore,
};

#[test]
fn measure_handle_submit() {
    measure_handle_parts("submit");
}
#[test]
fn measure_handle_cancel() {
    measure_handle_parts("cancel");
}
#[test]
fn measure_handle_hold() {
    measure_handle_parts("hold");
}

fn measure_handle_parts(verb: &str) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let db = dir.path().join("state.sqlite");
    let config = HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut c = Coordinator::open(
        SqliteStore::open(&db).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    submit.submission = Some(tla_submission());
    let tla_id = submit.submission.as_ref().unwrap().id.clone();
    c.handle(&submit, 0).unwrap();
    submit.submission = Some(submission());
    c.handle(&submit, 0).unwrap();

    // A single ended record larger than the write bound catches a rewrite of history.
    let mut ended = c.state.jobs["job-1"].clone();
    ended.id = "ended".into();
    ended.phase = Phase::Ended;
    ended.outcome = Some(Outcome::Passed);
    let bound = 8 * 1024;
    ended.job_file = "x".repeat(bound);
    c.state.jobs.insert(ended.id.clone(), ended);
    c.store.save(&c.state).unwrap();
    c.state.jobs.take_dirty();

    let mut request = Request::new(verb);
    match verb {
        "submit" => {
            let mut new_job = submission();
            new_job.id = "new-job".into();
            request.submission = Some(new_job);
        }
        "cancel" => request.id = Some("job-1".into()),
        "hold" => request.id = Some(tla_id.clone()),
        _ => unreachable!(),
    }
    TEST_CLONES.set(0);
    TEST_STATE_SERIALIZATIONS.set(0);
    assert!(c.handle(&request, 1).unwrap().error.is_none());
    if verb != "hold" {
        // Hold still uses the generic rollback path; submit and cancel are targeted.
        assert_eq!(TEST_CLONES.get(), 0);
        assert_eq!(TEST_STATE_SERIALIZATIONS.get(), 0);
    }
    let written = usize::try_from(c.store.last_save_json_bytes()).unwrap();
    assert!(
        (1..bound).contains(&written),
        "{verb} wrote {written} JSON bytes"
    );
    let saved = SqliteStore::open(&db).unwrap().load().unwrap().unwrap();
    assert_eq!(saved.jobs["ended"].job_file.len(), bound);
    match verb {
        "submit" => assert_eq!(saved.jobs["new-job"].phase, Phase::Queued),
        "cancel" => assert_eq!(saved.jobs["job-1"].outcome, Some(Outcome::Cancelled)),
        "hold" => assert_eq!(saved.jobs[&tla_id].held.as_deref(), Some("")),
        _ => unreachable!(),
    }
}

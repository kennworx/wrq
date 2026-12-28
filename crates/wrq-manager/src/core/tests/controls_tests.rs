use crate::{
    manager_tests::{submission, tla_submission},
    Manager, Request, SqliteStore,
};
use wrq_core::{JobId, JobKind, JobRequest};
use wrq_runner::Phase;

fn open(dir: &std::path::Path) -> Manager<SqliteStore> {
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    Manager::open(
        SqliteStore::open(&dir.join("state.sqlite")).unwrap(),
        dir.into(),
        config,
        120_000,
    )
    .unwrap()
}

fn control(verb: &str, id: &str) -> Request {
    let mut request = Request::new(verb);
    request.id = Some(id.into());
    request
}

/// A queued model job, and its id.
fn queued(coordinator: &mut Manager<SqliteStore>) -> String {
    let mut request = Request::new("submit");
    request.submission = Some(tla_submission());
    let id = request.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&request, 0).unwrap();
    id
}

/// What the service does at admission.
fn run(coordinator: &mut Manager<SqliteStore>, id: &str) {
    assert_eq!(coordinator.state.ledger.admit_all().len(), 1);
    coordinator.state.jobs.get_mut(id).unwrap().phase = Phase::Running;
}

include!("controls_tests/job_controls.rs");
include!("controls_tests/model_controls.rs");
include!("controls_tests/checkpoints.rs");
include!("controls_tests/queue_hold.rs");
include!("controls_tests/pool_controls.rs");

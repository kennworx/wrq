use crate::{lend_reclaim, Manager, SqliteStore};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use wrq_core::{Admission, JobId};

// Reclaim fixtures can use synthetic grants and real receipt times.
const CONFIG: &str = "lend_tla_as_pool=true\n[cpus]\ntla=[8,9,10,11]\ngeneral=[0,1]\n\
    [memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\n[sizes.small]\ncpus=2\nmemory='1GiB'\n\
    [admit_by_load]\nstart_confirm='0s'\n";

fn started(coordinator: &mut Manager<SqliteStore>, id: &str, admission: &Admission) {
    let job = coordinator.state.jobs.get_mut(id).unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.record_admission(admission, None, None);
    job.attempt = Some(
        serde_json::from_value(serde_json::json!({"host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(0).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0, "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0}, "last_output_at":null, "steps":[], "diagnostics":[]})).unwrap(),
    );
}

/// Two jobs fill the tests pool, a third is lent every idle TLA id, and a TLA job waits.
pub(crate) fn lent(dir: &std::path::Path, tla_first: bool) -> (Manager<SqliteStore>, JobId) {
    let mut coordinator = crate::fixtures::basic(dir).unwrap();
    coordinator
        .state
        .ledger
        .reload(wrq_core::HostConfig::parse(CONFIG).unwrap());
    let submit = |coordinator: &mut Manager<SqliteStore>, submission| {
        crate::fixtures::submit(coordinator, submission, 2000).unwrap();
    };
    let model = crate::manager_tests::tla_submission();
    let model_id = JobId::new(&model.id);
    if tla_first {
        submit(&mut coordinator, model.clone());
        let initial = coordinator.state.ledger.admit_all();
        assert_eq!(initial.len(), 2);
        for admission in &initial {
            started(&mut coordinator, &admission.id.to_string(), admission);
        }
    }
    for id in ["job-2", "job-3"] {
        submit(
            &mut coordinator,
            crate::fixtures::container_submission(id).unwrap(),
        );
    }
    let admitted = coordinator.state.ledger.admit_all();
    let borrower = admitted.last().unwrap().clone();
    assert!(borrower.tests_pool.as_ref().unwrap().lent);
    for admission in &admitted {
        started(&mut coordinator, &admission.id.to_string(), admission);
    }
    if !tla_first {
        submit(&mut coordinator, model);
    }
    (coordinator, model_id)
}

fn unused(_: &crate::Job, _: &str) -> anyhow::Result<()> {
    panic!("no borrower should be moved");
}

include!("lend_reclaim_tests/start_and_load_freeze.rs");
include!("lend_reclaim_tests/partial_reclaim.rs");
include!("lend_reclaim_tests/unconfirmed_starts.rs");
include!("lend_reclaim_tests/direct_lent_start.rs");
include!("lend_reclaim_tests/placement_and_reload.rs");
include!("lend_reclaim_tests/ci_reclaim.rs");
include!("lend_reclaim_tests/growth.rs");

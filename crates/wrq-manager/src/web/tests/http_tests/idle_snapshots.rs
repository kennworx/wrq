use super::{Arc, ListSnapshots};

#[test]
fn idle_refresh_updates_load_without_waking_job_waiters_and_rebuilds_on_change() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut manager = crate::fixtures::basic(root.path()).unwrap();
    manager
        .state
        .ledger
        .withdraw(&wrq_core::JobId::new("job-1"));
    manager.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Paused;
    let snapshots = ListSnapshots::shared("fixture");
    let mut lists = snapshots.lock().unwrap();
    lists.publish(&mut manager);
    let changes = lists.wait_changes.subscribe();
    let first = lists.snapshot.load_full().unwrap();
    manager
        .state
        .ledger
        .observe_cpu_loads([(0, [8.0, 3.0])].into(), 5_000);
    lists.last_published = None;
    assert!(lists.publish_if_due(&mut manager));
    let refreshed = lists.snapshot.load_full().unwrap();
    assert!(Arc::ptr_eq(&first.client_jobs, &refreshed.client_jobs));
    assert!(!changes.has_changed().unwrap());
    assert_ne!(first.publication_stamp(), refreshed.publication_stamp());
    assert_eq!(refreshed.ledger.pool_load(&[0], 5_000).unwrap().avg10, 8.0);
    assert!(first.ledger.pool_load(&[0], 5_000).is_none());

    manager.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
    assert!(lists.publish_if_due(&mut manager));
    assert!(changes.has_changed().unwrap());
    let ended = lists.snapshot.load_full().unwrap();
    assert_eq!(ended.client_jobs[0].phase, wrq_runner::Phase::Ended);
    assert_eq!(first.client_jobs[0].phase, wrq_runner::Phase::Paused);
}

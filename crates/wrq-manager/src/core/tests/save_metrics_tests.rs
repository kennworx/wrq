use crate::{store_metrics::SaveMetrics, Store};

#[test]
fn breakdown_failure_is_reported() {
    let result = crate::store_metrics::format_breakdown(Err(anyhow::anyhow!("test failure")));
    assert_eq!(result, "state_sizes error=test failure");
    assert_eq!(
        crate::store_metrics::format_breakdown(Ok("state_sizes ok".into())),
        "state_sizes ok"
    );
}

#[test]
fn breakdown_reports_each_serialized_part_and_the_largest_jobs() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let state = &coordinator.state;
    let report = crate::store_metrics::breakdown(state).unwrap();
    let job = &state.jobs["job-1"];
    assert!(report.contains(&format!(
        "jobs={}",
        serde_json::to_vec(&state.jobs).unwrap().len()
    )));
    assert!(report.contains(&format!(
        "ledger={}",
        serde_json::to_vec(&state.ledger).unwrap().len()
    )));
    assert!(report.contains(&format!(
        "pool={}",
        serde_json::to_vec(&state.pool).unwrap().len()
    )));
    assert!(report.contains(&format!(
        "duration_history={}",
        serde_json::to_vec(&state.duration_history).unwrap().len()
    )));
    assert!(report.contains(&format!("job-1:{}", serde_json::to_vec(job).unwrap().len())));
}

#[test]
fn breakdown_bounds_and_orders_jobs_and_counts_ended_records() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut state = coordinator.state.clone();
    let mut job = state.jobs.remove("job-1").unwrap();
    for n in 0..12 {
        job.id = format!("job-{n:02}");
        job.name = "x".repeat(n + 1);
        job.phase = if n == 0 {
            wrq_runner::Phase::Ended
        } else {
            wrq_runner::Phase::Running
        };
        state.jobs.insert(job.id.clone(), job.clone());
    }
    let report = crate::store_metrics::breakdown(&state).unwrap();
    let ended = serde_json::to_vec(&state.jobs["job-00"]).unwrap().len();
    assert!(report.contains(&format!("ended_jobs_sum={ended}")));
    let top = report
        .split("top_jobs=[")
        .nth(1)
        .unwrap()
        .trim_end_matches(']');
    assert_eq!(top.split(',').count(), 10);
    assert!(top.starts_with("job-11:"));
    assert!(!top.contains("job-00:"));
}

#[test]
fn breakdown_is_due_on_every_thousandth_successful_save() {
    let state = crate::store_tests::state();
    let mut store =
        SaveMetrics::new(crate::SqliteStore::open(std::path::Path::new(":memory:")).unwrap());
    for _ in 0..999 {
        store.save(&state).unwrap();
    }
    assert_eq!(store.breakdowns, 0);
    store.save(&state).unwrap();
    assert_eq!(store.breakdowns, 1);
    store.save(&state).unwrap();
    assert_eq!(store.breakdowns, 1);
}

#[test]
fn counts_successful_saves_and_formats_intervals() {
    let state = crate::store_tests::state();
    let mut store =
        SaveMetrics::new(crate::SqliteStore::open(std::path::Path::new(":memory:")).unwrap());
    store.save(&state).unwrap();
    let size = store.last_save_bytes();
    assert!(size > 0);
    assert_eq!(
        store.line(None),
        format!("saves=1 bytes=na state_row_bytes={size} by=other:1")
    );
    assert_eq!(
        store.line(Some(123)),
        "saves=0 bytes=123 state_row_bytes=0 by=none"
    );
}

#[test]
fn save_causes_are_counted_and_reset() {
    let state = crate::store_tests::state();
    let mut store =
        SaveMetrics::new(crate::SqliteStore::open(std::path::Path::new(":memory:")).unwrap());
    store.save_as(&state, "poll").unwrap();
    store.save_as(&state, "decision").unwrap();
    store.save_as(&state, "poll").unwrap();
    assert!(store.line(None).ends_with("by=decision:1,poll:2"));
    assert!(store.line(None).ends_with("by=none"));
}

#[test]
fn level_merges_reach_the_wrapped_store() {
    let mut store =
        SaveMetrics::new(crate::SqliteStore::open(std::path::Path::new(":memory:")).unwrap());
    store
        .append_level(
            "run",
            "run",
            1,
            &crate::level_facts_tests::record("level", 1),
            10,
        )
        .unwrap();
    store
        .append_level(
            "run",
            "run",
            2,
            &crate::level_facts_tests::record("level", 2),
            10,
        )
        .unwrap();
    store.merge_levels("run", 1, 2).unwrap();
    assert_eq!(store.levels("run").unwrap().len(), 1);
}

#[test]
fn failed_saves_are_not_counted() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    let mut store = SaveMetrics::new(crate::SqliteStore::open(&path).unwrap());
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON ledger_state BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .unwrap();
    assert!(store.save(&crate::store_tests::state()).is_err());
    assert_eq!(store.breakdowns, 0);
    assert_eq!(
        store.line(None),
        "saves=0 bytes=na state_row_bytes=0 by=none"
    );
}

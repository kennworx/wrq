use crate::{Coordinator, SqliteStore, Store};
use serde_json::json;
use wrq_runner::{Attempt, Counts, LevelRecord, LevelResources};

pub(crate) fn record(kind: &str, depth: u64) -> LevelRecord {
    let counts = Counts {
        depth,
        generated: depth * 20,
        distinct: depth * 10,
        queue: depth,
    };
    LevelRecord {
        kind: kind.into(),
        from_depth: depth,
        to_depth: depth,
        size: 10,
        counts,
        level_baseline: counts,
        counts_known: true,
        running_ms: depth * 1000,
        resolution_ms: 60_000,
        coarse: true,
        merged: false,
        resumes: 0,
        wall_ms: depth * 1000,
        resources: LevelResources {
            memory_current: Some(1024),
            disk_bytes: 512,
            ..LevelResources::default()
        },
    }
}

fn attempt(id: &str, records: &[LevelRecord]) -> Attempt {
    attempt_after(id, 0, records)
}

/// A report whose facts carry the sequences after `acknowledged`.
pub(crate) fn attempt_after(id: &str, acknowledged: usize, records: &[LevelRecord]) -> Attempt {
    serde_json::from_value(json!({
        "id": id, "host": "test", "project_name": "test", "tree": ".",
        "compose": "compose.yml", "service": "job", "source_project": "test",
        "source_worktree": "/a", "cpu_ids": [0], "memory_limit": 1024,
        "phase": "Running", "outcome": null, "started_ms": 0, "ended_ms": null,
        "timeout_ms": 10000, "boot_id": "test", "outputs": [], "stop_reason": null,
        "cleaned": false, "usage": {"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
        "last_output_ms": null, "steps": [], "diagnostics": [], "log": [], "omitted": 0, "seen": {},
        "level_facts": records.iter().enumerate().map(|(i, record)| json!({
            "kind": "level", "sequence": acknowledged + i + 1, "record": record
        })).collect::<Vec<_>>()
    }))
    .unwrap()
}

#[test]
fn attempt_timeout_is_relayed_and_old_status_remains_readable() {
    let mut report = attempt("job-1", &[]);
    report.timeout_ms = 3_600_000;
    let status = crate::AttemptStatus::from(&report);
    let mut value = serde_json::to_value(status).unwrap();
    assert_eq!(value["timeout_ms"], 3_600_000);
    value.as_object_mut().unwrap().remove("timeout_ms");
    let old: crate::AttemptStatus = serde_json::from_value(value).unwrap();
    assert!(serde_json::to_value(old)
        .unwrap()
        .get("timeout_ms")
        .is_none());
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator.observed("job-1", Ok(report), false).unwrap();
    let recorded = serde_json::to_value(&coordinator.state.jobs["job-1"].attempt).unwrap();
    assert_eq!(recorded["timeout_ms"], 3_600_000);
}

#[test]
fn reported_level_facts_are_stored_once_and_survive_reopen() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let config = coordinator.state.ledger.config().clone();
    let records = [
        record("level", 1),
        record("heartbeat", 1),
        record("level", 4),
    ];
    let report = attempt("job-1", &records);
    coordinator
        .observed("job-1", Ok(report.clone()), false)
        .unwrap();
    coordinator.observed("job-1", Ok(report), false).unwrap();
    let rows = coordinator.store.levels("job-1").unwrap();
    assert_eq!(
        rows,
        records
            .iter()
            .enumerate()
            .map(|(i, r)| (i as u64 + 1, r.clone()))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        coordinator.state.jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .level_series,
        records
    );
    drop(coordinator);
    let reopened = Coordinator::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        1000,
    )
    .unwrap();
    assert_eq!(reopened.store.levels("job-1").unwrap(), rows);
}

#[test]
fn level_facts_wait_for_the_ledger_timer_but_survive_reopen() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator
        .observed("job-1", Ok(attempt("job-1", &[])), false)
        .unwrap();
    let saved = coordinator.saved_ms;
    let records = [record("level", 1)];
    coordinator
        .observed("job-1", Ok(attempt("job-1", &records)), false)
        .unwrap();
    let reopened = SqliteStore::open(&root.path().join("state.sqlite")).unwrap();
    assert_eq!(reopened.levels("job-1").unwrap().len(), 1);
    assert!(reopened.load().unwrap().unwrap().jobs["job-1"]
        .attempt
        .as_ref()
        .unwrap()
        .level_series
        .is_empty());
    coordinator
        .save_when_due(false, saved + crate::coordinator::SAVE_POLLS_EVERY_MS - 1)
        .unwrap();
    assert!(reopened.load().unwrap().unwrap().jobs["job-1"]
        .attempt
        .as_ref()
        .unwrap()
        .level_series
        .is_empty());
    coordinator
        .save_when_due(false, saved + crate::coordinator::SAVE_POLLS_EVERY_MS)
        .unwrap();
    assert_eq!(
        reopened.load().unwrap().unwrap().jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .level_series,
        records
    );
}

#[test]
fn restart_republishes_committed_facts_before_an_empty_settling_observation() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let config = coordinator.state.ledger.config().clone();
    coordinator
        .observed("job-1", Ok(attempt("job-1", &[])), false)
        .unwrap();
    let records = [record("level", 1)];
    coordinator
        .observed("job-1", Ok(attempt("job-1", &records)), false)
        .unwrap();
    drop(coordinator);
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        1000,
    )
    .unwrap();
    let status = coordinator.state.jobs["job-1"].attempt.as_ref().unwrap();
    assert_eq!(status.level_series, records);
    assert_eq!(status.level_sequence, 1);
    let mut ending = attempt("job-1", &[]);
    ending.phase = wrq_runner::Phase::Ended;
    ending.cleaned = true;
    coordinator.observed("job-1", Ok(ending), false).unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    assert_eq!(
        saved.jobs["job-1"].attempt.as_ref().unwrap().level_series,
        records
    );
}

#[test]
fn recovery_republishes_facts_when_the_snapshot_has_no_attempt() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let config = coordinator.state.ledger.config().clone();
    coordinator.store.save(&coordinator.state).unwrap();
    coordinator
        .store
        .append_level("job-1", 1, &record("level", 1), 1000)
        .unwrap();
    drop(coordinator);
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        1000,
    )
    .unwrap();
    coordinator
        .observed("job-1", Ok(attempt("job-1", &[])), false)
        .unwrap();
    assert_eq!(
        coordinator.state.jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .level_sequence,
        1
    );
}

#[test]
fn protocol_five_refuses_four_and_three() {
    assert_eq!(wrq_core::PROTOCOL_VERSION, 5);
    assert!(!wrq_core::accepts(4));
    assert!(!wrq_core::accepts(3));
}

#[test]
fn stale_fact_attempt_faults_the_job_without_stopping_observation() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let report = attempt("stale-attempt", &[record("level", 1)]);
    coordinator.observed("job-1", Ok(report), false).unwrap();
    assert_eq!(
        coordinator.state.jobs["job-1"].fault.as_deref(),
        Some("facts belong to another attempt")
    );
}

#[test]
fn failed_fact_persistence_can_be_retried_without_duplicates() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let records = [record("level", 1), record("heartbeat", 1)];
    let report = attempt("job-1", &records);
    let database = rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap();
    database.execute_batch("CREATE TRIGGER refuse_second BEFORE INSERT ON levels WHEN NEW.sequence=2 BEGIN SELECT RAISE(ABORT,'test fault'); END;").unwrap();
    assert!(coordinator
        .observed("job-1", Ok(report.clone()), false)
        .is_err());
    assert!(coordinator.state.jobs["job-1"].attempt.is_none());
    database
        .execute_batch("DROP TRIGGER refuse_second")
        .unwrap();
    coordinator.observed("job-1", Ok(report), false).unwrap();
    assert_eq!(coordinator.store.levels("job-1").unwrap().len(), 2);
}

#[test]
fn a_fact_report_for_another_attempt_is_refused() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    coordinator
        .observed("job-1", Ok(attempt("other", &[record("level", 1)])), false)
        .unwrap();
    assert_eq!(
        coordinator.state.jobs["job-1"].fault.as_deref(),
        Some("facts belong to another attempt")
    );
    assert_eq!(coordinator.store.levels("other").unwrap(), Vec::new());
}

#[test]
fn report_series_stays_within_cap_for_a_long_run() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    // A resumed run starts from a full report of its earlier attempts.
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .prior_level_series = (1..=900).map(|depth| record("level", depth)).collect();
    for chunk in 0..3 {
        let records: Vec<_> = (1..=100)
            .map(|depth| record("level", 900 + chunk * 100 + depth))
            .collect();
        let report = attempt_after("job-1", (chunk * 100) as usize, &records);
        coordinator.observed("job-1", Ok(report), false).unwrap();
        let status = coordinator.state.jobs["job-1"].attempt.as_ref().unwrap();
        assert!(status.level_series.len() <= 1000, "chunk {chunk}");
    }
    let series = &coordinator.state.jobs["job-1"]
        .attempt
        .as_ref()
        .unwrap()
        .level_series;
    assert_eq!(series.len(), 1000);
    // Merging keeps every level covered, in order, with sizes summed.
    assert_eq!(series.first().unwrap().from_depth, 1);
    assert_eq!(series.last().unwrap().to_depth, 1200);
    assert_eq!(series.iter().map(|row| row.size).sum::<u64>(), 1200 * 10);
    assert_eq!(
        coordinator.state.jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .level_sequence,
        300
    );
}

#[test]
fn observation_after_restart_sends_only_unacknowledged_facts() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let config = coordinator.state.ledger.config().clone();
    let records: Vec<_> = (1..=5).map(|depth| record("level", depth)).collect();
    // The runner keeps every fact; the coordinator stored the first three before it restarted.
    coordinator
        .observed("job-1", Ok(attempt("job-1", &records[..3])), false)
        .unwrap();
    drop(coordinator);
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        1000,
    )
    .unwrap();
    assert_eq!(coordinator.store.acknowledged("job-1").unwrap(), 3);
    assert_eq!(coordinator.store.acknowledged("other").unwrap(), 0);
    let job = coordinator.state.jobs["job-1"].clone();
    let request = crate::pool_service::observing(&coordinator, "runner-poll", &job).unwrap();
    assert_eq!(request.acknowledged, 3);

    let mut reply = attempt("job-1", &records);
    reply.retain_facts_after(request.acknowledged);
    assert_eq!(
        reply.level_facts.len(),
        2,
        "only the unacknowledged facts are sent"
    );
    coordinator
        .observed("job-1", Ok(reply.clone()), false)
        .unwrap();
    coordinator.observed("job-1", Ok(reply), false).unwrap();
    assert_eq!(coordinator.store.levels("job-1").unwrap().len(), 5);
    assert_eq!(coordinator.store.acknowledged("job-1").unwrap(), 5);

    // Nothing newer: the report keeps the series it holds instead of losing it.
    let mut quiet = attempt("job-1", &records);
    quiet.retain_facts_after(5);
    assert!(quiet.level_facts.is_empty());
    coordinator.observed("job-1", Ok(quiet), false).unwrap();
    let status = coordinator.state.jobs["job-1"].attempt.as_ref().unwrap();
    assert_eq!(status.level_series, records);
    assert_eq!(status.level_sequence, 5);
}

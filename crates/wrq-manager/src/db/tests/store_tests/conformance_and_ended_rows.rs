use std::{collections::BTreeMap, path::Path};
use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger};
use wrq_runner::{Counts, LevelRecord, LevelResources, Outcome};

pub(crate) fn state() -> State {
    State {
        duration_history: crate::duration_history::DurationHistory::default(),
        pool: None,
        ledger: Ledger::new(
            HostConfig::parse(
                "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
            )
            .unwrap(),
        ),
        jobs: crate::jobs::Jobs::default(),
        ci_handles: BTreeMap::new(),
        enrolled_hosts: Default::default(),
        elastic_targets: Vec::new(),
        peer_queues: Vec::new(),
        peer_executor: Default::default(),
        peer_owner: Default::default(),
        legacy_ci: crate::forge_adapter::LegacyCi::Unassigned,
        history: None,
        service_waits: Default::default(),
    }
}

#[test]
fn duration_history_is_bounded_and_old_state_loads_empty() {
    let mut value = state();
    for seconds in 1..=25 {
        value.duration_history.record("gate", seconds);
    }
    assert_eq!(
        value.recent_durations("gate"),
        (6..=25)
            .map(std::time::Duration::from_secs)
            .collect::<Vec<_>>()
    );
    let encoded = serde_json::to_value(&value).unwrap();
    let restored: State = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(
        restored.recent_durations("gate"),
        (6..=25)
            .map(std::time::Duration::from_secs)
            .collect::<Vec<_>>()
    );
    let mut legacy = encoded;
    legacy.as_object_mut().unwrap().remove("duration_history");
    let restored: State = serde_json::from_value(legacy).unwrap();
    assert!(restored.recent_durations("gate").is_empty());
}

#[test]
fn duration_history_evicts_least_recent_name_at_capacity() {
    let mut value = state();
    for n in 0..256 {
        value.duration_history.record(&format!("name-{n}"), 10);
    }
    value.duration_history.record("name-0", 20);
    value.duration_history.record("new", 30);
    assert_eq!(
        value.recent_durations("name-0"),
        [10, 20].map(std::time::Duration::from_secs)
    );
    assert!(value.recent_durations("name-1").is_empty());
    assert_eq!(
        value.recent_durations("new"),
        [std::time::Duration::from_secs(30)]
    );
}

/// Shared suite: every future store implementation runs these checks unchanged.
fn conformance(store: &mut impl Store) {
    assert!(store.load().unwrap().is_none());
    let mut value = state();
    value
        .ledger
        .submit(JobRequest {
            id: JobId::new("job"),
            kind: JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(128),
            size: None,
        })
        .unwrap();
    store.save(&value).unwrap();
    assert_eq!(store.load().unwrap().unwrap().ledger, value.ledger);
    value.ledger.admit_all();
    store.save(&value).unwrap();
    assert_eq!(store.load().unwrap().unwrap().ledger, value.ledger);
    store.save(&state()).unwrap();
    assert_eq!(store.load().unwrap().unwrap().ledger, state().ledger);
    let mut first = LevelRecord {
        kind: "level".into(),
        from_depth: 1,
        to_depth: 1,
        size: 10,
        counts: Counts::default(),
        level_baseline: Counts::default(),
        counts_known: true,
        running_ms: 100,
        resolution_ms: 10_000,
        coarse: false,
        merged: false,
        resumes: 0,
        wall_ms: 100,
        resources: LevelResources::default(),
    };
    store.append_level("run", "run", 1, &first, 2).unwrap();
    store.append_level("run", "run", 1, &first, 2).unwrap();
    first.from_depth = 2;
    first.to_depth = 2;
    store.append_level("run", "run", 2, &first, 2).unwrap();
    first.from_depth = 3;
    first.to_depth = 3;
    store.append_level("run", "run", 3, &first, 2).unwrap();
    let rows = store.levels("run").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].1.from_depth, rows[0].1.to_depth, rows[0].1.size),
        (1, 2, 20)
    );
    assert!(rows[0].1.merged);
    assert_eq!(store.acknowledged("run").unwrap(), 3, "merging keeps it");
    store.append_level("run", "run", 1, &first, 2).unwrap();
    assert_eq!(store.levels("run").unwrap(), rows);
    assert!(store.merge_levels("run", 1, 3).is_err());
    store.merge_levels("run", 2, 3).unwrap();
    let merged = store.levels("run").unwrap();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].1.size, 30);
    assert!(store.merge_levels("run", 2, 3).is_err());
    assert_eq!(store.levels("other").unwrap(), Vec::new());
    assert_eq!(store.acknowledged("other").unwrap(), 0);
}

// r[verify storage.level-commit]
#[test]
fn failed_level_merge_rolls_back_append() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut store = SqliteStore::open(&path).unwrap();
    let record = LevelRecord {
        kind: "level".into(),
        from_depth: 1,
        to_depth: 1,
        size: 1,
        counts: Counts::default(),
        level_baseline: Counts::default(),
        counts_known: true,
        running_ms: 1,
        resolution_ms: 10_000,
        coarse: false,
        merged: false,
        resumes: 0,
        wall_ms: 1,
        resources: LevelResources::default(),
    };
    store.append_level("run", "run", 1, &record, 1).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_merge BEFORE DELETE ON levels BEGIN SELECT RAISE(ABORT,'test fault'); END;").unwrap();
    assert!(store.append_level("run", "run", 2, &record, 1).is_err());
    assert_eq!(store.levels("run").unwrap(), vec![(1, record.clone())]);
    db.execute_batch("DROP TRIGGER refuse_merge").unwrap();
    store.append_level("run", "run", 2, &record, 1).unwrap();
    assert_eq!(store.levels("run").unwrap()[0].1.size, 2);
    assert!(store.append_level("run", "run", 3, &record, 0).is_err());
}

// r[verify storage.relational-ledger]
// r[verify storage.fact-replay]
#[test]
fn sqlite_conformance_and_reopen() {
    conformance(&mut SqliteStore::open(Path::new(":memory:")).unwrap());
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    conformance(&mut SqliteStore::open(&path).unwrap());
    assert_eq!(
        SqliteStore::open(&path)
            .unwrap()
            .load()
            .unwrap()
            .unwrap()
            .ledger,
        state().ledger
    );
}

// r[verify storage.ledger-commit]
#[test]
fn ended_rows_are_atomic_incremental_and_reassembled() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let mut value = crate::fixtures::basic(dir.path()).unwrap().state;
    let mut job = value.jobs.remove("job-1").unwrap();
    job.phase = wrq_runner::Phase::Ended;
    let ended_count = i64::try_from(crate::store::MAX_IN_MEMORY_ENDED + 2).unwrap();
    for n in 0..ended_count {
        job.id = format!("ended-{n}");
        value.jobs.insert(job.id.clone(), job.clone());
    }
    let mut store = SqliteStore::open(&path).unwrap();
    store.save(&value).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM ended_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, ended_count);
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(
        loaded
            .jobs
            .values()
            .filter(|job| job.phase == wrq_runner::Phase::Ended)
            .count(),
        crate::store::MAX_IN_MEMORY_ENDED
    );
    assert_eq!(
        serde_json::to_value(store.job_by_id("ended-0", None).unwrap().as_deref()).unwrap(),
        serde_json::to_value(value.jobs.get("ended-0")).unwrap()
    );
    db.execute_batch(
        "CREATE TRIGGER no_rewrite BEFORE DELETE ON ledger_job
         WHEN OLD.record_id NOT IN ('ended-0', 'ended-1', 'ended-2')
         BEGIN SELECT RAISE(ABORT,'rewritten'); END;",
    )
    .unwrap();
    store.save(&value).unwrap();
    value.jobs.remove("ended-0");
    value.jobs.get_mut("ended-1").unwrap().phase = wrq_runner::Phase::Running;
    store.save(&value).unwrap();
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM ended_jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, ended_count - 2);
    let mut newly_ended = value.jobs["ended-1"].clone();
    newly_ended.id = "newly-ended".into();
    newly_ended.phase = wrq_runner::Phase::Ended;
    value.jobs.insert(newly_ended.id.clone(), newly_ended);
    store.save(&value).unwrap();
    store.save(&value).unwrap();
    let original_name = value.jobs["ended-2"].name.clone();
    value.jobs.get_mut("ended-2").unwrap().name = "changed reference".into();
    db.execute_batch(
        "CREATE TRIGGER fail_changed_job BEFORE INSERT ON ledger_job
         WHEN NEW.record_id = 'ended-2' BEGIN SELECT RAISE(ABORT,'test fault'); END;",
    )
    .unwrap();
    assert!(store.save(&value).is_err());
    assert_eq!(
        store.job_by_id("ended-2", None).unwrap().unwrap().name,
        original_name
    );
    db.execute_batch("DROP TRIGGER fail_changed_job").unwrap();
    store.save(&value).unwrap();
    drop(store);
    let reopened = SqliteStore::open(&path).unwrap();
    let loaded = reopened.load().unwrap().unwrap();
    assert_eq!(loaded.jobs.len(), crate::store::MAX_IN_MEMORY_ENDED + 1);
    assert_eq!(loaded.jobs["ended-1"].phase, wrq_runner::Phase::Running);
    assert_eq!(
        reopened.job_by_id("ended-2", None).unwrap().unwrap().name,
        "changed reference"
    );
    assert!(reopened.job_by_id("newly-ended", None).unwrap().is_some());
    assert!(reopened.job_by_id("ended-0", None).unwrap().is_none());
}

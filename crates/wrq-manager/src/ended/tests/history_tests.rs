use crate::level_facts_tests::{attempt_after, record};
use crate::{Manager, RunKey, SqliteStore, Store, Submission};
use wrq_core::{HostConfig, JobId};
use wrq_runner::{Attempt, Checkpoint, Outcome, Phase, Recovery};

fn config() -> HostConfig {
    HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap()
}

fn open(root: &std::path::Path) -> Manager<SqliteStore> {
    Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        config(),
        1000,
    )
    .unwrap()
}

fn key(submission: &Submission) -> RunKey {
    RunKey {
        project: submission.source.project.clone(),
        job: submission.name.clone(),
        configuration: "Spec.cfg".into(),
    }
}

/// An attempt of `id` that has ended with `outcome`, reporting levels `depths`.
fn settled(id: &str, after: usize, depths: &[u64], outcome: Outcome, times: (u64, u64)) -> Attempt {
    let records: Vec<_> = depths.iter().map(|d| record("level", *d)).collect();
    let mut attempt = attempt_after(id, after, &records);
    attempt.phase = if matches!(outcome, Outcome::Paused(_)) {
        Phase::Paused
    } else {
        Phase::Ended
    };
    attempt.outcome = Some(outcome);
    attempt.cleaned = true;
    attempt.host = "h1".into();
    (attempt.started_ms, attempt.ended_ms) = (times.0, Some(times.1));
    attempt.usage.peak_memory = 4096;
    attempt.facts = Some(
        serde_json::from_value(serde_json::json!({
            "output_truncated": false, "exit_status": 0, "signal": null,
            "elapsed_ms": times.1 - times.0, "cap_exhausted": false,
            "tla": {"counts": {"depth": 2, "generated": 40, "distinct": 20, "queue": 2},
                    "errors": [], "out_of_memory": false, "checkpoint": null}
        }))
        .unwrap(),
    );
    attempt
}

pub(crate) fn receipts_until_commit<S: Store>(
    open_store: impl Fn(&std::path::Path) -> S,
    ended_table: &str,
) {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("state.sqlite");
    let reopen = || {
        let mut config = config();
        config.history.max_disk_mib = 1;
        Manager::open(open_store(&path), root.path().into(), config, 1000).unwrap()
    };
    let mut manager = reopen();
    let submission = crate::manager_tests::tla_submission();
    let id = &submission.id;
    manager.submit(&submission, 1).unwrap();
    manager.state.withdraw(&JobId::new(id));
    manager
        .observed(id, Ok(attempt_after(id, 0, &[])), false)
        .unwrap();

    // The protected run alone fills the cap. A shorter timeout cannot keep even its entry.
    let mut longest = crate::store_tests::run("longest", "Spec.cfg", 100);
    longest.key = key(&submission);
    longest.running_ms = 9_000;
    longest.source.worktree = "x".repeat(1 << 20);
    manager.store.record_run(&longest, &[]).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(&format!(
        "CREATE TRIGGER refuse_end BEFORE INSERT ON {ended_table}
         BEGIN SELECT RAISE(ABORT,'test fault'); END;"
    ))
    .unwrap();
    let report = settled(id, 0, &[1], Outcome::Timeout, (1000, 2000));
    assert!(manager.observed(id, Ok(report), false).is_err());
    drop(manager);

    let mut manager = reopen();
    let status = manager.state.jobs[id].attempt.as_ref().unwrap();
    assert_eq!(status.level_series, [record("level", 1)]);
    assert_eq!(status.level_sequence, 1);
    // Another settlement can run retention before the runner replies after restart.
    manager.retain_history(&longest.key).unwrap();
    assert_eq!(manager.store.acknowledged(id).unwrap(), 1);
    assert_eq!(manager.store.levels(id).unwrap(), [(1, record("level", 1))]);

    let empty = settled(id, 1, &[], Outcome::Timeout, (1000, 2000));
    assert!(manager.observed(id, Ok(empty), false).is_err());
    db.execute_batch("DROP TRIGGER refuse_end").unwrap();
    manager.save_when_due(false, 3000).unwrap();
    let saved = manager.store.load().unwrap().unwrap();
    let job = &saved.jobs[id];
    assert_eq!(job.phase, Phase::Ended);
    assert_eq!(
        job.attempt.as_ref().unwrap().level_series,
        [record("level", 1)]
    );
    assert_eq!(manager.store.acknowledged(id).unwrap(), 0);
    assert!(manager.store.levels(id).unwrap().is_empty());
    assert_eq!(manager.store.runs(&longest.key).unwrap(), [longest]);
}

// r[verify storage.fact-recovery]
#[test]
fn sqlite_keeps_level_receipts_until_settlement_commits() {
    receipts_until_commit(|path| SqliteStore::open(path).unwrap(), "ended_jobs");
}

#[test]
fn a_settled_run_adds_one_entry_with_its_series() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let submission = crate::manager_tests::tla_submission();
    let id = submission.id.clone();
    coordinator.submit(&submission, 1).unwrap();
    let mut report = settled(&id, 0, &[1, 2], Outcome::Passed, (1000, 9000));
    report.written_bytes = Some(123);
    coordinator
        .observed(&id, Ok(report.clone()), false)
        .unwrap();
    coordinator.observed(&id, Ok(report), false).unwrap();
    let runs = coordinator.store.runs(&key(&submission)).unwrap();
    assert_eq!(runs.len(), 1, "settling twice is still one run");
    let entry = &runs[0];
    assert_eq!(entry.job_id, id);
    assert_eq!(entry.written_bytes, Some(123));
    assert_eq!(coordinator.state.jobs[&id].written_bytes, Some(123));
    assert_eq!(
        (entry.engine.as_str(), entry.identity.as_str()),
        ("tlx", "tlx abc")
    );
    assert!(entry.spec_hash.is_some() && entry.config_hash.is_some());
    assert_eq!(
        (entry.started_ms, entry.ended_ms, entry.running_ms),
        (1000, 9000, 8000)
    );
    assert_eq!(
        (entry.outcome.clone(), entry.complete),
        (Outcome::Passed, true)
    );
    assert_eq!((entry.counts.distinct, entry.counts.queue), (20, 2));
    assert_eq!(
        (entry.peak_memory, entry.peak_disk, entry.paused_ms),
        (4096, 512, 0)
    );
    assert_eq!(entry.host, "h1");
    assert_eq!(entry.source, submission.source);
    let series = coordinator.store.run_series(&entry.run).unwrap().unwrap();
    assert_eq!(series, vec![record("level", 1), record("level", 2)]);
    let mut old = serde_json::to_value(entry).unwrap();
    old.as_object_mut().unwrap().remove("written_bytes");
    let old: crate::RunEntry = serde_json::from_value(old).unwrap();
    assert_eq!(old.written_bytes, None);
    drop(coordinator);
    let reopened = open(root.path());
    assert_eq!(
        reopened.store.runs(&key(&submission)).unwrap()[0].written_bytes,
        Some(123)
    );
}

#[test]
fn a_resumed_run_is_one_entry_with_its_pause_time() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let submission = crate::manager_tests::tla_submission();
    let id = submission.id.clone();
    coordinator.submit(&submission, 1).unwrap();
    coordinator.state.withdraw(&JobId::new(&id));
    std::fs::create_dir_all(root.path().join("attempts/checkpoints").join(&id)).unwrap();
    let mut paused = settled(
        &id,
        0,
        &[1, 2],
        Outcome::Paused("at cap".into()),
        (1000, 5000),
    );
    paused.checkpoint = Some(Checkpoint {
        attempt: id.clone(),
        recovery: Recovery {
            cpus: 4,
            fingerprint: None,
        },
    });
    paused.phase = Phase::Ended;
    paused.written_bytes = Some(100);
    coordinator
        .observed(&id, Ok(paused.clone()), false)
        .unwrap();
    coordinator.observed(&id, Ok(paused), false).unwrap();
    assert_eq!(coordinator.state.jobs[&id].written_bytes, Some(100));
    let runs = coordinator.store.runs(&key(&submission)).unwrap();
    assert_eq!(runs.len(), 1, "a paused run is already an entry");
    assert_eq!((runs[0].complete, runs[0].paused_ms), (false, 0));
    drop(coordinator);
    let mut coordinator = open(root.path());
    assert_eq!(coordinator.state.jobs[&id].written_bytes, Some(100));
    let mut resume = crate::Request::new("resume");
    resume.id = Some(id.clone());
    coordinator.handle(&resume, 9000).unwrap();
    coordinator.state.withdraw(&JobId::new(&id));
    let next = format!("{id}-1");
    let mut report = settled(&next, 0, &[3, 4], Outcome::Passed, (9500, 20_000));
    report.written_bytes = Some(50);
    coordinator
        .observed(&id, Ok(report.clone()), false)
        .unwrap();
    coordinator.observed(&id, Ok(report), false).unwrap();
    assert_eq!(coordinator.state.jobs[&id].written_bytes, Some(150));
    let runs = coordinator.store.runs(&key(&submission)).unwrap();
    assert_eq!(runs.len(), 1, "the resume is the same run");
    let entry = &runs[0];
    assert_eq!(entry.written_bytes, Some(150));
    assert_eq!(
        entry.paused_ms, 4000,
        "from the pause at 5000 to the resume at 9000"
    );
    assert_eq!((entry.started_ms, entry.ended_ms), (1000, 20_000));
    assert_eq!(
        entry.running_ms, 14_500,
        "4000 before the pause and 10500 after; the start size reads this, not the wall time"
    );
    assert_eq!(
        (entry.outcome.clone(), entry.complete),
        (Outcome::Passed, true)
    );
    let series = coordinator.store.run_series(&entry.run).unwrap().unwrap();
    assert_eq!(series.len(), 4, "one series across the resume");
}

#[test]
fn history_spans_keep_millisecond_precision_and_saturate_at_the_numeric_boundary() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let submission = crate::manager_tests::tla_submission();
    let id = &submission.id;
    coordinator.submit(&submission, 1).unwrap();
    let job = coordinator.state.jobs.get_mut(id).unwrap();
    let attempt = settled(id, 0, &[], Outcome::Passed, (1000, 1003));
    job.attempt = Some(crate::AttemptStatus::from(&attempt));
    job.outcome = Some(Outcome::Passed);
    job.ended_ms = attempt.ended_ms;
    let mut level = record("level", 1);
    level.running_ms = 9;
    job.attempt.as_mut().unwrap().level_series.push(level);

    job.run.paused_ms = u64::MAX - 2;
    job.track_resume(1002);
    assert_eq!(job.run.paused_ms, u64::MAX - 2, "backwards clock");
    job.track_resume(1004);
    assert_eq!(job.run.paused_ms, u64::MAX - 1, "one millisecond later");
    job.track_resume(1006);
    assert_eq!(job.run.paused_ms, u64::MAX);

    job.prior_running_ms = 2;
    assert_eq!(job.run_entry().unwrap().0.running_ms, 9, "series is ahead");
    job.prior_running_ms = 8;
    assert_eq!(job.run_entry().unwrap().0.running_ms, 11);
    job.prior_running_ms = u64::MAX - 1;
    let entry = serde_json::to_value(job.run_entry().unwrap().0).unwrap();
    assert_eq!(entry["started_at"], "1970-01-01T00:00:01.000Z");
    assert_eq!(entry["ended_at"], "1970-01-01T00:00:01.003Z");
    let saturated = format!("{}ms", u64::MAX);
    assert_eq!(entry["running"], saturated);
    assert_eq!(entry["paused"], saturated);
}

#[test]
fn resumed_writes_keep_known_attempts_when_another_is_unknown() {
    for (first, second, expected) in [
        (Some(100), None, Some(100)),
        (None, Some(0), Some(0)),
        (None, None, None),
    ] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = open(root.path());
        let submission = crate::manager_tests::tla_submission();
        let id = submission.id.clone();
        coordinator.submit(&submission, 1).unwrap();
        coordinator.state.withdraw(&JobId::new(&id));
        std::fs::create_dir_all(root.path().join("attempts/checkpoints").join(&id)).unwrap();
        let mut paused = settled(&id, 0, &[1], Outcome::Paused("at cap".into()), (1000, 5000));
        paused.phase = Phase::Ended;
        paused.written_bytes = first;
        paused.checkpoint = Some(Checkpoint {
            attempt: id.clone(),
            recovery: Recovery {
                cpus: 4,
                fingerprint: None,
            },
        });
        coordinator.observed(&id, Ok(paused), false).unwrap();
        let mut resume = crate::Request::new("resume");
        resume.id = Some(id.clone());
        coordinator.handle(&resume, 9000).unwrap();
        coordinator.state.withdraw(&JobId::new(&id));
        let mut report = settled(&format!("{id}-1"), 0, &[2], Outcome::Passed, (9500, 20_000));
        report.written_bytes = second;
        coordinator
            .observed(&id, Ok(report.clone()), false)
            .unwrap();
        coordinator.observed(&id, Ok(report), false).unwrap();
        assert_eq!(coordinator.state.jobs[&id].written_bytes, expected);
        assert_eq!(
            coordinator.store.runs(&key(&submission)).unwrap()[0].written_bytes,
            expected
        );
    }
}

#[test]
fn a_cache_hit_adds_no_entry() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let submission = crate::manager_tests::tla_submission();
    let id = submission.id.clone();
    coordinator.submit(&submission, 1).unwrap();
    let report = settled(&id, 0, &[1], Outcome::Passed, (1000, 2000));
    coordinator.observed(&id, Ok(report), false).unwrap();
    let mut again = submission.clone();
    again.source.worktree = "/another".into();
    let hit = coordinator.submit(&again, 30).unwrap();
    assert_eq!(
        hit.outcome,
        Some(Outcome::Passed),
        "answered from the cache"
    );
    assert_eq!(coordinator.store.runs(&key(&submission)).unwrap().len(), 1);
}

#[test]
fn the_history_survives_a_restart() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let submission = crate::manager_tests::tla_submission();
    let id = submission.id.clone();
    let mut coordinator = open(root.path());
    coordinator.submit(&submission, 1).unwrap();
    let report = settled(&id, 0, &[1, 2], Outcome::Unexpected, (1000, 2000));
    coordinator.observed(&id, Ok(report), false).unwrap();
    let before = coordinator.store.runs(&key(&submission)).unwrap();
    drop(coordinator);
    let coordinator = open(root.path());
    let after = coordinator.store.runs(&key(&submission)).unwrap();
    assert_eq!(after, before);
    assert!(after[0].complete, "an unexpected result is a complete run");
    let series = coordinator
        .store
        .run_series(&after[0].run)
        .unwrap()
        .unwrap();
    assert_eq!(series.len(), 2);
}

#[test]
fn a_changed_spec_changes_its_hash_and_not_the_configuration_hash() {
    use wrq_core::{TlaContents, TlaFile, TlaLimits};
    let package = |spec: &str, cfg: &str| {
        let files = vec![
            TlaFile {
                path: "model/Spec.tla".into(),
                bytes: spec.as_bytes().to_vec(),
            },
            TlaFile {
                path: "model/job.cfg".into(),
                bytes: cfg.as_bytes().to_vec(),
            },
        ];
        let contents = TlaContents::new(files, TlaLimits::default()).unwrap();
        crate::history::RunTrack::of_package(&contents, &["-workers".into(), "2".into()])
    };
    let base = package("a", "INVARIANT Safe");
    let edited = package("b", "INVARIANT Safe");
    assert_ne!(base.spec_hash, edited.spec_hash);
    assert_eq!(base.config_hash, edited.config_hash);
    assert_ne!(
        base.config_hash,
        package("a", "INVARIANT Other").config_hash
    );
    assert_eq!(base.spec_hash, package("a", "INVARIANT Other").spec_hash);
}

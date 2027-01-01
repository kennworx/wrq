use crate::{
    attempt_db::{
        attempt_version_readonly, visit_logs_readonly, AttemptLogMeta, AttemptLogStore,
        AttemptStore, SqliteAttemptDb,
    },
    logs::{LogLine, Stream},
    model::{Attempt, Phase},
};
use std::io;

fn sample_attempt(id: &str, phase: Phase, cleaned: bool) -> Attempt {
    let mut attempt = crate::retention_tests::attempt();
    attempt.id = id.into();
    attempt.phase = phase;
    attempt.cleaned = cleaned;
    attempt
}

fn line(seq: u64, stream: Stream, text: &str) -> LogLine {
    LogLine {
        sequence: seq,
        newline: true,
        timestamp_ms: 1_700_000_000_000 + seq * 100,
        service: "job".into(),
        stream,
        text: text.into(),
    }
}

#[test]
fn attempt_db_appends_compacts_queries_and_deletes() {
    let dir = tempfile::tempdir().unwrap();
    let mut visited = Vec::new();
    let meta = visit_logs_readonly::<io::Error>(dir.path(), "a1", |l| {
        visited.push(l.clone());
        Ok(())
    })
    .unwrap();
    assert!(meta.is_none());
    assert!(attempt_version_readonly(dir.path(), "a1").is_none());

    let db = SqliteAttemptDb::open(dir.path()).unwrap();
    let mut attempt = sample_attempt("a1", Phase::Running, false);
    attempt.started_ms = 10;
    attempt.ended_ms = Some(20);
    attempt.end = Some(crate::AttemptEnd {
        attempt: 1,
        exit_code: Some(0),
        signal: crate::Signal::None,
        oom_killed: false,
        error: None,
        reason: crate::EndReason::Exited,
        ran_s: 0,
        started_at: Some(wrq_core::UnixMillis::from_millis(10)),
        ended_at: Some(wrq_core::UnixMillis::from_millis(20)),
        waited_s: None,
    });
    attempt.timeout_ms = 30;
    attempt.last_output_ms = Some(40);
    attempt.placement_prepare_until_ms = Some(wrq_core::UnixMillis::from_millis(50));
    attempt.cap_stop_requested_ms = Some(wrq_core::UnixMillis::from_millis(60));
    attempt.overload_freeze = crate::FreezeTime {
        since_ms: Some(70),
        total_ms: 80,
        last_unfreeze_ms: Some(90),
        observed_elapsed_ms: Some(100),
        ..Default::default()
    };
    attempt.freeze_intent = Some(crate::model::FreezeIntent {
        frozen: true,
        at_ms: wrq_core::UnixMillis::from_millis(110),
    });
    attempt.steps.push(crate::logs::Step {
        timestamp_ms: 120,
        depth: 1,
        name: "test".into(),
        status: "running".into(),
    });
    attempt.log_cursors.insert(
        "job".into(),
        [
            crate::logs::LogCursor {
                last_ms: 130,
                count_at_last_ms: 1,
            },
            crate::logs::LogCursor::default(),
        ],
    );
    attempt.log = vec![
        line(1, Stream::Stdout, "one"),
        line(2, Stream::Stderr, "two"),
    ];
    attempt.next_log_sequence = 2;
    db.save_attempt(&attempt, 2000).unwrap();
    db.save_logs(
        "a1",
        AttemptLogMeta {
            ended: false,
            next_log_sequence: 2,
            omitted: 0,
        },
        &attempt.log,
    )
    .unwrap();
    assert!(db.attempt_exists("a1").unwrap());
    assert_eq!(db.poll_ids().unwrap(), ["a1"]);
    assert_eq!(db.list_attempt_ids().unwrap(), ["a1"]);
    assert_eq!(attempt_version_readonly(dir.path(), "a1"), Some((2000, 2)));

    let sql = rusqlite::Connection::open(dir.path().join("attempts.sqlite")).unwrap();
    let raw: (i64, i64, i64, i64, i64) = sql
        .query_row(
            "SELECT updated_ms, l.timestamp_ms, f.started_ms, f.timeout_ms, e.ended_at_ms
             FROM attempts AS a
             JOIN attempt_logs AS l ON a.id = l.attempt_id
             JOIN attempt_facts AS f ON a.id = f.attempt_id
             JOIN attempt_end AS e ON a.id = e.attempt_id
             WHERE a.id = 'a1' AND l.idx = 0",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(raw, (2000, 1_700_000_000_100, 10, 30, 20));

    let loaded = db.load_attempt("a1").unwrap().unwrap();
    assert_eq!(loaded.id, "a1");
    assert_eq!(loaded.phase, Phase::Running);
    assert_eq!(loaded.end, attempt.end);
    assert_eq!(loaded.overload_freeze, attempt.overload_freeze);
    assert_eq!(loaded.freeze_intent, attempt.freeze_intent);
    assert_eq!(loaded.steps, attempt.steps);
    assert_eq!(loaded.log_cursors, attempt.log_cursors);
    let mut expected = attempt.clone();
    expected.log.clear();
    assert_eq!(loaded, expected);

    // Incremental append adds only sequence 3.
    attempt.log.push(line(3, Stream::Marker, "three"));
    attempt.next_log_sequence = 3;
    sql.execute_batch(
        "CREATE TRIGGER reject_rewrite BEFORE INSERT ON attempt_logs WHEN NEW.sequence < 3
         BEGIN SELECT RAISE(ABORT, 'unexpected rewrite'); END;",
    )
    .unwrap();
    db.save_attempt_with_logs(&attempt, 3000).unwrap();
    sql.execute_batch("DROP TRIGGER reject_rewrite").unwrap();

    let (meta, after1) = db.read_logs_after("a1", 1).unwrap().unwrap();
    assert!(!meta.ended);
    assert_eq!(meta.next_log_sequence, 3);
    assert_eq!(after1.len(), 2);
    assert_eq!(after1[0].sequence, 2);
    assert_eq!(after1[1].sequence, 3);

    // Compaction replaces stored rows cleanly.
    attempt.log = vec![
        line(1, Stream::Stdout, "one"),
        line(5, Stream::Stdout, "five"),
    ];
    attempt.omitted = 3;
    attempt.next_log_sequence = 5;
    attempt.phase = Phase::Ended;
    attempt.cleaned = true;
    db.save_attempt(&attempt, 4000).unwrap();
    db.save_logs(
        "a1",
        AttemptLogMeta {
            ended: true,
            next_log_sequence: 5,
            omitted: 3,
        },
        &attempt.log,
    )
    .unwrap();
    assert!(db.poll_ids().unwrap().is_empty());

    let all = db.read_logs("a1").unwrap().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[1].sequence, 5);

    let meta = visit_logs_readonly::<io::Error>(dir.path(), "a1", |l| {
        visited.push(l.clone());
        Ok(())
    })
    .unwrap()
    .unwrap();
    assert!(meta.ended);
    assert_eq!(meta.omitted, 3);
    assert_eq!(visited.len(), 2);

    assert!(db.read_logs("missing").unwrap().is_none());
    assert!(db.read_logs_after("missing", 0).unwrap().is_none());

    db.delete_logs("a1").unwrap();
    db.delete_attempt("a1").unwrap();
    assert!(!db.attempt_exists("a1").unwrap());
    assert!(db.poll_ids().unwrap().is_empty());
    assert!(db.read_logs("a1").unwrap().is_none());
}

#[test]
fn version_checks_detect_same_millisecond_replacement_and_missing_attempts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let changed = || {
        crate::changed_attempts(
            dir.path(),
            [("done", Some((123, 1))), ("gone", Some((123, 1)))].into_iter(),
        )
        .unwrap()
    };
    assert_eq!(changed(), ["done", "gone"]);
    let db = SqliteAttemptDb::open(dir.path()).unwrap();
    let mut attempt = sample_attempt("done", Phase::Ended, true);
    attempt.log = vec![line(1, Stream::Stdout, "first")];
    attempt.next_log_sequence = 1;
    db.save_attempt_with_logs(&attempt, 123).unwrap();
    assert_eq!(changed(), ["gone"]);
    attempt.diagnostics.push("late update".into());
    db.save_attempt_with_logs(&attempt, 123).unwrap();
    assert_eq!(changed(), ["done", "gone"]);
}

// r[verify storage.retention-refresh]
#[test]
fn missing_history_probe_checks_expiry_without_a_database_and_reports_storage_errors() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let changed =
        || crate::changed_attempts(dir.path(), [("gone", None), ("expired", None)].into_iter());
    assert_eq!(changed().unwrap(), Vec::<String>::new());
    crate::expired::save(dir.path(), &sample_attempt("expired", Phase::Ended, true)).unwrap();
    assert_eq!(changed().unwrap(), ["expired"]);
    let path = dir.path().join("attempts.sqlite");
    assert!(!path.exists());
    std::fs::create_dir(&path).unwrap();
    changed().unwrap_err();
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(path, b"not a database").unwrap();
    changed().unwrap_err();
}

#[test]
fn idle_scans_separate_cleanup_from_checkpoint_retention_and_skip_log_replay() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().into(), crate::RunnerConfig::default()).unwrap();
    for (id, phase, cleaned) in [
        ("active", Phase::Running, false),
        ("cleanup", Phase::Ended, false),
        ("done", Phase::Ended, true),
        ("paused", Phase::Paused, true),
        ("resume", Phase::Ended, true),
    ] {
        let mut attempt = sample_attempt(id, phase, cleaned);
        attempt.checkpoint = (id == "resume").then(|| crate::Checkpoint {
            attempt: id.into(),
            recovery: crate::Recovery {
                cpus: 1,
                fingerprint: None,
            },
        });
        attempt.log = vec![line(1, Stream::Stdout, "retained output")];
        attempt.next_log_sequence = 1;
        runner.save_attempt(&attempt).unwrap();
    }
    assert_eq!(runner.poll_ids().unwrap(), ["active", "cleanup", "paused"]);
    assert_eq!(
        runner.archive_ids().unwrap(),
        ["active", "paused", "resume"]
    );
    assert!(runner.recover_facts("resume").unwrap().log.is_empty());
    assert_eq!(
        runner.poll_snapshot("active").unwrap().log[0].text,
        "retained output"
    );
    assert_eq!(runner.logs("resume").unwrap()[0].text, "retained output");

    let db = rusqlite::Connection::open(dir.path().join("attempts.sqlite")).unwrap();
    db.execute("DELETE FROM attempt_facts WHERE attempt_id = 'done'", [])
        .unwrap();
    assert!(runner.archive_ids().unwrap().iter().any(|id| id == "done"));
    assert!(runner.attempt_facts("done").is_err());
}

#[test]
fn attempt_db_checks_phases_readonly_fallbacks_and_runner_with_store() {
    use crate::{read_attempt_readonly, Phase, Runner, RunnerConfig};
    use std::sync::Arc;

    // 1. Missing DB returns None; corrupt DB triggers ro_err error path.
    let empty = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(read_attempt_readonly(empty.path(), "nope")
        .unwrap()
        .is_none());
    assert!(
        visit_logs_readonly::<io::Error>(empty.path(), "nope", |_| Ok(()))
            .unwrap()
            .is_none()
    );
    let corrupt = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(corrupt.path().join("attempts.sqlite"), b"not a sqlite db").unwrap();
    assert!(visit_logs_readonly::<io::Error>(corrupt.path(), "nope", |_| Ok(())).is_err());
    assert!(read_attempt_readonly(corrupt.path(), "nope").is_err());
    assert!(
        crate::attempt_db::ro_io("open", rusqlite::Error::InvalidQuery)
            .to_string()
            .contains("open:")
    );

    // 2. save_attempt_to_db / delete_attempt_from_db round-trip via attempts.sqlite.
    crate::attempt_db::delete_attempt_from_db(empty.path(), "nope").unwrap();
    let saved = sample_attempt("saved-1", Phase::Ended, true);
    crate::attempt_db::save_attempt_to_db(empty.path(), &saved).unwrap();
    assert_eq!(
        read_attempt_readonly(empty.path(), "saved-1")
            .unwrap()
            .unwrap()
            .id,
        "saved-1"
    );
    crate::attempt_db::delete_attempt_from_db(empty.path(), "saved-1").unwrap();
    assert!(read_attempt_readonly(empty.path(), "saved-1")
        .unwrap()
        .is_none());

    let db = SqliteAttemptDb::open(empty.path()).unwrap();
    for (idx, phase) in [
        Phase::Queued,
        Phase::Running,
        Phase::Paused,
        Phase::Stopping,
        Phase::Ended,
    ]
    .into_iter()
    .enumerate()
    {
        let att = sample_attempt(&format!("p-{idx}"), phase, false);
        db.save_attempt(&att, 100 + idx as u64).unwrap();
        assert_eq!(
            read_attempt_readonly(empty.path(), &att.id)
                .unwrap()
                .unwrap()
                .phase,
            phase
        );
    }
    assert!(
        visit_logs_readonly::<io::Error>(empty.path(), "missing-id", |_| Ok(()))
            .unwrap()
            .is_none()
    );

    // The injected store, rather than the runner's default database, owns the saved attempts.
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::open(root.path().to_path_buf(), RunnerConfig::default())
        .unwrap()
        .with_store(Arc::new(db));
    assert!(runner.has_attempt("p-0").unwrap());
}

// r[verify storage.runner-preflight]
#[test]
fn attempt_db_rejects_legacy_schema_without_mutating_it() {
    for (version, record) in [
        (0, ""),
        (0, ", record TEXT NOT NULL DEFAULT '{}'"),
        (1, ""),
        (2, ""),
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let db_path = dir.path().join("attempts.sqlite");
        let wal = dir.path().join("attempts.sqlite-wal");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.set_db_config(
                rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
                true,
            )
            .unwrap();
            conn.execute_batch(&format!(
                "PRAGMA journal_mode=WAL;
                 PRAGMA user_version={version};
                 CREATE TABLE attempts (id TEXT PRIMARY KEY{record});
                 INSERT INTO attempts (id) VALUES ('old-attempt');"
            ))
            .unwrap();
        }
        let before = std::fs::read(&db_path).unwrap();
        let before_wal = std::fs::read(&wal).unwrap();
        let error = SqliteAttemptDb::open(dir.path()).err().unwrap();
        assert!(
            error.to_string().contains("use a fresh attempt database"),
            "{error}"
        );
        let error = crate::read_attempt_readonly(dir.path(), "old-attempt").unwrap_err();
        assert!(
            error.to_string().contains("use a fresh attempt database"),
            "{error}"
        );
        let error = crate::Runner::open(dir.path().to_path_buf(), crate::RunnerConfig::default())
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("use a fresh attempt database"),
            "{error}"
        );
        assert_eq!(std::fs::read(&db_path).unwrap(), before);
        assert_eq!(std::fs::read(wal).unwrap(), before_wal);
    }
}

// r[verify storage.attempt-replacement]
#[test]
fn attempt_db_replaces_collections_and_preserves_nested_values() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut a = sample_attempt("collections", Phase::Paused, false);
    a.platforms = Some(vec!["arm64".into(), "x86_64".into(), "arm64".into()]);
    a.container_identities = Some(Vec::new());
    a.cpu_ids = vec![3, 1, 3];
    a.outputs = vec!["out/z".into(), "out/a".into()];
    a.env = [("EXAMPLE".into(), "literal: \n {}".into())]
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>()
        .into();
    a.level_series = crate::tla_history_estimate_tests::run(2, 1000);
    a.level_facts = vec![crate::RunnerFact::Level {
        sequence: 19,
        record: a.level_series[0].clone(),
    }];
    a.forgejo_task = Some((u64::MAX, "project/repo".into()));
    a.forgejo_cleanup = Some(crate::model::CiTaskCleanup {
        containers: vec!["c".into(), "c".into()],
        volumes: vec![crate::model::CiTaskVolume {
            name: "shared".into(),
            created_at: "created".into(),
            container: "c".into(),
            removable: false,
            removed: true,
        }],
        no_task_reported: Some(false),
        ..Default::default()
    });
    a.checkpoint = Some(crate::Checkpoint {
        attempt: "prior".into(),
        recovery: crate::Recovery {
            cpus: 2,
            fingerprint: Some(31),
        },
    });
    a.expectation = Some(wrq_core::Expectation::Fail("Invariant".into()));
    a.facts = Some(crate::ExecFacts {
        output_truncated: true,
        exit_status: None,
        signal: Some(9),
        elapsed_ms: 345,
        cap_exhausted: false,
        cap_reason: None,
        pause_kind: Some(crate::PauseKind::Requested),
        simulate_capped: false,
        tla: crate::TlaFacts {
            probe: Some(crate::Probe {
                queue_percent: 5,
                growth_percent: None,
                expanding: false,
            }),
            counts: Some(crate::Counts {
                generated: 554,
                ..Default::default()
            }),
            errors: vec!["second".into(), "first".into()],
            out_of_memory: true,
            checkpoint: Some("snapshot".into()),
        },
    });
    a.outcome = Some(crate::Outcome::Paused(crate::Pause::new(
        crate::PauseKind::ResumeFailed,
        "resume",
    )));
    a.stop_reason = Some(crate::Outcome::Failed(-7));
    a.prepared_claim = Some(crate::ClaimToken {
        instance: "runner".into(),
        number: u64::MAX,
    });
    a.write_counters
        .observe("empty", "no devices", &Default::default());
    a.write_counters
        .observe("c", "one", &[("8:0".into(), u64::MAX)].into());
    a.usage
        .container_written_bytes
        .insert("one".into(), u64::MAX);
    a.usage.containers.insert(
        "two".into(),
        crate::ContainerMemory {
            anon_mib: 6,
            container_name: Some("sidecar".into()),
            ..Default::default()
        },
    );
    a.usage.running_container_ids = Some(vec!["c".into(), "d".into()]);
    a.usage.samples = vec![
        crate::model::WireSample {
            container_id: "c".into(),
            job_id: "job".into(),
            ts_ms: 123,
            host_cpu_pressure: vec![
                crate::model::HostPressureSegment {
                    start_ms: 1,
                    end_ms: 2,
                    share_ppm: 300,
                },
                crate::model::HostPressureSegment {
                    start_ms: 3,
                    end_ms: 4,
                    share_ppm: 400,
                },
            ],
            ..Default::default()
        },
        crate::model::WireSample {
            container_id: "d".into(),
            ..Default::default()
        },
    ];
    a.log_generations.insert("job".into(), (u64::MAX, 17));
    a.seen.insert("job".into(), [3, 9]);
    a.built_images = vec!["z".into(), "a".into()];
    a.diagnostics = vec!["one".into(), "one".into()];

    crate::save_attempt_to_db(dir.path(), &a).unwrap();
    assert_eq!(
        crate::read_attempt_readonly(dir.path(), &a.id).unwrap(),
        Some(a.clone())
    );

    let db = SqliteAttemptDb::open(dir.path()).unwrap();
    a.usage.running_container_ids = None;
    assert_eq!(db.load_attempt(&a.id).unwrap(), Some(a.clone()));

    let mut replacement = sample_attempt("collections", Phase::Ended, true);
    replacement.platforms = Some(Vec::new());
    db.save_attempt(&replacement, 10).unwrap();
    assert_eq!(db.load_attempt(&replacement.id).unwrap(), Some(replacement));
}

// r[verify storage.attempt-replacement]
#[test]
fn attempt_db_rolls_back_replacement_if_log_write_fails() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut a = sample_attempt("atomic", Phase::Running, false);
    a.log.push(line(1, Stream::Stdout, "retained"));
    a.diagnostics.push("existing".into());
    crate::save_attempt_to_db(dir.path(), &a).unwrap();
    let sql = rusqlite::Connection::open(dir.path().join("attempts.sqlite")).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER reject_log BEFORE INSERT ON attempt_logs
         BEGIN SELECT RAISE(ABORT, 'log write rejected'); END;",
    )
    .unwrap();

    let mut replacement = a.clone();
    replacement.phase = Phase::Ended;
    replacement.diagnostics.clear();
    // Explicit replacement must rewrite even when the sequence numbers are identical.
    replacement.log = vec![line(1, Stream::Stdout, "replacement")];
    let error = crate::save_attempt_to_db(dir.path(), &replacement).unwrap_err();
    assert!(error.to_string().contains("log write rejected"), "{error}");

    let db = SqliteAttemptDb::open(dir.path()).unwrap();
    assert_eq!(
        db.read_logs(&a.id).unwrap(),
        Some(std::mem::take(&mut a.log))
    );
    assert_eq!(db.load_attempt(&a.id).unwrap(), Some(a));
}

// r[verify storage.attempt-replacement]
#[test]
fn runner_save_rolls_back_facts_and_replay_positions_on_log_failure() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().to_path_buf(), crate::RunnerConfig::default()).unwrap();
    let mut saved = sample_attempt("atomic", Phase::Running, false);
    saved.log = vec![
        line(1, Stream::Stdout, "head"),
        line(2, Stream::Stdout, "old tail"),
    ];
    saved.next_log_sequence = 2;
    saved.diagnostics.push("existing".into());
    saved.seen.insert("job".into(), [2, 0]);
    saved.log_cursors.insert(
        "job".into(),
        [
            crate::logs::LogCursor {
                last_ms: saved.log[1].timestamp_ms,
                count_at_last_ms: 1,
            },
            crate::logs::LogCursor::default(),
        ],
    );
    runner.save_attempt(&saved).unwrap();

    let sql = rusqlite::Connection::open(dir.path().join("attempts.sqlite")).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER reject_tail BEFORE INSERT ON attempt_logs WHEN NEW.sequence = 4
         BEGIN SELECT RAISE(ABORT, 'tail rejected'); END;",
    )
    .unwrap();
    let mut ended = saved.clone();
    ended.phase = Phase::Ended;
    ended.cleaned = true;
    ended.outcome = Some(crate::Outcome::Passed);
    ended.diagnostics.clear();
    // A compacted log can grow: row 2 is gone even though there are now three rows.
    ended.log[1] = line(3, Stream::Stdout, "new tail");
    ended.log.push(line(4, Stream::Stdout, "final"));
    ended.next_log_sequence = 4;
    ended.omitted = 1;
    ended.seen.insert("job".into(), [4, 0]);
    ended.log_cursors.get_mut("job").unwrap()[0].last_ms = ended.log[2].timestamp_ms;
    let error = runner.save_attempt(&ended).unwrap_err();
    assert!(error.to_string().contains("tail rejected"), "{error}");

    assert_eq!(runner.poll_ids().unwrap(), [saved.id.as_str()]);
    assert_eq!(runner.attempt(&saved.id).unwrap(), saved);
    let page = runner.log_page(&saved.id, 1).unwrap();
    assert_eq!(page.cursor, 2);
    assert_eq!(page.lines, saved.log[1..]);

    sql.execute_batch("DROP TRIGGER reject_tail").unwrap();
    runner.save_attempt(&ended).unwrap();
    assert_eq!(runner.attempt(&ended.id).unwrap(), ended);
}

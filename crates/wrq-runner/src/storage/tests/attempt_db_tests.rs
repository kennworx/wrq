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
    assert!(!db.is_ended_and_cleaned("a1"));
    assert_eq!(db.list_attempt_ids().unwrap(), ["a1"]);
    assert_eq!(attempt_version_readonly(dir.path(), "a1"), Some((2000, 2)));

    let loaded = db.load_attempt("a1").unwrap().unwrap();
    assert_eq!(loaded.id, "a1");
    assert_eq!(loaded.phase, Phase::Running);

    // Incremental append adds only sequence 3.
    attempt.log.push(line(3, Stream::Marker, "three"));
    attempt.next_log_sequence = 3;
    db.save_attempt(&attempt, 3000).unwrap();
    db.save_logs(
        "a1",
        AttemptLogMeta {
            ended: false,
            next_log_sequence: 3,
            omitted: 0,
        },
        &attempt.log,
    )
    .unwrap();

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
    assert!(db.is_ended_and_cleaned("a1"));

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
    assert!(!db.is_ended_and_cleaned("a1"));
    assert!(db.read_logs("a1").unwrap().is_none());
}

#[test]
fn attempt_db_covers_migration_phases_readonly_fallbacks_and_runner_with_stores() {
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

    // 3. Schema migration adds missing `record` column on older attempts tables.
    let mig_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let db_path = mig_dir.path().join("attempts.sqlite");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE attempts (id TEXT PRIMARY KEY, phase TEXT NOT NULL, cleaned INTEGER NOT NULL, ended INTEGER NOT NULL DEFAULT 0, next_log_sequence INTEGER NOT NULL DEFAULT 0, omitted INTEGER NOT NULL DEFAULT 0, updated_ms INTEGER NOT NULL DEFAULT 0, log_count INTEGER NOT NULL DEFAULT 0);",
        )
        .unwrap();
    }
    let db = SqliteAttemptDb::open(mig_dir.path()).unwrap();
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
            read_attempt_readonly(mig_dir.path(), &att.id)
                .unwrap()
                .unwrap()
                .phase,
            phase
        );
    }
    assert!(
        visit_logs_readonly::<io::Error>(mig_dir.path(), "missing-id", |_| Ok(()))
            .unwrap()
            .is_none()
    );

    // 4. Runner::with_stores wires custom relational and log stores.
    let store = Arc::new(db);
    let runner = Runner::open(mig_dir.path().to_path_buf(), RunnerConfig::default())
        .unwrap()
        .with_stores(
            Arc::clone(&store) as Arc<dyn AttemptStore>,
            store as Arc<dyn AttemptLogStore>,
        );
    assert!(runner.has_attempt("p-0").unwrap());
}

use crate::{Coverage, RetentionStore, SqliteAttemptDb};
use std::collections::BTreeSet;

// r[verify jobs.start-number]
#[test]
fn a_replay_keeps_its_number_and_retiring_every_start_never_resets_it() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let db = SqliteAttemptDb::open(root.path()).unwrap();
    assert_eq!(db.number_start("a").unwrap(), 1);
    assert_eq!(db.number_start("b").unwrap(), 2);
    drop(db);
    let db = SqliteAttemptDb::open(root.path()).unwrap();
    assert_eq!(db.number_start("a").unwrap(), 1);
    assert!(db.retention_state().unwrap().checkpoint_refs.is_none());
    let empty = BTreeSet::new();
    let retired = ["a".into(), "b".into()].into();
    assert_eq!(
        db.save_retention(&empty, &empty, &retired, None).unwrap(),
        2
    );
    let state = db.retention_state().unwrap();
    assert_eq!(state.checkpoint_refs, Some(empty));
    assert!(state.accepted.is_empty());
    assert_eq!(db.number_start("c").unwrap(), 3);
    db.release_starts(&["c".into()]).unwrap();
    assert!(!db.accepted_start("c").unwrap());
    assert_eq!(db.number_start("d").unwrap(), 4);
}

#[test]
fn identical_snapshots_and_replays_write_no_wal_frames() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let db = SqliteAttemptDb::open(root.path()).unwrap();
    let sql = rusqlite::Connection::open(root.path().join("attempts.sqlite")).unwrap();
    let checkpoint = || {
        sql.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap()
    };
    let refs = ["keep".into()].into();
    let live = ["running".into()].into();
    let retired = ["old".into()].into();
    let coverage = Coverage {
        instance: "runner".into(),
        number: db.number_start("running").unwrap(),
    };
    db.save_retention(&refs, &live, &retired, Some(&coverage))
        .unwrap();
    assert_eq!(checkpoint(), 0);
    for _ in 0..3 {
        assert_eq!(db.number_start("running").unwrap(), 1);
        assert_eq!(
            db.save_retention(&refs, &live, &retired, Some(&coverage))
                .unwrap(),
            1
        );
    }
    let frames = sql
        .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
            row.get::<_, i64>(1)
        })
        .unwrap();
    assert_eq!(frames, 0);
    db.save_retention(&refs, &live, &retired, None).unwrap();
    assert_eq!(db.retention_state().unwrap().coverage, None);
}

#[test]
fn failed_publication_keeps_the_old_snapshot_and_start_protection() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let db = SqliteAttemptDb::open(root.path()).unwrap();
    let empty = BTreeSet::new();
    let ids = ["job".into()].into();
    let coverage = Coverage {
        instance: "runner".into(),
        number: db.number_start("job").unwrap(),
    };
    db.save_retention(&ids, &ids, &empty, Some(&coverage))
        .unwrap();
    let before = db.retention_state().unwrap();
    let sql = rusqlite::Connection::open(root.path().join("attempts.sqlite")).unwrap();
    sql.execute_batch("CREATE TRIGGER blocked BEFORE DELETE ON accepted_starts BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();
    db.save_retention(&empty, &empty, &ids, None).unwrap_err();
    assert_eq!(db.retention_state().unwrap(), before);
    sql.execute_batch("DROP TABLE accepted_starts").unwrap();
    db.retention_state().unwrap_err();
    db.accepted_start("job").unwrap_err();
}

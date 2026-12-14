use super::*;

#[test]
fn image_use_coverage_restart_skips_preupgrade_and_fallback_time() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let journal = ImageUseCoverage::open_at(root.path(), 100).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), Some(100));
    let scope = journal.begin_at(110).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
    drop(journal);

    let journal = ImageUseCoverage::open_at(root.path(), 200).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
    journal.settle_at(scope, 210).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), Some(210));
    drop(journal);

    let journal = ImageUseCoverage::open_at(root.path(), 300).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), Some(300));
    drop(journal);
    let journal = ImageUseCoverage::open_at(root.path(), 290).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), Some(300));
}

#[test]
fn image_use_coverage_compacts_completed_consumers_without_erasing_unknown_use() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let journal = ImageUseCoverage::open_at(root.path(), 100).unwrap();
    let first = journal.begin_at(110).unwrap();
    let second = journal.begin_at(120).unwrap();
    journal.settle_at(second, 140).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
    journal.settle_at(first, 130).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), Some(140));
    let next = journal.begin_at(150).unwrap();
    assert_ne!(next, first);
    assert!(matches!(
        journal.settle_at(first, 160),
        Err(Error::Invalid(_))
    ));
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
    journal.settle_at(next, 145).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), Some(150));
}

#[test]
fn image_use_coverage_failed_settlement_keeps_the_scope_durable() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let journal = ImageUseCoverage::open_at(root.path(), 100).unwrap();
    let db = Connection::open(root.path().join(FILE)).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_reserve BEFORE INSERT ON pending BEGIN
             SELECT RAISE(ABORT, 'reservation write failed');
         END;",
    )
    .unwrap();
    assert!(matches!(journal.begin_operation(), Err(Error::Sqlite(_))));
    assert_eq!(journal.unknown_through_ms().unwrap(), Some(100));
    db.execute_batch("DROP TRIGGER fail_reserve;").unwrap();
    let scope = journal.begin_at(110).unwrap();
    db.execute_batch(
        "CREATE TRIGGER fail_cutoff BEFORE UPDATE ON coverage BEGIN
             SELECT RAISE(ABORT, 'cutoff write failed');
         END;",
    )
    .unwrap();
    assert!(matches!(
        journal.settle_at(scope, 120),
        Err(Error::Sqlite(_))
    ));
    db.execute_batch("DROP TRIGGER fail_cutoff;").unwrap();
    drop(journal);
    let journal = ImageUseCoverage::open_at(root.path(), 130).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
    db.execute("DELETE FROM coverage", []).unwrap();
    assert!(matches!(
        journal.unknown_through_ms(),
        Err(Error::Sqlite(_))
    ));
    assert!(matches!(
        journal.settle_at(scope, 140),
        Err(Error::Invalid(_))
    ));
    drop(journal);
    let journal = ImageUseCoverage::open_at(root.path(), 150).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
    journal.settle_at(scope, 160).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), Some(160));
}

#[test]
fn image_use_coverage_full_journal_refuses_new_scopes_without_forgetting_pending() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let journal = ImageUseCoverage::open_at(root.path(), 100).unwrap();
    let db = Connection::open(root.path().join(FILE)).unwrap();
    db.execute(
        "WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n < ?1)
         INSERT INTO pending(started_ms) SELECT 110 FROM ids",
        [MAX_PENDING],
    )
    .unwrap();
    assert!(matches!(journal.begin_at(120), Err(Error::Invalid(_))));
    journal.settle_at(ImageUseScope(1), 130).unwrap();
    journal.begin_at(140).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
    let overflow = journal.begin_operation().unwrap();
    journal
        .record_compose(overflow, ["image"].into_iter(), 150)
        .unwrap();
    assert!(journal.settle_unknown(overflow).is_err());
    db.execute("DELETE FROM pending WHERE scope>0", []).unwrap();
    drop(journal);
    let journal = ImageUseCoverage::open_at(root.path(), 160).unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
}

#[test]
fn image_use_coverage_bounds_exact_history_without_hiding_the_gap() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let journal = ImageUseCoverage::open_at(root.path(), 100).unwrap();
    let scope = journal.begin_at(110).unwrap();
    assert!(journal
        .record_compose(scope, std::iter::empty(), 120)
        .is_err());
    let db = Connection::open(root.path().join(FILE)).unwrap();
    db.execute(
        "WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n < ?1)
         INSERT INTO exact_image_uses SELECT 'old-' || n, 115 FROM ids",
        [MAX_EXACT_IMAGES],
    )
    .unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), None);
    journal
        .record_compose(scope, ["new"].into_iter(), 120)
        .unwrap();
    assert_eq!(journal.unknown_through_ms().unwrap(), Some(115));
    assert!(journal
        .record_compose(scope, ["new"].into_iter(), 121)
        .is_err());
    let sql = "SELECT last_ms FROM exact_image_uses WHERE image_id='new'";
    assert_eq!(
        db.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap(),
        120
    );
}

#[test]
fn image_use_coverage_is_combined_only_and_unavailable_is_not_empty() {
    use std::{collections::BTreeSet, num::NonZeroUsize};

    use crate::{Runner, RunnerConfig};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let attempts = root.path().join("attempts");
    let journal_path = root.path().join(FILE);
    let runner = Runner::open(attempts.clone(), RunnerConfig::default()).unwrap();
    assert!(runner.image_use_coverage().is_none());
    assert!(!journal_path.exists());
    assert!(!attempts.join(FILE).exists());
    let _fake = crate::MockEngine::install();
    let runner = Runner::open_combined(root.path(), RunnerConfig::default()).unwrap();
    assert!(!attempts.join(FILE).exists());
    let journal = runner.image_use_coverage().unwrap();
    let token = journal.begin_unknown().unwrap();
    journal.settle_unknown(token).unwrap();
    drop(runner);
    std::fs::remove_file(&journal_path).unwrap();
    std::fs::create_dir(&journal_path).unwrap();
    let _fake = crate::MockEngine::install();
    let runner = Runner::open_combined(root.path(), RunnerConfig::default()).unwrap();
    assert!(runner.image_use_coverage().is_none());
    runner
        .maintain_recovering(
            &BTreeSet::new(),
            &BTreeSet::new(),
            NonZeroUsize::MIN,
            || {},
            |_| {},
        )
        .unwrap();
}

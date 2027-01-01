use super::{ReplayIndexes, MAX_FILES, MAX_INDEXED_FILE_BYTES};
use crate::http_logs::SCAN_COUNT;
use std::{path::Path, sync::atomic::Ordering};
use wrq_runner::{AttemptLogMeta, AttemptLogStore, AttemptStore, LogLine, SqliteAttemptDb, Stream};

fn fixture(db: &SqliteAttemptDb, id: &str, text: &str) {
    let mut attempt = crate::pool_service_tests::ended_attempt();
    id.clone_into(&mut attempt.id);
    db.save_attempt(&attempt, 10).unwrap();
    let lines = [1, 2].map(|sequence| LogLine {
        sequence,
        newline: true,
        timestamp_ms: 0,
        service: "job".into(),
        stream: Stream::Stdout,
        text: text.into(),
    });
    db.save_logs(
        id,
        AttemptLogMeta {
            ended: true,
            next_log_sequence: 2,
            omitted: 0,
        },
        &lines,
    )
    .unwrap();
}

fn read(cache: &ReplayIndexes, root: &Path, id: &str, seq: u64) -> Vec<(u64, String)> {
    let source = crate::http_logs::open(root, id).unwrap().unwrap();
    let mut result = Vec::new();
    cache
        .visit(source, seq, |line| {
            result.push((line.sequence, line.text.clone()));
            Ok(false)
        })
        .unwrap();
    result
}

#[test]
fn replay_index_keeps_only_the_tail_hint_for_large_snapshots() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(root.path().join("attempts")).unwrap();
    let db = SqliteAttemptDb::open(&root.path().join("attempts")).unwrap();
    let text = "x".repeat(MAX_INDEXED_FILE_BYTES / 2);
    fixture(&db, "large", &text);
    let cache = ReplayIndexes::default();
    let before = SCAN_COUNT.load(Ordering::Relaxed);
    assert!(read(&cache, root.path(), "large", 3).is_empty());
    assert!(read(&cache, root.path(), "large", 3).is_empty());
    assert_eq!(SCAN_COUNT.load(Ordering::Relaxed) - before, 1);
    assert_eq!(read(&cache, root.path(), "large", 2), [(2, text)]);
    assert_eq!(SCAN_COUNT.load(Ordering::Relaxed) - before, 2);
}

#[test]
fn replay_index_is_bounded_and_separates_jobs_with_matching_stamps() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(root.path().join("attempts")).unwrap();
    let db = SqliteAttemptDb::open(&root.path().join("attempts")).unwrap();
    let cache = ReplayIndexes::default();
    fixture(&db, "first", "first");
    assert_eq!(
        read(&cache, root.path(), "first", 1),
        [(1, "first".into()), (2, "first".into())]
    );
    for i in 0..MAX_FILES {
        let id = format!("job-{i}");
        fixture(&db, &id, &id);
        assert_eq!(read(&cache, root.path(), &id, 2), [(2, id)]);
    }
    let before = SCAN_COUNT.load(Ordering::Relaxed);
    assert_eq!(read(&cache, root.path(), "first", 2), [(2, "first".into())]);
    assert_eq!(SCAN_COUNT.load(Ordering::Relaxed) - before, 1);
}

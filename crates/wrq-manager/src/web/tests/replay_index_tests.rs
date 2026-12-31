use super::{ReplayIndexes, MAX_FILES, MAX_INDEXED_FILE_BYTES};
use crate::http_logs::SCAN_COUNT;
use std::{
    fs::{self, File},
    path::Path,
    sync::atomic::Ordering,
};

fn fixture(path: &Path, sequences: &[u64], padding: usize) {
    let log: Vec<_> = sequences
        .iter()
        .map(|sequence| {
            serde_json::json!({
                "sequence": sequence, "newline": true, "timestamp": "1970-01-01T00:00:00.000Z", "service": "job",
                "stream": "Stdout", "text": "output"
            })
        })
        .collect();
    fs::write(
        path,
        serde_json::to_vec(&serde_json::json!({"log": log, "padding": "x".repeat(padding)}))
            .unwrap(),
    )
    .unwrap();
}

fn read(cache: &ReplayIndexes, path: &Path, seq: u64) -> Vec<u64> {
    let mut result = Vec::new();
    cache
        .visit(
            crate::http_logs::LogSource::File(File::open(path).unwrap()),
            seq,
            |line| {
                result.push(line.sequence);
                Ok(false)
            },
        )
        .unwrap();
    result
}

#[test]
fn replay_index_keeps_only_the_tail_hint_for_large_snapshots() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("large");
    fixture(
        &path,
        &[1, 2],
        usize::try_from(MAX_INDEXED_FILE_BYTES).unwrap(),
    );
    let cache = ReplayIndexes::default();
    let before = SCAN_COUNT.load(Ordering::Relaxed);
    assert!(read(&cache, &path, 3).is_empty());
    assert!(read(&cache, &path, 3).is_empty());
    assert_eq!(SCAN_COUNT.load(Ordering::Relaxed) - before, 1);
    assert_eq!(read(&cache, &path, 2), [2]);
    assert_eq!(SCAN_COUNT.load(Ordering::Relaxed) - before, 2);
}

#[test]
fn replay_index_is_bounded_and_preserves_legacy_order() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let cache = ReplayIndexes::default();
    let first = root.path().join("first");
    fixture(&first, &[2, 1], 0);
    assert_eq!(read(&cache, &first, 1), [1, 2, 1]); // The first gap emits a marker at 1.
    assert_eq!(read(&cache, &first, 2), [2]);
    for i in 0..MAX_FILES {
        let path = root.path().join(i.to_string());
        fixture(&path, &[1], 0);
        assert_eq!(read(&cache, &path, 1), [1]);
    }
    let before = SCAN_COUNT.load(Ordering::Relaxed);
    assert_eq!(read(&cache, &first, 1), [1, 2, 1]);
    assert_eq!(SCAN_COUNT.load(Ordering::Relaxed) - before, 1);
}

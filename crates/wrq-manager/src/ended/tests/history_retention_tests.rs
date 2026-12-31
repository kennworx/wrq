use crate::store_tests::{level, run};
use crate::{Manager, RunEntry, RunKey, SqliteStore, Store};
use wrq_core::HostConfig;
use wrq_runner::{Counts, LevelRecord, Outcome};

/// A coordinator whose host config carries `history` as its `[history]` table.
fn open(root: &std::path::Path, history: &str) -> Manager<SqliteStore> {
    let config = HostConfig::parse(&format!("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[history]\n{history}")).unwrap();
    Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        config,
        1000,
    )
    .unwrap()
}

fn key(configuration: &str) -> RunKey {
    run("x", configuration, 1000).key
}

/// A run that ended at `ended`, ran for `running` and is complete or not.
fn timed(name: &str, configuration: &str, ended: u64, running: u64, complete: bool) -> RunEntry {
    let mut entry = run(name, configuration, ended);
    entry.running_ms = running;
    entry.complete = complete;
    if !complete {
        entry.outcome = Outcome::Timeout;
    }
    entry
}

/// A series of `levels` records whose counts do not compress away.
fn noisy(seed: u64, levels: u64) -> Vec<LevelRecord> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (1..=levels)
        .map(|depth| {
            let mut next = || {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x
            };
            LevelRecord {
                counts: Counts {
                    depth,
                    generated: next(),
                    distinct: next(),
                    queue: next(),
                },
                ..level(depth)
            }
        })
        .collect()
}

fn names(runs: &[RunEntry]) -> Vec<&str> {
    runs.iter().map(|entry| entry.run.as_str()).collect()
}

// r[verify storage.history-count]
#[test]
fn retention_keeps_the_last_n_runs_per_key() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path(), "keep_runs = 3");
    for (name, ended) in [("a", 100), ("b", 200), ("c", 300), ("d", 400), ("e", 500)] {
        let mut entry = run(name, "Spec.cfg", ended);
        entry.running_ms = 10 + ended / 100;
        coordinator.store.record_run(&entry, &[level(1)]).unwrap();
        coordinator.retain_history(&entry.key).unwrap();
    }
    for (name, ended) in [("f", 100), ("g", 200)] {
        let entry = run(name, "Other.cfg", ended);
        coordinator.store.record_run(&entry, &[]).unwrap();
        coordinator.retain_history(&entry.key).unwrap();
    }
    let runs = coordinator.store.runs(&key("Spec.cfg")).unwrap();
    assert_eq!(names(&runs), ["e", "d", "c"], "the newest three of five");
    assert_eq!(coordinator.store.run_series("a").unwrap(), None);
    assert!(coordinator.store.run_series("c").unwrap().is_some());
    let other = coordinator.store.runs(&key("Other.cfg")).unwrap();
    assert_eq!(names(&other), ["g", "f"], "another key is counted apart");
}

// r[verify storage.history-count]
#[test]
fn the_latest_complete_and_the_longest_run_are_always_kept() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path(), "keep_runs = 2");
    let all = [
        timed("longest", "Spec.cfg", 100, 9_000, true),
        timed("gone", "Spec.cfg", 200, 50, true),
        timed("latest-complete", "Spec.cfg", 300, 60, true),
        timed("gone-too", "Spec.cfg", 400, 70, false),
        timed("new", "Spec.cfg", 500, 80, false),
        timed("newest", "Spec.cfg", 600, 90, false),
    ];
    for entry in &all {
        coordinator.store.record_run(entry, &[level(1)]).unwrap();
    }
    coordinator.retain_history(&key("Spec.cfg")).unwrap();
    let runs = coordinator.store.runs(&key("Spec.cfg")).unwrap();
    assert_eq!(
        names(&runs),
        ["newest", "new", "latest-complete", "longest"],
        "the newest two, the latest complete run and the longest run"
    );
    assert!(coordinator.store.run_series("longest").unwrap().is_some());
}

#[test]
fn failed_trim_preserves_the_committed_ledger_and_retries_on_next_save() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut manager = open(dir.path(), "keep_runs = 1");
    let old = timed("old", "Spec.cfg", 100, 10, true);
    let new = timed("new", "Spec.cfg", 200, 20, true);
    for entry in [&old, &new] {
        manager.store.record_run(entry, &[level(1)]).unwrap();
    }
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_trim BEFORE DELETE ON run_history
         BEGIN SELECT RAISE(ABORT, 'trim refused'); END;",
    )
    .unwrap();
    manager.pending_history.push(old.key.clone());
    manager.save_now(200, "settlement").unwrap();
    assert!(manager.store.load().unwrap().is_some());
    assert_eq!(
        names(&manager.store.runs(&old.key).unwrap()),
        ["new", "old"]
    );
    db.execute_batch("DROP TRIGGER refuse_trim").unwrap();
    manager.save_now(300, "timer").unwrap();
    assert_eq!(names(&manager.store.runs(&old.key).unwrap()), ["new"]);
    assert_eq!(manager.store.run_series("old").unwrap(), None);
}

#[test]
fn a_resumed_attempt_keeps_acknowledged_samples_during_retention() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut manager = crate::fixtures::basic(dir.path()).unwrap();
    let job = manager.state.jobs.get_mut("job-1").unwrap();
    job.run.id = "job-1".into();
    job.attempt_number = 1;
    job.phase = wrq_runner::Phase::Running;
    let paused = timed("job-1", "Spec.cfg", 100, 10, false);
    let latest = timed("other", "Spec.cfg", 200, 20, true);
    manager.store.record_run(&paused, &[level(1)]).unwrap();
    manager.store.record_run(&latest, &[]).unwrap();
    manager
        .store
        .append_level("job-1", "job-1-1", 1, &level(2), 10)
        .unwrap();
    let ack = manager.store.acknowledged("job-1-1").unwrap();
    manager.retain_history_within(&paused.key, 1, 0).unwrap();
    assert_eq!(manager.store.run_series("job-1").unwrap(), None);
    manager
        .store
        .append_level("job-1", "job-1-1", ack + 1, &level(3), 10)
        .unwrap();
    assert_eq!(
        manager.store.levels("job-1-1").unwrap(),
        [(1, level(2)), (2, level(3))]
    );
    manager.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Ended;
    manager.retain_history_within(&paused.key, 1, 0).unwrap();
    assert_eq!(manager.store.acknowledged("job-1-1").unwrap(), 0);
}

// r[verify storage.history-space]
#[test]
fn series_are_evicted_before_entries() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path(), "keep_runs = 100");
    let key = key("Spec.cfg");
    for (name, ended) in [("a", 100), ("b", 200), ("c", 300), ("d", 400)] {
        let entry = timed(name, "Spec.cfg", ended, 10, true);
        coordinator
            .store
            .record_run(&entry, &noisy(ended, 30))
            .unwrap();
    }
    let stored = coordinator.store.stored_runs().unwrap();
    let total: u64 = stored
        .iter()
        .map(|run| run.entry_bytes + run.series_bytes.unwrap_or(0))
        .sum();
    let series_of = |name: &str| {
        stored
            .iter()
            .find(|run| run.entry.run == name)
            .and_then(|run| run.series_bytes)
            .unwrap()
    };
    let entries: u64 = stored.iter().map(|run| run.entry_bytes).sum();

    // One byte over: the oldest series goes, every entry stays.
    coordinator
        .retain_history_within(&key, 100, total - 1)
        .unwrap();
    assert_eq!(coordinator.store.run_series("a").unwrap(), None);
    assert!(coordinator.store.run_series("b").unwrap().is_some());
    assert_eq!(coordinator.store.runs(&key).unwrap().len(), 4);

    // Room for the entries and the newest series (the latest complete run, never dropped) only.
    let cap = entries + series_of("d");
    coordinator.retain_history_within(&key, 100, cap).unwrap();
    for name in ["a", "b", "c"] {
        assert_eq!(coordinator.store.run_series(name).unwrap(), None, "{name}");
    }
    assert!(coordinator.store.run_series("d").unwrap().is_some());
    assert_eq!(
        coordinator.store.runs(&key).unwrap().len(),
        4,
        "no entry is evicted while dropping series is enough"
    );

    // Room for less than the entries: the oldest entries go, the protected run stays.
    let kept = coordinator.store.stored_runs().unwrap();
    let largest = kept.iter().map(|run| run.entry_bytes).max().unwrap();
    coordinator
        .retain_history_within(&key, 100, series_of("d") + 2 * largest)
        .unwrap();
    let runs = coordinator.store.runs(&key).unwrap();
    assert_eq!(
        names(&runs),
        ["d", "c"],
        "entries go last, oldest first; the latest complete run stays"
    );
}

#[test]
fn history_disk_use_is_bounded_and_reported() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path(), "keep_runs = 100\nmax_disk = \"1MiB\"");
    let cap = 1 << 20;
    let older = timed("older", "Spec.cfg", 1000, 10, true);
    let newer = timed("newer", "Spec.cfg", 1001, 11, true);
    let mut other = timed("other", "Other.cfg", 1002, 12, true);
    let series = [level(1)];
    for entry in [&older, &newer, &other] {
        coordinator.store.record_run(entry, &series).unwrap();
    }
    let before = coordinator.history_disk().unwrap();
    assert_eq!(before.cap_bytes, cap);
    assert_eq!((before.runs, before.series), (3, 3));

    // Cross the global cap by one byte on another key. Only Spec.cfg's older series
    // has to go. Pad the entry rather than encoding thousands of level records.
    other
        .source
        .worktree
        .push_str(&"x".repeat(usize::try_from(cap - before.used_bytes + 1).unwrap()));
    coordinator.store.record_run(&other, &series).unwrap();
    assert_eq!(coordinator.history_disk().unwrap().used_bytes, cap + 1);
    coordinator.retain_history(&other.key).unwrap();

    let disk = coordinator.history_disk().unwrap();
    assert!(disk.used_bytes <= cap, "history exceeds its cap: {disk:?}");
    assert_eq!((disk.runs, disk.series), (3, 2));
    assert_eq!(
        names(&coordinator.store.runs(&older.key).unwrap()),
        ["newer", "older"]
    );
    assert_eq!(
        names(&coordinator.store.runs(&other.key).unwrap()),
        ["other"]
    );
    assert!(coordinator.store.run_series("older").unwrap().is_none());
    assert!(coordinator.store.run_series("newer").unwrap().is_some());
    assert!(coordinator.store.run_series("other").unwrap().is_some());
    let stored = coordinator.store.history_use().unwrap();
    assert_eq!(
        (stored.runs, stored.series, stored.bytes),
        (disk.runs, disk.series, disk.used_bytes)
    );
}

use crate::{series::Series, Counts};
use std::time::Duration;

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

#[tokio::test(start_paused = true)]
async fn series_records_virtual_utc_and_saturates_numeric_milliseconds() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series");
    let mut series = Series::open(&path, 10).unwrap();
    let before = crate::clock::now_unix();
    tokio::time::advance(Duration::from_secs(2)).await;
    series
        .heartbeat(Duration::MAX, Duration::from_secs(10))
        .unwrap();
    let row = &read_records(&path)[0];
    assert_eq!(
        row.wall_ms,
        before.saturating_add(Duration::from_secs(2)).as_millis()
    );
    assert_eq!(row.running_ms, u64::MAX);
    assert_eq!(row.resolution_ms, 10_000);
    assert!(!row.coarse);
}

#[test]
fn series_writes_only_the_fact_spool() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    let mut series = Series::open(&path, 10).unwrap();
    series.heartbeat(ms(10_000), ms(10_000)).unwrap();
    assert_eq!(
        crate::series::read_facts(&path.with_extension("facts.jsonl"))
            .unwrap()
            .len(),
        1
    );
    assert!(!path.exists());
    assert!(!path.with_extension("snapshot.sqlite").exists());
}

#[test]
fn sequenced_facts_ignore_a_partial_line_and_reject_corrupt_complete_lines() {
    use std::{fs, io::Write};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    let spool = path.with_extension("facts.jsonl");
    assert_eq!(crate::series::read_facts(&spool).unwrap(), Vec::new());
    let mut series = Series::open(&path, 10).unwrap();
    series.heartbeat(ms(10_000), ms(60_000)).unwrap();
    series.heartbeat(ms(20_000), ms(60_000)).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&spool)
        .unwrap()
        .write_all(b"{\"kind\":")
        .unwrap();
    let facts = crate::series::read_facts(&spool).unwrap();
    assert_eq!(facts.len(), 2);
    assert!(
        matches!(&facts[1], crate::RunnerFact::Level { sequence: 2, record } if record.kind == "heartbeat" && record.resolution_ms == 60_000)
    );
    fs::write(&spool, "invalid\n").unwrap();
    crate::series::read_facts(&spool).unwrap_err();
    crate::series::read_facts(root.path()).unwrap_err();
    crate::series::read_facts(&spool.join("child")).unwrap_err();
}

#[test]
fn append_after_a_torn_tail_keeps_the_spool_readable() {
    use std::{fs, io::Write};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series");
    let spool = path.with_extension("facts.jsonl");
    let mut series = Series::open(&path, 10).unwrap();
    series.heartbeat(ms(10_000), ms(10_000)).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&spool)
        .unwrap()
        .write_all(b"{\"Level\":{\"seq")
        .unwrap();
    // The supervisor restarts after being killed mid-write.
    let mut again = Series::open(&path, 10).unwrap();
    again.heartbeat(ms(20_000), ms(10_000)).unwrap();
    let facts = crate::series::read_facts(&spool).unwrap();
    assert_eq!(facts.len(), 2);
    assert!(matches!(
        &facts[1],
        crate::RunnerFact::Level { sequence: 2, .. }
    ));
}

#[test]
fn spool_retains_sequenced_levels() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    let mut series = Series::open(&path, 2).unwrap();
    for depth in 1..=3 {
        series
            .level(
                Counts {
                    depth,
                    distinct: depth * 10,
                    generated: depth * 20,
                    queue: depth,
                },
                ms(depth * 100),
                ms(60_000),
            )
            .unwrap();
    }
    let rows = read_records(&path);
    assert_eq!(rows.len(), 3);
    assert_eq!(
        (rows[2].from_depth, rows[2].to_depth, rows[2].size),
        (3, 3, 10)
    );
}

#[test]
fn heartbeat_and_resume_keep_the_previous_level_baseline() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    let mut series = Series::open(&path, 100).unwrap();
    series
        .level(
            Counts {
                depth: 2,
                distinct: 10,
                generated: 15,
                queue: 5,
            },
            ms(100),
            ms(10_000),
        )
        .unwrap();
    series
        .level(
            Counts {
                depth: 2,
                distinct: 13,
                generated: 18,
                queue: 6,
            },
            ms(150),
            ms(10_000),
        )
        .unwrap();
    series.heartbeat(ms(200), ms(10_000)).unwrap();
    drop(series);
    let mut series = Series::open(&path, 100).unwrap();
    series.resume(ms(300), ms(10_000)).unwrap();
    series
        .level(
            Counts {
                depth: 4,
                distinct: 16,
                generated: 25,
                queue: 7,
            },
            ms(400),
            ms(10_000),
        )
        .unwrap();
    let rows = read_records(&path);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1].kind, "heartbeat");
    assert_eq!(rows[1].counts.distinct, 13);
    assert_eq!(rows[2].kind, "resume");
    assert_eq!(
        (rows[3].from_depth, rows[3].to_depth, rows[3].size),
        (3, 4, 6)
    );
}

#[test]
fn resource_samples_read_memory_and_bounded_disk() {
    use std::fs;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let cgroup = root.path().join("cgroup");
    let state = root.path().join("state");
    fs::create_dir_all(&cgroup).unwrap();
    fs::create_dir_all(state.join("scratch")).unwrap();
    fs::create_dir_all(state.join("recover")).unwrap();
    fs::write(cgroup.join("memory.current"), "1234\n").unwrap();
    fs::write(cgroup.join("memory.peak"), "2345\n").unwrap();
    fs::write(state.join("scratch/data"), [0; 10]).unwrap();
    fs::write(state.join("recover/data"), [0; 20]).unwrap();
    fs::write(state.join("recover/.wrq-series-facts"), [0; 100]).unwrap();
    let sample =
        crate::series::resources(&cgroup, &state, &state.join("scratch"), std::process::id());
    assert_eq!(sample.memory_current, Some(1234));
    assert_eq!(sample.memory_peak, Some(2345));
    assert!(sample.engine_rss.unwrap() > 0);
    assert_eq!(sample.disk_bytes, 30);
    assert!(!sample.disk_incomplete);
}

#[test]
fn resource_walk_reports_missing_memory_and_symlinks() {
    use std::{fs, os::unix::fs::symlink};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("scratch")).unwrap();
    symlink("missing", state.join("scratch/link")).unwrap();
    let sample = crate::series::resources(root.path(), &state, &state.join("scratch"), 0);
    assert_eq!(sample.memory_current, None);
    assert_eq!(sample.memory_peak, None);
    assert_eq!(sample.engine_rss, None);
    assert!(sample.disk_incomplete);
}

#[test]
fn spool_keeps_resume_count() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut series = Series::open(&root.path().join("series"), 2).unwrap();
    series
        .level(
            Counts {
                depth: 1,
                distinct: 1,
                generated: 1,
                queue: 1,
            },
            ms(1),
            ms(10_000),
        )
        .unwrap();
    series.resume(ms(2), ms(10_000)).unwrap();
    series.heartbeat(ms(3), ms(10_000)).unwrap();
    series
        .level(
            Counts {
                depth: 2,
                distinct: 2,
                generated: 2,
                queue: 1,
            },
            ms(4),
            ms(10_000),
        )
        .unwrap();
    let rows = read_records(&root.path().join("series"));
    assert_eq!(rows.iter().map(|row| row.resumes).sum::<u64>(), 1);
}

#[test]
fn tlx_accounted_memory_uses_the_reported_unit() {
    assert_eq!(
        crate::series::accounted("  accounted at search end              1.5 MiB (12.0%)"),
        Some(1_572_864)
    );
    assert_eq!(
        crate::series::accounted("  accounted at search end              2.0 KiB"),
        Some(2048)
    );
    assert_eq!(
        crate::series::accounted("  peak RSS                              1.0 MiB"),
        None
    );
    assert_eq!(
        crate::series::accounted("accounted at search end 1.0 GiB"),
        None
    );
    assert_eq!(
        crate::series::accounted("accounted at search end invalid KiB"),
        None
    );
    assert_eq!(crate::series::accounted("accounted at search end"), None);
}

#[test]
fn heartbeat_before_first_progress_marks_counters_unknown() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut series = Series::open(&root.path().join("series"), 10).unwrap();
    series.heartbeat(ms(10_000), ms(10_000)).unwrap();
    let rows = read_records(&root.path().join("series"));
    assert!(!rows[0].counts_known);
    series
        .level(
            Counts {
                depth: 1,
                distinct: 1,
                generated: 1,
                queue: 1,
            },
            ms(11_000),
            ms(10_000),
        )
        .unwrap();
    assert!(read_records(&root.path().join("series"))[1].counts_known);
}

#[test]
fn coordinator_series_seeds_the_level_baseline() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut original = Series::open(&root.path().join("original"), 2).unwrap();
    original
        .level(
            Counts {
                depth: 4,
                distinct: 10,
                generated: 15,
                queue: 5,
            },
            ms(100),
            ms(10_000),
        )
        .unwrap();
    original.heartbeat(ms(200), ms(10_000)).unwrap();
    original.heartbeat(ms(300), ms(10_000)).unwrap();
    let rows = read_records(&root.path().join("original"));
    let mut resumed = Series::open(&root.path().join("resumed"), 3).unwrap();
    resumed.seed(&rows);
    resumed.resume(ms(400), ms(10_000)).unwrap();
    resumed
        .level(
            Counts {
                depth: 7,
                distinct: 16,
                generated: 25,
                queue: 7,
            },
            ms(500),
            ms(10_000),
        )
        .unwrap();
    let rows = read_records(&root.path().join("resumed"));
    let last = rows.last().unwrap();
    assert!(last.counts_known);
    assert_eq!((last.from_depth, last.to_depth, last.size), (5, 7, 6));
}

#[test]
fn seed_does_not_move_back_the_baseline_of_a_spool_that_has_facts() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series");
    let counts = |depth: u64| Counts {
        depth,
        distinct: depth * 10,
        generated: depth * 20,
        queue: depth,
    };
    let mut earlier = Series::open(&root.path().join("earlier"), 10).unwrap();
    earlier.level(counts(1), ms(100), ms(10_000)).unwrap();
    let prior = read_records(&root.path().join("earlier"));
    let mut first = Series::open(&path, 10).unwrap();
    first.seed(&prior);
    first.level(counts(5), ms(200), ms(10_000)).unwrap();
    // The supervisor restarts inside the same attempt: the prior series must not win.
    let mut again = Series::open(&path, 10).unwrap();
    again.seed(&prior);
    again.level(counts(5), ms(300), ms(10_000)).unwrap();
    again.level(counts(6), ms(400), ms(10_000)).unwrap();
    let rows = read_records(&path);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[1].from_depth, rows[1].to_depth, rows[1].size),
        (6, 6, 10)
    );
}

#[test]
fn empty_seed_is_a_noop() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    let mut series = Series::open(&path, 10).unwrap();
    series.seed(&[]);
    assert_eq!(read_records(&path), []);
    assert!(!path.exists());
}

fn read_records(path: &std::path::Path) -> Vec<crate::series::Record> {
    crate::series::read_facts(&path.with_extension("facts.jsonl"))
        .unwrap()
        .into_iter()
        .map(|fact| match fact {
            crate::RunnerFact::Level { record, .. } => record,
        })
        .collect()
}

#[test]
fn resource_walk_reports_an_invalid_state_path() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("not-a-directory");
    std::fs::write(&state, "x").unwrap();
    let sample = crate::series::resources(root.path(), &state, &state.join("scratch"), 0);
    assert!(sample.disk_incomplete);
}

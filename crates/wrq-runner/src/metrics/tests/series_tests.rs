use crate::{series::Series, Counts};
use std::time::Duration;

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

#[tokio::test(start_paused = true)]
async fn series_records_virtual_utc_and_saturates_numeric_milliseconds() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    let mut series = Series::open(&path).unwrap();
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
fn series_stores_nullable_measurements_and_full_width_counts() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    let mut series = Series::open(&path).unwrap();
    let resources = crate::LevelResources {
        memory_current: Some(0),
        memory_peak: Some(u64::MAX),
        engine_rss: None,
        engine_accounted: Some(15),
        disk_bytes: 4096,
        disk_incomplete: true,
    };
    let counts = Counts {
        depth: 9,
        generated: u64::MAX,
        distinct: 42,
        queue: 17,
    };
    series.set_resources(resources.clone());
    series.level(counts, ms(100), ms(60_000)).unwrap();
    let db = crate::snapshot_db::open(&path).unwrap();
    let sample: (i64, i64, Option<i64>, bool) = db
        .query_row(
            "SELECT distinct_states, memory_current, engine_rss, disk_incomplete
             FROM levels WHERE sequence = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(sample, (42, 0, None, true));
    let row = &read_records(&path)[0];
    assert_eq!(row.counts, counts);
    assert_eq!(row.level_baseline, counts);
    assert_eq!(row.resources, resources);
}

#[test]
fn series_rejects_broken_sequences_and_corrupt_snapshots_on_read_and_restart() {
    use crate::series::read_facts;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    assert_eq!(read_facts(&path).unwrap(), Vec::new());
    let mut series = Series::open(&path).unwrap();
    series.heartbeat(ms(10_000), ms(60_000)).unwrap();
    series.heartbeat(ms(20_000), ms(60_000)).unwrap();
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM levels WHERE sequence = 1", [])
        .unwrap();
    read_facts(&path).unwrap_err();
    assert!(Series::open(&path).is_err());
    series.heartbeat(ms(30_000), ms(60_000)).unwrap_err();
    std::fs::write(&path, b"not a database").unwrap();
    read_facts(&path).unwrap_err();
    assert!(Series::open(&path).is_err());
    read_facts(root.path()).unwrap_err();
    read_facts(&path.join("child")).unwrap_err();
}

#[test]
fn live_copy_keeps_the_committed_prefix_while_a_restart_continues_the_series() {
    use std::fs::File;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    let copy = root.path().join("copy.sqlite");
    let mut series = Series::open(&path).unwrap();
    series.heartbeat(ms(10_000), ms(60_000)).unwrap();
    let mut source = File::open(&path).unwrap();
    series.heartbeat(ms(20_000), ms(60_000)).unwrap();
    drop(series);
    let mut again = Series::open(&path).unwrap();
    again.resume(ms(30_000), ms(60_000)).unwrap();
    std::io::copy(&mut source, &mut File::create(&copy).unwrap()).unwrap();
    let prefix = crate::series::read_facts(&copy).unwrap();
    let facts = crate::series::read_facts(&path).unwrap();
    assert_eq!(prefix, facts[..1]);
    assert!(matches!(
        &facts[2],
        crate::RunnerFact::Level { sequence: 3, record } if record.kind == "resume"
    ));
}

#[test]
fn spool_retains_sequenced_levels() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    let mut series = Series::open(&path).unwrap();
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
    let mut series = Series::open(&path).unwrap();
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
    let mut series = Series::open(&path).unwrap();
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
    let mut series = Series::open(&root.path().join("series.sqlite")).unwrap();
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
    let rows = read_records(&root.path().join("series.sqlite"));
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
    let mut series = Series::open(&root.path().join("series.sqlite")).unwrap();
    series.heartbeat(ms(10_000), ms(10_000)).unwrap();
    let rows = read_records(&root.path().join("series.sqlite"));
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
    assert!(read_records(&root.path().join("series.sqlite"))[1].counts_known);
}

#[test]
fn coordinator_series_seeds_the_level_baseline() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut original = Series::open(&root.path().join("original.sqlite")).unwrap();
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
    let rows = read_records(&root.path().join("original.sqlite"));
    let mut resumed = Series::open(&root.path().join("resumed.sqlite")).unwrap();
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
    let rows = read_records(&root.path().join("resumed.sqlite"));
    let last = rows.last().unwrap();
    assert!(last.counts_known);
    assert_eq!((last.from_depth, last.to_depth, last.size), (5, 7, 6));
}

#[test]
fn seed_does_not_move_back_the_baseline_of_a_spool_that_has_facts() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series.sqlite");
    let counts = |depth: u64| Counts {
        depth,
        distinct: depth * 10,
        generated: depth * 20,
        queue: depth,
    };
    let mut earlier = Series::open(&root.path().join("earlier.sqlite")).unwrap();
    earlier.level(counts(1), ms(100), ms(10_000)).unwrap();
    let prior = read_records(&root.path().join("earlier.sqlite"));
    let mut first = Series::open(&path).unwrap();
    first.seed(&prior);
    first.level(counts(5), ms(200), ms(10_000)).unwrap();
    // The supervisor restarts inside the same attempt: the prior series must not win.
    let mut again = Series::open(&path).unwrap();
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
    let mut series = Series::open(&path).unwrap();
    series.seed(&[]);
    assert_eq!(read_records(&path), []);
    assert!(!path.exists());
}

fn read_records(path: &std::path::Path) -> Vec<crate::series::Record> {
    crate::series::read_facts(path)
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

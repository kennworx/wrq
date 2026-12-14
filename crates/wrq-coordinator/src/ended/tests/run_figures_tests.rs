use crate::run_figures::{aggregate, figures, last_summary, AttemptWindow, FiguresKey};
use crate::sample_store::{ContainerId, Sample};
use crate::sample_store::{SampleStore, SqliteSampleStore};

fn sample(container: &str, ts_ms: i64, cpu_usage: f64, memory_usage: u64) -> Sample {
    Sample {
        container: ContainerId {
            container_id: container.into(),
            job_id: "job".into(),
        },
        ts_ms,
        cpu_usage,
        memory_usage,
        job_name: None,
        source_project: None,
        kind: None,
        host: None,
        pool: None,
        service: None,
        cpu_throttled_usec: None,
        cpu_pressure_usec: None,
        host_cpu_pressure: Vec::new(),
        memory_peak: None,
        final_cpu_usec: None,
        final_sample: false,
        interval_ms: None,
        reading_count: None,
        cpu_max: None,
        memory_max: None,
    }
}

#[test]
fn contention_counts_pool_or_container_stall_without_counting_overlaps_twice() {
    let history = wrq_core::AdmitByHistory::default();
    let first = |id| Sample {
        cpu_pressure_usec: Some(1_000_000),
        ..sample(id, 10_000, 1.0, 10)
    };
    let later = |id| Sample {
        cpu_pressure_usec: Some(2_100_000),
        ..sample(id, 20_000, 1.0, 10)
    };
    let samples = [
        later("main"),
        first("main"),
        first("sidecar"),
        later("sidecar"),
    ];
    let share = |samples: &[Sample], pool| {
        crate::run_figures::contended_share(samples, pool, 0, 20_000, &history)
    };
    assert_eq!(share(&samples, vec![(0, 20_000, false)]), Some(0.5));
    assert_eq!(share(&samples, vec![(10_000, 20_000, true)]), Some(0.5));
    assert_eq!(share(&samples, vec![(-5_000, 15_000, true)]), Some(1.0));
    assert_eq!(share(&[], vec![(21_000, 22_000, true)]), None);
    let reset = Sample {
        cpu_pressure_usec: Some(1),
        ..later("main")
    };
    assert_eq!(share(&[first("main"), reset], Vec::new()), None);
}

#[test]
fn container_pressure_covers_the_interval_between_counter_observations() {
    let mut first = sample("main", 10_000, 1.0, 10);
    first.interval_ms = Some(10_000);
    first.cpu_pressure_usec = Some(1_000_000);
    let later = Sample {
        ts_ms: 30_000,
        cpu_pressure_usec: Some(5_000_000),
        ..first.clone()
    };
    assert_eq!(
        crate::run_figures::contended_share(
            &[first, later],
            Vec::new(),
            0,
            40_000,
            &wrq_core::AdmitByHistory::default()
        ),
        Some(0.5)
    );
}

#[test]
fn staggered_container_intervals_are_integrated_once() {
    let mut samples = vec![
        sample("a", 10_000, 1.0, 10),
        sample("a", 20_000, 1.0, 10),
        sample("b", 15_000, 1.0, 10),
        sample("b", 25_000, 1.0, 10),
    ];
    for sample in &mut samples {
        sample.interval_ms = Some(10_000);
    }
    assert!((figures(&samples).unwrap().cpu_mean - 1.6).abs() < 1e-9);
}

#[test]
fn mixed_intervals_weight_figures_and_preserve_burst_peak() {
    let mut short = sample("c", 5000, 1.0, 10);
    short.interval_ms = Some(5000);
    let mut long = sample("c", 15000, 3.0, 30);
    long.interval_ms = Some(10000);
    long.cpu_max = Some(8.0);
    long.memory_max = Some(80);
    let samples = [short, long];
    let result = figures(&samples).unwrap();
    assert!((result.cpu_mean - 7.0 / 3.0).abs() < 1e-9);
    assert_eq!(result.cpu_peak, 8.0);
    assert_eq!(result.memory_peak, 80);
    assert_eq!(crate::run_figures::live_cpu_peak(&samples, 0), Some(8.0));
}

#[test]
fn aggregate_reports_a_pruned_beginning_as_partial() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let store = SqliteSampleStore::open(&dir.path().join("samples.sqlite")).unwrap();
    store.write(&sample("main", 1_000, 1.0, 100)).unwrap();
    store.write(&sample("main", 61_000, 2.0, 200)).unwrap();
    store.retain(120_000, 60_000, 600_000).unwrap();
    let result = aggregate(
        &store,
        &[AttemptWindow {
            job: "job".into(),
            attempt: 0,
            attempt_start: 0,
            from: 0,
            to: 70_000,
        }],
    )
    .unwrap();
    assert_eq!(result.partial, vec![("job".into(), 0)]);
    assert_eq!(result.figures.unwrap().cpu_mean, 2.0);
}

#[test]
fn aggregate_reads_attempt_ranges_and_reports_missing() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let store = SqliteSampleStore::open(&dir.path().join("samples.sqlite")).unwrap();
    store.write(&sample("main", 1000, 1.0, 100)).unwrap();
    store.write(&sample("db", 1000, 2.0, 50)).unwrap();
    store.write(&sample("main", 6000, 5.0, 200)).unwrap();
    let windows = [
        AttemptWindow {
            job: "job".into(),
            attempt: 1,
            attempt_start: 0,
            from: 1000,
            to: 6000,
        },
        AttemptWindow {
            job: "missing".into(),
            attempt: 2,
            attempt_start: 0,
            from: 0,
            to: 9000,
        },
    ];
    let result = aggregate(&store, &windows).unwrap();
    let figures = result.figures.unwrap();
    assert_eq!(figures.cpu_mean, 4.0);
    assert_eq!(figures.cpu_median, 4.0);
    assert!((figures.cpu_p90 - 4.8).abs() < 1e-9);
    assert_eq!(figures.cpu_peak, 5.0);
    assert_eq!(figures.memory_mean, 175.0);
    assert_eq!(figures.memory_median, 175.0);
    assert_eq!(figures.memory_p90, 195.0);
    assert_eq!(figures.memory_peak, 200.0);
    assert_eq!(result.missing, vec![("missing".into(), 2)]);
    assert!(aggregate(&store, &windows[1..]).unwrap().figures.is_none());
    let key = FiguresKey::Container {
        project: "p".into(),
        job: "j".into(),
    };
    assert!(last_summary(&store, &key, 10).unwrap().is_none());
    let run = figures_for_test();
    store
        .save_figures("job", 1, Some(&key), "passed", 1, &run)
        .unwrap();
    let summary = last_summary(&store, &key, 10).unwrap().unwrap();
    assert_eq!(summary.cpu_p90_median, run.cpu_p90);
    assert_eq!(summary.memory_peak_max, run.memory_peak);
    let mut other = run.clone();
    other.cpu_p90 = 8.0;
    other.memory_peak = 500;
    store
        .save_figures("second", 1, Some(&key), "failed", 2, &other)
        .unwrap();
    assert_eq!(
        last_summary(&store, &key, 2)
            .unwrap()
            .unwrap()
            .cpu_p90_median,
        5.0
    );
    assert_eq!(
        last_summary(&store, &key, 2)
            .unwrap()
            .unwrap()
            .memory_peak_max,
        500
    );
    assert_eq!(
        last_summary(&store, &key, 1)
            .unwrap()
            .unwrap()
            .cpu_p90_median,
        8.0
    );
    let later = AttemptWindow {
        job: "job".into(),
        attempt: 1,
        attempt_start: 0,
        from: 6000,
        to: 6000,
    };
    let selected = aggregate(&store, &[later]).unwrap().figures.unwrap();
    assert_eq!(selected.cpu_mean, 5.0);
    assert_eq!(selected.memory_mean, 200.0);
}

#[test]
fn range_lookback_respects_final_attempt_start_and_empty_range() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let store = SqliteSampleStore::open(&dir.path().join("samples.sqlite")).unwrap();
    let mut ended = sample("ended", 3000, 3.0, 300);
    ended.final_sample = true;
    store.write(&ended).unwrap();
    store
        .write(&sample("old-attempt", 1000, 10.0, 1000))
        .unwrap();
    store.write(&sample("current", 6000, 1.0, 100)).unwrap();
    let window = AttemptWindow {
        job: "job".into(),
        attempt: 2,
        attempt_start: 2000,
        from: 6000,
        to: 6000,
    };
    let result = aggregate(&store, &[window]).unwrap();
    let figures = result.figures.unwrap();
    assert_eq!(figures.cpu_mean, 1.0);
    assert_eq!(figures.memory_mean, 100.0);
    let empty = AttemptWindow {
        job: "job".into(),
        attempt: 2,
        attempt_start: 2000,
        from: 7000,
        to: 8000,
    };
    let result = aggregate(&store, &[empty]).unwrap();
    assert!(result.figures.is_none());
    assert_eq!(result.missing, vec![("job".into(), 2)]);
}

fn figures_for_test() -> crate::run_figures::RunFigures {
    figures(&[sample("main", 1, 2.0, 100)]).unwrap()
}

#[test]
fn empty_and_one_container() {
    assert!(figures(&[]).is_none());
    let value = figures(&[sample("main", 1000, 2.0, 100)]).unwrap();
    assert_eq!(
        (
            value.cpu_mean,
            value.cpu_median,
            value.cpu_p90,
            value.cpu_peak,
            value.memory_peak
        ),
        (2.0, 2.0, 2.0, 2.0, 100)
    );
}

#[test]
fn bursty_series_has_mean_1_7_and_peak_8() {
    let samples: Vec<_> = (0..10)
        .map(|i| sample("main", i * 5000, if i == 9 { 8.0 } else { 1.0 }, 100))
        .collect();
    let value = figures(&samples).unwrap();
    assert_eq!(value.cpu_mean, 1.7);
    assert_eq!(value.cpu_median, 1.0);
    assert!((value.cpu_p90 - 1.7).abs() < 1e-9);
    assert_eq!(value.cpu_peak, 8.0);
}

#[test]
fn overlapping_sidecar_intervals_contribute_only_while_covered() {
    let samples = vec![
        sample("main", 0, 1.0, 100),
        sample("db", 1000, 0.7, 20),
        sample("main", 5000, 8.0, 200),
        sample("main", 12000, 1.0, 100),
    ];
    let value = figures(&samples).unwrap();
    assert_eq!(value.cpu_peak, 8.7);
    assert!((value.cpu_mean - 53.5 / 15.0).abs() < 1e-9);
}

#[test]
fn duplicate_final_sample_does_not_double_count_sidecar_interval() {
    let regular = sample("db", 5000, 0.7, 20);
    let mut final_sample = regular.clone();
    final_sample.final_sample = true;
    let samples = vec![
        sample("db", 0, 0.7, 20),
        regular,
        final_sample,
        sample("main", 6000, 8.0, 100),
    ];
    let value = figures(&samples).unwrap();
    assert_eq!(value.cpu_peak, 8.7);
    assert!((value.cpu_mean - 47.0 / 11.0).abs() < 1e-9);
}

#[test]
fn throttled_time_adds_the_largest_counter_per_container() {
    let mut main = sample("main", 0, 1.0, 100);
    main.cpu_throttled_usec = Some(20);
    let mut later = sample("main", 5000, 1.0, 100);
    later.cpu_throttled_usec = Some(30);
    let mut sidecar = sample("db", 5000, 1.0, 10);
    sidecar.cpu_throttled_usec = Some(7);
    let value = figures(&[main, later, sidecar]).unwrap();
    assert_eq!(value.throttled_usec, 37);
    assert_eq!(value.frozen_usec, 0);
}

#[test]
fn cgroup_memory_peak_is_preferred_to_sampled_memory() {
    let mut first = sample("main", 0, 1.0, 100);
    first.memory_peak = Some(900);
    let mut second = sample("main", 5000, 1.0, 200);
    second.memory_peak = Some(950);
    assert_eq!(figures(&[first, second]).unwrap().memory_peak, 950);
}

#[test]
fn memory_peak_sums_the_containers_that_can_be_resident_together() {
    // Two containers at 10 and 20 MiB cgroup peaks: the job may hold 30 MiB at once.
    let mut main = sample("main", 0, 1.0, 5);
    main.memory_peak = Some(10);
    let mut sidecar = sample("db", 0, 1.0, 5);
    sidecar.memory_peak = Some(20);
    assert_eq!(figures(&[main, sidecar]).unwrap().memory_peak, 30);
    // A container without a cgroup peak counts its largest sampled use beside one with it.
    let mut main = sample("main", 0, 1.0, 5);
    main.memory_peak = Some(10);
    let later = sample("main", 5000, 1.0, 7);
    let plain = sample("db", 0, 1.0, 8);
    let plain_later = sample("db", 5000, 1.0, 6);
    assert_eq!(
        figures(&[main, later, plain, plain_later])
            .unwrap()
            .memory_peak,
        18
    );
}

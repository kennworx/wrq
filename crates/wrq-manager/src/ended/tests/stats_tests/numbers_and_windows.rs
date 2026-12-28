#[test]
fn percentiles_interpolate_between_ranks() {
    let values = [1.0, 2.0, 3.0, 4.0];
    assert!((percentile(&values, 50) - 2.5).abs() < 1e-9);
    assert!((percentile(&values, 95) - 3.85).abs() < 1e-9);
    assert!((percentile(&values, 100) - 4.0).abs() < 1e-9);
    assert!((percentile(&values, 0) - 1.0).abs() < 1e-9);
    assert!((percentile(&[7.0], 95) - 7.0).abs() < 1e-9);
    assert!(percentile(&[], 50).abs() < 1e-9);
    // Five runs: the median is the middle one, the 95th percentile sits between the last two.
    assert!((percentile(&[1.0, 2.0, 3.0, 4.0, 5.0], 50) - 3.0).abs() < 1e-9);
    assert!((percentile(&[1.0, 2.0, 3.0, 4.0, 5.0], 95) - 4.8).abs() < 1e-9);
}

#[test]
fn memory_numbers_are_declared_against_the_peaks_and_the_waste_is_gib_hours() {
    let runs = [
        run("gate", "passed", 8.0, 1.0, 1800.0),
        run("gate", "passed", 8.0, 1.3, 3600.0),
        run("gate", "failed", 8.0, 1.2, 5400.0),
    ];
    let row = numbers(&runs.iter().collect::<Vec<_>>());
    assert_eq!(row.runs, 3);
    assert_eq!(row.outcomes["passed"], 2);
    assert_eq!(row.outcomes["failed"], 1);
    assert!((row.declared_gib.unwrap() - 8.0).abs() < 1e-9);
    assert!((row.peak_max_gib.unwrap() - 1.3).abs() < 1e-9);
    assert!((row.peak_median_gib.unwrap() - 1.2).abs() < 1e-9);
    assert!((row.peak_p95_gib.unwrap() - 1.29).abs() < 1e-9);
    assert!((row.ratio.unwrap() - 8.0 / 1.3).abs() < 1e-9);
    assert!((row.cpus - 2.0).abs() < 1e-9);
    assert!((row.peak_cpus_max - 1.5).abs() < 1e-9);
    let running = row.running_s;
    assert!((running.median - 3600.0).abs() < 1e-9);
    assert!((running.max - 5400.0).abs() < 1e-9);
    // (8 - 1.3) GiB held for the median hour.
    assert!((row.waste_gib_h - 6.7).abs() < 1e-9);
}

#[test]
fn a_peak_of_zero_has_no_ratio_and_a_peak_over_the_declaration_wastes_nothing() {
    let none = numbers(&[&run("a", "passed", 4.0, 0.0, 10.0)]);
    assert_eq!(none.ratio, None);
    let over = numbers(&[&run("a", "oom", 1.0, 1.5, 3600.0)]);
    assert!(over.waste_gib_h.abs() < 1e-9);
}

#[test]
fn waits_are_counted_only_for_runs_that_have_one() {
    let mut first = run("a", "passed", 1.0, 0.5, 1.0);
    first.wait_s = Some(10.0);
    let mut resumed = run("a", "paused", 1.0, 0.5, 1.0);
    resumed.wait_s = None;
    let mut last = run("a", "passed", 1.0, 0.5, 1.0);
    last.wait_s = Some(30.0);
    let row = numbers(&[&first, &resumed, &last]);
    let wait = row.wait_s.unwrap();
    assert!((wait.median - 20.0).abs() < 1e-9);
    assert!((wait.max - 30.0).abs() < 1e-9);
    assert_eq!(numbers(&[&resumed]).wait_s, None);
}

#[test]
fn published_stats_match_mixed_jobs_across_reload_and_time() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let base = coordinator.state.jobs["job-1"].clone();
    for (id, phase, held, frozen) in [
        ("running", wrq_runner::Phase::Running, false, false),
        ("waiting", wrq_runner::Phase::Queued, false, false),
        ("held", wrq_runner::Phase::Queued, true, false),
        ("frozen", wrq_runner::Phase::Running, false, true),
        ("ended", wrq_runner::Phase::Ended, false, false),
    ] {
        let mut job = base.clone();
        job.id = id.into();
        job.phase = phase;
        job.held = held.then(|| "held".into());
        job.frozen = frozen;
        if phase == wrq_runner::Phase::Running {
            job.attempt = Some(crate::AttemptStatus::from(
                &crate::level_facts_tests::attempt_after(id, 0, &[]),
            ));
        }
        if phase == wrq_runner::Phase::Ended {
            job.outcome = Some(wrq_runner::Outcome::Passed);
        }
        coordinator.state.jobs.insert(id.into(), job);
    }
    let db = crate::ended_read::open(root.path()).unwrap();
    let mut cache = crate::jobs::ListViewCache::default();
    for _ in 0..2 {
        let snapshot = cache.publish(&mut coordinator.state, "fixture");
        for now in [10_000, 30_000_000] {
            for window in [
                crate::stats::Window::All,
                crate::stats::Window::Hour,
                crate::stats::Window::Day,
                crate::stats::Window::Week,
            ] {
                for query in [
                    std::collections::BTreeMap::new(),
                    [("project".into(), "missing".into())].into(),
                ] {
                    let old =
                        crate::stats::input(&coordinator.state, "fixture", window, now).unwrap();
                    let (new, _) = crate::stats::read(&db, &snapshot, window, now).unwrap();
                    assert_eq!(
                        crate::stats::stats(&new, &query, window),
                        crate::stats::stats(&old, &query, window)
                    );
                }
            }
        }
        let config = wrq_core::HostConfig::parse(
            "[cpus]\ntla=[2,3]\ngeneral=[0,1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
        )
        .unwrap();
        coordinator.state.ledger.reload(config);
    }
}

#[test]
fn windows_name_their_length_and_all_reaches_back_to_the_start() {
    let hour = 3_600_000;
    let now = 10 * 24 * hour;
    assert_eq!(Window::parse("1h").unwrap().since(now), now - hour);
    assert_eq!(Window::parse("24h").unwrap().since(now), now - 24 * hour);
    assert_eq!(Window::parse("7d").unwrap().since(now), now - 7 * 24 * hour);
    assert_eq!(Window::parse("all").unwrap().since(now), 0);
    // A clock before the window began still reads from zero.
    assert_eq!(Window::parse("7d").unwrap().since(hour), 0);
    assert_eq!(Window::parse("2d"), None);
    assert_eq!(Window::parse("7d").unwrap().name(), "7d");
}

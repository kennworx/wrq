#[test]
fn attempt_wait_is_unknown_before_previous_end_and_truncates_to_whole_seconds() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.attempt_number = 1;
    job.attempts.push(
        serde_json::from_value(serde_json::json!({
            "attempt": 0, "exit_code": 0, "signal": "None", "oom_killed": false,
            "error": null, "reason": "Exited", "ran_s": 1, "ended_at":wrq_core::UnixMillis::from_millis(2000).to_utc_text().unwrap()
        }))
        .unwrap(),
    );
    let mut attempt = crate::level_facts_tests::attempt_after("job-1-1", 0, &[]);
    attempt.started_ms = 1_999;
    job.record_observed_attempt(&Ok(attempt.clone()));
    assert_eq!(job.attempts[0].waited_s, None);
    attempt.started_ms = 3_999;
    job.record_observed_attempt(&Ok(attempt));
    assert_eq!(job.attempts[0].waited_s, Some(1));
}

#[test]
fn cpu_reading_age_preserves_the_freshness_boundary_and_clamps_rollback() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Running;
    assert_eq!(job.cpu_reading_age_ms(1_000), None);
    assert_eq!(job.cpu_reading_reason(1_000), Some("not sampled yet"));
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.usage.cpu_reading_partial = true;
    job.attempt = Some((&attempt).into());
    job.meter.used_at_ms = 1_000;
    assert_eq!(job.cpu_reading_age_ms(999), Some(0));
    assert!(job.cpu_reading_partial(41_000));
    assert!(!job.cpu_reading_partial(41_001));
    assert_eq!(job.cpu_reading_reason(41_000), None);
    assert_eq!(
        job.cpu_reading_reason(41_001),
        Some("sampler has not reported a recent reading")
    );
}

#[test]
fn attempt_usage_keeps_explicit_bucket_width_when_merging_buckets() {
    use wrq_core::UnixMillis;
    let attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    let mut status = crate::AttemptStatus::from(&attempt);
    for (timestamp, cpu_millis) in [(1_000, 1), (1_999, 2), (2_000, 3), (999, 4), (60_000, 5)] {
        status.usage.cpu_millis = cpu_millis;
        status.record_usage(None, Some(UnixMillis::from_millis(timestamp)), true);
    }
    let saved = serde_json::to_value(&status).unwrap();
    assert_eq!(
        saved["cpu_history"],
        serde_json::json!({ "width": "2s", "points": [[1000, 1], [60000, 5]] })
    );
    assert_eq!(
        status
            .series
            .iter()
            .map(|sample| sample.timestamp_ms)
            .collect::<Vec<_>>(),
        [1_000, 2_000, 60_000]
    );
    let restored: crate::AttemptStatus = serde_json::from_value(saved).unwrap();
    assert_eq!(restored.cpu_history.points, status.cpu_history.points);
}

#[test]
fn settled_attempt_figures_survive_restart_and_duplicate_observation() {
    use crate::sample_store::SampleStore;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.overload_freeze.total_ms = 2000;
    attempt.started_ms = 1_000;
    attempt.ended_ms = Some(11_000);
    attempt.phase = Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(Outcome::Passed);
    attempt.usage.samples.push(wrq_runner::WireSample {
        container_id: "main".into(),
        job_id: "job-1".into(),
        service: None,
        kind: None,
        pool: None,
        ts_ms: 8000,
        cpu_usage: 1700,
        memory_usage: 42,
        usage_usec: None,
        throttled_usec: Some(10),
        host_cpu_pressure: vec![
            wrq_runner::HostPressureSegment {
                start_ms: 1000,
                end_ms: 4000,
                share_ppm: 100_000,
            },
            wrq_runner::HostPressureSegment {
                start_ms: 5000,
                end_ms: 7000,
                share_ppm: 200_000,
            },
        ],
        memory_peak: Some(50),
        final_sample: true,
        ..Default::default()
    });
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    drop(coordinator);
    let store =
        crate::sample_store::SqliteSampleStore::open(&dir.path().join("samples.sqlite")).unwrap();
    let figures = store.attempt_figures("job-1", 0).unwrap().unwrap();
    assert_eq!(figures.cpu_mean, 1.7);
    assert_eq!(figures.memory_peak, 50);
    assert_eq!(figures.throttled_usec, 10);
    assert_eq!(figures.frozen_usec, 2_000_000);
    assert_eq!(figures.contended_share, None);
}

#[test]
fn pool_load_settles_contention_without_container_pressure() {
    use crate::sample_store::SampleStore;
    for (tests_load, expected, unavailable_pool_loads) in [
        ([35.0, 35.0], 0.0, false),
        ([35.0, 95.0], 0.5, false),
        ([35.0, 35.0], 0.5, true),
    ] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut c = crate::fixtures::basic(dir.path()).unwrap();
        c.state.ledger.reload(wrq_core::HostConfig::parse(
            "[admit_by_history]\ncontention_host_pct=1\n[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
        ).unwrap());
        let admission = c.state.ledger.admit_all().remove(0);
        c.state
            .jobs
            .get_mut("job-1")
            .unwrap()
            .record_admission(&admission, None, None);
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.started_ms = 1_000;
        attempt.ended_ms = Some(11_000);
        attempt.phase = Phase::Ended;
        attempt.cleaned = true;
        attempt.outcome = Some(Outcome::Passed);
        attempt.usage.samples.push(wrq_runner::WireSample {
            container_id: "main".into(),
            job_id: "job-1".into(),
            ts_ms: 11_000,
            cpu_usage: 1000,
            host_cpu_pressure: vec![wrq_runner::HostPressureSegment {
                start_ms: 1_000,
                end_ms: 11_000,
                share_ppm: 400_000,
            }],
            ..Default::default()
        });
        for (ts, avg10) in [6_000, 11_000].into_iter().zip(tests_load) {
            c.state.ledger.cpu_loads = Some((
                wrq_core::UnixMillis::from_millis(ts),
                [(0, [avg10, 35.0]), (1, [avg10, 35.0])].into(),
            ));
            let snapshot = crate::allocation_snapshot::capture(&c.state, &attempt.host, ts);
            c.samples
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .record_allocation(&snapshot[0])
                .unwrap();
        }
        if unavailable_pool_loads {
            rusqlite::Connection::open(dir.path().join("samples.sqlite"))
                .unwrap()
                .execute("DROP TABLE allocation_pool_members", [])
                .unwrap();
            attempt.usage.samples[0].cpu_pressure_usec = Some(1_000_000);
            attempt.usage.samples.push(wrq_runner::WireSample {
                ts_ms: 6_000,
                cpu_pressure_usec: Some(0),
                ..attempt.usage.samples[0].clone()
            });
        }
        c.observed("job-1", Ok(attempt), false).unwrap();
        let found = c
            .samples
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .attempt_figures("job-1", 0)
            .unwrap()
            .unwrap();
        assert_eq!(found.contended_share, Some(expected));
    }
}

#[test]
fn overload_freeze_settles_duration_without_samples() {
    use crate::sample_store::SampleStore;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut c = crate::fixtures::basic(dir.path()).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.phase = Phase::Ended;
    attempt.outcome = Some(Outcome::Passed);
    attempt.ended_ms = Some(11_000);
    attempt.cleaned = true;
    attempt.overload_freeze.total_ms = 2000;
    c.observed("job-1", Ok(attempt), false).unwrap();
    let input = crate::http_figures::Input::new(&c.state.jobs["job-1"]);
    drop(c);
    let store =
        crate::sample_store::SqliteSampleStore::open(&dir.path().join("samples.sqlite")).unwrap();
    let result = crate::http_figures::query(&store, &input, 12_000).unwrap();
    assert_eq!(result["attempts"][0]["frozen_usec"], 2_000_000);
    assert!(result["attempts"][0]["figures"].is_null());
    assert!(store.attempt_figures("job-1", 0).unwrap().is_none());
}

#[test]
fn figures_store_failure_does_not_block_job_settlement() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("samples.sqlite")).unwrap();
    db.execute("DROP TABLE run_figures", []).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.phase = Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(Outcome::Passed);
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Ended);
}

#[test]
fn container_duration_is_recorded_once_when_observation_settles() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.started_ms = 1_000;
    attempt.ended_ms = Some(11_000);
    attempt.phase = Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(Outcome::Passed);
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    assert_eq!(
        coordinator.state.recent_durations("gate"),
        [std::time::Duration::from_secs(10)]
    );
    assert_eq!(
        coordinator
            .store
            .load()
            .unwrap()
            .unwrap()
            .recent_durations("gate"),
        [std::time::Duration::from_secs(10)]
    );
}

#[test]
fn observation_counts_only_the_current_attempt_log() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt_number = 1;
    let attempt = crate::level_facts_tests::attempt_after("job-1-1", 0, &[]);
    let mut value = serde_json::to_value(attempt).unwrap();
    value["phase"] = serde_json::json!("Running");
    value["log"] = serde_json::json!([
        {"sequence":1,"newline":true,"timestamp":"1970-01-01T00:00:00.000Z","service":"job","stream":"Stdout","text":"one"},
        {"sequence":3,"newline":true,"timestamp":"1970-01-01T00:00:00.000Z","service":"job","stream":"Stdout","text":"three"}
    ]);
    value["next_log_sequence"] = serde_json::json!(3);
    value["truncated_lines"] = serde_json::json!(0);
    coordinator
        .observed("job-1", Ok(serde_json::from_value(value).unwrap()), false)
        .unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].attempt_lines, Some(3));
}

/// An attempt's lines are counted once, as it ends and at a start that finds an ended job without
/// the count.
#[test]
fn the_lines_of_an_ended_attempt_are_counted_as_it_ends_and_at_a_start() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    crate::fixtures::long_log(dir.path(), "Ended", 50).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.phase = Phase::Running;
    coordinator
        .observed("job-1", Ok(attempt.clone()), false)
        .unwrap();
    assert_eq!(
        coordinator.state.jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .log_lines,
        None
    );
    attempt.phase = Phase::Ended;
    attempt.cleaned = true;
    attempt.outcome = Some(Outcome::Passed);
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    let lines = |coordinator: &Manager<SqliteStore>| {
        coordinator.state.jobs["job-1"]
            .attempt
            .as_ref()
            .unwrap()
            .log_lines
    };
    assert_eq!(lines(&coordinator), Some(50));
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt
        .as_mut()
        .unwrap()
        .log_lines = None;
    coordinator.store.save(&coordinator.state).unwrap();
    drop(coordinator);
    let reopened = Manager::open(
        SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    assert_eq!(lines(&reopened), Some(50));
    assert!(reopened.unsaved);
}

use wrq_core::UnixMillis;

#[test]
fn sample_pool_does_not_gate_moves_on_telemetry_files() {
    use crate::sample_pool::SamplePool;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(root.path().to_owned(), crate::RunnerConfig::default()).unwrap();
    fs::create_dir_all(runner.directory("ci").join("sample-pool")).unwrap();
    runner.keep_sample_pool("ci", true);
    assert_eq!(runner.sample_pool("ci").map(SamplePool::name), Some("lent"));
    let error = runner
        .move_sample_pool("ci", false, || {
            runner.restore_tests_pool("ci", true);
            assert!(runner.sample_pool("ci").is_none());
            Err(Error::Docker("partial move".into()))
        })
        .unwrap_err();
    assert!(error.to_string().contains("partial move"));
    assert!(runner.sample_pool("ci").is_none());
    runner.restore_tests_pool("reclaimed", false);
    assert_eq!(
        runner.sample_pool("reclaimed").map(SamplePool::name),
        Some("tests")
    );
    runner.move_sample_pool("ci", false, || Ok(())).unwrap();
    assert_eq!(
        runner.sample_pool("ci").map(SamplePool::name),
        Some("tests")
    );
}

#[test]
fn remote_growth_sample_pool_survives_reopen_until_reclaim() {
    use crate::sample_pool::SamplePool;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open =
        || crate::Runner::open(root.path().to_owned(), crate::RunnerConfig::default()).unwrap();
    let record = root.path().join("ci/placement.json");
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    fs::write(
        &record,
        r#"{"generation":4,"cpus":[8,9,10,11],"applied":true,"update_pending":false,"lent":true}"#,
    )
    .unwrap();
    assert_eq!(open().sample_pool("ci").map(SamplePool::name), Some("lent"));
    fs::write(
        &record,
        r#"{"generation":5,"cpus":[0],"applied":true,"update_pending":false}"#,
    )
    .unwrap();
    assert_eq!(
        open().sample_pool("ci").map(SamplePool::name),
        Some("tests")
    );
}

#[test]
fn sample_outbox_splits_at_pool_changes_before_it_is_drained() {
    use crate::{docker::RunningJob, stats::SampleOutbox};
    let outbox = SampleOutbox::default();
    let container = RunningJob {
        id: "ci-container".into(),
        name: "ci-container".into(),
        job: "ci".into(),
        service: None,
        kind: None,
    };
    use crate::sample_pool::SamplePool::{Launch, Moved};
    let tests = Some(Moved("tests", 1));
    for (at, placement) in (1..).zip([Some(Launch("lent")), tests, tests]) {
        let at = UnixMillis::from_millis(at * 1000);
        outbox.record(&container, &Reading::default(), at, None, placement);
    }
    outbox.finish_job("ci");
    let samples = outbox.drain("ci");
    assert_eq!(samples.len(), 3);
    for (sample, pool) in samples.iter().zip([Some("lent"), None, Some("tests")]) {
        assert_eq!(sample.pool.as_deref(), pool);
        assert_eq!(sample.interval_ms, Some(1000));
    }
    assert!(samples[2].final_sample);
}

#[test]
fn sample_outbox_averages_ten_readings() {
    use crate::{docker::RunningJob, stats::SampleOutbox};
    let outbox = SampleOutbox::default();
    let container = RunningJob {
        id: "c".into(),
        name: "c".into(),
        job: "job".into(),
        service: None,
        kind: None,
    };
    let start = Instant::now();
    let mut clock = crate::cpu_pressure::HostClock::default();
    let ms = UnixMillis::from_millis;
    clock.observe(Some(0), start, ms(0));
    for n in 1..=10 {
        let elapsed = if n == 10 { 19 } else { n };
        let total = if n == 10 { 2_000_000 } else { 0 };
        let at = ms(elapsed * 1000);
        outbox.record(
            &container,
            &Reading {
                cpu_millis: n * 100,
                memory: n * 10,
                ..Reading::default()
            },
            at,
            clock.observe(Some(total), start + Duration::from_secs(elapsed), at),
            None,
        );
    }
    let samples = outbox.drain("job");
    assert_eq!(samples.len(), 1);
    assert_eq!((samples[0].cpu_usage, samples[0].memory_usage), (550, 55));
    assert_eq!(
        samples[0].host_cpu_pressure,
        [crate::HostPressureSegment {
            start_ms: 0,
            end_ms: 19_000,
            share_ppm: 105_263
        }]
    );
    assert_eq!(samples[0].ts_ms, 19_000);
    assert_eq!(
        (
            samples[0].cpu_max,
            samples[0].memory_max,
            samples[0].reading_count,
            samples[0].interval_ms
        ),
        (Some(1000), Some(100), Some(10), Some(10_000))
    );
    for n in 1..=3 {
        outbox.record(
            &container,
            &Reading {
                cpu_millis: n * 100,
                memory: n * 10,
                ..Reading::default()
            },
            ms((19 + n) * 1000),
            (n != 2).then_some(crate::cpu_pressure::HostInterval {
                start: ms((18 + n) * 1000),
                end: ms((19 + n) * 1000),
                stalled_usec: if n == 1 { 0 } else { 200_000 },
                elapsed_usec: 1_000_000,
            }),
            None,
        );
    }
    outbox.finish_job("job");
    let samples = outbox.drain("job");
    assert_eq!(samples.len(), 1);
    assert_eq!(
        (
            samples[0].cpu_usage,
            samples[0].memory_usage,
            samples[0].cpu_max,
            samples[0].memory_max,
            samples[0].reading_count,
            samples[0].interval_ms,
            samples[0].final_sample
        ),
        (200, 20, Some(300), Some(30), Some(3), Some(3000), true)
    );
    assert_eq!(
        samples[0].host_cpu_pressure,
        [
            crate::HostPressureSegment {
                start_ms: 19_000,
                end_ms: 20_000,
                share_ppm: 0
            },
            crate::HostPressureSegment {
                start_ms: 21_000,
                end_ms: 22_000,
                share_ppm: 200_000
            },
        ]
    );
}

#[test]
fn final_sample_keeps_host_pressure_when_the_last_read_is_missing() {
    use crate::{cpu_pressure::HostInterval, docker::RunningJob, stats::SampleOutbox};
    let ms = UnixMillis::from_millis;
    let outbox = SampleOutbox::default();
    let container = RunningJob {
        id: "c".into(),
        name: "c".into(),
        job: "job".into(),
        service: None,
        kind: None,
    };
    outbox.record(
        &container,
        &Reading::default(),
        ms(8_000),
        Some(HostInterval {
            start: ms(1_000),
            end: ms(8_000),
            elapsed_usec: 7_000_000,
            stalled_usec: 1_400_000,
        }),
        None,
    );
    outbox.record(&container, &Reading::default(), ms(9_000), None, None);
    outbox.finish_job("job");
    let samples = outbox.drain("job");
    assert_eq!(samples.len(), 1);
    assert_eq!(
        samples[0].host_cpu_pressure,
        [crate::HostPressureSegment {
            start_ms: 1_000,
            end_ms: 8_000,
            share_ppm: 200_000
        }]
    );
}

#[test]
fn final_marker_at_interval_boundary_has_no_duration() {
    use crate::{docker::RunningJob, stats::SampleOutbox};
    let outbox = SampleOutbox::default();
    let container = RunningJob {
        id: "c".into(),
        name: "c".into(),
        job: "job".into(),
        service: None,
        kind: None,
    };
    for at in 1..=10 {
        outbox.record(
            &container,
            &Reading {
                cpu_usage_usec: Some(at),
                ..Reading::default()
            },
            UnixMillis::from_millis(at * 1000),
            None,
            None,
        );
    }
    outbox.finish_job("job");
    let samples = outbox.drain("job");
    assert_eq!(samples.len(), 2);
    assert_eq!(
        (samples[0].interval_ms, samples[1].interval_ms),
        (Some(10_000), Some(0))
    );
    assert_eq!(
        (samples[1].final_sample, samples[1].usage_usec),
        (true, Some(10))
    );
}

#[test]
fn sample_outbox_counts_each_container_and_drains_each_job() {
    use crate::{docker::RunningJob, stats::SampleOutbox};
    let outbox = SampleOutbox::default();
    let job = |id: &str, job: &str| RunningJob {
        id: id.into(),
        name: id.into(),
        job: job.into(),
        service: Some("db".into()),
        kind: Some("container".into()),
    };
    let a = job("a", "one");
    let b = job("b", "two");
    let unknown = job("c", "");
    let reading = Reading {
        cpu_millis: 1250,
        memory: 42,
        cpu_usage_usec: Some(50),
        cpu_throttled_usec: Some(3),
        cpu_pressure_usec: None,
        memory_peak: None,
        ..Reading::default()
    };
    for at in 1..=12 {
        let stamp = UnixMillis::from_millis(at);
        outbox.record(&a, &reading, stamp, None, None);
        if at <= 10 {
            outbox.record(&b, &reading, stamp, None, None);
            outbox.record(&unknown, &reading, stamp, None, None);
        }
    }
    let first = outbox.drain("one");
    assert_eq!(first.len(), 1);
    assert_eq!(
        first.iter().map(|sample| sample.ts_ms).collect::<Vec<_>>(),
        vec![10]
    );
    assert_eq!(first[0].service.as_deref(), Some("db"));
    assert_eq!(first[0].kind.as_deref(), Some("container"));
    assert_eq!(
        (
            first[0].cpu_usage,
            first[0].memory_usage,
            first[0].usage_usec,
            first[0].throttled_usec
        ),
        (1250, 42, Some(50), Some(3))
    );
    assert!(!first[0].final_sample);
    assert_eq!(outbox.drain("two").len(), 1);
    assert_eq!(outbox.drain("unknown"), Vec::<crate::WireSample>::new());
    assert_eq!(outbox.drain("one"), Vec::<crate::WireSample>::new());
    assert_eq!(outbox.dropped(), 1);
}

#[test]
fn sample_outbox_emits_last_reading_once_when_container_disappears() {
    use crate::{docker::RunningJob, stats::SampleOutbox};
    let outbox = SampleOutbox::default();
    let container = RunningJob {
        id: "c".into(),
        name: "c".into(),
        job: "job".into(),
        service: None,
        kind: None,
    };
    let reading = Reading {
        cpu_usage_usec: Some(20),
        ..Reading::default()
    };
    let ms = UnixMillis::from_millis;
    outbox.record(&container, &reading, ms(1), None, None);
    outbox.record(&container, &reading, ms(2), None, None);
    outbox.finish_missing(&[]);
    let samples = outbox.drain("job");
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].ts_ms, 2);
    assert_eq!(samples[0].usage_usec, Some(20));
    assert!(samples[0].final_sample);
    outbox.finish_missing(&[]);
    assert_eq!(outbox.drain("job"), Vec::<crate::WireSample>::new());
}

#[test]
fn wire_samples_round_trip_and_old_usage_remains_readable() {
    let old =
        serde_json::json!({"cpu_millis": 0, "peak_cpu_millis": 0, "memory": 0, "peak_memory": 0});
    let mut usage: crate::ResourceUse = serde_json::from_value(old).unwrap();
    assert_eq!(usage.samples, Vec::<crate::WireSample>::new());
    assert!(serde_json::to_value(&usage)
        .unwrap()
        .get("samples")
        .is_none());
    usage.samples.push(crate::WireSample {
        container_id: "container".into(),
        job_id: "job".into(),
        service: Some("main".into()),
        kind: None,
        pool: Some("lent".into()),
        ts_ms: 100,
        cpu_usage: 1500,
        memory_usage: 42,
        usage_usec: Some(300),
        throttled_usec: None,
        cpu_pressure_usec: None,
        host_cpu_pressure: Vec::new(),
        memory_peak: None,
        final_sample: false,
        ..Default::default()
    });
    let json = serde_json::to_value(&usage).unwrap();
    let decoded: crate::ResourceUse = serde_json::from_value(json).unwrap();
    assert_eq!(decoded, usage);
    let old_sample = serde_json::json!({"container_id":"c", "ts_ms":1, "cpu_usage":1000, "memory_usage":2, "final_sample":false});
    let decoded: crate::WireSample = serde_json::from_value(old_sample).unwrap();
    assert_eq!(decoded.job_id, "");
    assert_eq!(decoded.service, None);
}

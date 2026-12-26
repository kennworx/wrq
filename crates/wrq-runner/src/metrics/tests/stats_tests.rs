use crate::{
    docker::Container,
    runner::Error,
    stats::{quota_breach, usage, Cgroups, Reading, SEARCH_AGAIN},
};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

const MIB: u64 = 1 << 20;

#[tokio::test(start_paused = true)]
async fn forgejo_live_cpu_reading_follows_the_task_across_sample_passes() {
    let fake = crate::MockEngine::install();
    let root = tree();
    let runner = crate::Runner::open(root.path().into(), crate::RunnerConfig::default()).unwrap();
    let mut attempt = crate::retention_tests::attempt();
    attempt.id = "ci-cpu".into();
    attempt.forgejo_cleanup = Some(crate::model::CiTaskCleanup::default());
    attempt.boot_id = crate::runner::boot_id().unwrap();
    attempt.started_ms = crate::runner::now();
    attempt.timeout_ms = 60_000;
    attempt.memory_limit = 1 << 30;
    fs::create_dir(runner.directory(&attempt.id)).unwrap();
    runner.save(&attempt).unwrap();
    for (name, label) in [
        ("one-job", "com.docker.compose.service=job"),
        ("workflow", "wrq.component=ci-task"),
    ] {
        fake.docker(&[
            "create",
            "--name",
            name,
            "--label",
            label,
            "--label",
            "wrq.job=ci-cpu",
            "--label",
            &format!("wrq.runner={}", runner.instance()),
            "--label",
            &format!("wrq.host={}", runner.config().host),
            "alpine:3.20",
        ]);
        fake.join_network(name, "forgejo-task-network", &[]);
        fake.set_memory_use(name, 1 << 20);
        fake.set_cpu_usec(name, 0);
    }
    runner.sample_stats(); // The counters need a baseline before there is a CPU rate.
    let mut last = 0;
    for usec in [1_000_000, 2_000_000] {
        crate::clock::record_off_runtime_advance(Duration::from_millis(50));
        tokio::time::advance(Duration::from_millis(50)).await;
        fake.set_cpu_usec("workflow", usec);
        runner.sample_stats();
        runner.poll("ci-cpu").unwrap();
        let usage = runner.poll_snapshot("ci-cpu").unwrap().usage;
        assert!(
            usage.cpu_millis > 0,
            "one-job is idle; the workflow uses CPU"
        );
        let sample = serde_json::to_value(usage).unwrap();
        let at = sample["cpu_sampled_at_ms"].as_u64().expect("measured CPU");
        assert!(at > last);
        last = at;
    }
    let task = crate::docker::inspect(&ids(&["workflow"]))
        .unwrap()
        .remove(0);
    let group = fake
        .cgroup_root()
        .join(format!("system.slice/docker-{}.scope", task.id));
    fs::remove_file(group.join("cpu.stat")).unwrap();
    fake.set_cpu_usec("one-job", 1_000_000);
    crate::clock::record_off_runtime_advance(Duration::from_millis(50));
    tokio::time::advance(Duration::from_millis(50)).await;
    runner.sample_stats();
    runner.poll("ci-cpu").unwrap();
    let usage = runner.poll_snapshot("ci-cpu").unwrap().usage;
    let partial_at = usage.cpu_sampled_at_ms;
    let reason = usage.cpu_reading_reason;
    fs::remove_file(group.join("memory.current")).unwrap();
    runner.sample_stats();
    runner.poll("ci-cpu").unwrap();
    let missing = runner
        .poll_snapshot("ci-cpu")
        .unwrap()
        .usage
        .cpu_reading_reason;
    let last_live = runner.live_reading("ci-cpu").unwrap();
    let one_job = crate::docker::inspect(&ids(&["one-job"]))
        .unwrap()
        .remove(0);
    fs::remove_file(
        fake.cgroup_root()
            .join(format!("system.slice/docker-{}.scope/cpu.stat", one_job.id)),
    )
    .unwrap();
    runner.sample_stats();
    let retained = runner.live_reading("ci-cpu");
    for name in ["workflow", "one-job"] {
        fake.docker(&["rm", "-f", name]);
    }
    assert!(
        partial_at > Some(last),
        "the one-job still supplies a fresh CPU rate"
    );
    assert_eq!(
        reason.as_deref(),
        Some("container workflow has no CPU rate: CPU counter unavailable")
    );
    assert_eq!(
        missing.as_deref(),
        Some("container workflow has no CPU rate: cgroup unreadable or gone")
    );
    let retained = retained.expect("a pass without a CPU rate must retain the last reading");
    assert_eq!(retained.at_ms, last_live.at_ms);
    assert!(retained.reason.unwrap().contains("no CPU rate"));
}

#[test]
fn slow_job_does_not_hold_the_other_reading() {
    use crate::stats::{Sampled, Sampler, Tree};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    };
    struct Slow {
        id: String,
        delay: Arc<AtomicBool>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl Sampler for Slow {
        fn read(&self, ids: &[String], _: &mut Tree) -> Vec<(String, Reading)> {
            if self.delay.load(Ordering::Relaxed) && ids.contains(&self.id) {
                let _released = self
                    .release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(4));
            }
            ids.iter()
                .map(|id| {
                    (
                        id.clone(),
                        Reading {
                            cpu_sampled_at_ms: Some(crate::runner::now()),
                            ..Reading::default()
                        },
                    )
                })
                .collect()
        }
    }
    let fake = crate::MockEngine::install();
    let root = tree();
    let mut runner =
        crate::Runner::open(root.path().into(), crate::RunnerConfig::default()).unwrap();
    let label = format!("wrq.runner={}", runner.instance());
    for name in ["slow", "fast"] {
        fake.docker(&[
            "create",
            "--name",
            name,
            "--label",
            &label,
            "--label",
            &format!("wrq.job={name}"),
            "alpine:3.20",
        ]);
        fake.join_network(name, "stats-test-network", &[]);
    }
    let listed = crate::docker::running_jobs(runner.instance()).unwrap();
    let container_id = |job: &str| listed.iter().find(|c| c.job == job).unwrap().id.clone();
    let (release, blocked) = mpsc::channel();
    let delay = Arc::new(AtomicBool::new(false));
    runner.sampled = Sampled::new(Box::new(Slow {
        id: container_id("slow"),
        delay: Arc::clone(&delay),
        release: Mutex::new(blocked),
    }));
    let sample = |id: &str| runner.sampled_job(id, &[container_id(id)]);
    let initial = sample("slow").1;
    runner.sample_stats();
    let last_slow = sample("slow").0[0].1.cpu_sampled_at_ms.unwrap();
    delay.store(true, Ordering::Relaxed);
    runner.sample_stats();
    assert_eq!(sample("slow").1, Some("read timed out"));
    assert_eq!(
        sample("slow").0[0].1.cpu_sampled_at_ms,
        Some(last_slow),
        "retain the timed-out job's last reading"
    );
    runner.sample_stats();
    assert_eq!(sample("slow").1, Some("sampler busy"));
    let fast = sample("fast").0[0].1.cpu_sampled_at_ms.unwrap();
    let now = crate::runner::now();
    assert!(fast > last_slow);
    assert!(
        now.saturating_sub(fast) < 2_000,
        "the healthy job stays current"
    );
    release.send(()).unwrap();
    runner.sample_stats();
    let recovered = sample("slow");
    let fast = sample("fast").0[0].1.cpu_sampled_at_ms.unwrap();
    fake.on_call(|_, op| {
        if op.starts_with("list_containers") {
            return Some(Err(std::io::Error::other("listing failed")));
        }
        None
    });
    runner.sample_stats();
    assert!(sample("fast").0[0].1.cpu_sampled_at_ms >= Some(fast));
    assert_eq!(sample("fast").1, None);
    assert_eq!(
        runner.sampled_job("unlisted", &[]).1,
        Some("container listing failed")
    );
    fake.clear_hook();
    for name in ["slow", "fast"] {
        fake.docker(&["rm", "-f", name]);
    }
    runner.sample_stats();
    assert_eq!(
        sample("fast").1,
        Some("container gone from sampler listing")
    );
    assert!(
        recovered.0[0].1.cpu_sampled_at_ms > Some(last_slow),
        "publish the late result"
    );
    assert_eq!(recovered.1, None);
    assert_eq!(initial, Some("not sampled yet"));
}

#[test]
fn a_stalled_listing_does_not_freeze_known_jobs() {
    let fake = crate::MockEngine::install();
    let root = tree();
    let runner = crate::Runner::open(root.path().into(), crate::RunnerConfig::default()).unwrap();
    let label = format!("wrq.runner={}", runner.instance());
    for name in ["first", "second"] {
        fake.docker(&[
            "create",
            "--name",
            name,
            "--label",
            &label,
            "--label",
            &format!("wrq.job={name}"),
            "alpine:3.20",
        ]);
        fake.join_network(name, "stats-test-network", &[]);
        fake.set_memory_use(name, 1 << 20);
        fake.set_cpu_usec(name, 0);
    }
    let listed = crate::docker::running_jobs(runner.instance()).unwrap();
    let times = || {
        listed
            .iter()
            .map(|c| {
                runner.sampled_job(&c.job, std::slice::from_ref(&c.id)).0[0]
                    .1
                    .cpu_sampled_at_ms
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    runner.sample_stats();
    runner.sample_stats();
    let before = times();
    fake.on_call(|_, op| {
        if op.starts_with("list_containers") {
            crate::clock::sleep_blocking(Duration::from_secs(3));
        }
        None
    });
    let start = Instant::now();
    runner.sample_stats();
    runner.sample_stats();
    let elapsed = start.elapsed();
    let after = times();
    for name in ["first", "second"] {
        fake.docker(&["rm", "-f", name]);
    }
    assert!(
        elapsed < Duration::from_secs(2),
        "the listing stalled the pass for {elapsed:?}"
    );
    assert!(after
        .iter()
        .zip(before)
        .all(|(&after, before)| after > before));
    assert!(after
        .iter()
        .all(|&at| crate::runner::now().saturating_sub(at) < 2_000));
}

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
        outbox.record(&container, &Reading::default(), at * 1000, None, placement);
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
    clock.observe(Some(0), start, 0);
    for n in 1..=10 {
        let elapsed = if n == 10 { 19 } else { n };
        let total = if n == 10 { 2_000_000 } else { 0 };
        let at = elapsed * 1000;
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
            (19 + n) * 1000,
            (n != 2).then_some(crate::cpu_pressure::HostInterval {
                start_ms: (18 + n) * 1000,
                end_ms: (19 + n) * 1000,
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
        8_000,
        Some(HostInterval {
            start_ms: 1_000,
            end_ms: 8_000,
            elapsed_usec: 7_000_000,
            stalled_usec: 1_400_000,
        }),
        None,
    );
    outbox.record(&container, &Reading::default(), 9_000, None, None);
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
            at * 1000,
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
        outbox.record(&a, &reading, at, None, None);
        if at <= 10 {
            outbox.record(&b, &reading, at, None, None);
            outbox.record(&unknown, &reading, at, None, None);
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
    outbox.record(&container, &reading, 1, None, None);
    outbox.record(&container, &reading, 2, None, None);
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

#[test]
fn cgroup_io_reads_all_devices_and_missing_is_unknown() {
    let root = tree();
    group(root.path(), "docker/a", MIB, 0, 0);
    let io = root.path().join("docker/a/io.stat");
    fs::write(&io, "8:0 rbytes=9 wbytes=100\n8:1 wbytes=23 rios=1\n").unwrap();
    let cgroups = Cgroups::new(root.path().into());
    let read = cgroups.read_at(&ids(&["a"]), Instant::now());
    assert_eq!(read[0].1.written.as_ref().unwrap().get("8:0"), Some(&100));
    assert_eq!(read[0].1.written.as_ref().unwrap().get("8:1"), Some(&23));
    fs::write(&io, "").unwrap();
    assert_eq!(
        cgroups.read_at(&ids(&["a"]), Instant::now())[0].1.written,
        Some(std::collections::BTreeMap::new())
    );
    fs::remove_file(io).unwrap();
    assert_eq!(
        cgroups.read_at(&ids(&["a"]), Instant::now())[0].1.written,
        None
    );
}

fn listed_jobs(pairs: &[(&str, &str)]) -> Vec<crate::docker::RunningJob> {
    pairs
        .iter()
        .map(|&(id, job)| crate::docker::RunningJob {
            id: id.into(),
            job: job.into(),
            name: id.into(),
            service: None,
            kind: None,
        })
        .collect()
}

#[test]
fn sampler_retains_job_writes_across_container_disappearance() {
    let root = tree();
    for id in ["main", "sidecar", "other", "unknown", "empty"] {
        group(root.path(), &format!("docker/{id}"), MIB, 0, 0);
    }
    for (id, text) in [
        ("main", "8:0 wbytes=100\n"),
        ("sidecar", "8:0 wbytes=50\n"),
        ("other", "8:0 wbytes=7\n"),
        ("empty", ""),
    ] {
        fs::write(root.path().join(format!("docker/{id}/io.stat")), text).unwrap();
    }
    let sampled = crate::stats::Sampled::new(Box::new(Cgroups::new(root.path().into())));
    let listed = listed_jobs;
    let all = listed(&[
        ("main", "one"),
        ("sidecar", "one"),
        ("other", "two"),
        ("unknown", "three"),
        ("empty", "four"),
    ]);
    sampled.sample_jobs(&all);
    sampled.sample_jobs(&all);
    assert_eq!(sampled.written_total("one"), Some(150));
    assert_eq!(sampled.written_total("two"), Some(7));
    assert_eq!(sampled.written_total("three"), None);
    assert_eq!(sampled.written_total("four"), Some(0));
    fs::remove_dir_all(root.path().join("docker/sidecar")).unwrap();
    fs::write(root.path().join("docker/main/io.stat"), "8:0 wbytes=120\n").unwrap();
    sampled.sample_jobs(&listed(&[("main", "one"), ("other", "two")]));
    assert_eq!(sampled.written_total("one"), Some(170));
    sampled.sample_jobs(&listed(&[("other", "two")]));
    assert_eq!(sampled.written_total("one"), Some(170));
    group(root.path(), "docker/other-sidecar", MIB, 0, 0);
    fs::write(
        root.path().join("docker/other-sidecar/io.stat"),
        "8:0 wbytes=50\n",
    )
    .unwrap();
    let cgroups = Cgroups::new(root.path().into());
    sampled.begin_sample();
    let readings = cgroups.read_at(&ids(&["main", "other-sidecar"]), Instant::now());
    assert_eq!(sampled.finish("one"), Some(170));
    assert_eq!(sampled.written_total("one"), None);
    fs::remove_dir_all(root.path().join("docker/other-sidecar")).unwrap();
    sampled.record_jobs(
        &listed(&[("main", "one"), ("other-sidecar", "two")]),
        &readings,
    );
    assert_eq!(
        sampled.written_total("one"),
        None,
        "a sample begun before cleanup cannot recreate the entry"
    );
    sampled.start("one");
    sampled.sample_jobs(&listed(&[("main", "one")]));
    assert_eq!(
        sampled.written_total("one"),
        Some(120),
        "a later attempt starts fresh"
    );
    assert_eq!(
        sampled.written_total("two"),
        Some(57),
        "the unrelated disappeared sidecar remains counted"
    );
}

#[test]
fn finish_retains_sidecars_and_rejects_late_ticks() {
    let root = tree();
    for (id, bytes) in [("main", 100), ("sidecar", 50)] {
        group(root.path(), &format!("docker/{id}"), MIB, 0, 0);
        fs::write(
            root.path().join(format!("docker/{id}/io.stat")),
            format!("8:0 wbytes={bytes}\n"),
        )
        .unwrap();
    }
    group(root.path(), "docker/unknown", MIB, 0, 0);
    group(root.path(), "docker/empty", MIB, 0, 0);
    fs::write(root.path().join("docker/empty/io.stat"), "").unwrap();
    let sampled = crate::stats::Sampled::new(Box::new(Cgroups::new(root.path().into())));
    let pairs = listed_jobs;
    sampled.sample_jobs(&pairs(&[
        ("main", "one"),
        ("sidecar", "one"),
        ("unknown", "unknown"),
        ("empty", "empty"),
    ]));
    fs::remove_dir_all(root.path().join("docker/sidecar")).unwrap();
    sampled.sample_jobs(&pairs(&[("main", "one")]));
    assert_eq!(sampled.finish("one"), Some(150));
    assert_eq!(sampled.finish("one"), None);
    assert_eq!(sampled.finish("unknown"), None);
    assert_eq!(sampled.finish("empty"), Some(0));
    sampled.sample_jobs(&pairs(&[("main", "one")]));
    assert_eq!(sampled.finish("one"), None);
    sampled.start("one");
    sampled.sample_jobs(&pairs(&[("main", "one")]));
    assert_eq!(sampled.finish("one"), Some(100));
    for n in 0..501 {
        sampled.finish(&format!("ended-{n}"));
    }
    sampled.sample_jobs(&pairs(&[("main", "one")]));
    assert_eq!(
        sampled.finish("one"),
        Some(100),
        "old tombstones are bounded"
    );
}

#[test]
fn io_stat_requires_valid_written_counters() {
    assert_eq!(
        crate::stats::parse_io_stat(""),
        Some(std::collections::BTreeMap::new())
    );
    let parsed =
        crate::stats::parse_io_stat("8:0 rbytes=1 wbytes=12 extra=4\n8:1 wbytes=8\n").unwrap();
    assert_eq!(parsed.get("8:0"), Some(&12));
    assert_eq!(parsed.get("8:1"), Some(&8));
    assert_eq!(crate::stats::parse_io_stat("8:0 rbytes=1\n"), None);
    assert_eq!(crate::stats::parse_io_stat("garbled\n"), None);
    assert_eq!(crate::stats::parse_io_stat("8:0 wbytes=no\n"), None);
}

#[test]
fn io_samples_keep_each_devices_high_counter() {
    let root = tree();
    group(root.path(), "docker/a", MIB, 0, 0);
    let io = root.path().join("docker/a/io.stat");
    let cgroups = Cgroups::new(root.path().into());
    let mut written = crate::stats::WrittenBytes::default();
    for text in [
        "8:0 wbytes=100\n8:1 wbytes=0\n",
        "8:0 wbytes=0\n8:1 wbytes=100\n",
    ] {
        fs::write(&io, text).unwrap();
        let readings = cgroups.read_at(&ids(&["a"]), Instant::now());
        written.observe("a", "a", readings[0].1.written.as_ref().unwrap());
    }
    assert_eq!(written.total(), Some(200));
}

#[test]
fn written_bytes_sum_devices_and_containers_and_missing_is_unknown() {
    let mut written = crate::stats::WrittenBytes::default();
    assert_eq!(written.total(), None);
    written.observe("a", "a", &[("8:0".into(), 100)].into());
    written.observe("a", "a", &[("8:1".into(), 20)].into());
    written.observe("b", "b", &[("8:0".into(), 3)].into());
    assert_eq!(written.total(), Some(123));
    // No further observation of a: its last value remains after it disappears.
    written.observe("b", "b", &[("8:0".into(), 2)].into());
    assert_eq!(written.total(), Some(123));
    let saved = serde_json::to_string(&written).unwrap();
    let restored: crate::stats::WrittenBytes = serde_json::from_str(&saved).unwrap();
    assert_eq!(restored.total(), Some(123));
    let mut zero = crate::stats::WrittenBytes::default();
    zero.observe("a", "a", &[("8:0".into(), 0)].into());
    assert_eq!(zero.total(), Some(0));
}

/// A container's cgroup under `root`, as the kernel keeps one: `memory.current` of `current` bytes
/// of which `inactive` are inactive file cache, and `usage_usec` of CPU time.
fn group(root: &Path, scope: &str, current: u64, inactive: u64, usage_usec: u64) {
    let dir = root.join(scope);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("memory.current"), format!("{current}\n")).unwrap();
    fs::write(
        dir.join("memory.stat"),
        format!("anon 1\ninactive_file {inactive}\nactive_file 5\n"),
    )
    .unwrap();
    fs::write(
        dir.join("cpu.stat"),
        format!("usage_usec {usage_usec}\nuser_usec 1\nsystem_usec 1\n"),
    )
    .unwrap();
}

fn tree() -> tempfile::TempDir {
    tempfile::tempdir_in("../../tmp").unwrap()
}

#[test]
fn memory_is_the_groups_current_less_its_inactive_file_cache() {
    let root = tree();
    group(
        root.path(),
        "system.slice/docker-a.scope",
        30 * MIB,
        10 * MIB,
        0,
    );
    let cgroups = Cgroups::new(root.path().into());
    let read = cgroups.read_at(&ids(&["a"]), Instant::now());
    assert_eq!(read[0].1.memory, 20 * MIB);
}

#[test]
fn cpu_is_the_growth_of_usage_usec_over_the_time_between_two_readings_in_thousandths_of_a_cpu() {
    let root = tree();
    let scope = "user.slice/user-1000.slice/user@1000.service/libpod-b.scope";
    group(root.path(), scope, MIB, 0, 1_000_000);
    fs::write(
        root.path().join(scope).join("cpu.stat"),
        "usage_usec 1000000\nthrottled_usec 123\n",
    )
    .unwrap();
    let pressure = root.path().join(scope).join("cpu.pressure");
    fs::write(&pressure, "some avg10=0.00 total=600\nfull total=400\n").unwrap();
    let cgroups = Cgroups::new(root.path().into());
    let start = Instant::now();
    let first = cgroups.read_at(&ids(&["b"]), start);
    fs::remove_file(pressure).unwrap();
    assert_eq!(first[0].1.cpu_sampled_at_ms, None);
    assert_eq!(first[0].1.cpu_usage_usec, Some(1_000_000));
    assert_eq!(first[0].1.cpu_throttled_usec, Some(123));
    assert_eq!(first[0].1.cpu_pressure_usec, Some(600));
    assert_eq!(
        first[0].1.cpu_millis, 0,
        "no earlier reading to compare with"
    );
    // 1.5 CPU-seconds in 2 s of wall time: three quarters of one CPU.
    group(root.path(), scope, MIB, 0, 2_500_000);
    let second = cgroups.read_at(&ids(&["b"]), start + Duration::from_secs(2));
    assert!(second[0].1.cpu_sampled_at_ms.is_some());
    assert_eq!(
        second[0].1,
        Reading {
            written: None,
            cpu_millis: 750,
            cpu_sampled_at_ms: second[0].1.cpu_sampled_at_ms,
            cpu_usage_usec: Some(2_500_000),
            cpu_throttled_usec: None,
            cpu_pressure_usec: None,
            memory_peak: None,
            split: None,
            memory: MIB,
            quota_memory: None,
            clean_file: None
        }
    );
    // A second CPU at full tilt, a whole second later.
    group(root.path(), scope, MIB, 0, 4_500_000);
    let third = cgroups.read_at(&ids(&["b"]), start + Duration::from_secs(3));
    assert_eq!(third[0].1.cpu_millis, 2000);
}

#[test]
fn a_container_with_no_group_is_looked_for_at_once_then_only_every_few_seconds() {
    let root = tree();
    group(root.path(), "docker/a", MIB, 0, 0);
    let cgroups = Cgroups::new(root.path().into());
    let now = Instant::now();
    assert_eq!(cgroups.read_at(&ids(&["a", "late"]), now).len(), 1);
    // The group appears, but the walk for it is not due: no reading inside the interval.
    group(root.path(), "docker/late", 2 * MIB, 0, 0);
    let soon = now + SEARCH_AGAIN - Duration::from_millis(1);
    assert_eq!(cgroups.read_at(&ids(&["a", "late"]), soon).len(), 1);
    let due = now + SEARCH_AGAIN;
    let read = cgroups.read_at(&ids(&["a", "late"]), due);
    assert_eq!(read.len(), 2);
    assert_eq!(
        read[1],
        (
            "late".into(),
            Reading {
                cpu_millis: 0,
                cpu_sampled_at_ms: None,
                cpu_usage_usec: Some(0),
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                memory_peak: None,
                split: None,
                memory: 2 * MIB,
                written: None,
                quota_memory: None,
                clean_file: None
            }
        )
    );
}

#[test]
fn a_container_not_looked_for_before_is_looked_for_at_once_inside_the_interval() {
    let root = tree();
    let cgroups = Cgroups::new(root.path().into());
    let now = Instant::now();
    assert_eq!(cgroups.read_at(&ids(&["a"]), now), []);
    group(root.path(), "docker/b", MIB, 0, 0);
    let read = cgroups.read_at(&ids(&["a", "b"]), now + Duration::from_secs(1));
    assert_eq!(read.len(), 1, "b is new, so the walk is made now");
    assert_eq!(read[0].0, "b");
}

#[test]
fn a_group_that_is_removed_is_no_reading_and_is_found_again_where_it_returns_after_the_interval() {
    let root = tree();
    group(root.path(), "docker/a", MIB, 0, 0);
    let cgroups = Cgroups::new(root.path().into());
    let now = Instant::now();
    assert_eq!(cgroups.read_at(&ids(&["a"]), now).len(), 1);
    fs::remove_dir_all(root.path().join("docker/a")).unwrap();
    assert_eq!(cgroups.read_at(&ids(&["a"]), now), []);
    group(root.path(), "elsewhere/docker-a.scope", 3 * MIB, 0, 0);
    assert_eq!(
        cgroups.read_at(&ids(&["a"]), now),
        [],
        "not walked again yet"
    );
    let later = cgroups.read_at(&ids(&["a"]), now + SEARCH_AGAIN);
    assert_eq!(later[0].1.memory, 3 * MIB);
}

#[test]
fn without_memory_stat_or_cpu_stat_memory_is_the_current_and_cpu_is_nothing() {
    let root = tree();
    let dir = root.path().join("docker/a");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("memory.current"), "4096\n").unwrap();
    let cgroups = Cgroups::new(root.path().into());
    let now = Instant::now();
    let read = cgroups.read_at(&ids(&["a"]), now);
    assert_eq!(
        read[0].1,
        Reading {
            cpu_millis: 0,
            cpu_sampled_at_ms: None,
            cpu_usage_usec: None,
            cpu_throttled_usec: None,
            cpu_pressure_usec: None,
            memory_peak: None,
            split: None,
            memory: 4096,
            written: None,
            quota_memory: None,
            clean_file: None
        }
    );
    // A file that is not a number is no reading.
    fs::write(dir.join("memory.current"), "max\n").unwrap();
    assert_eq!(cgroups.read_at(&ids(&["a"]), now), []);
    // No containers, nothing read, nothing walked.
    assert_eq!(cgroups.read_at(&[], now), []);
}

#[test]
fn container_memory_keeps_the_split_and_omits_missing_stats() {
    let fake = crate::MockEngine::new();
    let root = fake.cgroup_root();
    group(&root, "docker/a", 30 * MIB, 10 * MIB, 0);
    group(&root, "docker/b", 20 * MIB, 5 * MIB, 0);
    fs::write(
        root.join("docker/a/memory.stat"),
        "anon 1048576\nfile 2097152\nactive_file 1048576\ninactive_file 10485760\n",
    )
    .unwrap();
    fs::write(
        root.join("docker/b/memory.stat"),
        "anon 3145728\nfile 4194304\nactive_file 2097152\ninactive_file 5242880\n",
    )
    .unwrap();
    let cgroups = Cgroups::new(root.clone());
    let readings = cgroups.read_at(&ids(&["a", "b"]), Instant::now());
    let split = crate::stats::container_memory(
        &readings,
        &[container("a", "job"), container("b", "db")],
        false,
    );
    assert_eq!(
        serde_json::to_value(&split).unwrap(),
        serde_json::json!({"job":{"anon_mib":1,"file_mib":2,"active_file_mib":1,"current_mib":30,"container_name":"job-1"},"db":{"anon_mib":3,"file_mib":4,"active_file_mib":2,"current_mib":20,"container_name":"db-1"}})
    );
    assert_eq!(usage(&readings).1, 35 * MIB);
    let ci = container("a", "workflow");
    assert!(crate::stats::container_memory(&readings, &[ci], true).contains_key("workflow-1"));
    fs::remove_file(root.join("docker/b/memory.stat")).unwrap();
    let readings = cgroups.read_at(&ids(&["a", "b"]), Instant::now());
    let split = crate::stats::container_memory(
        &readings,
        &[container("a", "job"), container("b", "db")],
        false,
    );
    assert!(!split.contains_key("db"));
    fs::write(root.join("docker/a/io.stat"), "8:0 wbytes=123\n").unwrap();
    fs::remove_file(root.join("docker/a/memory.current")).unwrap();
    assert!(cgroups.read_at(&ids(&["a"]), Instant::now()).is_empty());
}

#[test]
fn quota_counts_unreclaimable_cgroup_memory_not_clean_cache() {
    let fake = crate::MockEngine::new();
    let root = fake.cgroup_root();
    group(&root, "docker/a", 100 * MIB, 30 * MIB, 0);
    group(&root, "docker/b", 100 * MIB, 30 * MIB, 0);
    let stat = |anon, dirty, writeback| {
        format!("anon {anon}\nshmem 0\nkernel 0\nslab_reclaimable 0\nfile_dirty {dirty}\nfile_writeback {writeback}\ninactive_file {}\nactive_file {}\n", 30 * MIB, 60 * MIB)
    };
    for id in ["a", "b"] {
        fs::write(
            root.join(format!("docker/{id}/memory.stat")),
            stat(10 * MIB, 0, 0),
        )
        .unwrap();
    }
    let cgroups = Cgroups::new(root.clone());
    let read = || cgroups.read_at(&ids(&["a", "b"]), Instant::now());
    let containers = [container("a", "job"), container("b", "db")];
    assert!(quota_breach(&read(), &containers, 100 * MIB, false).is_none());
    fs::write(root.join("docker/a/memory.stat"), stat(95 * MIB, 0, 0)).unwrap();
    assert!(quota_breach(&read(), &containers, 100 * MIB, false).is_some());
    fs::write(
        root.join("docker/a/memory.stat"),
        stat(10 * MIB, 50 * MIB, 40 * MIB),
    )
    .unwrap();
    assert!(quota_breach(&read(), &containers, 100 * MIB, false).is_some());
    assert!(quota_breach(&read()[..1], &containers, 99 * MIB, false).is_some());
    fs::remove_file(root.join("docker/a/memory.stat")).unwrap();
    assert!(quota_breach(&read(), &containers, 100 * MIB, false).is_some());
}

#[test]
fn usage_sums_the_readings() {
    let readings = [
        (
            "a".into(),
            Reading {
                written: None,
                cpu_millis: 125,
                cpu_sampled_at_ms: None,
                cpu_usage_usec: None,
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                memory_peak: None,
                split: None,
                memory: MIB,
                quota_memory: None,
                clean_file: None,
            },
        ),
        (
            "b".into(),
            Reading {
                written: None,
                cpu_millis: 75,
                cpu_sampled_at_ms: None,
                cpu_usage_usec: None,
                cpu_throttled_usec: None,
                cpu_pressure_usec: None,
                memory_peak: None,
                split: None,
                memory: 2 << 10,
                quota_memory: None,
                clean_file: None,
            },
        ),
    ];
    assert_eq!(usage(&readings), (200, MIB + (2 << 10)));
    assert_eq!(usage(&[]), (0, 0));
}

fn held(id: &str, mib: u64) -> (String, Reading) {
    (
        id.into(),
        Reading {
            cpu_millis: 0,
            cpu_sampled_at_ms: None,
            cpu_usage_usec: None,
            cpu_throttled_usec: None,
            cpu_pressure_usec: None,
            memory_peak: None,
            split: None,
            memory: mib * MIB,
            written: None,
            quota_memory: None,
            clean_file: None,
        },
    )
}

fn container(id: &str, service: &str) -> Container {
    serde_json::from_value(serde_json::json!({
        "Id": id,
        "Name": format!("/{service}-1"),
        "State": {"Status": "running", "Running": true, "FinishedAt": "", "OOMKilled": false, "ExitCode": 0, "Error": ""},
        "Config": {"Labels": {"com.docker.compose.service": service}, "WorkingDir": "/"}
    }))
    .unwrap()
}

#[test]
fn containers_that_together_pass_the_quota_name_it_and_the_largest_service() {
    let containers = [container("a", "job"), container("b", "db")];
    let reason = quota_breach(
        &[held("a", 1024), held("b", 2560)],
        &containers,
        3 << 30,
        false,
    );
    assert_eq!(
        reason.as_deref(),
        Some("the job passed its memory quota of 3 GiB (3.5 GiB counted (includes fallback usage); file cache unavailable; largest: `db`, 2.5 GiB; containers: `job` 1 GiB (split unavailable), `db` 2.5 GiB (split unavailable))")
    );
    let ci = quota_breach(
        &[held("a", 1024), held("b", 2560)],
        &containers,
        3 << 30,
        true,
    )
    .unwrap();
    assert!(ci.contains("`job-1` 1 GiB (split unavailable), `db-1` 2.5 GiB (split unavailable)"));
    let small = quota_breach(
        &[held("a", 300), held("b", 200)],
        &containers,
        400 << 20,
        false,
    );
    assert_eq!(
        small.as_deref(),
        Some("the job passed its memory quota of 400 MiB (500 MiB counted (includes fallback usage); file cache unavailable; largest: `job`, 300 MiB; containers: `job` 300 MiB (split unavailable), `db` 200 MiB (split unavailable))")
    );
}

#[test]
fn quota_verdict_includes_each_containers_memory_split() {
    let mut a = held("a", 600);
    a.1.split = Some(crate::ContainerMemory {
        anon_mib: 400,
        file_mib: 300,
        active_file_mib: 100,
        current_mib: 750,
        container_name: None,
    });
    let mut b = held("b", 500);
    b.1.split = Some(crate::ContainerMemory {
        anon_mib: 200,
        file_mib: 400,
        active_file_mib: 100,
        current_mib: 700,
        container_name: None,
    });
    let result = quota_breach(
        &[a, b],
        &[container("a", "job"), container("b", "db")],
        1024 << 20,
        false,
    )
    .unwrap();
    assert!(
        result.contains("`job` 600 MiB (anon 400 MiB, file 300 MiB, current 750 MiB)"),
        "{result}"
    );
    assert!(
        result.contains("`db` 500 MiB (anon 200 MiB, file 400 MiB, current 700 MiB)"),
        "{result}"
    );
}

#[test]
fn containers_within_the_quota_between_them_or_alone_are_no_breach() {
    let containers = [container("a", "job"), container("b", "db")];
    let quota = 3 << 30;
    assert_eq!(
        quota_breach(
            &[held("a", 1024), held("b", 2048)],
            &containers,
            quota,
            false
        ),
        None
    );
    assert!(quota_breach(&[held("a", 4096)], &containers, quota, false).is_some());
    assert_eq!(quota_breach(&[], &containers, quota, false), None);
}

#[test]
fn an_answer_of_a_container_not_inspected_is_named_by_its_id() {
    let reason = quota_breach(&[held("x", 800), held("y", 100)], &[], 512 << 20, false);
    assert_eq!(
        reason.as_deref(),
        Some("the job passed its memory quota of 512 MiB (900 MiB counted (includes fallback usage); file cache unavailable; largest: `x`, 800 MiB; containers: `x` 800 MiB (split unavailable), `y` 100 MiB (split unavailable))")
    );
}

#[test]
fn a_reading_carries_memory_peak_only_when_the_kernel_has_it() {
    let root = tree();
    let scope = "system.slice/docker-p.scope";
    group(root.path(), scope, 4 * MIB, 0, 0);
    let cgroups = Cgroups::new(root.path().into());
    assert_eq!(
        cgroups.read_at(&ids(&["p"]), Instant::now())[0]
            .1
            .memory_peak,
        None
    );
    fs::write(root.path().join(scope).join("memory.peak"), "9437184\n").unwrap();
    assert_eq!(
        cgroups.read_at(&ids(&["p"]), Instant::now())[0]
            .1
            .memory_peak,
        Some(9 * MIB)
    );
}

#[test]
fn an_attempt_keeps_at_most_its_cap_of_samples_dropping_the_oldest() {
    use crate::{docker::RunningJob, stats::SampleOutbox};
    let outbox = SampleOutbox::default();
    let container = RunningJob {
        id: "c".into(),
        name: "c".into(),
        job: "job".into(),
        service: None,
        kind: None,
    };
    for at in 1..=(2049 * 10) {
        outbox.record(&container, &Reading::default(), at, None, None);
    }
    let kept = outbox.drain("job");
    assert_eq!(kept.len(), 2048);
    assert_eq!(kept[0].ts_ms, 20, "the oldest sample (at 10) was dropped");
}

#[test]
fn an_ended_attempt_sends_the_last_reading_of_its_containers_only() {
    use crate::{docker::RunningJob, stats::SampleOutbox};
    let outbox = SampleOutbox::default();
    let mine = RunningJob {
        id: "a".into(),
        name: "a".into(),
        job: "job".into(),
        service: None,
        kind: None,
    };
    let other = RunningJob {
        id: "b".into(),
        name: "b".into(),
        job: "other".into(),
        service: None,
        kind: None,
    };
    let reading = Reading {
        cpu_usage_usec: Some(7),
        ..Reading::default()
    };
    outbox.record(&mine, &reading, 1, None, None);
    outbox.record(&other, &reading, 1, None, None);
    outbox.finish_job("job");
    let sent = outbox.drain("job");
    assert_eq!(
        (sent.len(), sent[0].final_sample, sent[0].usage_usec),
        (1, true, Some(7))
    );
    assert_eq!(
        outbox.drain("other"),
        Vec::<crate::WireSample>::new(),
        "the other attempt still runs"
    );
}

#[test]
fn only_take_samples_empties_the_outbox() {
    let _fake = crate::MockEngine::install();
    let dir =
        tempfile::tempdir_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp")).unwrap();
    let runner =
        crate::Runner::new(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let container = crate::docker::RunningJob {
        id: "c".into(),
        name: "c".into(),
        job: "job".into(),
        service: None,
        kind: None,
    };
    for at in 1..=10 {
        runner
            .sampled
            .samples
            .record(&container, &Reading::default(), at, None, None);
    }
    assert_eq!(runner.take_samples("job").len(), 1);
    assert_eq!(runner.take_samples("job"), Vec::<crate::WireSample>::new());
}

#[test]
fn a_reading_without_cpu_keeps_the_last_successful_cpu_for_the_final_sample() {
    use crate::{docker::RunningJob, stats::SampleOutbox};
    let outbox = SampleOutbox::default();
    let container = RunningJob {
        id: "c".into(),
        name: "c".into(),
        job: "job".into(),
        service: None,
        kind: None,
    };
    let good = Reading {
        cpu_usage_usec: Some(30),
        memory: 1,
        ..Reading::default()
    };
    let no_cpu = Reading {
        cpu_usage_usec: None,
        memory: 2,
        ..Reading::default()
    };
    outbox.record(&container, &good, 1, None, None);
    outbox.record(&container, &no_cpu, 2, None, None);
    outbox.finish_missing(&[]);
    let last = outbox.drain("job");
    assert_eq!(
        (
            last[0].ts_ms,
            last[0].memory_usage,
            last[0].usage_usec,
            last[0].final_sample
        ),
        (2, 1, Some(30), true)
    );
}

#[test]
fn engine_poll_stalled_tracks_fresh_listings_and_failures() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(root.path().to_owned(), crate::RunnerConfig::default()).unwrap();
    let limit = Duration::from_secs(30);

    // Before the first sample pass, or with zero limit, never reports stalled.
    assert!(runner.engine_poll_stalled(limit).is_none());
    assert!(runner.engine_poll_stalled(Duration::ZERO).is_none());

    // First sample fails to list containers: anchor falls back to started timestamp.
    fake.on_call(|_, op| {
        op.starts_with("list_containers")
            .then(|| Err(std::io::Error::other("frozen")))
    });
    let t0_before = crate::runner::now();
    runner.sample_stats();
    let t0_after = crate::runner::now();
    assert!(runner
        .engine_poll_stalled_at(limit, t0_before + 29_999)
        .is_none());
    let stalled = runner
        .engine_poll_stalled_at(limit, t0_after + 30_000)
        .unwrap();
    assert!(stalled >= limit);

    // Once container listing succeeds, engine_poll_ok_ms advances and clears the stall.
    fake.on_call(|_, _| None);
    let t1_before = crate::runner::now();
    runner.sample_stats();
    let t1_after = crate::runner::now();
    assert!(runner
        .engine_poll_stalled_at(limit, t1_before + 10_000)
        .is_none());
    assert!(runner
        .engine_poll_stalled_at(limit, t1_after + 30_000)
        .is_some());
}

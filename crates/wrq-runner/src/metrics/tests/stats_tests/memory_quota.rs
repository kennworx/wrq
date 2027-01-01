fn held(id: &str, mib: u64) -> (String, Reading) {
    (
        id.into(),
        Reading {
            cpu_millis: 0,
            cpu_sampled_at: None,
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
        outbox.record(
            &container,
            &Reading::default(),
            wrq_core::UnixMillis::from_millis(at),
            None,
            None,
        );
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
    let at = wrq_core::UnixMillis::from_millis(1);
    outbox.record(&mine, &reading, at, None, None);
    outbox.record(&other, &reading, at, None, None);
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
        runner.sampled.samples.record(
            &container,
            &Reading::default(),
            wrq_core::UnixMillis::from_millis(at),
            None,
            None,
        );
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
    let ms = wrq_core::UnixMillis::from_millis;
    outbox.record(&container, &good, ms(1), None, None);
    outbox.record(&container, &no_cpu, ms(2), None, None);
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
    assert_eq!(
        runner.engine_stall_in(limit, crate::clock::std_instant()),
        limit
    );
    assert_eq!(
        runner.engine_stall_in(Duration::ZERO, crate::clock::std_instant()),
        Duration::MAX
    );

    // First sample fails to list containers: anchor falls back to started timestamp.
    fake.on_call(|_, op| {
        op.starts_with("list_containers")
            .then(|| Err(std::io::Error::other("frozen")))
    });
    let t0_before = crate::clock::std_instant();
    runner.sample_stats();
    let t0_after = crate::clock::std_instant();
    assert!(runner
        .engine_poll_stalled_at(limit, t0_before + Duration::from_millis(29_999))
        .is_none());
    let stalled = runner
        .engine_poll_stalled_at(limit, t0_after + limit)
        .unwrap();
    assert!(stalled >= limit);
    assert_eq!(
        runner.engine_stall_in(limit, t0_after + limit),
        Duration::ZERO
    );

    // Once container listing succeeds, the anchor advances and clears the stall.
    fake.on_call(|_, _| None);
    let t1_before = crate::clock::std_instant();
    runner.sample_stats();
    let t1_after = crate::clock::std_instant();
    let recheck = t1_after + Duration::from_secs(10);
    assert!(runner.engine_stall_in(limit, recheck) <= Duration::from_secs(20));
    assert!(
        runner.engine_stall_in(limit, t1_before + Duration::from_secs(10))
            >= Duration::from_secs(20)
    );
    assert!(runner
        .engine_poll_stalled_at(limit, t1_before + Duration::from_secs(10))
        .is_none());
    assert!(runner
        .engine_poll_stalled_at(limit, t1_after + limit)
        .is_some());
    assert!(runner
        .engine_poll_stalled_at(Duration::ZERO, t1_after + limit)
        .is_none());
}

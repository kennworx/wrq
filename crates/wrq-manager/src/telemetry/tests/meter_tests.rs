use crate::meter::{bound, Meter};
use wrq_core::UnixMillis;

#[test]
fn usage_is_integrated_over_the_time_between_samples() {
    let mut meter = Meter::default();
    // The first sample only starts the clock.
    meter.used(10_000, 2000, 4 << 30);
    assert_eq!((meter.cpu_ms, meter.mem_mib_ms), (0, 0));
    // Two CPUs and 4 GiB for two seconds: 4 CPU-seconds, 4096 MiB for 2000 ms.
    meter.used(12_000, 2000, 4 << 30);
    assert_eq!(meter.cpu_ms, 4000);
    assert_eq!(meter.mem_mib_ms, 4096 * 2000);
    // A long silence (a paused job, a restart) counts for at most one step.
    meter.used(312_000, 1000, 1 << 30);
    assert_eq!(meter.cpu_ms, 34_000);
    assert_eq!(meter.used_at_ms, 312_000);
}

#[test]
fn meter_keeps_integer_rounding_saturation_and_backward_clock_behavior() {
    let mut meter = Meter::default();
    meter.used(5, 0, 0);
    meter.used(8, 999, (2 << 20) - 1);
    assert_eq!((meter.cpu_ms, meter.mem_mib_ms), (2, 3));
    meter.used(6, u64::MAX, u64::MAX);
    assert_eq!(
        (meter.cpu_ms, meter.mem_mib_ms, meter.used_at_ms),
        (2, 3, 6)
    );
    meter.mem_mib_ms = u64::MAX - 1;
    meter.used(8, u64::MAX, 1 << 20);
    assert_eq!(meter.cpu_ms, 2 + u64::MAX / 1000);
    assert_eq!(meter.mem_mib_ms, u64::MAX);
}

#[test]
fn a_wait_extends_while_the_reason_holds_and_a_new_span_starts_when_it_changes_or_lapses() {
    let mut meter = Meter::default();
    meter.waited(UnixMillis::from_millis(1000), true);
    meter.waited(UnixMillis::from_millis(6000), true);
    assert_eq!(meter.waits.len(), 1);
    assert_eq!((meter.waits[0].from_ms, meter.waits[0].to_ms), (1000, 6000));
    meter.waited(UnixMillis::from_millis(11_000), false);
    assert_eq!(meter.waits.len(), 2);
    assert!(!meter.waits[1].memory);
    // Not seen for a long while: the job was not waiting in between.
    meter.waited(UnixMillis::from_millis(500_000), false);
    assert_eq!(meter.waits.len(), 3);
    assert_eq!(meter.noted_ms, 500_000);
}

#[test]
fn the_spans_kept_are_bounded() {
    let mut meter = Meter::default();
    for at in 0..400 {
        meter.waited(UnixMillis::from_millis(at * 1_000_000), true);
    }
    assert_eq!(meter.waits.len(), 200);
    assert_eq!(meter.waits[199].from_ms, 399_000_000);
}

#[test]
fn only_memory_and_cpu_reasons_count_as_the_host_being_bound() {
    assert_eq!(bound("memory (6 GiB needed, 2 GiB free)"), Some(true));
    assert_eq!(
        bound("memory (6 GiB needed, 2 GiB free) on host1; CPUs on mac"),
        Some(true)
    );
    assert_eq!(bound("CPUs"), Some(false));
    assert_eq!(
        bound("home CPUs; lending blocked: j1 of the other side would use them"),
        Some(false)
    );
    // A pool joins one reason per host in host-name order: the memory reason counts wherever it is.
    assert_eq!(
        bound("CPUs on mac; memory (6 GiB needed, 2 GiB free) on host1"),
        Some(true)
    );
    assert_eq!(
        bound("runner unavailable on mac; memory (6 GiB needed, 2 GiB free) on host1"),
        Some(true)
    );
    assert_eq!(
        bound("runner unavailable on mac; CPUs on host1"),
        Some(false)
    );
    assert_eq!(bound("disk space"), None);
    assert_eq!(bound("runner unavailable on mac"), None);
    assert_eq!(bound("an earlier job in the queue"), None);
}

#[test]
fn a_job_waiting_for_memory_is_noted_every_few_seconds_and_a_job_with_room_is_not() {
    use crate::manager_tests::submission;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    // 192 MiB usable: one 128 MiB job fits, the second waits for memory.
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1,2]\n[memory]\ntotal='1GiB'\nreserve='832MiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    for id in ["job-1", "job-2"] {
        let mut declaration = submission();
        declaration.id = id.into();
        coordinator.submit(&declaration, 1).unwrap();
    }
    coordinator.state.ledger.admit_next().unwrap();
    coordinator.note_waits(10_000);
    let waits =
        |coordinator: &crate::Manager<_>, id: &str| coordinator.state.jobs[id].meter.waits.clone();
    assert!(
        waits(&coordinator, "job-1").is_empty(),
        "the admitted job waits for nothing"
    );
    let spans = waits(&coordinator, "job-2");
    assert_eq!(
        (spans.len(), spans[0].memory, spans[0].from_ms),
        (1, true, 10_000)
    );
    // Looked at again only after a few seconds.
    coordinator.note_waits(12_000);
    assert_eq!(waits(&coordinator, "job-2")[0].to_ms, 10_000);
    coordinator.note_waits(16_000);
    assert_eq!(waits(&coordinator, "job-2")[0].to_ms, 16_000);
}

#[test]
fn an_observed_attempt_adds_its_use_to_the_job_meter() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        1000,
    )
    .unwrap();
    let submission = crate::manager_tests::tla_submission();
    let id = submission.id.clone();
    coordinator.submit(&submission, 1).unwrap();
    assert_eq!(
        coordinator.state.jobs[&id].meter.used_at_ms, 0,
        "nothing used before it runs"
    );
    let mut attempt = crate::level_facts_tests::attempt_after(&id, 0, &[]);
    attempt.usage.cpu_millis = 2000;
    attempt.usage.memory = 1 << 30;
    attempt.usage.cpu_sampled_at_ms = Some(crate::service::now());
    coordinator.observed(&id, Ok(attempt), false).unwrap();
    assert!(
        coordinator.state.jobs[&id].meter.used_at_ms > 1_000_000_000_000,
        "the sample's time is kept"
    );
}

#[test]
fn live_cpu_reading_advances_only_on_new_samples_and_cleanup_is_not_running() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.admit_next().unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.started_ms = 1_000;
    let mut value = serde_json::to_value(attempt).unwrap();
    value["forgejo_cleanup"] = serde_json::json!({
        "containers": [], "volumes": [], "prepared": false, "reported": false,
    });
    value["usage"]["cpu_millis"] = 1500.into();
    let mut observe = |sampled_at_ms, reason: Option<&str>| {
        value["usage"]["cpu_sampled_at_ms"] = serde_json::json!(sampled_at_ms);
        value["usage"]["cpu_reading_reason"] = serde_json::json!(reason);
        value["usage"]["cpu_reading_partial"] = serde_json::json!(reason.is_some());
        coordinator
            .observed(
                "job-1",
                Ok(serde_json::from_value(value.clone()).unwrap()),
                false,
            )
            .unwrap();
        let job = &coordinator.state.jobs["job-1"];
        (job.meter.cpu_ms, job.meter.used_at_ms)
    };
    assert_eq!(observe(10_000, None), (0, 10_000));
    assert_eq!(observe(20_000, None), (15_000, 20_000));
    assert_eq!(
        observe(20_000, Some("container workflow has no CPU rate")),
        (15_000, 20_000),
        "same partial reading"
    );
    let job = &coordinator.state.jobs["job-1"];
    assert_eq!(job.attempt.as_ref().unwrap().series.len(), 2);
    let row = crate::http_views::job_at(&coordinator.state, job, "test", false, 21_000).unwrap();
    assert_eq!(
        row["cpu_reading_reason"],
        "container workflow has no CPU rate"
    );
    assert_eq!(row["cpu_reading_partial"], true);

    value["phase"] = "Ended".into();
    value["cleaned"] = false.into();
    coordinator
        .observed("job-1", Ok(serde_json::from_value(value).unwrap()), false)
        .unwrap();
    let job = &coordinator.state.jobs["job-1"];
    assert_eq!(job.public().phase, wrq_runner::Phase::Stopping);
    let row = crate::http_views::job(&coordinator.state, job, "test", false).unwrap();
    assert_eq!(row["state"], "stopping");
    assert_eq!(row["cleaning_up"], true);
    assert!(row.get("cpu_series").is_none());
    assert!(row.get("cpu_reading_reason").is_none());
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    assert_eq!(job.meter.used_at_ms, 20_000);
}

// r[verify storage.sample-separation]
#[test]
fn an_observed_attempts_samples_go_to_the_metric_store_not_the_state() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = crate::Manager::open(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        1000,
    )
    .unwrap();
    let submission = crate::manager_tests::tla_submission();
    let id = submission.id.clone();
    coordinator.submit(&submission, 1).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after(&id, 0, &[]);
    attempt.usage.samples = vec![wrq_runner::WireSample {
        container_id: "c1".into(),
        job_id: id.clone(),
        ts_ms: 5000,
        cpu_usage: 250,
        memory_usage: 1 << 20,
        ..wrq_runner::WireSample::default()
    }];
    coordinator.observed(&id, Ok(attempt), false).unwrap();
    let status = coordinator.state.jobs[&id].attempt.as_ref().unwrap();
    assert!(
        status.usage.samples.is_empty(),
        "samples stay out of the saved state"
    );
    drop(coordinator);
    let store =
        crate::sample_store::SqliteSampleStore::open(&dir.path().join(crate::sample_store::FILE))
            .unwrap();
    let container = crate::sample_store::ContainerId {
        container_id: "c1".into(),
        job_id: id,
    };
    let kept = crate::sample_store::SampleStore::read(&store, &container, 0, 10_000).unwrap();
    assert_eq!((kept.len(), kept[0].cpu_usage), (1, 0.25));
}

use crate::http_tests::Fixture;
use crate::meter::Wait;
use crate::stats::{cpu_count, numbers, percentile, size_rank, totals, Finished, Window};
use serde_json::{json, Value};

fn run(name: &str, outcome: &'static str, declared: f64, peak: f64, running_s: f64) -> Finished {
    Finished {
        id: format!("{name}-{outcome}"),
        kind: "container".into(),
        name: name.into(),
        size: "container".into(),
        project: "wrq".into(),
        forge_name: None,
        outcome: outcome.into(),
        ended_ms: 0,
        declared_gib: declared,
        cpus: 2,
        peak_gib: peak,
        peak_cpus: 1.5,
        running_s,
        cap_s: None,
        wait_s: Some(0.0),
        metered: true,
        used_cpu_s: 0.0,
        used_gib_s: 0.0,
    }
}

#[test]
fn stats_window_uses_retained_samples_and_allocation_records() {
    use crate::allocation_snapshot::{AllocationFigures, AllocationSnapshot};
    use crate::sample_store::{ContainerId, Sample, SampleStore, SqliteSampleStore};
    let fixture = Fixture::with_state(|_| {});
    let store = SqliteSampleStore::open(&fixture.root.path().join("samples.sqlite")).unwrap();
    let now = crate::service::now();
    let timestamp = now - 10_000;
    // One reading per host, plus a second reading on the later host for its counter delta.
    let samples = [("fixture", 0, 1_u32), ("later", 5000, 2)].map(|(host, offset, usage)| Sample {
        container: ContainerId {
            container_id: host.into(),
            job_id: host.into(),
        },
        ts_ms: i64::try_from(timestamp + offset).unwrap(),
        cpu_usage: f64::from(usage),
        memory_usage: u64::from(usage) << 30,
        job_name: None,
        source_project: None,
        kind: None,
        host: Some(host.into()),
        pool: None,
        service: None,
        cpu_throttled_usec: Some(0),
        cpu_pressure_usec: None,
        host_cpu_pressure: Vec::new(),
        final_cpu_usec: None,
        final_sample: false,
        interval_ms: None,
        reading_count: None,
        cpu_max: None,
        memory_max: None,
        memory_peak: None,
    });
    store.write_batch(&samples).unwrap();
    let mut later = samples.last().unwrap().clone();
    later.ts_ms += 1000;
    later.cpu_throttled_usec = Some(3_000_000);
    store.write(&later).unwrap();
    for (time, ratio) in [(timestamp, 0.5), (timestamp + 5000, 1.5)] {
        let figures = AllocationFigures {
            declared_cpus: 2,
            used_cpu_millis: if ratio < 1.0 { 1000 } else { 3000 },
            used_memory: if ratio < 1.0 { 1024 } else { 3072 },
            ratio: Some(ratio),
            ..Default::default()
        };
        store
            .record_allocation(&AllocationSnapshot {
                ts_ms: time,
                host_name: "fixture".into(),
                host: figures.clone(),
                pool: Some(figures),
                cpu_waiting: 2,
                memory_waiting: 3,
            })
            .unwrap();
    }
    for (ts_ms, pool) in [
        (timestamp, None),
        (timestamp + 5000, Some(AllocationFigures::default())),
    ] {
        store
            .record_allocation(&AllocationSnapshot {
                ts_ms,
                host_name: "later".into(),
                host: AllocationFigures::default(),
                pool,
                cpu_waiting: 0,
                memory_waiting: 0,
            })
            .unwrap();
    }
    let (_, body) = fixture.get("/api/v1/stats?window=all");
    assert!((body["totals"]["used_cpu_h"].as_f64().unwrap() - 25.0 / 3600.0).abs() < 1e-8);
    assert_sampled_host_totals(&body);
    assert_eq!(body["metrics"]["samples_since_ms"], timestamp);
    assert_eq!(body["metrics"]["allocations_since_ms"], timestamp);
    assert_eq!(body["metrics"]["allocations"][0]["ratio"]["mean"], 1.0);
    assert_eq!(body["metrics"]["allocations"][1]["ratio"]["max"], 1.5);
    let rows = body["metrics"]["allocations"].as_array().unwrap();
    assert_eq!(
        rows.iter().filter(|row| row["host"] == "fixture").count(),
        2
    );
    for row in rows.iter().filter(|row| row["host"] == "fixture") {
        assert_eq!(row["used_cpu_millis"]["mean"], 2000.0);
        assert_eq!(row["used_cpu_millis"]["max"], 3000.0);
        assert_eq!(row["used_memory"]["mean"], 2048.0);
        assert_eq!(row["used_memory"]["max"], 3072.0);
        assert_eq!(row["since_ms"], timestamp);
    }
    for row in rows.iter().filter(|row| row["host"] == "later") {
        let expected = if row["scope"] == "host" {
            timestamp
        } else {
            timestamp + 5000
        };
        assert_eq!(row["since_ms"], expected);
    }
    assert_eq!(body["metrics"]["sample_hosts"][0]["since_ms"], timestamp);
    assert_eq!(
        body["metrics"]["sample_hosts"][1]["since_ms"],
        timestamp + 5000
    );
    let (_, week) = fixture.get("/api/v1/stats?window=7d");
    assert_eq!(week["totals"]["used_cpu_h"], body["totals"]["used_cpu_h"]);
}

#[test]
fn stats_pool_totals_report_only_attributed_samples_and_their_start() {
    use crate::sample_store::{ContainerId, Sample, SampleStore, SqliteSampleStore};
    let fixture = Fixture::with_state(|_| {});
    let store = SqliteSampleStore::open(&fixture.root.path().join("samples.sqlite")).unwrap();
    let now = i64::try_from(crate::service::now()).unwrap();
    let old = now - 5_000_000;
    let recent = now - 10_000;
    for (id, pool, time, cpu, memory, throttled) in [
        ("old", None, old, 4_u32, 5_u64, 7),
        ("lent", Some("lent"), recent, 1, 3, 2),
        ("tests", Some("tests"), recent + 1, 2, 1, 4),
    ] {
        store
            .write(&Sample {
                container: ContainerId {
                    container_id: id.into(),
                    job_id: id.into(),
                },
                ts_ms: time,
                cpu_usage: f64::from(cpu),
                memory_usage: memory << 30,
                host: Some("fixture".into()),
                pool: pool.map(str::to_owned),
                cpu_throttled_usec: Some(throttled * 1_000_000),
                job_name: None,
                source_project: None,
                kind: None,
                service: None,
                cpu_pressure_usec: None,
                host_cpu_pressure: Vec::new(),
                final_cpu_usec: None,
                final_sample: false,
                interval_ms: None,
                reading_count: None,
                cpu_max: None,
                memory_max: None,
                memory_peak: None,
            })
            .unwrap();
        if pool.is_none() {
            let (status, body) = fixture.get("/api/v1/stats?window=all");
            assert_eq!(status, 200);
            assert_eq!(body["metrics"]["pool_totals"], json!([]));
        }
    }
    let (status, body) = fixture.get("/api/v1/stats?window=all");
    assert_eq!(status, 200);
    let metrics = &body["metrics"];
    assert_eq!(metrics["sample_hosts"][0]["since_ms"], old);
    assert_eq!(metrics["host_totals"][0]["throttled_seconds"], 13.0);
    let rows = metrics["pool_totals"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (row, (pool, start, cpu, memory, throttled)) in rows.iter().zip([
        ("lent", recent, 1.0, 3.0, 2.0),
        ("tests", recent + 1, 2.0, 1.0, 4.0),
    ]) {
        assert_eq!(row["host"], "fixture");
        assert_eq!(row["pool"], pool);
        assert_eq!(row["since_ms"], start);
        assert!((row["cpu_hours"].as_f64().unwrap() * 720.0 - cpu).abs() < 1e-9);
        assert!((row["memory_gib_hours"].as_f64().unwrap() * 720.0 - memory).abs() < 1e-9);
        assert_eq!(row["throttled_seconds"], throttled);
    }
    let (_, hour) = fixture.get("/api/v1/stats?window=1h");
    assert_eq!(hour["metrics"]["pool_totals"], metrics["pool_totals"]);
    store.retain(now + 120_000, 60_000, 86_400_000).unwrap();
    let (_, rolled) = fixture.get("/api/v1/stats?window=all");
    let lent = &rolled["metrics"]["pool_totals"][0];
    assert_eq!(lent["since_ms"], recent.div_euclid(60_000) * 60_000);
    assert_eq!(lent["cpu_hours"], rows[0]["cpu_hours"]);
    assert_eq!(lent["memory_gib_hours"], rows[0]["memory_gib_hours"]);
    assert_eq!(lent["throttled_seconds"], Value::Null);
}

#[test]
fn new_containers_report_throttling_by_host_and_overall() {
    use crate::sample_store::{ContainerId, Sample, SampleStore, SqliteSampleStore};
    let fixture = Fixture::with_state(|_| {});
    let store = SqliteSampleStore::open(&fixture.root.path().join("samples.sqlite")).unwrap();
    let now = i64::try_from(crate::service::now()).unwrap();
    for (host, counter) in [("one", 2_000_000), ("two", 3_000_000)] {
        store
            .write(&Sample {
                container: ContainerId {
                    container_id: host.into(),
                    job_id: host.into(),
                },
                ts_ms: now - 1000,
                cpu_usage: 1.0,
                memory_usage: 1,
                job_name: None,
                source_project: None,
                kind: None,
                host: Some(host.into()),
                pool: None,
                service: None,
                cpu_throttled_usec: Some(counter),
                cpu_pressure_usec: None,
                host_cpu_pressure: Vec::new(),
                memory_peak: None,
                final_cpu_usec: None,
                final_sample: false,
                interval_ms: None,
                reading_count: None,
                cpu_max: None,
                memory_max: None,
            })
            .unwrap();
    }
    let (_, body) = fixture.get("/api/v1/stats?window=1h");
    let hosts = body["metrics"]["host_totals"].as_array().unwrap();
    assert_eq!(hosts[0]["throttled_seconds"], 2.0);
    assert_eq!(hosts[1]["throttled_seconds"], 3.0);
    assert_eq!(body["metrics"]["throttled_seconds"], 5.0);
}

#[test]
fn retained_rollups_do_not_report_throttling_as_zero() {
    use crate::sample_store::{ContainerId, Sample, SampleStore, SqliteSampleStore};
    let fixture = Fixture::with_state(|_| {});
    let store = SqliteSampleStore::open(&fixture.root.path().join("samples.sqlite")).unwrap();
    let now = crate::service::now();
    let time = i64::try_from(now - 7_200_000).unwrap();
    let row = Sample {
        container: ContainerId {
            container_id: "c".into(),
            job_id: "j".into(),
        },
        ts_ms: time,
        cpu_usage: 1.0,
        memory_usage: 1 << 30,
        job_name: None,
        source_project: None,
        kind: None,
        host: Some("fixture".into()),
        pool: None,
        service: None,
        cpu_throttled_usec: Some(3_000_000),
        cpu_pressure_usec: None,
        host_cpu_pressure: Vec::new(),
        memory_peak: None,
        final_cpu_usec: None,
        final_sample: false,
        interval_ms: None,
        reading_count: None,
        cpu_max: None,
        memory_max: None,
    };
    store.write(&row).unwrap();
    store
        .retain(i64::try_from(now).unwrap(), 3_600_000, 86_400_000)
        .unwrap();
    let (_, body) = fixture.get("/api/v1/stats?window=all");
    assert_eq!(
        body["metrics"]["host_totals"][0]["throttled_seconds"],
        Value::Null
    );
    assert_eq!(body["metrics"]["throttled_seconds"], Value::Null);
    let mut recent = row;
    recent.ts_ms = i64::try_from(now - 1000).unwrap();
    recent.cpu_throttled_usec = Some(5_000_000);
    store.write(&recent).unwrap();
    let (_, recent_window) = fixture.get("/api/v1/stats?window=1h");
    assert_eq!(
        recent_window["metrics"]["host_totals"][0]["throttled_seconds"],
        0.0
    );
    assert_eq!(recent_window["metrics"]["throttled_seconds"], 0.0);
}

#[test]
fn throttling_uses_zero_when_history_expired_and_missing_counters_are_unknown() {
    use crate::sample_store::{ContainerId, Sample, SampleStore, SqliteSampleStore};
    let fixture = Fixture::with_state(|_| {});
    let store = SqliteSampleStore::open(&fixture.root.path().join("samples.sqlite")).unwrap();
    let now = i64::try_from(crate::service::now()).unwrap();
    let mut row = Sample {
        container: ContainerId {
            container_id: "c".into(),
            job_id: "j".into(),
        },
        ts_ms: now - 172_800_000,
        cpu_usage: 1.0,
        memory_usage: 1 << 30,
        job_name: None,
        source_project: None,
        kind: None,
        host: Some("expired".into()),
        pool: None,
        service: None,
        cpu_throttled_usec: Some(3_000_000),
        cpu_pressure_usec: None,
        host_cpu_pressure: Vec::new(),
        memory_peak: None,
        final_cpu_usec: None,
        final_sample: false,
        interval_ms: None,
        reading_count: None,
        cpu_max: None,
        memory_max: None,
    };
    store.write(&row).unwrap();
    store.retain(now, 3_600_000, 86_400_000).unwrap();
    row.ts_ms = now - 1000;
    row.cpu_throttled_usec = Some(8_000_000);
    store.write(&row).unwrap();
    row.ts_ms += 1;
    row.cpu_throttled_usec = Some(0);
    store.write(&row).unwrap();
    row.container.container_id = "missing".into();
    row.host = Some("missing".into());
    row.cpu_throttled_usec = None;
    store.write(&row).unwrap();
    let (_, body) = fixture.get("/api/v1/stats?window=1h");
    let hosts = body["metrics"]["host_totals"].as_array().unwrap();
    assert_eq!(
        hosts.iter().find(|item| item["host"] == "missing").unwrap()["throttled_seconds"],
        Value::Null
    );
    assert_eq!(
        hosts.iter().find(|item| item["host"] == "expired").unwrap()["throttled_seconds"],
        8.0
    );
    assert_eq!(body["metrics"]["throttled_seconds"], Value::Null);
}

fn assert_sampled_host_totals(body: &Value) {
    assert!(
        (body["metrics"]["sampled_memory_gib_h"].as_f64().unwrap() - 25.0 / 3600.0).abs() < 1e-8
    );
    let hosts = body["metrics"]["host_totals"].as_array().unwrap();
    let fixture_host = hosts.iter().find(|row| row["host"] == "fixture").unwrap();
    let later_host = hosts.iter().find(|row| row["host"] == "later").unwrap();
    assert!((fixture_host["cpu_hours"].as_f64().unwrap() - 5.0 / 3600.0).abs() < 1e-8);
    assert!((later_host["memory_gib_hours"].as_f64().unwrap() - 20.0 / 3600.0).abs() < 1e-8);
    assert_eq!(later_host["throttled_seconds"], 3.0);
}

#[test]
fn allocation_windows_report_missing_and_reset_counters() {
    use crate::allocation_snapshot::{AllocationFigures, AllocationSnapshot};
    use crate::sample_store::{SampleStore, SqliteSampleStore};
    let fixture = Fixture::with_state(|_| {});
    let store = SqliteSampleStore::open(&fixture.root.path().join("samples.sqlite")).unwrap();
    let (_, empty) = fixture.get("/api/v1/stats?window=all");
    assert_eq!(empty["metrics"]["host_totals"], json!([]));
    assert_eq!(empty["metrics"]["sampled_memory_gib_h"], Value::Null);
    assert_eq!(empty["metrics"]["allocations"], json!([]));
    assert_eq!(empty["metrics"]["allocations_since_ms"], Value::Null);
    let now = crate::service::now();
    for (ts, cpus, ratio, reclaims, failed_reclaims, freezes, frozen_usec) in [
        (now - 10_000, 2, 0.5, 10, 5, 4, 100),
        (now - 5_000, 4, 1.5, 3, 9, 6, 40),
    ] {
        store
            .record_allocation(&AllocationSnapshot {
                ts_ms: ts,
                host_name: "fixture".into(),
                host: AllocationFigures {
                    declared_cpus: cpus,
                    ratio: Some(ratio),
                    reclaims,
                    failed_reclaims,
                    freezes,
                    frozen_usec,
                    brake_held_ms: ts - (now - 12_000),
                    brake_held_admissions: cpus as u64,
                    ..Default::default()
                },
                pool: Some(AllocationFigures {
                    overbooked_ms: ts - (now - 10_000),
                    overbooked_admissions: cpus as u64 / 2,
                    ..Default::default()
                }),
                cpu_waiting: 2,
                memory_waiting: 3,
            })
            .unwrap();
    }
    let (_, body) = fixture.get("/api/v1/stats?window=all");
    assert_eq!(body["metrics"]["host_totals"], json!([]));
    assert_eq!(body["metrics"]["sampled_memory_gib_h"], Value::Null);
    let row = &body["metrics"]["allocations"][0];
    assert_eq!(row["scope"], "host");
    assert_eq!(row["declared_cpus"]["mean"], 3.0);
    assert_eq!(row["declared_cpus"]["max"], 4.0);
    assert_eq!(row["ratio"]["mean"], 1.0);
    assert_eq!(row["ratio"]["max"], 1.5);
    assert_eq!(row["reclaims"], 3);
    assert_eq!(row["failed_reclaims"], 4);
    assert_eq!(row["brake_held_ms"], 5000);
    assert_eq!(row["brake_held_admissions"], 2);
    assert_eq!(row["freezes"], 2);
    assert_eq!(row["frozen_usec"], 40);
    let pool = &body["metrics"]["allocations"][1];
    assert_eq!(pool["scope"], "pool");
    assert_eq!(pool["overbooked_ms"], 5000);
    assert_eq!(pool["overbooked_admissions"], 1);
    store
        .record_allocation(&AllocationSnapshot {
            ts_ms: now - 7_200_000,
            host_name: "old".into(),
            host: AllocationFigures::default(),
            pool: None,
            cpu_waiting: 0,
            memory_waiting: 0,
        })
        .unwrap();
    let (_, hour) = fixture.get("/api/v1/stats?window=1h");
    assert_eq!(hour["metrics"]["allocations_since_ms"], now - 7_200_000);
    assert_eq!(hour["metrics"]["allocations"].as_array().unwrap().len(), 2);
}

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

/// Four ended container jobs, each one minute running after two minutes in the queue,: `gate` passed twice and failed once (`wrq`), `lint` passed (`other`).
/// the last one ended two hours ago. Memory declared 128 MiB each; peaks 64, 64, 128 and 32 MiB.
fn ended_jobs() -> Fixture {
    ended_jobs_with(|_| {})
}

fn ended_jobs_with(configure: impl FnOnce(&mut crate::State)) -> Fixture {
    Fixture::with_state(|coordinator| {
        let now = crate::service::now();
        let template = coordinator.state.jobs["job-1"].clone();
        let rows = [
            ("job-1", "wrq", wrq_runner::Outcome::Passed, 4, 64),
            ("job-2", "wrq", wrq_runner::Outcome::Passed, 6, 64),
            ("job-3", "wrq", wrq_runner::Outcome::Failed(1), 8, 128),
            ("job-4", "other", wrq_runner::Outcome::Passed, 120, 32),
        ];
        for (id, project, outcome, minutes_ago, peak_mib) in rows {
            let mut job = ended_job(
                &template,
                id,
                project,
                outcome,
                now - minutes_ago * 60_000,
                peak_mib,
            );
            job.forgejo = (id == "job-1").then(crate::http_tests::forgejo_source);
            // The oldest job ran before the meter was kept.
            if id == "job-4" {
                job.meter = crate::meter::Meter::default();
            }
            coordinator.state.jobs.insert(id.into(), job);
        }
        configure(&mut coordinator.state);
    })
}

fn ended_job(
    template: &crate::Job,
    id: &str,
    project: &str,
    outcome: wrq_runner::Outcome,
    ended: u64,
    peak_mib: u64,
) -> crate::Job {
    let mut job = template.clone();
    job.id = id.into();
    job.source.project = project.into();
    job.phase = wrq_runner::Phase::Ended;
    job.outcome = Some(outcome);
    job.submitted_ms = ended - 180_000;
    job.ended_ms = Some(ended);
    job.meter.used_at_ms = ended;
    job.meter.cpu_ms = 60_000;
    job.meter.mem_mib_ms = peak_mib * 60_000;
    job.attempt = Some(
        serde_json::from_value(json!({
            "host":"fixture", "started_ms":ended - 60_000, "ended_ms":ended, "memory_limit":134_217_728,
            "usage":{"cpu_millis":0,"peak_cpu_millis":1500,"memory":0,"peak_memory":peak_mib << 20},
            "last_output_ms":null,"steps":[],"diagnostics":[]
        }))
        .unwrap(),
    );
    job
}

fn names(body: &Value) -> Vec<(String, Value)> {
    body["names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| (row["name"].as_str().unwrap().to_owned(), row.clone()))
        .collect()
}

#[test]
fn history_contract_matches_ended_jobs_http_answers() {
    let fixture = ended_jobs();
    for (query, total, count) in [
        ("", 4, 4),
        ("?project=wrq&limit=1&offset=1", 3, 1),
        ("?kind=container&outcome=failed", 1, 1),
        ("?worktree=%2Fa&from=0", 4, 4),
        ("?worktree=%2Fa&from=0&to=1", 0, 0),
    ] {
        let (status, value) = fixture.get(&format!("/api/v1/history{query}"));
        assert_eq!(status, 200);
        assert_eq!(value["total"], total);
        assert_eq!(value["jobs"].as_array().unwrap().len(), count);
        if query.is_empty() {
            let jobs = value["jobs"].as_array().unwrap();
            let ci = jobs.iter().find(|job| job["id"] == "job-1").unwrap();
            assert_eq!(ci["forgejo"]["project"], "sergey/ruex");
            assert_eq!(ci["forgejo"]["run"], 2739);
            let other = jobs.iter().find(|job| job["id"] == "job-2").unwrap();
            assert!(other["forgejo"].is_null());
        }
        if query == "?project=wrq&limit=1&offset=1" {
            assert_eq!(value["jobs"][0]["id"], "job-2");
            assert_eq!(value["jobs"][0]["peak_mem_gib"], 0.0625);
        }
        let typed: wrq_api::types::History = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value, "{query}");
    }
}

#[test]
fn stats_contract_matches_ended_jobs_http_answers() {
    // Stats before !1579 (9d4bbc9a^). !1586 changed none of these fields;
    // the shared row types only gained optional forge metadata since then.
    #[derive(serde::Deserialize, serde::Serialize)]
    struct OldStats {
        window: String,
        runs: u64,
        names: Vec<wrq_api::types::StatsName>,
        overview: Vec<wrq_api::types::StatsOverview>,
        sizes: Vec<wrq_api::types::StatsSize>,
        totals: wrq_api::types::StatsTotals,
        choices: wrq_api::types::StatsChoices,
        #[serde(deserialize_with = "serde::Deserialize::deserialize")]
        metrics: Option<wrq_api::types::StatsMetrics>,
    }

    let fixture = ended_jobs();
    for (query, count) in [
        ("", 4),
        ("?project=wrq", 2),
        ("?outcome=failed", 1),
        ("?kind=tla", 0),
        ("?window=1h", 3),
    ] {
        let (status, value) = fixture.get(&format!("/api/v1/stats{query}"));
        assert_eq!(status, 200);
        assert_eq!(value["runs"], count, "{query}");
        // Filters affect matching jobs, not the three metered jobs in the host totals.
        assert_eq!(value["totals"]["runs"], 3, "{query}");
        if query.is_empty() {
            // Ledger meters do not supply CPU-hours to the HTTP response.
            assert_eq!(value["totals"]["used_cpu_h"], 0.0);
        }
        if query == "?window=1h" {
            assert!(value["totals"]["hours"].as_f64().unwrap() <= 1.0);
        }
        let typed: wrq_api::types::Stats = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(typed).unwrap(), value, "{query}");
        let old: OldStats = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(old).unwrap(), value, "{query}");
    }
}

#[test]
fn saved_finished_job_with_oversized_sidecar_caps_keeps_stats_and_detail_readable() {
    let fixture = ended_jobs_with(|state| {
        // This two-hour-old job was accepted before sidecar caps were checked against the quota.
        let job = state.jobs.get_mut("job-4").unwrap();
        job.job_file
            .push_str("\n[jobs.gate.sidecars.db]\ncpus=2\nmemory='256MiB'\n");
    });
    for (window, count) in [("all", 4), ("1h", 3)] {
        let (status, body) = fixture.get(&format!("/api/v1/stats?window={window}"));
        assert_eq!(status, 200, "{window}: {body}");
        assert_eq!(body["runs"], count, "{window}");
    }
    let (status, body) = fixture.get("/api/v1/jobs/job-4");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["id"], "job-4");
}

#[test]
fn stats_overview_groups_by_project_and_keeps_model_kinds_separate() {
    let fixture = ended_jobs_with(|state| {
        state.jobs.get_mut("job-1").unwrap().forgejo = None;
        let model_sources = [
            ("tla", "spec='Spec'"),
            ("quint", "model='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']"),
        ];
        for (kind, declaration) in model_sources {
            for (name, from, project) in [
                ("a", "job-2", "models"),
                ("b", "job-1", "models"),
                ("c", "job-1", "wrq"),
            ] {
                let mut job = state.jobs[from].clone();
                job.id = format!("{kind}-{name}");
                job.name = name.into();
                job.source.project = project.into();
                let cfgs = if kind == "tla" {
                    format!("\ncfgs=['{name}.cfg']")
                } else {
                    String::new()
                };
                job.job_file = format!("[jobs.{name}]\nkind='{kind}'\n{declaration}{cfgs}");
                job.forgejo = None;
                state.jobs.insert(job.id.clone(), job);
            }
        }
    });
    let get = |query: &str| {
        let (status, body) = fixture.get(&format!("/api/v1/stats{query}"));
        assert_eq!(status, 200, "{body}");
        body
    };
    let body = get("");
    let overview = body["overview"].as_array().expect("overview rows");
    assert_eq!(overview.len(), 6);
    assert_eq!(body["names"].as_array().unwrap().len(), 7);
    for (project, runs, latest) in [("wrq", 3, "job-1"), ("other", 1, "job-4")] {
        let row = overview
            .iter()
            .find(|row| row["project"] == project && row["kind"] == "container")
            .unwrap();
        let filtered = get(&format!("?project={project}&kind=container"));
        let mut expected = filtered["names"][0].clone();
        expected["project"] = json!(project);
        assert_eq!(row, &expected);
        assert_eq!(row["runs"], runs);
        assert_eq!(row["latest_job"], latest);
    }
    for kind in ["tla", "quint"] {
        let row = overview
            .iter()
            .find(|row| row["kind"] == kind && row["project"] == "models")
            .unwrap();
        assert!(overview
            .iter()
            .any(|row| row["kind"] == kind && row["project"] == "wrq" && row["runs"] == 1));
        assert_eq!(row["runs"], 2);
        assert_eq!(row["outcomes"], json!({"passed": 2}));
        assert_eq!(row["latest_job"], format!("{kind}-b"));
        assert_eq!(row["running_s"]["median"], 60.0);
        assert_eq!(row["wait_s"]["median"], 120.0);
        assert!(row["waste_gib_h"].as_f64().unwrap() > 0.0);
        for field in [
            "name",
            "declared_gib",
            "peak_max_gib",
            "peak_median_gib",
            "peak_p95_gib",
            "ratio",
        ] {
            assert_eq!(row.get(field), Some(&Value::Null), "{kind}.{field}");
        }
        let filtered = get(&format!("?project=models&kind={kind}"));
        assert_eq!(filtered["overview"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["overview"], json!([row]));
        assert_eq!(filtered["names"].as_array().unwrap().len(), 2);
    }
    assert_eq!(
        get("?project=other")["overview"],
        json!([overview
            .iter()
            .find(|row| row["project"] == "other")
            .unwrap()])
    );
    let recent = get("?window=1h&outcome=failed");
    assert_eq!(recent["overview"].as_array().unwrap().len(), 1);
    assert_eq!(recent["overview"][0]["latest_job"], "job-3");
    assert_eq!(get("?window=1h")["overview"].as_array().unwrap().len(), 5);
    let typed: wrq_api::types::Stats = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), body);
}

#[test]
fn stats_ci_project_names_apply_to_history_and_filters() {
    let fixture = ended_jobs_with(|state| {
        for (id, repo, project) in [
            ("job-1", 2, "repo-2"),
            ("job-3", 7, "repo-7"),
            ("job-4", 2, "sergey/ruex"),
        ] {
            let job = state.jobs.get_mut(id).unwrap();
            job.source.project = format!("repo-{repo}");
            let mut ci = crate::http_tests::forgejo_source();
            ci.repo_id = repo;
            ci.project = project.into();
            ci.resolved_repository = id == "job-4";
            job.forgejo = Some(ci);
        }
        state.jobs.get_mut("job-2").unwrap().source.project = "ruex".into();
    });
    let (_, all) = fixture.get("/api/v1/stats");
    assert!(all.get("ci_by_forge").is_none());
    assert_eq!(
        all["choices"]["projects"],
        json!(["repo-7 ci", "ruex", "ruex ci"])
    );
    for (query, project, runs) in [
        ("project=ruex+ci", "ruex ci", 2),
        ("project=ruex", "ruex", 1),
        ("project=repo-7+ci", "repo-7 ci", 1),
        ("project=ruex+ci&window=1h", "ruex ci", 1),
    ] {
        let (status, stats) = fixture.get(&format!("/api/v1/stats?{query}"));
        assert_eq!(status, 200);
        assert_eq!(stats["overview"].as_array().unwrap().len(), 1, "{query}");
        assert_eq!(stats["overview"][0]["project"], project, "{query}");
        assert_eq!(stats["overview"][0]["runs"], runs, "{query}");
    }
}

#[test]
fn stats_keep_named_forge_repositories_with_the_same_id_separate() {
    let fixture = ended_jobs_with(|state| {
        let mut config = state.ledger.config().clone();
        let forge = crate::forgejo_ci_tests::host("https://alpha.invalid", "/unused", "/unused")
            .forges
            .remove("forgejo")
            .unwrap();
        config.forges.insert("alpha".into(), forge.clone());
        config.forges.insert("beta".into(), forge);
        state.ledger.reload(config);
        for (id, name, project) in [
            ("job-1", "alpha", "owner/alpha-only"),
            ("job-2", "beta", "repo-2"),
            ("job-3", "beta", "other/shared"),
        ] {
            let job = state.jobs.get_mut(id).unwrap();
            let mut source = crate::http_tests::forgejo_source();
            source.forge_name = Some(name.into());
            source.project = project.into();
            job.forgejo = Some(source);
        }
    });
    let (status, stats) = fixture.get("/api/v1/stats");
    assert_eq!(status, 200, "{stats}");
    assert_eq!(
        stats["ci_by_forge"],
        json!([
            {"forge_name":"alpha", "runs":1, "outcomes":{"passed":1}},
            {"forge_name":"beta", "runs":2, "outcomes":{"passed":1,"failed":1}}
        ])
    );
    let (_, filtered) = fixture.get("/api/v1/stats?project=beta%3A+shared+ci");
    assert_eq!(filtered["runs"], 2);
    assert_eq!(filtered["overview"][0]["project"], "beta: shared ci");
    assert_eq!(filtered["overview"][0]["runs"], 2);
}

#[test]
fn the_stats_answer_groups_ended_jobs_by_name_and_by_size() {
    let fixture = ended_jobs();
    let (status, body) = fixture.get("/api/v1/stats");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["window"], "all");
    assert_eq!(body["runs"], 4);
    let rows = names(&body);
    assert_eq!(rows.len(), 1, "one job name: {body}");
    let (name, row) = &rows[0];
    assert_eq!(
        name,
        &fixture.get("/api/v1/jobs/job-1").1["name"]
            .as_str()
            .unwrap()
    );
    assert_eq!(row["kind"], "container");
    assert_eq!(row["runs"], 4);
    assert_eq!(row["outcomes"], json!({"passed":3, "failed":1}));
    assert_eq!(row["declared_gib"], 0.125);
    assert_eq!(row["peak_max_gib"], 0.125);
    assert_eq!(row["ratio"], 1.0);
    assert_eq!(row["running_s"]["median"], 60.0);
    assert_eq!(row["wait_s"]["median"], 120.0);
    assert_eq!(row["peak_cpus_max"], 1.5);
    // The page opens the name's latest job: the one that ended most recently (job-1, four minutes ago).
    assert_eq!(row["latest_job"], "job-1");
    let sizes = body["sizes"].as_array().unwrap();
    assert_eq!(sizes.len(), 1);
    assert_eq!(sizes[0]["size"], "container");
    assert_eq!(sizes[0]["runs"], 4);
}

#[test]
fn the_stats_answer_filters_by_project_kind_outcome_and_window() {
    let fixture = ended_jobs();
    let runs = |query: &str| {
        let (status, body) = fixture.get(&format!("/api/v1/stats?{query}"));
        assert_eq!(status, 200, "{body}");
        body["runs"].clone()
    };
    assert_eq!(runs("project=wrq"), 2);
    assert_eq!(runs("project=other"), 1);
    assert_eq!(runs("outcome=failed"), 1);
    assert_eq!(runs("kind=container"), 4);
    assert_eq!(runs("kind=tla"), 0);
    assert_eq!(runs("project=wrq&outcome=passed"), 1);
    // Ended 4, 6, 8 and 120 minutes ago.
    assert_eq!(runs("window=1h"), 3);
    assert_eq!(runs("window=24h"), 4);
    assert_eq!(fixture.get("/api/v1/stats?window=2d").0, 400);
}

#[test]
fn the_stats_answer_leaves_out_jobs_that_have_not_ended_or_never_ran() {
    let fixture = Fixture::with_state(|_| {});
    let (status, body) = fixture.get("/api/v1/stats");
    assert_eq!(status, 200);
    assert_eq!(body["runs"], 0);
    assert_eq!(body["names"], json!([]));
    assert_eq!(body["overview"], json!([]));
    assert_eq!(body["sizes"], json!([]));
}

/// The stats answer for `query` when the only job is a model check paused as `pause`, resumed once.
#[test]
fn stats_choices_include_older_jobs_and_are_bounded() {
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        let template = coordinator.state.jobs["job-1"].clone();
        for n in 0..5_000 {
            let mut job = template.clone();
            job.id = format!("ended-{n:05}");
            job.phase = wrq_runner::Phase::Ended;
            job.source.project = format!("project-{:04}", n % 600);
            job.ended_ms = Some(n);
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
    });
    let (status, _, bytes) = fixture.raw("GET", "/api/v1/stats");
    assert_eq!(status, 200);
    assert!(bytes.len() < 30_000);
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    let projects = value["choices"]["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 500);
    assert_eq!(projects[0], "project-0000");
    assert_eq!(value["choices"]["kinds"][0], "container");
    assert_eq!(value["choices"]["truncated"], true);
}

#[test]
fn stats_choices_omit_oversized_projects_and_flag_the_omission() {
    let fixture = crate::http_tests::Fixture::with_state(|coordinator| {
        coordinator
            .state
            .jobs
            .get_mut("job-1")
            .unwrap()
            .source
            .project = "x".repeat(129);
    });
    let (status, value) = fixture.get("/api/v1/stats");
    assert_eq!(status, 200);
    assert_eq!(value["choices"]["projects"], serde_json::json!([]));
    assert_eq!(value["choices"]["truncated"], true);
    assert_eq!(fixture.get("/api/v1/stats").1["choices"], value["choices"]);
}

fn paused_check_fixture(pause: wrq_runner::Pause) -> Fixture {
    Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let mut request = crate::Request::new("submit");
        request.submission = Some(crate::coordinator_tests::tla_submission());
        let id = request.submission.as_ref().unwrap().id.clone();
        coordinator.handle(&request, 0).unwrap();
        coordinator
            .state
            .ledger
            .withdraw(&wrq_core::JobId::new(&id));
        let mut series = crate::progress_tests::shrinking_series();
        series[0].resources.memory_peak = Some(3 << 30);
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.phase = wrq_runner::Phase::Paused;
        job.outcome = Some(wrq_runner::Outcome::Paused(pause));
        job.size = Some(wrq_core::Size::Small);
        job.prior_running_ms = 100_000;
        job.run.started_ms = Some(500);
        job.ended_ms = Some(crate::service::now());
        job.attempt = Some(crate::AttemptStatus {
            timeout_ms: None,
            level_series: series,
            level_sequence: 13,
            facts: None,
            host: "fixture".into(),
            started_ms: 1000,
            ended_ms: Some(61_000),
            memory_limit: 1,
            usage: wrq_runner::ResourceUse {
                peak_memory: 1 << 30,
                ..wrq_runner::ResourceUse::default()
            },
            last_output_ms: None,
            steps: vec![],
            diagnostics: vec![],
            series: vec![],
            cpu_history: crate::model::CpuHistory::default(),
            frozen: false,
            overload_freeze: None,
            runner_instance: None,
            pause_requested: false,
            oom_reason: None,
            scratch_dir: None,
            log_lines: None,
        });
    })
}

#[test]
fn a_resumed_paused_check_counts_its_running_time_across_attempts_and_its_level_peak() {
    let cap = wrq_runner::Pause::new(wrq_runner::PauseKind::Cap, "at its 300s cap");
    let fixture = paused_check_fixture(cap);
    let (status, body) = fixture.get("/api/v1/stats?kind=tla");
    assert_eq!(status, 200, "{body}");
    let row = &body["sizes"][0];
    assert_eq!(row["size"], "small");
    assert_eq!(row["outcomes"], json!({"at_cap":1}));
    assert_eq!(row["running_s"]["max"], 160.0);
    assert_eq!(row["peak_max_gib"], 3.0);
    assert_eq!(row["wait_s"], Value::Null);
    assert_eq!(row["cap_s"], 300);
    assert_eq!(body["names"][0]["kind"], "tla");
}

#[test]
fn a_pause_and_a_stop_at_the_cap_are_counted_apart_and_filtered_by_their_own_names() {
    use wrq_runner::{Pause, PauseKind};
    let kinds = [
        (PauseKind::Requested, "paused"),
        (PauseKind::Interrupted, "paused"),
        (PauseKind::ResumeFailed, "paused"),
        (PauseKind::Cap, "at_cap"),
    ];
    for (kind, counted) in kinds {
        let fixture = paused_check_fixture(Pause::new(kind, "t"));
        let get = |query: &str| {
            let (status, body) = fixture.get(query);
            assert_eq!(status, 200, "{body}");
            body
        };
        let body = get("/api/v1/stats?kind=tla");
        assert_eq!(body["sizes"][0]["outcomes"], json!({counted:1}), "{kind:?}");
        // The filter takes the same names: only the other name leaves nothing.
        let other = if counted == "at_cap" {
            "paused"
        } else {
            "at_cap"
        };
        let query = |name| format!("/api/v1/stats?kind=tla&outcome={name}");
        assert_eq!(get(&query(counted))["runs"], 1);
        assert_eq!(get(&query(other))["runs"], 0);
    }
}

#[test]
fn sizes_are_shown_small_to_big_with_containers_last() {
    let mut sizes = ["container", "big", "small", "medium"];
    sizes.sort_by_key(|size| size_rank(size));
    assert_eq!(sizes, ["small", "medium", "big", "container"]);
}

fn hours(count: u64) -> u64 {
    count * 3_600_000
}

#[test]
fn totals_hold_reserved_against_used_memory_and_cpus_in_hours() {
    // Two jobs of two CPUs and 8 GiB, one running an hour and one half an hour.
    let mut first = run("a", "passed", 8.0, 1.0, 3600.0);
    first.used_gib_s = 2.0 * 3600.0;
    first.used_cpu_s = 3600.0;
    let mut second = run("b", "passed", 8.0, 1.0, 1800.0);
    second.used_gib_s = 1.0 * 1800.0;
    second.used_cpu_s = 900.0;
    let total = totals(&[&first, &second], &[], 8, 0, hours(2));
    assert_eq!(total.runs, 2);
    assert!((total.reserved_gib_h - 12.0).abs() < 1e-9);
    assert!((total.used_gib_h - 2.5).abs() < 1e-9);
    assert!((total.unused_share.unwrap() - (1.0 - 2.5 / 12.0)).abs() < 1e-9);
    assert!((total.reserved_cpu_h - 3.0).abs() < 1e-9);
    assert!((total.used_cpu_h - 1.25).abs() < 1e-9);
    // Eight CPUs for two hours, three CPU-hours of them reserved.
    assert!((total.idle_cpu_h - 13.0).abs() < 1e-9);
    assert!((total.hours - 2.0).abs() < 1e-9);
    assert_eq!(total.cpus, 8);
}

#[test]
fn totals_leave_out_jobs_that_were_not_metered_and_have_no_share_of_nothing() {
    let mut old = run("old", "passed", 8.0, 1.0, 3600.0);
    old.metered = false;
    let total = totals(&[&old], &[], 4, 0, hours(1));
    assert_eq!(total.runs, 0);
    assert!(total.reserved_gib_h.abs() < 1e-9);
    assert_eq!(total.unused_share, None);
    // Reserved is more than the host held: nothing was idle, not a negative amount.
    let mut busy = run("busy", "passed", 1.0, 1.0, 36_000.0);
    busy.cpus = 8;
    assert!(totals(&[&busy], &[], 4, 0, hours(1)).idle_cpu_h.abs() < 1e-9);
}

#[test]
fn the_time_bound_is_the_share_of_the_window_with_a_job_waiting_for_memory_or_cpus() {
    let wait = |from: u64, to: u64, memory: bool| Wait {
        from_ms: hours(from),
        to_ms: hours(to),
        memory,
    };
    // Memory waits overlap (1h to 3h and 2h to 4h): their union is three of the ten hours.
    // The CPU wait reaches back before the window began (at hour 5) and counts from there.
    let waits = [
        wait(1, 3, true),
        wait(2, 4, true),
        wait(4, 7, false),
        wait(0, 5, false),
    ];
    let total = totals(&[], &waits, 4, hours(5), hours(15));
    assert!(
        total.memory_bound.abs() < 1e-9,
        "memory waits end before the window"
    );
    assert!(
        (total.cpu_bound - 0.2).abs() < 1e-9,
        "5h to 7h of ten: {}",
        total.cpu_bound
    );
    let all = totals(&[], &waits, 4, 0, hours(10));
    assert!((all.memory_bound - 0.3).abs() < 1e-9);
    assert!((all.cpu_bound - 0.7).abs() < 1e-9);
    // No time observed, no share.
    assert!(totals(&[], &waits, 4, hours(10), hours(10)).cpu_bound.abs() < 1e-9);
}

#[test]
fn the_stats_answer_carries_the_host_totals_over_every_job_whatever_the_filters() {
    use std::collections::BTreeMap;
    use wrq_runner::Outcome;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let state = &mut coordinator.state;
    let template = state.jobs["job-1"].clone();
    let now = hours(3);
    let first = ended_job(&template, "job-1", "wrq", Outcome::Passed, now - 60_000, 64);
    let second = ended_job(
        &template,
        "job-2",
        "other",
        Outcome::Failed(1),
        now - 60_000,
        128,
    );
    state.jobs.insert(first.id.clone(), first);
    state.jobs.insert(second.id.clone(), second);

    let input = crate::stats::input(state, "fixture", Window::All, now).unwrap();
    let all = crate::stats::stats(&input, &BTreeMap::new(), Window::All);
    let total = &all["totals"];
    assert_eq!(all["runs"], 2);
    assert_eq!(total["runs"], 2);
    let close = |key: &str, expected: f64| {
        let actual = total[key].as_f64().unwrap();
        assert!(
            (actual - expected).abs() < 1e-9,
            "{key}: {actual} vs {expected}"
        );
    };
    close("reserved_gib_h", 0.25 / 60.0);
    close("used_gib_h", (64.0 + 128.0) / 1024.0 / 60.0);
    close("reserved_cpu_h", 2.0 / 60.0);
    assert!(total["unused_share"].as_f64().unwrap() > 0.0);
    assert_eq!(total["memory_bound"], 0.0);

    for (filter, value, rows) in [
        ("project", "other", 1),
        ("kind", "tla", 0),
        ("outcome", "passed", 1),
    ] {
        let query = BTreeMap::from([(filter.into(), value.into())]);
        let filtered = crate::stats::stats(&input, &query, Window::All);
        assert_eq!(filtered["runs"], rows, "{filter}");
        assert_eq!(&filtered["totals"], total, "{filter}");
    }
}

#[test]
fn the_cpus_are_the_hosts_own_or_those_of_every_host_of_the_pool() {
    let home = |config: &wrq_core::HostConfig| {
        config.home(wrq_core::Side::Tla).len() + config.home(wrq_core::Side::General).len()
    };
    drop(Fixture::with_state(|coordinator| {
        let single = home(coordinator.state.ledger.config());
        assert!(single > 0);
        assert_eq!(cpu_count(&coordinator.state), single);
        let pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/arm64"]);
        let both: usize = pool
            .hosts
            .values()
            .map(|host| home(host.ledger.config()))
            .sum();
        assert_eq!(pool.hosts.len(), 2);
        coordinator.state.pool = Some(pool);
        assert_eq!(cpu_count(&coordinator.state), both);
    }));
}

fn assert_metric_time(value: &Value, millis: impl TryInto<i64>) {
    let expected = wrq_core::format_utc_millis(millis.try_into().ok().unwrap()).unwrap();
    assert_eq!(value.as_str(), Some(expected.as_str()));
}

// r[verify api.stats-totals]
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
            .record_allocation(&[AllocationSnapshot {
                ts_ms: time,
                host_name: "fixture".into(),
                host: figures.clone(),
                pool: Some(figures),
                cpu_waiting: 2,
                memory_waiting: 3,
            }])
            .unwrap();
    }
    for (ts_ms, pool) in [
        (timestamp, None),
        (timestamp + 5000, Some(AllocationFigures::default())),
    ] {
        store
            .record_allocation(&[AllocationSnapshot {
                ts_ms,
                host_name: "later".into(),
                host: AllocationFigures::default(),
                pool,
                cpu_waiting: 0,
                memory_waiting: 0,
            }])
            .unwrap();
    }
    let (_, body) = fixture.get("/api/v1/stats?window=all");
    assert!((body["totals"]["used_cpu_h"].as_f64().unwrap() - 25.0 / 3600.0).abs() < 1e-8);
    assert_sampled_host_totals(&body);
    assert_metric_time(&body["metrics"]["samples_since"], timestamp);
    assert_metric_time(&body["metrics"]["allocations_since"], timestamp);
    assert!(body["metrics"].get("samples_since_ms").is_none());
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
        assert_metric_time(&row["since"], timestamp);
        assert!(row.get("since_ms").is_none());
    }
    for row in rows.iter().filter(|row| row["host"] == "later") {
        let expected = if row["scope"] == "host" {
            timestamp
        } else {
            timestamp + 5000
        };
        assert_metric_time(&row["since"], expected);
    }
    assert_metric_time(&body["metrics"]["sample_hosts"][0]["since"], timestamp);
    assert_metric_time(
        &body["metrics"]["sample_hosts"][1]["since"],
        timestamp + 5000,
    );
    let (_, week) = fixture.get("/api/v1/stats?window=7d");
    assert_eq!(week["totals"]["used_cpu_h"], body["totals"]["used_cpu_h"]);
}

// r[verify api.sample-coverage]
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
    assert_metric_time(&metrics["sample_hosts"][0]["since"], old);
    assert_eq!(metrics["host_totals"][0]["throttled_seconds"], 13.0);
    let rows = metrics["pool_totals"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for (row, (pool, start, cpu, memory, throttled)) in rows.iter().zip([
        ("lent", recent, 1.0, 3.0, 2.0),
        ("tests", recent + 1, 2.0, 1.0, 4.0),
    ]) {
        assert_eq!(row["host"], "fixture");
        assert_eq!(row["pool"], pool);
        assert_metric_time(&row["since"], start);
        assert!((row["cpu_hours"].as_f64().unwrap() * 720.0 - cpu).abs() < 1e-9);
        assert!((row["memory_gib_hours"].as_f64().unwrap() * 720.0 - memory).abs() < 1e-9);
        assert_eq!(row["throttled_seconds"], throttled);
    }
    let (_, hour) = fixture.get("/api/v1/stats?window=1h");
    assert_eq!(hour["metrics"]["pool_totals"], metrics["pool_totals"]);
    store.retain(now + 120_000, 60_000, 86_400_000).unwrap();
    let (_, rolled) = fixture.get("/api/v1/stats?window=all");
    let lent = &rolled["metrics"]["pool_totals"][0];
    assert_metric_time(&lent["since"], recent.div_euclid(60_000) * 60_000);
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

// r[verify api.allocation-counters]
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

// r[verify api.allocation-counters]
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

// r[verify api.allocation-counters]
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
    assert_eq!(empty["metrics"]["allocations_since"], Value::Null);
    let now = crate::service::now();
    for (ts, cpus, ratio, reclaims, failed_reclaims, freezes, frozen_usec) in [
        (now - 10_000, 2, 0.5, 10, 5, 4, 100),
        (now - 5_000, 4, 1.5, 3, 9, 6, 40),
    ] {
        store
            .record_allocation(&[AllocationSnapshot {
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
            }])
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
        .record_allocation(&[AllocationSnapshot {
            ts_ms: now - 7_200_000,
            host_name: "old".into(),
            host: AllocationFigures::default(),
            pool: None,
            cpu_waiting: 0,
            memory_waiting: 0,
        }])
        .unwrap();
    let (_, hour) = fixture.get("/api/v1/stats?window=1h");
    assert_metric_time(&hour["metrics"]["allocations_since"], now - 7_200_000);
    assert_eq!(hour["metrics"]["allocations"].as_array().unwrap().len(), 2);
}

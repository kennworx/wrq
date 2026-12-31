use crate::clickhouse_store::{ClickHouseClient, ClickHouseConfig};
use crate::sample_store::{ContainerId, Sample};
use crate::storage::RunnerUsageReader;
use std::sync::{Arc, Mutex};
use wrq_api::types::{HttpRouteCost, RunnerThreadMinute, RunnerUsageMinute};

fn usage_schema(engine: &str, sorting_key: &str) -> String {
    let engine = format!("\t{engine}");
    format!(
        "wrq_runner_usage_minutes\tts_ms\tUInt64\t{engine}\t{sorting_key}\n\
         wrq_runner_usage_minutes\tbuild\tString\tDEFAULT{engine}\t{sorting_key}\n\
         wrq_runner_usage_minutes\tprocess_cpu_ms\tUInt64\t{engine}\t{sorting_key}\n\
         wrq_runner_usage_minutes\trss_mib\tNullable(UInt64)\t{engine}\t{sorting_key}\n\
         wrq_runner_usage_minutes\tthreads\tUInt64\t{engine}\t{sorting_key}\n\
         wrq_runner_usage_minutes\topen_connections\tNullable(UInt64)\t{engine}\t{sorting_key}\n\
         wrq_runner_usage_minutes\tqueue_waiting\tNullable(UInt64)\t{engine}\t{sorting_key}\n\
         wrq_runner_usage_minutes\tqueue_running\tNullable(UInt64)\t{engine}\t{sorting_key}\n\
         wrq_runner_usage_minutes\tthread_groups\tArray(Tuple(thread String, cpu_ms UInt64, threads UInt64))\t{engine}\t{sorting_key}\n\
         wrq_runner_usage_minutes\tpaths\tArray(Tuple(route String, status_class String, requests UInt64, cpu_us UInt64, response_bytes UInt64, p50_us UInt64, p99_us UInt64))\t{engine}\t{sorting_key}\n"
    )
}

// r[verify storage.clickhouse-columns]
#[test]
fn clickhouse_client_round_trips_schema_samples_and_runner_usage() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let recorded: Arc<Mutex<Vec<(String, String, Option<String>, Option<String>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let stored_usage: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let recorded_bg = Arc::clone(&recorded);
    let stored_usage_bg = Arc::clone(&stored_usage);

    let handle = std::thread::spawn(move || {
        for _ in 0..8 {
            let mut req = server.recv().unwrap();
            let url = req.url().to_owned();
            let user = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("X-ClickHouse-User"))
                .map(|h| h.value.as_str().to_owned());
            let pass = req
                .headers()
                .iter()
                .find(|h| h.field.equiv("X-ClickHouse-Key"))
                .map(|h| h.value.as_str().to_owned());
            let mut body = String::new();
            req.as_reader().read_to_string(&mut body).unwrap();
            recorded_bg
                .lock()
                .unwrap()
                .push((url.clone(), body.clone(), user, pass));
            if url.contains("BAD_SQL") {
                req.respond(
                    wrq_runner::test_http::Response::from_string("syntax error")
                        .with_status_code(400),
                )
                .unwrap();
            } else if url.contains("FROM+system.columns") {
                req.respond(wrq_runner::test_http::Response::from_string(usage_schema(
                    "MergeTree",
                    "ts_ms",
                )))
                .unwrap();
            } else if url.contains("INSERT+INTO+wrq_runner_usage_minutes") {
                *stored_usage_bg.lock().unwrap() = Some(body.trim().to_owned());
                req.respond(wrq_runner::test_http::Response::from_string(""))
                    .unwrap();
            } else if url.contains("ORDER+BY+ts_ms+DESC") {
                let reply = stored_usage_bg.lock().unwrap().clone().unwrap_or_default();
                req.respond(wrq_runner::test_http::Response::from_string(reply))
                    .unwrap();
            } else {
                req.respond(wrq_runner::test_http::Response::from_string(""))
                    .unwrap();
            }
        }
    });

    let client = ClickHouseClient::new(ClickHouseConfig {
        url: format!("http://{addr}"),
        database: "wrq_test".into(),
        username: Some("wrq".into()),
        password: Some("secret".into()),
    });

    // 1. Schema guard and DDL (3 requests).
    client.ensure_schema().unwrap();
    // 2. Empty batch is a no-op (0 requests).
    client.insert_samples(&[]).unwrap();
    // 3. Query before insert returns None (1 request).
    assert!(client.latest().unwrap().is_none());
    // 4. Insert 1 sample (1 request).
    client
        .insert_samples(&[Sample {
            container: ContainerId {
                container_id: "cid-1".into(),
                job_id: "job-1".into(),
            },
            ts_ms: 1_700_000_000_000,
            cpu_usage: 2.5,
            memory_usage: 128 * 1024 * 1024,
            interval_ms: Some(1000),
            reading_count: Some(u64::from(u32::MAX) + 1),
            cpu_max: Some(3.0),
            memory_max: Some(140 * 1024 * 1024),
            job_name: Some("gate".into()),
            source_project: Some("wrq".into()),
            kind: Some("container".into()),
            host: Some("host1".into()),
            pool: Some("general".into()),
            service: None,
            cpu_throttled_usec: Some(120),
            cpu_pressure_usec: Some(300),
            host_cpu_pressure: vec![
                wrq_runner::HostPressureSegment {
                    start_ms: 10,
                    end_ms: 20,
                    share_ppm: 800_000,
                },
                wrq_runner::HostPressureSegment {
                    start_ms: 20,
                    end_ms: 30,
                    share_ppm: 500_000,
                },
            ],
            final_cpu_usec: Some(4_000_000),
            final_sample: true,
            memory_peak: Some(150 * 1024 * 1024),
        }])
        .unwrap();
    // 5. Insert 1 runner usage minute (1 request).
    let minute = RunnerUsageMinute {
        sampled_at: "2023-11-14T22:14:20.123Z".into(),
        build: "0.1.0-abc1234".into(),
        process_cpu_ms: 420,
        rss_mib: Some(48),
        threads: 9,
        open_connections: Some(2),
        queue_waiting: None,
        queue_running: Some(3),
        thread_groups: vec![
            RunnerThreadMinute {
                thread: "runner".into(),
                cpu_ms: 420,
                threads: 2,
            },
            RunnerThreadMinute {
                thread: "network".into(),
                cpu_ms: 80,
                threads: 1,
            },
        ],
        paths: vec![HttpRouteCost {
            route: "/stats".into(),
            status_class: "2xx".into(),
            requests: 2,
            cpu_us: 450,
            response_bytes: 4096,
            p50_us: 220,
            p99_us: 420,
        }],
    };
    client.insert_runner_usage(&minute).unwrap();
    // 6. Latest runner usage reads back via RunnerUsageReader (1 request).
    let latest = client.latest().unwrap().expect("stored usage minute");
    assert_eq!(latest, minute);
    // 7. HTTP 400 surfaces ClickHouse error (1 request).
    let bad_client = ClickHouseClient::new(ClickHouseConfig {
        url: format!("http://{addr}"),
        database: "BAD_SQL".into(),
        username: None,
        password: None,
    });
    assert!(bad_client.latest_runner_usage().is_err());

    handle.join().unwrap();

    let log = recorded.lock().unwrap();
    assert_eq!(log.len(), 8);
    assert_eq!(log[0].2.as_deref(), Some("wrq"));
    assert_eq!(log[0].3.as_deref(), Some("secret"));
    assert!(log[1].0.contains("host_cpu_pressure+Array%28Tuple"));
    assert!(log[2].0.contains("thread_groups+Array%28Tuple"));
    assert!(log[2].0.contains("paths+Array%28Tuple"));
    let sample: serde_json::Value = serde_json::from_str(&log[4].1).unwrap();
    assert_eq!(sample["job_id"], "job-1");
    assert_eq!(sample["service"], serde_json::Value::Null);
    assert_eq!(sample["reading_count"], u64::from(u32::MAX) + 1);
    assert_eq!(sample["cpu_pressure_usec"], 300);
    assert_eq!(sample["final_cpu_usec"], 4_000_000);
    assert_eq!(
        sample["host_cpu_pressure"],
        serde_json::json!([
            {"start_ms": 10, "end_ms": 20, "share_ppm": 800_000},
            {"start_ms": 20, "end_ms": 30, "share_ppm": 500_000}
        ])
    );
    let row: serde_json::Value = serde_json::from_str(&log[5].1).unwrap();
    assert_eq!(
        row,
        serde_json::json!({
            "ts_ms": 1_700_000_060_123_u64,
            "build": "0.1.0-abc1234",
            "process_cpu_ms": 420,
            "rss_mib": 48,
            "threads": 9,
            "open_connections": 2,
            "queue_waiting": null,
            "queue_running": 3,
            "thread_groups": [
                {"thread": "runner", "cpu_ms": 420, "threads": 2},
                {"thread": "network", "cpu_ms": 80, "threads": 1}
            ],
            "paths": [{
                "route": "/stats", "status_class": "2xx", "requests": 2, "cpu_us": 450,
                "response_bytes": 4096, "p50_us": 220, "p99_us": 420
            }]
        })
    );

    // Transport error on closed port + from_env check.
    let closed = ClickHouseClient::new(ClickHouseConfig {
        url: "http://127.0.0.1:1".into(),
        database: "wrq".into(),
        username: None,
        password: None,
    });
    assert!(closed.latest_runner_usage().is_err());
    let _ = ClickHouseConfig::from_env();
    assert!(ClickHouseConfig::from_env_with(|_| None).is_none());
    assert!(
        ClickHouseConfig::from_env_with(|k| (k == "WRQ_CLICKHOUSE_URL").then(|| "  ".into()))
            .is_none()
    );
    let from_env = ClickHouseConfig::from_env_with(|k| match k {
        "WRQ_CLICKHOUSE_URL" => Some("http://ch.local:8123/".into()),
        "WRQ_CLICKHOUSE_DATABASE" => Some("metrics".into()),
        "WRQ_CLICKHOUSE_USER" => Some("u".into()),
        "WRQ_CLICKHOUSE_PASSWORD" => Some("p".into()),
        _ => None,
    })
    .unwrap();
    assert_eq!(from_env.url, "http://ch.local:8123");
    assert_eq!(from_env.database, "metrics");
    assert_eq!(from_env.username.as_deref(), Some("u"));
    assert_eq!(from_env.password.as_deref(), Some("p"));
}

// r[verify storage.clickhouse-compatibility]
#[test]
fn clickhouse_legacy_schema_is_rejected_before_ddl() {
    assert_schema_rejected(
        "wrq_runner_usage_minutes\tpayload_json\tString\tMergeTree\tts_ms\n",
        "wrq_runner_usage_minutes",
    );
}

// r[verify storage.clickhouse-compatibility]
#[test]
fn clickhouse_sample_table_with_only_the_native_marker_is_rejected_before_ddl() {
    assert_schema_rejected(
        "wrq_container_samples\thost_cpu_pressure\tArray(Tuple(start_ms UInt64, end_ms UInt64, share_ppm UInt32))\tMergeTree\tjob_id, container_id, ts_ms\n",
        "wrq_container_samples",
    );
}

// r[verify storage.clickhouse-compatibility]
#[test]
fn clickhouse_rejects_wrong_engine_or_sorting_key_before_ddl() {
    assert_schema_rejected(usage_schema("Null", "ts_ms"), "wrq_runner_usage_minutes");
    assert_schema_rejected(
        usage_schema("MergeTree", "ts_ms").replace(
            "rss_mib\tNullable(UInt64)\t\t",
            "rss_mib\tNullable(UInt64)\tMATERIALIZED\t",
        ),
        "wrq_runner_usage_minutes",
    );
    assert_schema_rejected(
        usage_schema("MergeTree", "build"),
        "wrq_runner_usage_minutes",
    );
}

fn assert_schema_rejected(schema: impl Into<String>, table: &str) {
    use wrq_runner::test_http::{Response, Server};

    let schema = schema.into();
    let server = Server::http("127.0.0.1:0").unwrap();
    let addr = server.server_addr().to_ip().unwrap();
    let handle = std::thread::spawn(move || {
        let request = server.recv().unwrap();
        assert!(request.url().contains("FROM+system.columns"));
        request.respond(Response::from_string(schema)).unwrap();
        assert!(server
            .recv_timeout(std::time::Duration::from_millis(50))
            .unwrap()
            .is_none());
    });
    let client = ClickHouseClient::new(ClickHouseConfig {
        url: format!("http://{addr}"),
        database: "wrq".into(),
        username: None,
        password: None,
    });
    let error = client.ensure_schema().unwrap_err().to_string();
    assert!(error.contains(table));
    assert!(error.contains("use a fresh ClickHouse database"));
    handle.join().unwrap();
}

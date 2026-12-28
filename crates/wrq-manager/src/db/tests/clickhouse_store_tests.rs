use crate::clickhouse_store::{ClickHouseClient, ClickHouseConfig};
use crate::sample_store::{ContainerId, Sample};
use crate::storage::RunnerUsageReader;
use std::sync::{Arc, Mutex};
use wrq_api::types::RunnerUsageMinute;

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
        for _ in 0..7 {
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
            } else if url.contains("INSERT+INTO+wrq_runner_usage_minutes") {
                *stored_usage_bg.lock().unwrap() = Some(body.trim().to_owned());
                req.respond(wrq_runner::test_http::Response::from_string(""))
                    .unwrap();
            } else if url.contains("SELECT+ts_ms") {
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

    // 1. Schema DDL (2 requests).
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
            reading_count: Some(1),
            cpu_max: None,
            memory_max: None,
            job_name: Some("gate".into()),
            source_project: Some("wrq".into()),
            kind: Some("container".into()),
            host: Some("pve".into()),
            pool: Some("general".into()),
            service: Some("main".into()),
            cpu_throttled_usec: None,
            cpu_pressure_usec: None,
            host_cpu_pressure: Vec::new(),
            final_cpu_usec: None,
            final_sample: true,
            memory_peak: None,
        }])
        .unwrap();
    // 5. Insert 1 runner usage minute (1 request).
    let minute = RunnerUsageMinute {
        ts_ms: 1_700_000_060_000,
        build: "0.1.0-abc1234".into(),
        process_cpu_ms: 420,
        rss_mib: Some(48),
        threads: 9,
        open_connections: Some(2),
        queue_waiting: Some(1),
        queue_running: Some(3),
        thread_groups: Vec::new(),
        paths: Vec::new(),
    };
    client.insert_runner_usage(&minute).unwrap();
    // 6. Latest runner usage reads back via RunnerUsageReader (1 request).
    let latest = client.latest().unwrap().expect("stored usage minute");
    assert_eq!(latest.ts_ms, 1_700_000_060_000);
    assert_eq!(latest.build, "0.1.0-abc1234");
    assert_eq!(latest.rss_mib, Some(48));
    assert_eq!(latest.threads, 9);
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
    assert_eq!(log.len(), 7);
    assert_eq!(log[0].2.as_deref(), Some("wrq"));
    assert_eq!(log[0].3.as_deref(), Some("secret"));
    assert!(log[3].1.contains("\"job_id\":\"job-1\""));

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

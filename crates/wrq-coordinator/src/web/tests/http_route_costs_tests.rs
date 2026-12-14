#![expect(
    clippy::option_option,
    reason = "preserve absent and null fields in the previous wire type"
)]

use super::{percentile, route, Counts, Measurement, Route, EXACT};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use wrq_api::types::{ImageReport, RunnerUsage, RunnerVersion, ThreadCpuReport};

fn required_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

fn double_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

// Wire shape of the generated ClientVersion at 02da225d, before http_route_costs.
#[derive(Serialize, Deserialize)]
pub(crate) struct ClientVersion {
    version: u32,
    jobs: Vec<String>,
    logs: Vec<String>,
    cursor: u64,
    progress: String,
    #[serde(deserialize_with = "required_option")]
    error: Option<String>,
    code: u8,
    tla_policy: (),
    runs: (),
    series: (),
    #[serde(deserialize_with = "required_option")]
    recovering: Option<u64>,
    queue_hold: (),
    drain: (),
    switching_to: (),
    #[serde(deserialize_with = "required_option")]
    runner_version: Option<String>,
    #[serde(deserialize_with = "required_option")]
    runner_usage: Option<RunnerUsage>,
    #[serde(deserialize_with = "required_option")]
    runner_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runner_cpu: Option<ThreadCpuReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runner_client_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handover: Option<bool>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    runner_versions: Option<Option<Vec<RunnerVersion>>>,
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    runner_pruning: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image_reports: Option<std::collections::BTreeMap<String, ImageReport>>,
}

#[test]
fn http_route_costs_template_never_copies_url_fragments() {
    for entry in &EXACT {
        assert_eq!(route(entry.label).label, entry.label);
    }
    for (path, template) in [
        (
            "/api/v1/client/replay?id=secret&seq=2",
            "/api/v1/client/replay",
        ),
        (
            "/api/v1/history/runs/secret/series",
            "/api/v1/history/runs/{id}/series",
        ),
        ("/api/v1/jobs/secret", "/api/v1/jobs/{id}"),
        (
            "/api/v1/jobs/secret/log/raw?stream=stdout",
            "/api/v1/jobs/{id}/log/raw",
        ),
        (
            "/api/v1/jobs/secret/attempts/17/log",
            "/api/v1/jobs/{id}/attempts/{n}/log",
        ),
        ("/jobs/secret-12", "/jobs/{id}"),
        ("/assets/secret.js", "/assets/{name}"),
        ("/stats/job/secret/job", "/stats/job/{project}/{name}"),
        ("/stats/quint/secret", "/stats/quint/{project}"),
        ("/stats/tla/secret", "/stats/tla/{project}"),
        ("/api/v1/jobs//tail", "<unknown>"),
        ("/api/v1/jobs/secret/unknown", "<unknown>"),
        ("/api/v1/stats/unknown", "<unknown>"),
    ] {
        assert_eq!(route(path).label, template, "{path}");
    }
}

#[test]
fn http_route_costs_histogram_preserves_slow_samples() {
    let fixture = Route::new("/api/v1/jobs");
    let counts = fixture.counts(200);
    for _ in 0..99 {
        counts.record(10, 8, 3);
    }
    counts.record(11, 500_000, 4);
    let row = counts.row("/api/v1/jobs", "2xx").unwrap();
    assert_eq!(row.requests, 100);
    assert_eq!(row.cpu_us, 1);
    assert_eq!(row.response_bytes, 301);
    assert_eq!(row.p50_us, 15);
    assert_eq!(row.p99_us, 15);
    assert!(fixture.counts(400).row("/api/v1/jobs", "4xx").is_none());
    let latency = counts.latency.each_ref().map(|n| n.load(Relaxed));
    assert_eq!(percentile(&latency, 100), 524_287);
    assert_eq!(percentile(&latency, 101), 0);
    let extreme = Counts::new();
    extreme.record(0, 0, 0);
    extreme.record(0, u64::MAX, 0);
    let row = extreme.row("/api/v1/jobs", "2xx").unwrap();
    assert_eq!(row.p50_us, 0);
    assert_eq!(row.p99_us, u64::MAX);
}

#[test]
fn runner_path_usage_subtracts_raw_cpu_and_histogram_before_rounding() {
    let counts = Counts::new();
    for _ in 0..100 {
        counts.record(19, 640, 100);
    }
    let baseline = super::Snapshot::from([(("/fixture", "2xx"), counts.read().unwrap())]);
    counts.record(999, 8, 30);
    counts.record(999, 64, 40);
    let now = super::Snapshot::from([(("/fixture", "2xx"), counts.read().unwrap())]);
    let rows = super::minute_rows(&baseline, &now);
    let row = rows.first().unwrap();
    assert_eq!((row.requests, row.cpu_us, row.response_bytes), (2, 1, 70));
    assert_eq!((row.p50_us, row.p99_us), (15, 127));
    assert_eq!(
        super::minute_rows(&now, &now),
        [] as [wrq_api::types::HttpRouteCost; 0]
    );
}

// Required exec response fields and optional version fields before http_route_costs.
#[derive(Serialize, Deserialize)]
struct PreviousExecVersion {
    version: u32,
    jobs: Vec<crate::Job>,
    logs: Vec<wrq_runner::LogLine>,
    cursor: u64,
    progress: String,
    error: Option<String>,
    code: u8,
    runner_version: Option<String>,
    runner_usage: Option<crate::OwnUsage>,
    runner_cpu: Option<crate::ThreadCpuReport>,
    runner_sha256: Option<String>,
}

fn exec_version(coordinator: &mut crate::Coordinator<crate::SqliteStore>) -> serde_json::Value {
    use std::io::Read as _;
    use std::os::unix::net::UnixStream;
    let (mut client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    crate::service::respond_parsed(
        coordinator,
        &|_, _| panic!("version does not read logs"),
        server,
        &crate::Request::new("version"),
        &|_| {},
    );
    let mut wire = Vec::new();
    client.read_to_end(&mut wire).unwrap();
    let old: PreviousExecVersion = serde_json::from_slice(&wire).unwrap();
    assert_eq!(old.version, wrq_core::PROTOCOL_VERSION);
    assert_eq!(old.code, 0);
    assert!(old.runner_version.is_some());
    let old = serde_json::to_value(old).unwrap();
    assert!(old.get("http_route_costs").is_none());
    assert!(old.get("runner_usage_minute").is_none());
    serde_json::from_slice(&wire).unwrap()
}

#[test]
fn http_route_costs_count_three_routes_and_parallel_unknown_paths() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpStream;
    use std::sync::Barrier;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", root.path(), "fixture").unwrap();
    http.poll(&mut coordinator).unwrap();
    let address = http.address();
    let send = |method: &str, path: &str| {
        let mut socket = TcpStream::connect(address.as_str()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        write!(socket, "{method} {path} HTTP/1.0\r\nHost: fixture\r\n\r\n").unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).unwrap();
        response
    };
    let routes = [
        "/api/v1/hosts",
        "/api/v1/client/capabilities",
        "/api/v1/status",
    ];
    let start = Barrier::new(10);
    std::thread::scope(|scope| {
        for client in 0..10 {
            let start = &start;
            scope.spawn(move || {
                start.wait();
                for route in routes {
                    let path = format!("{route}?token=fixture-private-{client}");
                    assert!(send("GET", &path).contains(" 200 "));
                }
                let path = format!("/not-a-route/fixture-private-{client}");
                assert!(send("POST", &path).contains(" 405 "));
            });
        }
    });
    assert!(send("GET", "/api/v1/jobs?limit=0").contains(" 400 "));
    assert!(send("POST", "/api/v1/jobs").contains(" 405 "));
    let db = rusqlite::Connection::open(root.path().join(crate::sample_store::FILE)).unwrap();
    db.execute(
        "INSERT INTO runner_usage VALUES (60000, 'fixture-build', 17, NULL, 1, NULL, NULL, NULL)",
        [],
    )
    .unwrap();
    let exec = exec_version(&mut coordinator);
    let response = send("GET", "/api/v1/client/version");
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let reply: serde_json::Value = serde_json::from_str(body).unwrap();
    let old: ClientVersion = serde_json::from_str(body).expect("previous client decodes new reply");
    assert_eq!(old.version, wrq_core::PROTOCOL_VERSION);
    let old_wire = serde_json::to_string(&old).unwrap();
    assert!(!old_wire.contains("http_route_costs"));
    let new: wrq_api::types::ClientVersion = serde_json::from_str(&old_wire).unwrap();
    assert!(new.http_route_costs.is_none());
    assert!(new.runner_usage_minute.is_none());
    assert_eq!(reply["runner_usage_minute"]["build"], "fixture-build");
    assert_eq!(exec["runner_usage_minute"], reply["runner_usage_minute"]);
    let rows = reply["http_route_costs"]
        .as_array()
        .expect("route cost report missing");
    assert_eq!(exec["http_route_costs"], reply["http_route_costs"]);
    for (route, class, requests) in routes
        .into_iter()
        .map(|route| (route, "2xx", 10))
        .chain([("<unknown>", "4xx", 10), ("/api/v1/jobs", "4xx", 2)])
    {
        let row = rows
            .iter()
            .find(|row| row["route"] == route && row["status_class"] == class)
            .unwrap_or_else(|| panic!("missing {route} {class}: {rows:?}"));
        assert_eq!(row["requests"], requests, "{row}");
        assert!(row["cpu_us"].as_u64().unwrap() > 0, "{row}");
        assert!(row["response_bytes"].as_u64().unwrap() > 0, "{row}");
    }
    assert_eq!(rows.len(), 5);
    assert!(!body.contains("fixture-private"));
    assert!(rows
        .windows(2)
        .all(|pair| pair[0]["cpu_us"].as_u64() >= pair[1]["cpu_us"].as_u64()));
}

#[test]
fn http_route_costs_hot_path_overhead() {
    let record = || {
        Measurement::start(Instant::now()).finish("/api/v1/jobs?limit=100", 200, 4_096);
    };
    record();
    let started = Instant::now();
    for _ in 0..100_000 {
        record();
    }
    eprintln!(
        "HTTP route cost hot path: {} ns/request (100,000 warmed samples)",
        started.elapsed().as_nanos() / 100_000
    );
    Measurement::start(Instant::now())
        .finish("/api/v1/jobs?limit=100", 200, 0)
        .add(17);
    let rows = super::report().unwrap();
    let row = rows.first().unwrap();
    assert_eq!(row.requests, 100_002);
    assert_eq!(row.response_bytes, 100_001 * 4096 + 17);
}

#[test]
fn http_route_costs_parallel_writers_and_report_reader() {
    let barrier = std::sync::Barrier::new(33);
    let started = std::thread::scope(|scope| {
        for client in 0..32 {
            let barrier = &barrier;
            scope.spawn(move || {
                let path = if client % 2 == 0 {
                    "/api/v1/jobs?limit=100"
                } else {
                    "/api/v1/hosts"
                };
                barrier.wait();
                for _ in 0..2_000 {
                    Measurement::start(Instant::now()).finish(path, 200, 42);
                }
            });
        }
        let started = Instant::now();
        barrier.wait();
        for _ in 0..16 {
            std::hint::black_box(super::report());
        }
        started
    });
    eprintln!("HTTP route costs with 32 writers and 16 report reads: {} elapsed ns/sample across all writers (64,000 samples)", started.elapsed().as_nanos() / 64_000);
    let rows = super::report().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|row| row.requests == 32_000 && row.response_bytes == 32_000 * 42));
}

use serde_json::{json, Value};

fn fixture() -> Value {
    let cpus: Vec<_> = (0..32).map(|id| {
        let siblings = if id < 16 { vec![id / 2 * 2, id / 2 * 2 + 1] } else { vec![id] };
        json!({"id": id, "kind": if id < 16 { "performance" } else { "efficiency" }, "core_id": if id < 16 { id / 2 } else { id }, "siblings":siblings})
    }).collect();
    json!([{ "host":"pve", "topology_source":"sysfs", "topology":cpus, "general_cpus":(16..32).collect::<Vec<_>>(), "tla_cpus":(4..16).collect::<Vec<_>>(), "disk":[], "tests_pool":null, "cpus":[], "free_cpus":[], "free_memory_mib":0, "usable_memory_mib":0, "state":"up", "running":[], "frozen":[], "waiting":[] }])
}

#[test]
fn hosts_text_and_json_show_topology() {
    let data = fixture();
    assert_eq!(crate::hosts::render(&data).unwrap(), "pve (sysfs)\n  performance 0-15 (8 cores, siblings 0-1..14-15), efficiency 16-31\n  general 16-31 (efficiency)\n  tla 4-15 (performance)\n  disk: not configured\n  state volume: unknown\n");
    let json = crate::hosts::output(&data, true).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), data);
}

#[test]
fn host_write_totals_show_ok_warn_unknown_and_unconfigured() {
    let cases = [
        (
            json!({"device":"nvme0n1","written_today_bytes":1200000000000u64,"written_24h_bytes":3400000000000u64,"window_secs":86400,"approximate":true,"warn_bytes":6000000000000u64,"level":"ok"}),
            "  disk nvme0n1: written today 1.2 TB (approx., from the sampled hours) (warn at 6 TB), last ~24 h 3.4 TB, level ok\n",
        ),
        (
            json!({"device":"nvme0n1","written_today_bytes":6100000000000u64,"written_24h_bytes":null,"window_secs":null,"approximate":null,"warn_bytes":6000000000000u64,"level":"warn"}),
            "  disk nvme0n1: written today 6.1 TB (approx., from the sampled hours) (warn at 6 TB), last ~24 h unknown, level warn ALERT\n",
        ),
        (
            json!({"device":"nvme0n1","written_today_bytes":null,"written_24h_bytes":null,"window_secs":null,"approximate":null,"warn_bytes":6000000000000u64}),
            "  disk nvme0n1: written today unknown (warn at 6 TB), last ~24 h unknown, level unknown\n",
        ),
        (Value::Null, "  disk: not configured\n"),
    ];
    for (mut disk, expected) in cases {
        let mut data = fixture();
        if !disk.is_null() {
            let text = expected
                .trim()
                .strip_suffix(" ALERT")
                .unwrap_or(expected.trim());
            disk["text"] = json!(text);
            data[0]["disk_writes"] = disk;
        }
        assert!(crate::hosts::render(&data).unwrap().contains(expected));
        let json = crate::hosts::output(&data, true).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), data);
    }
}

#[test]
fn hosts_state_volume_line_distinguishes_unknown_and_partial() {
    let mut data = fixture();
    let line = |data: &Value| {
        crate::hosts::render(data)
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .to_owned()
    };
    assert_eq!(line(&data), "  state volume: unknown");
    data[0]["state_volume"] = json!({"database_bytes":1024,"backups_bytes":2,"attempts_bytes":3,"archives_bytes":4,"samples_bytes":0,"partial":false});
    let complete =
        "  state volume: database 1 KiB, backups 2 B, attempts 3 B, archives 4 B, samples 0 B";
    assert_eq!(line(&data), complete);
    data[0]["state_volume"]["partial"] = json!(true);
    assert_eq!(line(&data), format!("{complete} (partial)"));
    data[0]["state_volume"]["archives_bytes"] = json!(0);
    data[0]["state_volume"]["incomplete"] = json!({"attempts":"partial", "archives":"unknown"});
    assert_eq!(line(&data), "  state volume: database 1 KiB, backups 2 B, attempts 3 B (partial), archives unknown, samples 0 B (partial)");
}

#[test]
fn hosts_use_generated_http_client() {
    use std::io::{Read, Write};
    assert!(crate::hosts::fetch("")
        .unwrap_err()
        .to_string()
        .contains("configured coordinator URL"));
    let mut data = fixture();
    data[0]["disk_writes"] = json!({"device":"nvme0n1", "written_today_bytes":1200000000000u64, "written_24h_bytes":3400000000000u64, "window_secs":86400, "approximate":true, "warn_bytes":6000000000000u64, "level":"ok", "text":"disk nvme0n1: written today 1.2 TB (approx., from the sampled hours) (warn at 6 TB), last ~24 h 3.4 TB, level ok"});
    data[0]["tests_pool"] = json!({"cpus":[16], "size":1, "used":0, "jobs":[], "load":null});
    data[0]["state_volume"] = json!({"database_bytes":1024,"backups_bytes":2,"attempts_bytes":3,"archives_bytes":4,"samples_bytes":0,"partial":false});
    let mut wire = data.clone();
    wire[0]["tests_pool"]["mode"] = json!("limit");
    let body = wire.to_string();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0; 4096];
        let n = stream.read(&mut request).unwrap();
        assert!(std::str::from_utf8(&request[..n])
            .unwrap()
            .starts_with("GET /api/v1/hosts "));
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
    });
    let actual = crate::hosts::fetch(&format!("http://{addr}")).unwrap();
    server.join().unwrap();
    assert_eq!(actual, data);
    assert_eq!(
        crate::hosts::render(&actual).unwrap(),
        crate::hosts::render(&data).unwrap()
    );
}

#[test]
fn hosts_retries_transient_http_failure() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    std::env::set_var("WRQ_POLL_MS", "0");
    let body = fixture().to_string();
    let thread = std::thread::spawn(move || {
        server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap()
            .respond(
                wrq_runner::test_http::Response::from_string("unavailable").with_status_code(503),
            )
            .unwrap();
        server
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap()
            .unwrap()
            .respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
    });
    assert_eq!(crate::hosts::fetch(&base).unwrap(), fixture());
    std::env::remove_var("WRQ_POLL_MS");
    thread.join().unwrap();
}

#[test]
fn hosts_exhaustion_is_connection_fault_and_refusal_is_not_retried() {
    for (status, retryable) in [(503, true), (403, false)] {
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        std::env::set_var("WRQ_RECONNECT_SECS", "0");
        let thread = std::thread::spawn(move || {
            server
                .recv_timeout(std::time::Duration::from_secs(2))
                .unwrap()
                .unwrap()
                .respond(
                    wrq_runner::test_http::Response::from_string("refused")
                        .with_status_code(status),
                )
                .unwrap();
        });
        let error = crate::hosts::fetch(&base).unwrap_err();
        assert_eq!(error.is::<crate::transport::ConnectionFault>(), retryable);
        if retryable {
            assert!(error.to_string().contains("gave up after waiting 0 s"));
        }
        std::env::remove_var("WRQ_RECONNECT_SECS");
        thread.join().unwrap();
    }
}

#[test]
fn hosts_does_not_retry_a_successful_response_that_fails_decoding() {
    use std::time::Duration;
    std::env::set_var("WRQ_RECONNECT_SECS", "1");
    std::env::set_var("WRQ_POLL_MS", "10");
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let thread = std::thread::spawn(move || {
        let mut calls = 0;
        while let Some(request) = server.recv_timeout(Duration::from_millis(500)).unwrap() {
            calls += 1;
            request
                .respond(wrq_runner::test_http::Response::from_string("[{}]"))
                .unwrap();
        }
        calls
    });
    let error = crate::hosts::fetch(&base).unwrap_err().to_string();
    std::env::remove_var("WRQ_RECONNECT_SECS");
    std::env::remove_var("WRQ_POLL_MS");
    assert_eq!(thread.join().unwrap(), 1, "HTTP 200 must not be retried");
    assert!(
        error.contains("HTTP hosts response 200 OK could not be decoded: missing field `host`"),
        "{error}"
    );
    assert!(error.contains("client may be older than the runner"));
    assert!(error.contains("wrq version --runner"));
    assert!(error.contains("just install"));
    assert!(!error.contains("gave up after waiting"));
}

#[test]
fn hosts_reports_connection_and_request_faults() {
    std::env::set_var("WRQ_RECONNECT_SECS", "0");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let error = crate::hosts::fetch(&format!("http://{address}")).unwrap_err();
    assert!(error.is::<crate::transport::ConnectionFault>());
    let error = crate::hosts::fetch("http://example.invalid?bad").unwrap_err();
    assert!(!error.is::<crate::transport::ConnectionFault>());
    std::env::remove_var("WRQ_RECONNECT_SECS");
}

#[test]
fn hosts_unknown_and_mixed_ranges() {
    let mut data = fixture();
    data[0]["general_cpus"] = json!([14, 15, 16, 17]);
    assert!(crate::hosts::render(&data)
        .unwrap()
        .contains("general 14-17 (performance, efficiency)\n  warning: a range mixes kinds\n"));
    data[0]["general_cpus"] = json!([4, 5, 16, 17]);
    let separate = crate::hosts::render(&data).unwrap();
    assert!(separate.contains("general 4-5 (performance), 16-17 (efficiency)"));
    assert!(!separate.contains("warning: a range mixes kinds"));
    let unknown = json!([{ "host":"old", "topology_source":"unknown", "topology":[], "general_cpus":[0,1], "tla_cpus":[] }]);
    assert_eq!(
        crate::hosts::render(&unknown).unwrap(),
        "old (unknown)\n  unknown 0-1\n  general 0-1 (unknown)\n  tla none\n  disk: not configured\n  state volume: unknown\n"
    );
    let irregular = json!([{ "host":"odd", "topology_source":"host_config", "topology":[{"id":0,"kind":"performance","siblings":[0,3]}, {"id":3,"kind":"performance","siblings":[0,3]}, {"id":4,"kind":"performance","siblings":[4]}], "general_cpus":[0,3,4], "tla_cpus":[] }]);
    assert!(crate::hosts::render(&irregular)
        .unwrap()
        .contains("performance 0,3-4 (2 cores, siblings 0,3)"));
    assert!(crate::hosts::render(&json!({})).is_err());
    assert!(crate::hosts::render(&json!([{}])).is_err());
}

#[test]
fn peer_queues_text_renders_fresh_and_stale_peers() {
    let text = crate::hosts::peer_queues_text(&[
        wrq_api::types::PeerQueueView {
            peer_id: "peer-1".into(),
            peer_name: "friend-lab".into(),
            stale: false,
            last_fresh_ms: 100_000,
            entries: vec![wrq_api::types::PeerQueueEntry {
                entry_id: "e1".into(),
                project: "https://github.com/kennworx/wrq".into(),
                job_name: "gate".into(),
                branch: Some("main".into()),
                kind: "container".into(),
                platform: "linux/amd64".into(),
                cpus: 4,
                memory_mib: 4096,
                timeout_secs: 1800,
                wait_secs: 25,
            }],
        },
        wrq_api::types::PeerQueueView {
            peer_id: "peer-2".into(),
            peer_name: "silent-site".into(),
            stale: true,
            last_fresh_ms: 10_000,
            entries: vec![wrq_api::types::PeerQueueEntry {
                entry_id: "e2".into(),
                project: "local-proj".into(),
                job_name: "test".into(),
                branch: None,
                kind: "container".into(),
                platform: "linux/amd64".into(),
                cpus: 2,
                memory_mib: 2048,
                timeout_secs: 600,
                wait_secs: 45,
            }],
        },
    ]);
    assert!(text.contains("peer friend-lab (fresh, 1 queued)\n"));
    assert!(text.contains(
        "  https://github.com/kennworx/wrq gate (main) container linux/amd64 4c 4096MiB cap=1800s wait=25s\n"
    ));
    let ph_text = crate::hosts::steal_placeholders_text(&[wrq_api::types::StealPlaceholderView {
        placeholder_id: "ph-1".into(),
        peer_id: "peer-1".into(),
        peer_name: "friend-lab".into(),
        project: "https://github.com/kennworx/wrq".into(),
        job_name: "gate".into(),
        branch: Some("main".into()),
        kind: "container".into(),
        host: "pve1".into(),
        cpus: 4,
        memory_mib: 4096,
        stage: "running".into(),
    }]);
    assert!(
        ph_text.contains("stealing from friend-lab: https://github.com/kennworx/wrq / gate (main)")
    );
    assert!(ph_text.contains("container, 4c, 4096 MiB on pve1 [running]"));
    assert!(text.contains("peer silent-site (stale, 1 queued)\n"));
    assert!(text.contains("  local-proj test container linux/amd64 2c 2048MiB cap=600s wait=45s\n"));
}

//! `wrq version --runner` and `wrq status --runner` against a fake transport peer: no Docker runs. The fake `docker` records
//! the request it was sent and answers with the reply in `reply.json`.
#![expect(
    clippy::unwrap_used,
    reason = "fixture setup failures retain the failing call site"
)]
use std::{fs, os::unix::fs::PermissionsExt, process::Command};
use wrq_coordinator::Response;

/// Run `wrq version --runner` against a runner that answers `reply`; the output and the request.
fn ask(reply: &Response) -> (std::process::Output, serde_json::Value) {
    ask_with(&["version", "--runner"], reply)
}

/// Run `wrq <args>` against a runner that answers `reply`; the output and the request.
fn ask_with(
    args: &[&str],
    reply: &impl serde::Serialize,
) -> (std::process::Output, serde_json::Value) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    fs::create_dir(root.join("bin")).unwrap();
    fs::write(
        root.join("bin/docker"),
        "#!/bin/sh\ncat > \"$WRQ_CAPTURE/request.json\"\ncat \"$WRQ_CAPTURE/reply.json\"\n",
    )
    .unwrap();
    fs::set_permissions(root.join("bin/docker"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(root.join("reply.json"), serde_json::to_vec(reply).unwrap()).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(args)
        .env(
            "PATH",
            format!(
                "{}:{}",
                root.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("WRQ_CAPTURE", &root)
        .env("XDG_CONFIG_HOME", &root)
        .output()
        .unwrap();
    let request = serde_json::from_slice(&fs::read(root.join("request.json")).unwrap()).unwrap();
    (output, request)
}

#[test]
fn version_runner_prints_the_version_the_runner_runs() {
    let (output, request) = ask(&Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("0.1.0-1763500000".into()),
        ..Response::default()
    });
    assert!(output.status.success());
    assert_eq!(request["verb"], "version");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!(
            "runner 0.1.0-1763500000 (protocol {})\n",
            wrq_core::PROTOCOL_VERSION
        )
    );
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
}

#[test]
fn version_display_keeps_the_full_name_available() {
    let full = "0.1.0-4855e72-20261205T032347Z";
    let reply = Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some(full.into()),
        ..Response::default()
    };
    for (args, expected) in [
        (&["version", "--runner"][..], full),
        (&["version", "--runner", "--long"][..], full),
        (&["status", "--runner"][..], full),
    ] {
        let (output, _) = ask_with(args, &reply);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(
            text.starts_with(&format!("runner {expected} (protocol ")),
            "{text}"
        );
    }
}

#[test]
fn version_runner_all_lists_the_volume_inventory() {
    let mut reply = serde_json::to_value(Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("2.0.0".into()),
        ..Response::default()
    })
    .unwrap();
    reply["runner_pruning"] = serde_json::json!("pruning skipped: launcher protocol unknown");
    reply["runner_versions"] = serde_json::json!([
        {"version":"4.0.0","protocol":5,"ledger_schema":1,"bad":null,"skipped":"ledger_schema older"},
        {"version":"3.0.0","protocol":5,"ledger_schema":2,"bad":"config refused (recorded when newest 3.0.0; a newer candidate permits retry)","skipped":null},
        {"version":"2.0.0","protocol":5,"ledger_schema":2,"bad":null,"skipped":null},
        {"version":"1.0.0","protocol":5,"ledger_schema":2,"bad":null,"skipped":null}
    ]);
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir(dir.path().join("bin")).unwrap();
    fs::write(
        dir.path().join("reply"),
        serde_json::to_vec(&reply).unwrap(),
    )
    .unwrap();
    fs::write(
        dir.path().join("bin/docker"),
        "#!/bin/sh\nprintf '%s' \"$*\" > \"$WRQ_CAPTURE/call\"\ncat > /dev/null\ncat \"$WRQ_CAPTURE/reply\"\n",
    )
    .unwrap();
    fs::set_permissions(
        dir.path().join("bin/docker"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["version", "--runner", "--all"])
        .env(
            "PATH",
            format!(
                "{}:{}",
                fs::canonicalize(dir.path().join("bin")).unwrap().display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("WRQ_CAPTURE", fs::canonicalize(dir.path()).unwrap())
        .env("XDG_CONFIG_HOME", fs::canonicalize(dir.path()).unwrap())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        [
            "1.0.0",
            "2.0.0",
            "3.0.0",
            "4.0.0",
            "config refused",
            "recorded when newest 3.0.0",
            "skipped: ledger_schema older",
            "pruning skipped: launcher protocol unknown"
        ]
        .iter()
        .all(|part| text.contains(part)),
        "{text}"
    );
    assert!(fs::read_to_string(dir.path().join("call"))
        .unwrap()
        .ends_with("vm versions"));
}

#[test]
fn version_runner_all_uses_the_generated_http_route_when_configured() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    fs::create_dir(dir.path().join("wrq")).unwrap();
    fs::write(
        dir.path().join("wrq/config.toml"),
        format!("url = 'http://{}'\n", server.server_addr()),
    )
    .unwrap();
    let mut reply = serde_json::to_value(Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("2.0.0".into()),
        ..Response::default()
    })
    .unwrap();
    reply["runner_pruning"] = serde_json::json!("pruning skipped: launcher protocol unknown");
    reply["runner_versions"] = serde_json::json!([{"version":"2.0.0","protocol":5,"ledger_schema":1,"bad":null,"skipped":null}]);
    let thread = std::thread::spawn(move || {
        let req = server.recv().unwrap();
        assert_eq!(req.url(), "/api/v1/client/versions");
        req.respond(wrq_runner::test_http::Response::from_string(
            reply.to_string(),
        ))
        .unwrap();
    });
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["version", "--runner", "--all"])
        .env("XDG_CONFIG_HOME", fs::canonicalize(dir.path()).unwrap())
        .output()
        .unwrap();
    thread.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("ledger_schema 1"));
    assert!(stdout.contains("pruning skipped: launcher protocol unknown"));
}

#[test]
fn version_runner_says_recovering_on_stderr_while_the_runner_reconciles() {
    let (output, _) = ask(&Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("0.1.0".into()),
        recovering: Some(2),
        ..Response::default()
    });
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("recovering: checking 2 running jobs"));
}

#[test]
fn status_runner_prints_what_the_runner_uses_of_its_own() {
    let (output, request) = ask_with(
        &["status", "--runner"],
        &Response {
            version: wrq_core::PROTOCOL_VERSION,
            runner_usage: Some(wrq_coordinator::OwnUsage {
                rss_bytes: 53556 * 1024,
                cpu_millis: 6_960_000,
                running_ms: (3 * 3600 + 12 * 60) * 1000,
            }),
            ..Response::default()
        },
    );
    assert!(output.status.success());
    assert_eq!(
        request["verb"], "version",
        "asked of the build, not the queue"
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "runner uses 52.3 MiB and 60.4% CPU averaged over 3h 12m\nrunner CPU report not available on this platform or runner\n"
    );
}

#[test]
fn status_runner_says_so_when_the_runner_cannot_read_its_use() {
    let (output, _) = ask_with(
        &["status", "--runner"],
        &Response {
            version: wrq_core::PROTOCOL_VERSION,
            ..Response::default()
        },
    );
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "runner use is not readable on this runner\nrunner CPU report not available on this platform or runner\n"
    );
}

#[test]
fn status_runner_prints_thread_cpu_seconds() {
    let mut reply = serde_json::to_value(Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Response::default()
    })
    .unwrap();
    reply["runner_cpu"] = serde_json::json!({
        "process": {"cpu_millis": 4250, "minute_cpu_millis": 1020},
        "threads": [
            {"name": "http-worker", "cpu_millis": 2310, "minute_cpu_millis": 450},
            {"name": "tick", "cpu_millis": 730, "minute_cpu_millis": null}
        ]
    });
    let (output, _) = ask_with(&["status", "--runner"], &reply);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    for row in [
        "process total: 4.250 s since start, 1.020 s last minute",
        "http-worker: 2.310 s since start, 0.450 s last minute",
        "tick: 0.730 s since start, last minute unavailable",
    ] {
        assert!(text.contains(row), "missing {row}: {text}");
    }
}

#[test]
fn status_runner_prints_http_route_costs() {
    let mut reply = serde_json::to_value(Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Response::default()
    })
    .unwrap();
    reply["http_route_costs"] = serde_json::json!([
        {"route":"/api/v1/hosts","status_class":"2xx","requests":10,"cpu_us":450,"response_bytes":1240,"p50_us":63,"p99_us":127},
        {"route":"<unknown>","status_class":"4xx","requests":1,"cpu_us":5,"response_bytes":23,"p50_us":7,"p99_us":7}
    ]);
    let (output, _) = ask_with(&["status", "--runner"], &reply);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<Vec<&str>> = text
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert!(
        rows.windows(2).any(|pair| pair[0]
            == ["/api/v1/hosts", "2xx", "10", "450", "1240", "63", "127"]
            && pair[1] == ["<unknown>", "4xx", "1", "5", "23", "7", "7"]),
        "{text}"
    );

    let (output, _) = ask_with(&["status", "--runner", "--json"], &reply);
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["http_route_costs"], reply["http_route_costs"]);

    let older_runner = Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Response::default()
    };
    let (output, _) = ask_with(&["status", "--runner", "--json"], &older_runner);
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(json.get("http_route_costs").is_none());
}

/// The note on stderr of `wrq version --runner` when the runner reports the checksum `sum`.
fn note_for(sum: Option<String>) -> String {
    let (output, _) = ask(&Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("0.1.0-1763500000".into()),
        runner_sha256: sum,
        ..Response::default()
    });
    assert!(output.status.success());
    String::from_utf8(output.stderr).unwrap()
}

#[test]
fn version_runner_tells_a_client_that_is_not_the_runners_to_self_update() {
    use sha2::{Digest, Sha256};
    let own = format!(
        "{:x}",
        Sha256::digest(fs::read(env!("CARGO_BIN_EXE_wrq")).unwrap())
    );
    let behind = note_for(Some("0".repeat(64)));
    assert!(behind.contains("wrq self-update"), "{behind}");
    assert_eq!(
        note_for(Some(own)),
        "",
        "the runner's own client is told nothing"
    );
    assert_eq!(note_for(None), "", "an older runner reports no checksum");
}

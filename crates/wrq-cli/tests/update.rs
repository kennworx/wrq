//! The update CLI against a scripted coordinator, without Docker or Forge.
#![allow(clippy::unwrap_used, reason = "fixture setup and replies must succeed")]
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

const UPDATE: &str = "/api/v1/client/update";
const PROGRESS: &str = "/api/v1/client/update/progress?version=v1";
const BUILD: &str = r#"{"verb":"build"}"#;
const APPLY: &str = r#"{"verb":"apply","version":"v1"}"#;
const START: Exchange<'static> = (BUILD, 200, r#"{"message":"building v1","version":"v1"}"#);
const UNAVAILABLE: Exchange<'static> = (PROGRESS, 503, "unavailable");
type Exchange<'a> = (&'a str, u16, &'a str);

fn fixture(args: &[&str]) -> (tempfile::TempDir, wrq_runner::test_http::Server, Command) {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    let url = format!("url = 'http://{}'\n", server.server_addr());
    std::fs::write(home.path().join("wrq/config.toml"), url).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
    command
        .arg("update")
        .args(args)
        .env("XDG_CONFIG_HOME", home.path())
        .env("WRQ_CALL_SECS", "2")
        .env("WRQ_POLL_MS", "5")
        .env(
            "WRQ_RECONNECT_SECS",
            if args == ["--build-only"] { "2" } else { "0" },
        );
    (home, server, command)
}

fn receive(server: &wrq_runner::test_http::Server) -> wrq_runner::test_http::Request {
    server
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .expect("expected an update request")
}

fn answer(server: &wrq_runner::test_http::Server, (expect, status, reply): Exchange<'_>) {
    let mut request = receive(server);
    if expect.starts_with('/') {
        assert_eq!(
            (request.method(), request.url()),
            (&wrq_runner::test_http::Method::Get, expect)
        );
    } else {
        assert_eq!(
            (request.method(), request.url()),
            (&wrq_runner::test_http::Method::Post, UPDATE)
        );
        let mut sent = String::new();
        request.as_reader().read_to_string(&mut sent).unwrap();
        assert_eq!(value(&sent), value(expect));
    }
    request
        .respond(wrq_runner::test_http::Response::from_string(reply).with_status_code(status))
        .unwrap();
}

fn run(args: &[&str], exchanges: &[Exchange<'_>], code: i32, lines: &[&str]) -> Output {
    let (_home, server, mut command) = fixture(args);
    let output = std::thread::scope(|scope| {
        let serving = scope.spawn(|| {
            for &exchange in exchanges {
                answer(&server, exchange);
            }
        });
        let output = command.output().unwrap();
        assert!(
            serving.join().is_ok(),
            "{:?}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            server.try_recv().unwrap().is_none(),
            "unexpected extra call"
        );
        output
    });
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{stderr}");
    let mut next = stderr.as_ref();
    for line in lines {
        assert!(next.contains(line), "missing {line:?} in {next:?}");
        next = next.split_once(line).unwrap().1;
    }
    output
}

#[test]
fn update_reconnect_window_begins_after_a_real_call_timeout() {
    let (_home, server, mut command) = fixture(&["--build-only"]);
    command
        .env("WRQ_CALL_SECS", "1")
        .env("WRQ_RECONNECT_SECS", "1");
    std::thread::scope(|scope| {
        let serving = scope.spawn(|| {
            answer(&server, START);
            let stalled = receive(&server);
            assert_eq!(stalled.url(), PROGRESS);
            // Keep the response open until the client's call timeout starts a new request.
            answer(&server, poll(&progress("staged", None)));
            drop(stalled);
        });
        let output = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        serving.join().unwrap();
        assert!(stderr.contains("reconnecting"), "{stderr}");
    });
}

#[test]
fn update_validates_wait_settings_before_posting() {
    for setting in ["WRQ_CALL_SECS", "WRQ_POLL_MS", "WRQ_RECONNECT_SECS"] {
        let (_home, server, mut command) = fixture(&[]);
        let output = command.env(setting, "invalid").output().unwrap();
        assert!(
            server.try_recv().unwrap().is_none(),
            "sent a POST with invalid {setting}"
        );
        assert_eq!(output.status.code(), Some(64));
        assert!(String::from_utf8_lossy(&output.stderr).contains(setting));
    }
}

#[test]
fn update_interrupts_both_wait_sleeps_without_mutating_again() {
    let pending = progress("pending", None);
    for (exchange, marker) in [(poll(&pending), "pending"), (UNAVAILABLE, "reconnecting")] {
        let (_home, server, mut command) = fixture(&[]);
        let mut child = command
            .env("WRQ_POLL_MS", "60000")
            .env("WRQ_RECONNECT_SECS", "60")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        answer(&server, START);
        answer(&server, exchange);
        let mut stderr = BufReader::new(child.stderr.take().unwrap()).lines();
        assert!(stderr
            .by_ref()
            .take(2)
            .any(|line| line.unwrap().contains(marker)));
        let signal = Command::new("kill")
            .args(["-s", "INT", &child.id().to_string()])
            .status()
            .unwrap();
        assert!(signal.success());
        let deadline = Instant::now() + Duration::from_secs(2);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("update did not wake from {marker} sleep");
            }
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        };
        assert_eq!(status.code(), Some(130));
        assert!(stderr.any(|line| line.unwrap().contains("build was not cancelled")));
        assert!(server.try_recv().unwrap().is_none());
    }
}

fn value(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}
fn poll(body: &str) -> Exchange<'_> {
    (PROGRESS, 200, body)
}
fn progress(state: &str, detail: Option<&str>) -> String {
    json!({"version":"v1","job_id":"job-1","state":state,"detail":detail}).to_string()
}

#[test]
fn update_waits_past_job_pass_and_reconnects_until_staged() {
    let lines = ["pending", "reconnecting", "Job passed", "version staged"];
    run(
        &["--build-only"],
        &[
            START,
            poll(&progress("pending", None)),
            UNAVAILABLE,
            poll(&progress("passed", None)),
            poll(&progress("staged", None)),
        ],
        0,
        &lines,
    );
}

#[test]
fn update_applies_only_after_staging() {
    let refusal = wrq_manager::Response {
        code: 64,
        error: Some("cannot switch while image prune apply is in flight".into()),
        ..Default::default()
    };
    let staged = progress("staged", None);
    let refusal = serde_json::to_string(&refusal).unwrap();
    let rejected = (APPLY, 400, refusal.as_str());
    let applied = (APPLY, 200, r#"{"message":"applied v1"}"#);
    let lines = [
        "version staged",
        "cannot switch while image prune apply is in flight",
    ];
    run(&[], &[START, poll(&staged), rejected], 64, &lines);
    let output = run(&[], &[START, poll(&staged), applied], 0, &lines[..1]);
    assert_eq!(output.stdout, b"applied v1\n");
}

#[test]
fn update_wait_reports_terminal_failures_without_applying() {
    let fetch = Some("runner version source: fetch failed");
    for (state, detail, expected) in [
        ("failed", fetch, "fetch failed before a Job was created"),
        ("superseded", None, "pending request superseded"),
        ("failed", Some("exit code 19"), "build failed: exit code 19"),
        ("unknown", None, "unknown build"),
        ("recorded", None, "not staged"),
        ("unexpected", None, "unrecognized build state"),
    ] {
        run(
            &[],
            &[START, poll(&progress(state, detail))],
            70,
            &[expected],
        );
    }
}

#[test]
fn update_single_call_forms() {
    let build = ["build", "--commit", "abc", "--allow-unverified"];
    for (args, body) in [
        (&["check"][..], r#"{"verb":"check"}"#),
        (&["hold"][..], r#"{"verb":"hold"}"#),
        (&["unhold"][..], r#"{"verb":"unhold"}"#),
        (
            &build[..],
            r#"{"verb":"build","commit":"abc","allow_unverified":true}"#,
        ),
        (&["apply"][..], r#"{"verb":"apply"}"#),
        (&["apply", "v1"][..], APPLY),
        (
            &["apply", "v1", "--confirm-schema"][..],
            r#"{"verb":"apply","version":"v1","confirm_schema":true}"#,
        ),
        (&["rollback"][..], r#"{"verb":"rollback"}"#),
    ] {
        let reply = (body, 200, r#"{"message":"reply"}"#);
        assert_eq!(run(args, &[reply], 0, &[]).stdout, b"reply\n");
    }
}

#[test]
fn update_status_shows_draining_jobs_and_hosts_without_a_reported_version() {
    let status = json!({
        "current": "v2", "check": null, "held": false, "builds": [], "history": [],
        "restart": {"state": "draining", "running_jobs": 2, "reason": "applying v3"},
        "hosts": [
            {"host": "alpha", "role": "coordinator", "version": "v2", "available": true},
            {"host": "beta", "role": "runner", "version": null, "available": false}
        ]
    });
    let output = run(&["status"], &[(UPDATE, 200, &status.to_string())], 0, &[]);
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "runner v2\n\
         scheduled update checks: not held\n\
         last check: none\n\
         restart: draining (2 running, applying v3)\n\
         host: alpha (coordinator) v2 [up]\n\
         host: beta (runner) unknown [down]\n"
    );
}

#[test]
fn update_status_reports_builds_and_history() {
    let record = |version, outcome, failure| {
        json!({
            "version":version,"commit":null,"trigger":null,"job_id":null,"build_started_ms":null,
            "build_finished_ms":null,"build_outcome":null,"build_failure":failure,"binary_sha256":null,
            "ledger_schema":null,"schema_changing":null,"applied_ms":null,"replaces":null,
            "applied_outcome":outcome,"ended_ms":null
        })
    };
    let status = json!({"current":"v0","check":"newer head","held":true,
        "autoupdate":true,"autoupdate_status":"stopped after 3 failed updates",
        "builds":[value(&progress("Running", None))],
        "history":[record("v-old", json!("never_applied"), Some("old fault")),
            record("v-other", json!({"rolled_back":"health check failed"}), None)]});
    let output = run(&["status"], &[(UPDATE, 200, &status.to_string())], 0, &[]);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let summary = [
        "v0",
        "newer head",
        "held",
        "job-1",
        "v-old",
        "old fault",
        "rolled back",
        "autoupdate: stopped after 3 failed updates",
    ];
    assert!(summary.iter().all(|text| stdout.contains(text)), "{stdout}");
}

#[test]
fn update_reconnects_only_for_progress_and_gives_up_at_the_deadline() {
    run(
        &[],
        &[(BUILD, 503, "unavailable")],
        70,
        &["operation outcome unknown"],
    );
    run(
        &[],
        &[START, UNAVAILABLE],
        69,
        &["gave up after waiting 0 s"],
    );
    run(&["status"], &[(UPDATE, 503, "unavailable")], 69, &["503"]);
    run(
        &["status"],
        &[(UPDATE, 404, "no update API")],
        70,
        &["no update API"],
    );
}

#[test]
fn update_does_not_retry_malformed_successful_progress() {
    let malformed = poll(r#"{"version":"v1","job_id":"build-1","detail":null}"#);
    let output = run(
        &["--build-only"],
        &[START, malformed],
        64,
        &[
            "could not be decoded: missing field `state`",
            "client may be older than the runner",
            "wrq version --runner",
            "just install",
        ],
    );
    assert!(!String::from_utf8_lossy(&output.stderr).contains("lost the coordinator"));
}

#[test]
fn malformed_successful_build_reply_still_reports_unknown_outcome() {
    run(
        &["--build-only"],
        &[(BUILD, 200, "{}")],
        70,
        &[
            "could not be decoded: missing field `message`",
            "client may be older than the runner",
            "operation outcome unknown",
        ],
    );
}

#[test]
fn update_rejects_replies_without_the_expected_build_identity() {
    let wrong = progress("staged", None).replace("v1", "v2");
    let missing = (BUILD, 200, r#"{"message":"build"}"#);
    run(&[], &[missing], 70, &["build reply has no version"]);
    run(
        &[],
        &[START, poll(&wrong)],
        70,
        &["progress reply names a different build"],
    );
}

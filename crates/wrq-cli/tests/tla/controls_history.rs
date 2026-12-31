#[test]
fn tla_controls_send_their_verb_and_say_what_was_asked() {
    let fixture = Fixture::new();
    for (args, verb) in [
        (vec!["tla", "pause", "abc"], "pause"),
        (vec!["tla", "freeze", "abc"], "freeze"),
        (vec!["tla", "unfreeze", "abc"], "unfreeze"),
        (vec!["tla", "release", "abc"], "release"),
        (
            vec!["tla", "hold", "abc", "--reason", "nightly build"],
            "hold",
        ),
    ] {
        let output = fixture.cmd(&args).output().unwrap();
        assert!(output.status.success(), "{args:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("abc {verb}\n")
        );
        let json: serde_json::Value =
            serde_json::from_slice(&fs::read(fixture.root().join(format!("{verb}.json"))).unwrap())
                .unwrap();
        assert_eq!(json["id"], "abc");
        assert_eq!(json["version"], wrq_core::PROTOCOL_VERSION);
        assert_eq!(json["verb"], verb);
        assert_eq!(
            json["reason"],
            if verb == "hold" {
                "nightly build".into()
            } else {
                serde_json::Value::Null
            }
        );
    }
    assert_eq!(
        fixture
            .cmd(&["tla", "hold"])
            .output()
            .unwrap()
            .status
            .code(),
        Some(64),
        "a job id is required"
    );
}

#[test]
fn tla_runs_and_series_send_their_query_and_print_the_answer_as_json() {
    let fixture = Fixture::new();
    let reply = |body: serde_json::Value| {
        let mut reply = serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"jobs":[],"logs":[],"cursor":0,"progress":"","error":null,"code":0});
        reply
            .as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        fs::write(
            fixture.root().join("reply.json"),
            serde_json::to_vec(&reply).unwrap(),
        )
        .unwrap();
    };
    let list = serde_json::json!({
        "key":{"project":"fixture","job":"model","configuration":"Spec.cfg"},
        "reference":{"spec_hash":"abc","config_hash":null}, "runs":[]
    });
    reply(serde_json::json!({"runs": list}));
    let output = fixture
        .cmd(&[
            "tla",
            "runs",
            "model",
            "--configuration",
            "Spec.cfg",
            "--project",
            "fixture",
            "--outcome",
            "passed",
            "--complete",
            "true",
            "--engine",
            "tlx",
            "--spec",
            "abc",
            "--comparable",
            "false",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        list
    );
    let sent: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.root().join("runs.json")).unwrap()).unwrap();
    assert_eq!(
        sent["runs"],
        serde_json::json!({
            "key":{"project":"fixture","job":"model","configuration":"Spec.cfg"},
            "outcome":"passed","complete":true,"engine":"tlx","spec_hash":"abc",
            "config_hash":null,"comparable":false
        })
    );
    // Without --project the current directory's project is asked for, and a bad flag is refused.
    let output = fixture
        .cmd(&["tla", "runs", "model", "--configuration", "Spec.cfg"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "");
    let sent: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.root().join("runs.json")).unwrap()).unwrap();
    assert_eq!(
        sent["runs"]["key"]["project"],
        fixture.root().file_name().unwrap().to_str().unwrap()
    );
    let refused = fixture
        .cmd(&[
            "tla",
            "runs",
            "model",
            "--configuration",
            "Spec.cfg",
            "--complete",
            "maybe",
        ])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(64));

    let series = serde_json::json!({"run":"abc-1","series":[]});
    reply(serde_json::json!({"series": series}));
    let output = fixture.cmd(&["tla", "series", "abc-1"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        series
    );
    let sent: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.root().join("series.json")).unwrap()).unwrap();
    assert_eq!(sent["id"], "abc-1");
}

#[test]
fn tla_unsupported_engine_option_exits_2_with_suggestion() {
    let fixture = Fixture::new();
    fs::write(
        fixture.root().join(".wrq.toml"),
        r#"
[jobs.sim]
kind = "tla"
spec = "Spec"
cfgs = ["Spec.cfg"]
simulate = { depth = 50, num = 100 }
"#,
    )
    .unwrap();
    let output = fixture.cmd(&["submit", "sim"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("simulate"), "stderr: {stderr}");
    assert!(stderr.contains("engine = \"tlc\""), "stderr: {stderr}");
}

#[test]
fn help_lists_exit_codes_and_wait_summary_and_tla_trace_work() {
    let fixture = Fixture::new();
    let help = fixture.cmd(&["--help"]).output().unwrap();
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(help_text.contains("Exit codes:"), "{help_text}");
    assert!(help_text.contains("65"), "{help_text}");
    assert!(help_text.contains("75"), "{help_text}");

    let log_text = "Progress(2) at now: 30 states generated, 15 distinct states found, 0 states left on queue.\nError: Invariant Safe is violated.\nState 1: <Initial predicate>\n/\\ x = 0\nState 2: <Bump line 8, col 1 of module Spec>\n/\\ x = 1\n";
    let job = serde_json::json!({
        "id": "j-trace-1",
        "name": "model",
        "job_file": "",
        "args": [],
        "tree": "/host",
        "source": {"project": "fixture", "worktree": "/fixture", "agent": null},
        "phase": "Ended",
        "outcome": "Unexpected",
        "submitted_at":"1970-01-01T00:00:01.000Z",
        "cpu_ids": [],
        "lease_until":"1970-01-01T00:00:00.000Z",
        "size": "Small",
        "tla": {"configuration": "Spec.cfg", "size": null, "identity": "tlc 1.8"},
        "attempt": {
            "host": "host",
            "started_at": "1970-01-01T00:00:01.000Z",
            "ended_at": "1970-01-01T00:00:01.500Z",
            "memory_limit": 1024,
            "usage": {"cpu_millis": 0, "peak_cpu_millis": 0, "memory": 0, "peak_memory": 0},
            "steps": [],
            "diagnostics": [],
            "facts": {
                "output_truncated": false,
                "exit_status": 12,
                "signal": null,
                "elapsed_ms": 500,
                "cap_exhausted": false,
                "tla": {
                    "counts": {"depth": 2, "generated": 30, "distinct": 15, "queue": 0},
                    "errors": ["Error: Invariant Safe is violated."],
                    "out_of_memory": false,
                    "checkpoint": null
                }
            }
        }
    });
    fs::write(
        fixture.root().join("reply.json"),
        serde_json::to_vec(&serde_json::json!({
            "version": wrq_core::PROTOCOL_VERSION,
            "jobs": [job],
            "logs": [{
                "sequence": 1,
                "newline": true,
                "timestamp": "1970-01-01T00:00:01.100Z",
                "service": "job",
                "stream": "Stdout",
                "text": log_text
            }],
            "cursor": 1,
            "progress": "ended",
            "error": null,
            "code": 0
        }))
        .unwrap(),
    )
    .unwrap();

    let summary_json = fixture
        .cmd(&["wait", "j-trace-1", "--summary", "--json"])
        .output()
        .unwrap();
    assert_eq!(summary_json.status.code(), Some(1));
    let parsed: wrq_runner::TlaSummary = serde_json::from_slice(&summary_json.stdout).unwrap();
    assert_eq!(parsed.engine.as_deref(), Some("tlc"));
    assert_eq!(parsed.outcome, "unexpected");
    assert_eq!(parsed.violation_type.as_deref(), Some("invariant"));
    assert_eq!(parsed.violation_name.as_deref(), Some("Safe"));
    assert_eq!(parsed.trace_length, 2);
    assert_eq!(parsed.actions, vec!["Bump"]);
    assert_eq!(parsed.running_ms, 500);

    let summary_txt = fixture
        .cmd(&["wait", "j-trace-1", "--summary"])
        .output()
        .unwrap();
    assert_eq!(summary_txt.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&summary_txt.stdout).contains("violation: invariant Safe"));

    let trace_json = fixture
        .cmd(&["tla", "trace", "j-trace-1", "--json"])
        .output()
        .unwrap();
    assert!(trace_json.status.success());
    let trace: wrq_runner::TlaTrace = serde_json::from_slice(&trace_json.stdout).unwrap();
    assert_eq!(trace.states.len(), 2);
    assert_eq!(trace.actions, vec!["Bump"]);

    let trace_txt = fixture
        .cmd(&["tla", "trace", "j-trace-1"])
        .output()
        .unwrap();
    assert!(trace_txt.status.success());
    assert!(String::from_utf8_lossy(&trace_txt.stdout).contains("State 2: <Bump>"));
}

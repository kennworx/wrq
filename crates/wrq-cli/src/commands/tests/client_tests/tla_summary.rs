#[test]
fn explain_outcome_describes_tla_parse_error_exit_65() {
    let mut job: wrq_manager::Job = serde_json::from_value(serde_json::json!({
        "id": "j-parse-65",
        "source": {
            "project": "wrq",
            "worktree": "/tmp/wt",
            "agent": null,
            "branch": null,
            "repository": null,
            "owner": null
        },
        "name": "model",
        "job_file": "",
        "args": [],
        "tree": "/tmp/wt",
        "phase": "Ended",
        "outcome": { "Failed": 65 },
        "submitted_ms": 1000,
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until": 0,
        "tla": {
            "configuration": "Spec.cfg",
            "size": null,
            "identity": "tlc 1.8"
        }
    }))
    .unwrap();
    let msg = crate::client::explain_outcome(&job, &wrq_runner::Outcome::Failed(65), None);
    assert_eq!(msg, "parse or semantic error (exit 65)");
    job.tla = None;
    let non_tla = crate::client::explain_outcome(&job, &wrq_runner::Outcome::Failed(65), None);
    assert_eq!(non_tla, "failed (exit 65)");
}

#[test]
fn build_tla_summary_extracts_all_fields_and_outcome_labels() {
    let log = "\
Auto-symmetry detected: 1 symmetry set
Progress(2) at now: 40 states generated, 20 distinct states found, 0 states left on queue.
Error: Invariant Safety is violated.
State 1: <Initial predicate>
/\\ x = 0
State 2: <Step line 5, col 1 of module M>
/\\ x = 1
";
    let mut job: wrq_manager::Job = serde_json::from_value(serde_json::json!({
        "id": "j-sum",
        "source": {
            "project": "wrq",
            "worktree": "/tmp/wt",
            "agent": null,
            "branch": null,
            "repository": null,
            "owner": null
        },
        "name": "model",
        "job_file": "",
        "args": [],
        "tree": "/tmp/wt",
        "phase": "Ended",
        "outcome": "Unexpected",
        "submitted_ms": 1000,
        "prior_running_ms": 500,
        "cpu_ids": [],
        "attempt": {
            "host": "pve",
            "started_ms": 1000,
            "ended_ms": 2200,
            "memory_limit": 1024,
            "usage": {"cpu_millis": 0, "peak_cpu_millis": 0, "memory": 0, "peak_memory": 0},
            "steps": [],
            "diagnostics": [],
            "facts": null
        },
        "fault": null,
        "host": null,
        "lease_until": 0,
        "tla": {
            "configuration": "Spec.cfg",
            "size": null,
            "identity": "tlc 1.8"
        }
    }))
    .unwrap();
    let summary = crate::client::build_tla_summary("j-sum", Some(&job), 1, log);
    assert_eq!(summary.engine.as_deref(), Some("tlc"));
    assert_eq!(summary.outcome, "unexpected");
    assert_eq!(summary.exit_code, 1);
    assert_eq!(summary.violation_type.as_deref(), Some("invariant"));
    assert_eq!(summary.violation_name.as_deref(), Some("Safety"));
    assert_eq!(summary.running_ms, 1700);
    assert_eq!(summary.trace_length, 2);
    assert_eq!(summary.actions, vec!["Step"]);
    assert!(summary.counts.unwrap().optimization_reduced);

    for (outcome, expected) in [
        (wrq_runner::Outcome::Passed, "passed"),
        (wrq_runner::Outcome::Failed(65), "failed"),
        (wrq_runner::Outcome::Oom, "oom"),
        (wrq_runner::Outcome::Timeout, "timeout"),
        (wrq_runner::Outcome::Cancelled, "cancelled"),
        (
            wrq_runner::Outcome::Paused(wrq_runner::Pause::new(wrq_runner::PauseKind::Cap, "cap")),
            "paused",
        ),
        (wrq_runner::Outcome::Error("boom".into()), "error"),
    ] {
        job.outcome = Some(outcome);
        let s = crate::client::build_tla_summary("j-sum", Some(&job), 0, "");
        assert_eq!(s.outcome, expected);
    }
    for (code, expected) in [
        (0, "passed"),
        (70, "error"),
        (75, "paused"),
        (124, "timeout"),
        (130, "cancelled"),
        (137, "oom"),
        (65, "failed"),
    ] {
        let fallback = crate::client::build_tla_summary("j-none", None, code, "");
        assert_eq!(fallback.outcome, expected);
    }
}

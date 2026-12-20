//! Unit tests for TLA+ trace, violation, and summary parsing (`tla_trace`).

use crate::{
    detect_optimization_reduced, format_tla_summary_text, format_tla_trace_text,
    parse_tla_parse_error, parse_tla_trace, parse_tla_violation, summarize_tla_log, Counts,
    TlaSummary, TlaSummaryCounts, TlaTrace, TlaViolation, TraceLasso,
};

#[test]
fn parses_invariant_trace_actions_and_counts() {
    let log = "\
TLC2 Version 2.19
Auto-symmetry detected: 2 symmetry sets enabled
Progress(3) at 2026-12-20 12:00:00: 120 states generated, 45 distinct states found, 0 states left on queue.
Error: Invariant TypeOK is violated.
Error: The behavior up to this point is:
State 1: <Initial predicate>
/\\ x = 0
/\\ y = 1

State 2: <Step line 14, col 3 to line 18, col 10 of module Spec>
/\\ x = 1
/\\ y = 1

State 3: <BadStep line 20, col 3 to line 22, col 9 of module Spec>
/\\ x = -1
/\\ y = 1
Finished in 01s at (2026-12-20 12:00:01)
";
    let facts = summarize_tla_log(log);
    assert_eq!(
        parse_tla_violation(&facts.errors),
        Some(TlaViolation {
            kind: "invariant".into(),
            name: Some("TypeOK".into()),
        })
    );
    assert_eq!(parse_tla_parse_error(&facts.errors), None);
    assert!(detect_optimization_reduced(log));

    let trace = parse_tla_trace(log);
    assert_eq!(trace.states.len(), 3);
    assert_eq!(trace.states[0].label, "Initial predicate");
    assert_eq!(trace.states[1].label, "Step");
    assert_eq!(trace.states[2].label, "BadStep");
    assert_eq!(trace.actions, vec!["Step", "BadStep"]);
    assert_eq!(trace.lasso, None);

    let text = format_tla_trace_text(&trace);
    assert!(text.contains("State 1: <Initial predicate>"));
    assert!(text.contains("State 3: <BadStep>"));
    assert!(text.contains("/\\ x = -1"));
}

#[test]
fn parses_temporal_lasso_stuttering_deadlock_and_parse_errors() {
    let lasso_log = "\
Error: Temporal property Liveness is violated.
State 1: <Initial predicate>
/\\ pc = \"idle\"
State 2: <Loop line 10, col 1 of module Live>
/\\ pc = \"busy\"
Back to state 1: <Reset line 15, col 1 of module Live>
";
    let trace = parse_tla_trace(lasso_log);
    assert_eq!(trace.states.len(), 2);
    assert_eq!(trace.actions, vec!["Loop"]);
    assert_eq!(
        trace.lasso,
        Some(TraceLasso {
            back_to: Some(1),
            kind: "back_to_state".into(),
            label: "Reset".into(),
        })
    );
    assert!(format_tla_trace_text(&trace).contains("Back to state 1: <Reset>"));

    let stutter_log = "State 1: <Initial predicate>\n/\\ x = 0\nState 2: Stuttering\n";
    let stutter = parse_tla_trace(stutter_log);
    assert_eq!(stutter.states.len(), 1);
    assert_eq!(
        stutter.lasso,
        Some(TraceLasso {
            back_to: None,
            kind: "stuttering".into(),
            label: "Stuttering".into(),
        })
    );
    assert!(format_tla_trace_text(&stutter).contains("Stuttering"));

    let state_prefixed_lasso =
        "State 1: <Initial predicate>\n/\\ x = 0\nState 2: Back to state 1.\n";
    let prefixed = parse_tla_trace(state_prefixed_lasso);
    assert_eq!(prefixed.states.len(), 1);
    assert_eq!(
        prefixed.lasso,
        Some(TraceLasso {
            back_to: Some(1),
            kind: "back_to_state".into(),
            label: String::new(),
        })
    );
    assert_eq!(
        format_tla_trace_text(&TlaTrace::default()),
        "no counterexample trace found\n"
    );

    assert_eq!(parse_tla_violation(&[]), None);
    assert_eq!(
        parse_tla_violation(&["Error: Invariant TypeOK is not defined.".into()]),
        None
    );
    assert_eq!(
        parse_tla_violation(&["Error: Deadlock reached.".into()]),
        Some(TlaViolation {
            kind: "deadlock".into(),
            name: None,
        })
    );
    for (line, kind, name) in [
        (
            "Error: Action property StepOK is violated.",
            "action_property",
            "StepOK",
        ),
        (
            "Error: Temporal property Live is violated.",
            "temporal_property",
            "Live",
        ),
        (
            "Error: Property Witness never witnessed.",
            "property",
            "Witness",
        ),
        (
            "Error: The _POSSIBLE predicate Reach was never witnessed.",
            "possible",
            "Reach",
        ),
    ] {
        assert_eq!(
            parse_tla_violation(&[line.into()]),
            Some(TlaViolation {
                kind: kind.into(),
                name: Some(name.into()),
            })
        );
    }
    assert_eq!(
        parse_tla_parse_error(&[
            "Error: Something else".into(),
            "Error: Parse error at line 3".into(),
        ]),
        Some("Error: Parse error at line 3".into())
    );
    assert!(!detect_optimization_reduced("plain log output\n"));

    let summary = TlaSummary {
        id: "abc".into(),
        engine: Some("tlc".into()),
        outcome: "unexpected".into(),
        exit_code: 1,
        violation_type: Some("temporal_property".into()),
        violation_name: Some("Liveness".into()),
        parse_error: Some("Error: Parse error".into()),
        counts: Some(TlaSummaryCounts::from_counts(
            Counts {
                depth: 3,
                generated: 10,
                distinct: 5,
                queue: 0,
            },
            true,
        )),
        running_ms: 1200,
        trace_length: 2,
        actions: vec!["Loop".into()],
        lasso: trace.lasso,
    };
    let rendered = format_tla_summary_text(&summary);
    assert!(rendered.contains("engine=tlc outcome=unexpected exit=1 running_ms=1200"));
    assert!(rendered.contains("violation: temporal_property Liveness"));
    assert!(rendered.contains("parse_error: Error: Parse error"));
    assert!(rendered.contains("optimization_reduced=true"));
    assert!(rendered.contains("trace: length=2 actions=[Loop]"));
    assert!(rendered.contains("lasso: back_to_state (Reset)"));
}

#[test]
fn parses_tlx_optimization_reduced_without_leaking_footer_and_parses_simulation_counts() {
    let tlx_log = "\
Error: Invariant Safety is violated.
State 1: <Initial predicate>
/\\ x = 0
State 2: <Step>
/\\ x = 1
336 states generated, 112 distinct states found, 0 states left on queue (optimization-reduced).
";
    assert!(detect_optimization_reduced(tlx_log));
    let trace = parse_tla_trace(tlx_log);
    assert_eq!(trace.states.len(), 2);
    assert_eq!(trace.states[1].body, "/\\ x = 1");

    let sim_log = "\
Running Random Simulation with seed 42.
Error: Invariant Safety is violated.
State 1: <Initial predicate>
/\\ x = 0
The number of states generated: 18,747
The maximum length of the traces is 25.
800 traces generated.
";
    let sim_trace = parse_tla_trace(sim_log);
    assert_eq!(sim_trace.states.len(), 1);
    assert_eq!(sim_trace.states[0].body, "/\\ x = 0");
    let facts = summarize_tla_log(sim_log);
    assert_eq!(
        facts.counts,
        Some(Counts {
            depth: 25,
            generated: 18_747,
            distinct: 0,
            queue: 0,
        })
    );
}

use crate::tla_result::{settle_tla, summarize};

// r[verify jobs.model-progress]
#[test]
fn progress_lines_report_depth_and_counters() {
    let line = "Progress(12) at 2026-11-15 12:00:00: 1,200 states generated, 900 distinct states found, 300 states left on queue.";
    let counts = crate::tla_result::progress_counts(line).unwrap();
    assert_eq!(
        (
            counts.depth,
            counts.generated,
            counts.distinct,
            counts.queue
        ),
        (12, 1200, 900, 300)
    );
    let tlc = "Progress(7) at 2026-11-15 12:00:00: 1,000 states generated (1 s/min), 400 distinct states found (1 ds/min), 200 states left on queue.";
    let counts = crate::tla_result::progress_counts(tlc).unwrap();
    assert_eq!(
        (
            counts.depth,
            counts.generated,
            counts.distinct,
            counts.queue
        ),
        (7, 1000, 400, 200)
    );
    assert!(crate::tla_result::progress_counts("not progress").is_none());
}
use crate::Outcome;
use wrq_core::Expectation;

#[test]
fn tla_final_probe_reports_queue_ratio_and_growth() {
    let facts = summarize("100 states generated, 100 distinct states found, 20 states left on queue.\n200 states generated, 100 distinct states found, 41 states left on queue.\n");
    let json = serde_json::to_value(facts).unwrap();
    assert_eq!(json["probe"]["queue_percent"], 41);
    assert_eq!(json["probe"]["growth_percent"], 21);
    assert_eq!(json["probe"]["expanding"], true);
    assert!(summarize("").probe.is_none());
    assert!(
        summarize("0 states generated, 0 distinct states found, 0 states left on queue.")
            .probe
            .is_none()
    );
    let one =
        summarize("100 states generated, 100 distinct states found, 40 states left on queue.")
            .probe
            .unwrap();
    assert!(one.expanding);
    assert!(one.growth_percent.is_none());
    let small = summarize("100 states generated, 100 distinct states found, 20 states left on queue.\n200 states generated, 100 distinct states found, 29 states left on queue.").probe.unwrap();
    assert!(!small.expanding);
    let grew = summarize("100 states generated, 100 distinct states found, 20 states left on queue.\n200 states generated, 100 distinct states found, 30 states left on queue.").probe.unwrap();
    assert!(grew.expanding);
}

// r[verify jobs.model-verdict]
#[test]
fn tla_must_fail_matches_only_the_diagnostic_property_field() {
    for message in [
        "Error: Invariant Safety is violated.",
        "Error: Temporal property Safety was violated.",
        "Error: Action property Safety is violated.",
        "Error: Property Safety never witnessed.",
    ] {
        let facts = summarize(message);
        assert_eq!(
            settle_tla(Some(12), &Expectation::Fail("Safety".into()), &facts),
            Outcome::Passed
        );
        for name in [
            "Error",
            "Invariant",
            "Temporal",
            "Action",
            "property",
            "Property",
            "is",
            "was",
            "violated",
            "never",
            "witnessed",
        ] {
            assert_eq!(
                settle_tla(Some(12), &Expectation::Fail(name.into()), &facts),
                Outcome::Unexpected,
                "{name}: {message}"
            );
        }
    }
    let possible = summarize("Error: The _POSSIBLE predicate PossibleA at line 211, col 19 to line 211, col 69 of module India was never witnessed.");
    assert_eq!(
        settle_tla(Some(12), &Expectation::Fail("PossibleA".into()), &possible),
        Outcome::Passed
    );
    assert_eq!(
        settle_tla(Some(12), &Expectation::Fail("India".into()), &possible),
        Outcome::Unexpected
    );
    assert_eq!(
        settle_tla(
            Some(12),
            &Expectation::Fail("Invariant".into()),
            &summarize("Error: Invariant Invariant is violated.")
        ),
        Outcome::Passed
    );
}

// r[verify jobs.model-verdict]
#[test]
fn tla_expected_property_must_be_the_one_reported() {
    let facts = summarize("Error: Invariant Safety is violated.\n1,024 states generated, 512 distinct states found, 3 states left on queue.\nThe depth of the complete state graph search is 9.\n");
    assert_eq!(facts.counts.unwrap().generated, 1024);
    assert_eq!(facts.counts.unwrap().depth, 9);
    assert_eq!(
        settle_tla(Some(12), &Expectation::Fail("Safety".into()), &facts),
        Outcome::Passed
    );
    assert_eq!(
        settle_tla(Some(12), &Expectation::Fail("Safe".into()), &facts),
        Outcome::Unexpected
    );
    assert_eq!(
        settle_tla(Some(0), &Expectation::Fail("Safety".into()), &facts),
        Outcome::Unexpected
    );
}

// r[verify jobs.model-verdict]
// r[verify jobs.checker-exit]
#[test]
fn tla_verdicts_follow_tlcq_exit_classes_and_word_boundaries() {
    let pass = summarize("Progress(7) at now: 1,000 states generated (1 s/min), 400 distinct states found (1 ds/min), 200 states left on queue.\n");
    assert_eq!(pass.counts.unwrap().queue, 200);
    assert_eq!(pass.counts.unwrap().depth, 7);
    assert_eq!(
        settle_tla(Some(0), &Expectation::Pass, &pass),
        Outcome::Passed
    );
    for code in [10, 11, 12, 13, 14] {
        assert_eq!(
            settle_tla(Some(code), &Expectation::Pass, &pass),
            Outcome::Unexpected
        );
    }
    for code in [75, 76, 77, 150, 151] {
        assert_eq!(
            settle_tla(Some(code), &Expectation::Pass, &pass),
            Outcome::Failed(crate::TLA_PARSE_ERROR_EXIT)
        );
    }
    let tlx_parse = summarize("Error: Parse error in Spec.tla line 4\n");
    assert_eq!(
        settle_tla(Some(1), &Expectation::Pass, &tlx_parse),
        Outcome::Failed(crate::TLA_PARSE_ERROR_EXIT)
    );
    let tlx_sem = summarize("Error: Parsing or semantic analysis failed.\n");
    assert_eq!(
        settle_tla(Some(1), &Expectation::Pass, &tlx_sem),
        Outcome::Failed(crate::TLA_PARSE_ERROR_EXIT)
    );
    for (code, reason) in [
        (Some(2), "checker did not complete: exit 2"),
        (Some(101), "checker did not complete: exit 101"),
        (Some(255), "checker did not complete: exit 255"),
        (
            None,
            "checker did not complete: terminated without an exit status",
        ),
    ] {
        assert_eq!(
            settle_tla(code, &Expectation::Pass, &pass),
            Outcome::Error(reason.into())
        );
    }
    let oom = summarize("java.lang.OutOfMemoryError\n");
    assert_eq!(
        settle_tla(Some(1), &Expectation::Pass, &oom),
        Outcome::Error("engine ran out of memory".into())
    );
    for (message, property) in [
        ("Error: Deadlock reached.", "deadlock"),
        ("Error: Temporal property Live was violated.", "Live"),
        ("Error: Property Witness never witnessed.", "Witness"),
    ] {
        let facts = summarize(message);
        assert_eq!(
            settle_tla(Some(11), &Expectation::Fail(property.into()), &facts),
            Outcome::Passed
        );
        assert_eq!(
            settle_tla(Some(0), &Expectation::Fail(property.into()), &facts),
            Outcome::Unexpected
        );
    }
    for error in [
        "Error: Invariant xSafety is violated.",
        "Error: Invariant Safety_x is violated.",
        "Error: Safety not checked",
    ] {
        assert_eq!(
            settle_tla(
                Some(12),
                &Expectation::Fail("Safety".into()),
                &summarize(error)
            ),
            Outcome::Unexpected
        );
    }
    assert_eq!(Outcome::Unexpected.exit_code(), 1);
}
// r[verify jobs.quint-invariants]
#[test]
fn quint_named_expectation_matches_only_its_checker_invariant() {
    use wrq_core::Expectation;
    let expected = Expectation::Fail("q_inv_Safe".into());
    let matching = summarize("Error: Invariant q_inv_Safe is violated.\n");
    let other = summarize("Error: Invariant q_inv_Other is violated.\n");
    assert_eq!(
        settle_tla(Some(12), &expected, &matching),
        crate::Outcome::Passed
    );
    assert_eq!(
        settle_tla(Some(12), &expected, &other),
        crate::Outcome::Unexpected
    );
    assert_eq!(
        settle_tla(Some(0), &expected, &matching),
        crate::Outcome::Unexpected
    );
    assert_eq!(
        settle_tla(Some(12), &Expectation::Pass, &matching),
        crate::Outcome::Unexpected
    );
}

// r[verify jobs.quint-invariants]
#[test]
fn quint_current_pin_reports_combined_invariants_and_temporal_properties() {
    let invariant = summarize("Error: Invariant q_inv is violated.\n");
    assert_eq!(
        settle_tla(
            Some(12),
            &Expectation::Fail("q_inv_Safe".into()),
            &invariant
        ),
        Outcome::Unexpected
    );
    let temporal = summarize("Error: Temporal property q_temporalProps is violated.\n");
    assert_eq!(
        settle_tla(
            Some(12),
            &Expectation::Fail("q_temporalProps".into()),
            &temporal
        ),
        Outcome::Passed
    );
}

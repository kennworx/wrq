use crate::client_waiting::{bounded, short};

#[test]
fn waiting_short_keeps_resource_and_estimate_clauses() {
    assert_eq!(short("#1 of 1, behind 0 jobs of higher priority; needs 8 CPUs; 0 free of 16 general; 16 general CPUs held by 4 jobs; the first ends in about 3m10s (cap 18m, ran 14m50s); expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s); estimate for the first position"), "needs 8 CPUs; 0 free of 16 general; the first ends in about 3m10s (cap 18m, ran 14m50s); expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s)");
    assert_eq!(
        short("#1 of 1, behind 0 jobs of higher priority; needs 1.9 CPUs measured (8 declared); 1.2 free of 16 in pool; 0 of 0 TLA CPUs lent; 14.8 counted CPUs held by 4 jobs"),
        "needs 1.9 CPUs measured (8 declared); 1.2 free of 16 in pool"
    );
    assert_eq!(
        short("#1 of 1; needs 8 CPUs; — no cap and fewer than three durations"),
        "needs 8 CPUs; — no cap and fewer than three durations"
    );
    assert_eq!(
        short("queue held since 20:51:44; — queue held"),
        "queue held since 20:51:44; — queue held"
    );
    assert_eq!(
        short("#1 of 1; expected start in about 0s; the first is past its typical end by 5m10s"),
        "expected start in about 0s; the first is past its typical end by 5m10s"
    );
    assert_eq!(short("#1 of 1; expected start any moment (estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds)"), "expected start any moment (estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds)");
    assert_eq!(short("#1 of 1; needs 1 CPU; expected start in about 1m (estimate from the cap: 2m; holder name unavailable); estimate for the first position"), "needs 1 CPU; expected start in about 1m (estimate from the cap: 2m; holder name unavailable)");
    assert_eq!(short("pinned to host1"), "pinned to host1");
}

#[test]
fn waiting_text_is_bounded_on_a_utf8_boundary() {
    let text = format!("{}🙂", "a".repeat(510));
    assert_eq!(bounded(&text), "a".repeat(510));
    assert_eq!(bounded("short"), "short");
}

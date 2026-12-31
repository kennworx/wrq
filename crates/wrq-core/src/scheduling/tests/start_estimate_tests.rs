use crate::{estimate_start, EstimateHolder, EstimateInput, StartEstimate};

fn holder(elapsed_secs: u64) -> EstimateHolder {
    EstimateHolder {
        name: "gate".into(),
        cpus: 8,
        memory_mib: 8192,
        elapsed_secs,
        timing_available: true,
        typical_secs: Some(crate::typical_wait_holder_duration(&[580; 20], Some(2700)).unwrap()),
        samples: 20,
    }
}

fn input(holders: &[EstimateHolder]) -> EstimateInput<'_> {
    EstimateInput {
        needs_cpus: 8,
        needs_memory_mib: 8192,
        free_cpus: 0,
        free_memory_mib: 0,
        holders,
    }
}

#[test]
fn estimate_start_median_and_overdue() {
    let estimate = estimate_start(&input(&[holder(200)]));
    assert_eq!(crate::render_start_estimate(&estimate), "expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s); estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds");
    assert_eq!(
        estimate,
        StartEstimate::Available {
            in_secs: 380,
            source: "gate".into(),
            typical_secs: 580,
            samples: 20,
            overdue_secs: 0
        }
    );
    let overdue = estimate_start(&input(&[holder(890)]));
    assert_eq!(crate::render_start_estimate(&overdue), "expected start in about 0s (estimate from the last 20 runs of gate: median 9m40s); the first is past its typical end by 5m10s; estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds");
}

#[test]
fn estimate_start_keeps_full_second_range_and_stable_release_order() {
    let first = EstimateHolder {
        name: "first".into(),
        typical_secs: Some(u64::MAX),
        ..holder(0)
    };
    let second = EstimateHolder {
        name: "second".into(),
        ..first.clone()
    };
    let estimate = estimate_start(&input(&[first, second]));
    let json = serde_json::to_value(&estimate).unwrap();
    assert_eq!(json["in_secs"], u64::MAX);
    assert_eq!(json["typical_secs"], u64::MAX);
    assert_eq!(json["source"], "first");
    let overdue = EstimateHolder {
        typical_secs: Some(0),
        ..holder(u64::MAX)
    };
    assert_eq!(
        estimate_start(&input(&[overdue])),
        StartEstimate::Available {
            in_secs: 0,
            source: "gate".into(),
            typical_secs: 0,
            samples: 20,
            overdue_secs: u64::MAX,
        }
    );
}

#[test]
fn estimate_start_overdue_note_describes_released_holders_only() {
    let mut a = holder(600);
    a.name = "a".into();
    let mut b = holder(1000);
    b.name = "b".into();
    let estimate = estimate_start(&input(&[a, b]));
    assert_eq!(crate::render_start_estimate(&estimate), "expected start in about 0s (estimate from the last 20 runs of a: median 9m40s); the first is past its typical end by 20s; estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds");
}

#[test]
fn estimate_start_unavailable_does_not_repeat_dash() {
    let reason = crate::typical_wait_holder_duration(&[], None).unwrap_err();
    assert_eq!(
        crate::render_start_estimate(&StartEstimate::Unavailable {
            reason: reason.into()
        }),
        "— no cap and fewer than three durations"
    );
}

#[test]
fn estimate_start_fallback_missing_and_insufficient() {
    let mut h = holder(200);
    h.typical_secs = Some(crate::typical_wait_holder_duration(&[100, 200], Some(2700)).unwrap());
    h.samples = 2;
    let cap = estimate_start(&input(&[h.clone()]));
    assert_eq!(crate::render_start_estimate(&cap), "expected start in about 41m40s (estimate from the cap: 45m); estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds");
    h.typical_secs = None;
    assert_eq!(
        crate::render_start_estimate(&estimate_start(&input(&[h]))),
        "— no cap and fewer than three durations"
    );
    let holders = [holder(200)];
    let mut request = input(&holders);
    request.needs_cpus = 16;
    assert_eq!(crate::render_start_estimate(&estimate_start(&request)), "— no holder will free enough: needs 16 CPUs and 8.0 GiB; at most 8 CPUs and 8.0 GiB available");
}

#[test]
fn estimate_start_cap_without_a_holder_name_says_so() {
    let mut anonymous = holder(200);
    anonymous.name.clear();
    anonymous.typical_secs = Some(2700);
    anonymous.samples = 0;
    let result = estimate_start(&input(&[anonymous]));
    assert_eq!(crate::render_start_estimate(&result), "expected start in about 41m40s (estimate from the cap: 45m; holder name unavailable); estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds");
}

#[test]
fn estimate_start_immediately_when_resources_already_fit() {
    let mut request = input(&[]);
    request.free_cpus = 8;
    request.free_memory_mib = 8192;
    assert_eq!(crate::render_start_estimate(&estimate_start(&request)), "expected start any moment (estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds)");
}

#[test]
fn estimate_start_ignores_holders_with_no_requested_resources() {
    let mut irrelevant = holder(0);
    irrelevant.cpus = 0;
    irrelevant.memory_mib = 0;
    irrelevant.typical_secs = None;
    let result = estimate_start(&input(&[irrelevant, holder(200)]));
    assert_eq!(crate::render_start_estimate(&result), "expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s); estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds");
}

#[test]
fn estimate_start_waits_for_enough_holders_in_end_order() {
    let mut first = holder(400);
    first.cpus = 4;
    first.memory_mib = 1024;
    let mut second = holder(200);
    second.cpus = 4;
    second.memory_mib = 7168;
    let result = estimate_start(&input(&[second, first]));
    assert_eq!(crate::render_start_estimate(&result), "expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s); estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds");
    let mut overdue = holder(890);
    overdue.cpus = 4;
    overdue.memory_mib = 1024;
    let mut later = holder(200);
    later.cpus = 4;
    later.memory_mib = 7168;
    let result = estimate_start(&input(&[overdue, later]));
    assert_eq!(crate::render_start_estimate(&result), "expected start in about 6m20s (estimate from the last 20 runs of gate: median 9m40s); the first is past its typical end by 5m10s; estimate for the first position; assumes interchangeable CPUs; ignores lending, shares and holds");
}

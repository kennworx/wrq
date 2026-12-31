// r[verify ci.sizing-labels]
// r[verify ci.invalid-size]
#[test]
fn sizing_labels_select_a_profile() {
    let config = forgejo("");
    assert_eq!(
        crate::forgejo_job::registration_labels(&config),
        [
            "cpu-1", "cpu-2", "cpu-4", "cpu-8", "cpu-16", "mem-2", "mem-4", "mem-8", "mem-16",
            "mem-32"
        ]
    );
    for (labels, expected) in [
        (vec!["docker"], profile(4, 8)),
        (vec!["cpu-8", "mem-16"], profile(8, 16)),
        (vec!["cpu-2"], profile(2, 8)),
        (vec!["mem-4"], profile(4, 4)),
    ] {
        assert_eq!(
            crate::forgejo_job::profile_for_labels(&labels, &config).unwrap(),
            (expected, false)
        );
    }
    for labels in [
        vec!["cpu-3"],
        vec!["mem-99"],
        vec!["cpu-x"],
        vec!["mem-"],
        vec!["cpu-2", "cpu-2"],
        vec!["mem-4", "mem-8"],
        vec!["cpu-02"],
    ] {
        crate::forgejo_job::profile_for_labels(&labels, &config).unwrap_err();
    }
}

// r[verify ci.invalid-freeze-label]
#[test]
fn malformed_and_duplicate_freeze_ready_labels_are_refused() {
    let config = forgejo("");
    for (labels, reason) in [
        (
            vec!["freeze-ready", "freeze-ready"],
            "duplicate freeze-ready label: freeze-ready",
        ),
        (
            vec!["freeze-ready=yes"],
            "malformed freeze-ready label: freeze-ready=yes",
        ),
    ] {
        assert_eq!(
            crate::forgejo_job::profile_for_labels(&labels, &config).unwrap_err(),
            reason
        );
    }
}

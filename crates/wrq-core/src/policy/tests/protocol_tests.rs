use crate::protocol::{accepts, accepts_from, OLDEST_SERVED, PROTOCOL_VERSION};

#[test]
fn a_build_accepts_its_own_version() {
    assert!(accepts(PROTOCOL_VERSION));
}

#[test]
fn a_build_refuses_a_version_that_does_not_exist_yet() {
    assert!(!accepts(PROTOCOL_VERSION + 1));
    assert!(!accepts(0));
}

#[test]
fn a_newer_build_also_accepts_the_previous_version() {
    assert!(accepts_from(2, 2));
    assert!(accepts_from(2, 1));
}

#[test]
fn a_newer_build_refuses_older_versions_than_the_previous_one() {
    assert!(!accepts_from(3, 1));
    assert!(!accepts_from(3, 4));
}

#[test]
fn the_first_version_has_no_previous_one() {
    assert!(!accepts_from(1, 0));
}

#[test]
fn protocol_five_serves_only_itself_because_a_paused_outcome_changed_shape() {
    assert_eq!(PROTOCOL_VERSION, 5);
    assert_eq!(OLDEST_SERVED, 5);
    assert!(accepts(5));
    assert!(!accepts(4), "protocol 4 reads a paused outcome as a string");
    assert!(!accepts(3));
    // The previous-version rule is unchanged for the version switch, and for the next bump.
    assert!(accepts_from(PROTOCOL_VERSION, 4));
}

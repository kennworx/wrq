use crate::protocol::{accepts, accepts_from, PROTOCOL_VERSION};

#[test]
fn a_build_accepts_its_own_version() {
    assert!(accepts(PROTOCOL_VERSION));
    assert!(accepts_from(2, 2));
}

#[test]
fn only_the_matching_nonzero_protocol_is_accepted() {
    assert_eq!(PROTOCOL_VERSION, 6);
    for different in [0, 3, 4, 5, 7] {
        assert!(!accepts(different));
    }
    assert!(!accepts_from(2, 1));
    assert!(!accepts_from(2, 3));
    assert!(!accepts_from(0, 0));
}

use crate::{
    decide_recordless_cancel, recordless_safe_to_release, AttemptRecordPresence,
    RecordlessCancelAction,
};

#[test]
fn recordless_cancel_tears_down_only_when_cancel_missing_and_not_starting() {
    assert_eq!(
        decide_recordless_cancel(true, AttemptRecordPresence::Missing, false),
        RecordlessCancelAction::TeardownRecordless
    );
    assert_eq!(
        decide_recordless_cancel(false, AttemptRecordPresence::Missing, false),
        RecordlessCancelAction::FailClosed
    );
    assert_eq!(
        decide_recordless_cancel(true, AttemptRecordPresence::Present, false),
        RecordlessCancelAction::FailClosed
    );
    assert_eq!(
        decide_recordless_cancel(true, AttemptRecordPresence::Corrupt, false),
        RecordlessCancelAction::FailClosed
    );
    assert_eq!(
        decide_recordless_cancel(true, AttemptRecordPresence::Missing, true),
        RecordlessCancelAction::FailClosed
    );
}

#[test]
fn recordless_release_requires_missing_complete_teardown_and_no_resources() {
    assert!(recordless_safe_to_release(
        AttemptRecordPresence::Missing,
        true,
        true
    ));
    assert!(!recordless_safe_to_release(
        AttemptRecordPresence::Missing,
        false,
        true
    ));
    assert!(!recordless_safe_to_release(
        AttemptRecordPresence::Missing,
        true,
        false
    ));
    assert!(!recordless_safe_to_release(
        AttemptRecordPresence::Present,
        true,
        true
    ));
    assert!(!recordless_safe_to_release(
        AttemptRecordPresence::Corrupt,
        true,
        true
    ));
}

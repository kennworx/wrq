//! Sans-IO decision rules for recordless `runner-cancel` teardown and release safety.
//!
//! Mirrors `models/recordless-cancel/recordless-cancel.qnt`: when an attempt record is
//! missing (`NotFound`) during `runner-cancel` and no start is in flight, the runner tears
//! down owned non-persistent resources before proving `safe_to_release`.

/// Presence of an attempt's durable record (`attempts.sqlite`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptRecordPresence {
    /// A readable durable record exists for the attempt.
    Present,
    /// No durable record exists (`NotFound`).
    Missing,
    /// A record lookup failed for a non-`NotFound` reason (e.g. corrupt state or I/O fault).
    Corrupt,
}

/// Pure decision returned by [`decide_recordless_cancel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordlessCancelAction {
    /// Tear down owned containers, networks, and non-persistent volumes for the missing attempt.
    TeardownRecordless,
    /// Do not run recordless teardown; fail closed.
    FailClosed,
}

/// Decide whether a failed runner operation should perform recordless resource teardown.
#[must_use]
pub const fn decide_recordless_cancel(
    is_cancel: bool,
    record: AttemptRecordPresence,
    start_in_flight: bool,
) -> RecordlessCancelAction {
    if is_cancel && matches!(record, AttemptRecordPresence::Missing) && !start_in_flight {
        RecordlessCancelAction::TeardownRecordless
    } else {
        RecordlessCancelAction::FailClosed
    }
}

/// Whether a missing-record attempt is safe for the manager to settle and release from the ledger.
#[must_use]
pub const fn recordless_safe_to_release(
    record: AttemptRecordPresence,
    resources_empty: bool,
    teardown_complete: bool,
) -> bool {
    matches!(record, AttemptRecordPresence::Missing) && teardown_complete && resources_empty
}

/// Whether releasing a `host_lost_cpu_hold` on absence requires an explicit start refusal.
///
/// Unstarted jobs (`attempt_observed == false`) must keep requiring refusal because a delayed
/// `runner-start` may still arrive; already-started jobs (`attempt_observed == true`) cannot
/// receive a fresh start and may release on proven absence.
#[must_use]
pub const fn host_lost_requires_start_refusal(attempt_observed: bool) -> bool {
    !attempt_observed
}

use super::DurationHistory;
use crate::level_facts_tests::attempt_after;
use std::time::Duration;
use wrq_runner::Phase;

#[test]
fn settled_durations_round_down_and_clamp_backwards_time() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let coordinator = crate::fixtures::basic(root.path()).unwrap();
    let mut job = coordinator.state.jobs["job-1"].clone();
    job.phase = Phase::Ended;
    let mut history = DurationHistory::default();
    let mut attempt = attempt_after(&job.id, 0, &[]);
    attempt.started_ms = 10_000;

    for end in [None, Some(11_999), Some(9_999)] {
        attempt.ended_ms = end;
        job.attempt = Some(crate::AttemptStatus::from(&attempt));
        history.record_settled(&job, Phase::Running);
    }

    assert_eq!(
        history.recent_durations(&job.name),
        [Duration::from_secs(1), Duration::ZERO]
    );
    let saved = serde_json::to_value(&history).unwrap();
    assert_eq!(
        saved["names"][&job.name]["durations"],
        serde_json::json!([{"secs": 1, "nanos": 0}, {"secs": 0, "nanos": 0}])
    );
}

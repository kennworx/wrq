use super::*;
use crate::{AttemptEnd, Signal};

fn refusal() -> Attempt {
    let mut attempt = crate::retention_tests::attempt();
    attempt.outcome = Some(Outcome::Failed(2));
    attempt.end = Some(AttemptEnd {
        attempt: 0,
        exit_code: Some(2),
        signal: Signal::Unknown,
        oom_killed: false,
        error: None,
        reason: EndReason::Exited,
        ran_s: 0,
        waited_s: None,
        started_at: None,
        ended_at: None,
    });
    attempt.truncated_lines = Some(0);
    attempt.log = [
        "level=trace msg=\"single task poller asking client https://forge for a task\"",
        "level=debug msg=\"single task poller received no task from https://forge\"",
        "level=info msg=\"single task poller is shutting down\"",
        "level=trace msg=\"all tasks have completed\"",
        "Error: no task received",
    ]
    .into_iter()
    .map(|message| logs::LogLine {
        sequence: 1,
        newline: true,
        timestamp_ms: 0,
        service: "job".into(),
        stream: Stream::Stderr,
        text: if message.starts_with("level=") {
            format!("time=\"2026-12-06T00:00:00Z\" {message}")
        } else {
            message.into()
        },
    })
    .collect();
    attempt
}

#[test]
fn exact_handle_refusal_requires_a_complete_uninterrupted_transcript() {
    let claim_refusal = |attempt: &Attempt| claim_evidence(attempt, true).0;
    let attempt = refusal();
    assert!(claim_refusal(&attempt));
    assert!(!info_only_no_task(&attempt.log));
    let mut mixed = attempt.clone();
    mixed.log[1].text = mixed.log[1].text.split_once("\" ").unwrap().1.to_owned();
    assert!(!claim_refusal(&mixed));
    for fault in [
        "level=trace msg=\"failed to fetch task: deadline exceeded\"",
        "level=error msg=\"failed to fetch task\" error=\"unavailable\"",
        "level=debug msg=\"shutdown, task fetching cancelled\"",
    ] {
        let mut attempt = attempt.clone();
        let mut line = attempt.log[0].clone();
        line.text = format!("time=\"2026-12-06T00:00:00Z\" {fault}");
        attempt.log.insert(1, line);
        assert!(!claim_refusal(&attempt), "{fault}");
    }
    let mut attempt = attempt;
    attempt.log[4].newline = false;
    assert!(!claim_refusal(&attempt));
    attempt.log[4].newline = true;
    attempt.omitted = 1;
    assert!(!claim_refusal(&attempt));
    attempt.omitted = 0;
    attempt.truncated_lines = Some(1);
    assert!(!claim_refusal(&attempt));
    attempt.truncated_lines = Some(0);
    attempt.forgejo_task = Some((7, "owner/repo".into()));
    assert!(!claim_refusal(&attempt));
    attempt.forgejo_task = None;
    attempt.outcome = Some(Outcome::Failed(1));
    assert!(!claim_refusal(&attempt));
    attempt.outcome = Some(Outcome::Failed(2));
    attempt.end.as_mut().unwrap().reason = EndReason::Cancelled;
    assert!(!claim_refusal(&attempt));
    attempt.end.as_mut().unwrap().reason = EndReason::Exited;
    attempt.log.truncate(1);
    assert!(!claim_refusal(&attempt));
    assert!(!info_only_no_task(&attempt.log));
}

#[test]
fn info_only_no_task_does_not_hide_a_fetch_fault() {
    let mut attempt = refusal();
    attempt.log.remove(3); // trace completion
    attempt.log.remove(1); // debug reply
    attempt.log[0].text = "level=info msg=\"single task poller launched\"".into();
    assert_eq!(claim_evidence(&attempt, true), (false, true));
    assert_eq!(claim_evidence(&attempt, false), (false, false));
    let mut fault = attempt.log[0].clone();
    fault.text = "level=error msg=\"failed to fetch task\" error=\"unavailable\"".into();
    attempt.log.insert(1, fault);
    assert!(!info_only_no_task(&attempt.log));
}

#[test]
fn legacy_no_task_recovery_preserves_contrary_evidence() {
    let mut attempt = refusal();
    attempt.log.remove(3);
    attempt.log.remove(1);
    attempt.log[0].text = "level=info msg=\"single task poller launched\"".into();
    let mut state = CiTaskCleanup::default();
    assert!(!legacy_no_task_report(&attempt, &state));
    state.prepared = true;
    assert!(legacy_no_task_report(&attempt, &state));
    state.containers.push("task-container".into());
    assert!(!legacy_no_task_report(&attempt, &state));
    state.containers.clear();
    attempt.forgejo_task = Some((7, "owner/repo".into()));
    assert!(!legacy_no_task_report(&attempt, &state));
    attempt.forgejo_task = None;
    state.no_task_reported = Some(false);
    attempt.forgejo_cleanup = Some(state);
    assert!(!attempt.forgejo_no_task_reported());
}

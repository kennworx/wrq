use crate::host_contact::{
    host_lost_message, job_contact, ContactPolicy, HostChange, HostContact, HostEvent, HostState,
    JobAction, JobContact,
};

/// 30 s to silent, 120 s more to down, 600 s of grace: the defaults, written out.
#[test]
fn contact_policy_uses_duration_strings_and_rejects_numeric_fields() {
    let encoded = serde_json::json!({"silent_after":"30s", "down_after":"2m", "lost_grace":"10m"});
    assert_eq!(serde_json::to_value(POLICY).unwrap(), encoded);
    assert_eq!(
        serde_json::from_value::<ContactPolicy>(encoded).unwrap(),
        POLICY
    );
    assert!(serde_json::from_value::<ContactPolicy>(
        serde_json::json!({"silent_after_secs":30, "down_after_secs":120, "lost_grace_secs":600})
    )
    .is_err());
}

const POLICY: ContactPolicy = ContactPolicy {
    silent_after: std::time::Duration::from_secs(30),
    down_after: std::time::Duration::from_mins(2),
    lost_grace: std::time::Duration::from_mins(10),
};

const SILENT: HostState = HostState::Silent {
    since: crate::UnixMillis::from_millis(30_000),
};
const DOWN: HostState = HostState::Down {
    since: crate::UnixMillis::from_millis(30_000),
};

fn contact(state: HostState) -> HostContact {
    // The host last answered at 0, so `Silent` and `Down` above are since 30 s.
    let mut host = HostContact::up(0);
    match state {
        HostState::Up => {}
        HostState::Silent { .. } => {
            host.step(HostEvent::Tick, 30_000, &POLICY);
        }
        HostState::Down { .. } => {
            host.step(HostEvent::Tick, 150_000, &POLICY);
        }
    }
    assert_eq!(host.state(), state);
    host
}

#[test]
fn host_contact_round_trips_numeric_clock_and_silence() {
    let saved = serde_json::json!({"last_seen_ms": 5000, "state": {"Silent": {"since_ms": 35000}}});
    let mut host: HostContact = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(serde_json::to_value(host).unwrap(), saved);
    assert_eq!(host.step(HostEvent::Tick, 154_999, &POLICY), []);
    assert_eq!(
        host.step(HostEvent::Tick, 155_000, &POLICY),
        [HostChange::WentDown]
    );
    assert_eq!(
        host.state(),
        HostState::Down {
            since: crate::UnixMillis::from_millis(35_000)
        }
    );
}

#[test]
fn the_defaults_are_30_seconds_2_minutes_and_10_minutes() {
    assert_eq!(ContactPolicy::default(), POLICY);
}

#[test]
fn every_state_and_event_moves_the_host_as_the_table_says() {
    let silent_since = HostState::Silent {
        since: crate::UnixMillis::from_millis(30_000),
    };
    let went_silent = vec![HostChange::WentSilent { since_ms: 30_000 }];
    #[rustfmt::skip]
    let table: Vec<(&str, HostState, HostEvent, u64, HostState, Vec<HostChange>)> = vec![
        ("up, answered", HostState::Up, HostEvent::Answered, 10_000, HostState::Up, vec![]),
        ("up, tick before the silent time", HostState::Up, HostEvent::Tick, 29_999, HostState::Up, vec![]),
        ("up, tick at the silent time", HostState::Up, HostEvent::Tick, 30_000, silent_since, went_silent.clone()),
        ("up, tick long after", HostState::Up, HostEvent::Tick, 90_000, HostState::Silent { since: crate::UnixMillis::from_millis(30_000) }, went_silent.clone()),
        ("up, tick past both times", HostState::Up, HostEvent::Tick, 150_000, DOWN,
            vec![HostChange::WentSilent { since_ms: 30_000 }, HostChange::WentDown]),
        ("silent, tick before the down time", SILENT, HostEvent::Tick, 149_999, SILENT, vec![]),
        ("silent, tick at the down time", SILENT, HostEvent::Tick, 150_000, DOWN, vec![HostChange::WentDown]),
        ("silent, answered", SILENT, HostEvent::Answered, 60_000, HostState::Up,
            vec![HostChange::Returned { from: SILENT }]),
        ("down, tick", DOWN, HostEvent::Tick, 900_000, DOWN, vec![]),
        ("down, answered", DOWN, HostEvent::Answered, 900_000, HostState::Up,
            vec![HostChange::Returned { from: DOWN }]),
    ];
    for (name, from, event, now, to, changes) in table {
        let mut host = contact(from);
        assert_eq!(host.step(event, now, &POLICY), changes, "{name}");
        assert_eq!(host.state(), to, "{name}");
    }
}

#[test]
fn an_answer_restarts_the_silent_clock() {
    let mut host = HostContact::up(0);
    host.step(HostEvent::Answered, 25_000, &POLICY);
    assert!(host.step(HostEvent::Tick, 54_999, &POLICY).is_empty());
    assert_eq!(
        host.step(HostEvent::Tick, 55_000, &POLICY),
        [HostChange::WentSilent { since_ms: 55_000 }]
    );
}

#[test]
fn a_clock_that_runs_backwards_changes_nothing() {
    let mut host = HostContact::up(100_000);
    assert!(host.step(HostEvent::Tick, 1, &POLICY).is_empty());
    assert_eq!(host.state(), HostState::Up);
}

#[test]
fn oversized_contact_delays_saturate_at_the_millisecond_limit() {
    let policy = ContactPolicy {
        silent_after: std::time::Duration::MAX,
        down_after: std::time::Duration::MAX,
        lost_grace: std::time::Duration::MAX,
    };
    let mut host = HostContact::up(0);
    assert_eq!(host.step(HostEvent::Tick, u64::MAX - 1, &policy), []);
    assert_eq!(
        host.step(HostEvent::Tick, u64::MAX, &policy),
        [HostChange::WentSilent { since_ms: u64::MAX }]
    );

    let silent = HostState::Silent {
        since: crate::UnixMillis::from_millis(0),
    };
    assert_eq!(
        job_contact(JobContact::Running, silent, u64::MAX, &policy),
        (JobContact::HostLost, JobAction::EndHostLost)
    );
    let policy = ContactPolicy {
        silent_after: std::time::Duration::ZERO,
        ..policy
    };
    assert_eq!(
        HostContact::up(0).step(HostEvent::Tick, u64::MAX, &policy),
        [HostChange::WentSilent { since_ms: 0 }, HostChange::WentDown]
    );
}

#[test]
fn state_names_are_up_silent_and_down() {
    let names = [HostState::Up, SILENT, DOWN].map(HostState::name);
    assert_eq!(names, ["up", "silent", "down"]);
}

const LOST: JobContact = JobContact::LostContact { since_ms: 30_000 };

#[test]
fn every_job_state_and_host_state_gives_the_action_in_the_table() {
    let grace_ms = 30_000 + 600_000;
    #[rustfmt::skip]
    let table: Vec<(&str, JobContact, HostState, u64, JobContact, JobAction)> = vec![
        ("running, host up", JobContact::Running, HostState::Up, 10_000, JobContact::Running, JobAction::Keep),
        ("running, host silent", JobContact::Running, SILENT, 40_000, LOST, JobAction::MarkLostContact),
        ("running, host down", JobContact::Running, DOWN, 200_000, LOST, JobAction::MarkLostContact),
        ("running, host silent past the grace (late tick)", JobContact::Running, SILENT, grace_ms,
            JobContact::HostLost, JobAction::EndHostLost),
        ("lost contact, host still silent", LOST, SILENT, 100_000, LOST, JobAction::Keep),
        ("lost contact, host down inside the grace", LOST, DOWN, grace_ms - 1, LOST, JobAction::Keep),
        ("lost contact, grace over, host down", LOST, DOWN, grace_ms, JobContact::HostLost, JobAction::EndHostLost),
        ("lost contact, grace over, host silent", LOST, SILENT, grace_ms, JobContact::HostLost, JobAction::EndHostLost),
        ("lost contact, host returned in the grace", LOST, HostState::Up, grace_ms - 1,
            JobContact::Running, JobAction::Settle),
        ("ended host lost, host up", JobContact::HostLost, HostState::Up, grace_ms, JobContact::HostLost, JobAction::Keep),
        ("ended host lost, host down", JobContact::HostLost, DOWN, grace_ms, JobContact::HostLost, JobAction::Keep),
        ("ended host lost, host silent", JobContact::HostLost, SILENT, 40_000, JobContact::HostLost, JobAction::Keep),
    ];
    for (name, job, host, now, next, action) in table {
        assert_eq!(
            job_contact(job, host, now, &POLICY),
            (next, action),
            "{name}"
        );
    }
}

#[test]
fn a_job_on_a_host_that_returns_during_the_grace_is_settled_not_killed() {
    let mut host = HostContact::up(0);
    let mut job = JobContact::Running;
    host.step(HostEvent::Tick, 30_000, &POLICY);
    let (next, action) = job_contact(job, host.state(), 31_000, &POLICY);
    assert_eq!(action, JobAction::MarkLostContact);
    job = next;
    host.step(HostEvent::Tick, 150_000, &POLICY);
    assert_eq!(host.state(), DOWN);
    assert_eq!(
        job_contact(job, host.state(), 150_000, &POLICY),
        (LOST, JobAction::Keep)
    );
    host.step(HostEvent::Answered, 400_000, &POLICY);
    assert_eq!(
        job_contact(job, host.state(), 400_000, &POLICY),
        (JobContact::Running, JobAction::Settle)
    );
}

#[test]
fn a_host_that_returns_after_the_grace_does_not_revive_the_job() {
    let mut host = HostContact::up(0);
    host.step(HostEvent::Tick, 150_000, &POLICY);
    let (job, action) = job_contact(JobContact::Running, host.state(), 700_000, &POLICY);
    assert_eq!(
        (job, action),
        (JobContact::HostLost, JobAction::EndHostLost)
    );
    host.step(HostEvent::Answered, 800_000, &POLICY);
    assert_eq!(
        job_contact(job, host.state(), 800_000, &POLICY),
        (JobContact::HostLost, JobAction::Keep),
        "a job that ended is never started again by wrq"
    );
}

#[test]
fn the_host_lost_line_names_the_host_and_says_to_resubmit() {
    let message = host_lost_message("host1");
    assert!(message.starts_with("host lost: host1 "));
    assert!(message.ends_with("resubmit it"));
}

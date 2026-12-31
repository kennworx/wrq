//! Replay Quint's checked ITF traces without running a model checker in nextest.
use crate::{
    job_contact, ContactPolicy, HostChange, HostContact, HostEvent, HostState, JobAction,
    JobContact,
};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Int {
    #[serde(rename = "#bigint", deserialize_with = "parse_decimal")]
    value: i64,
}

fn parse_decimal<'de, D: serde::Deserializer<'de>>(input: D) -> Result<i64, D::Error> {
    String::deserialize(input)?
        .parse()
        .map_err(serde::de::Error::custom)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event {
    Init,
    Place,
    Tick,
    Answer,
    Observe,
    Restart,
    Replace,
    Cleanup,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    event: Event,
    now: Int,
    host: String,
    silent_since: Int,
    host_effects: Vec<String>,
    job: Job,
    job_effect: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Job {
    running: bool,
    lost_since: Int,
    verdict: String,
}

#[derive(Deserialize)]
struct Trace {
    states: Vec<Frame>,
}

#[derive(Deserialize)]
struct Frame {
    s: Snapshot,
}

fn replay(trace: &str) {
    let Trace { states } = serde_json::from_str(trace).expect("Quint ITF trace");
    let mut frames = states.into_iter();
    let first = frames.next().expect("missing initial ITF frame").s;
    assert!(matches!(first.event, Event::Init));
    let mut now = u64::try_from(first.now.value).unwrap();
    let mut host = HostContact::up(now);
    let mut job = JobContact::Running;
    let mut running = first.job.running;
    assert!(frames.len() > 0, "ITF trace has no transitions");
    for (index, Frame { s }) in frames.enumerate() {
        let at = u64::try_from(s.now.value).unwrap();
        let context = format!("ITF frame {} ({:?} at {at} ms)", index + 1, s.event);
        assert!(at >= now, "{context}: clock went backwards");
        now = at;
        let previous_host = host.state();
        let (changes, action) = match s.event {
            Event::Tick | Event::Answer => {
                let event = if matches!(s.event, Event::Tick) {
                    HostEvent::Tick
                } else {
                    HostEvent::Answered
                };
                let policy = ContactPolicy::default();
                let changes = host.step(event, now, &policy);
                let check_job = event == HostEvent::Answered || !host.state().is_up();
                let (next, action) = if check_job && (running || job == JobContact::HostLost) {
                    job_contact(job, host.state(), now, &policy)
                } else {
                    (job, JobAction::Keep)
                };
                job = next;
                (changes, action)
            }
            Event::Restart => {
                host = HostContact::up(now);
                if matches!(job, JobContact::LostContact { .. }) {
                    job = JobContact::LostContact { since_ms: now };
                }
                (vec![], JobAction::Keep)
            }
            Event::Place | Event::Observe | Event::Replace | Event::Cleanup => {
                (vec![], JobAction::Keep)
            }
            Event::Init => panic!("{context}: unexpected init"),
        };
        check_host(&s, host.state(), previous_host, &changes, &context);
        let expected_job = if s.job.verdict == "host lost" {
            JobContact::HostLost
        } else if s.job.lost_since.value >= 0 {
            assert!(s.job.running, "{context}: lost job is not running");
            JobContact::LostContact {
                since_ms: u64::try_from(s.job.lost_since.value).unwrap(),
            }
        } else {
            JobContact::Running
        };
        running = s.job.running;
        assert_eq!(job, expected_job, "{context}");
        assert_eq!(format!("{action:?}"), s.job_effect, "{context}");
    }
}

fn check_host(s: &Snapshot, host: HostState, before: HostState, changes: &[HostChange], ctx: &str) {
    assert_eq!(host.name(), s.host, "{ctx}");
    let expected_since = u64::try_from(s.silent_since.value).ok();
    let since = match host {
        HostState::Up => None,
        HostState::Silent { since } | HostState::Down { since } => Some(since.as_millis()),
    };
    assert_eq!(since, expected_since, "{ctx}: silence timestamp");
    let names: Vec<_> = changes
        .iter()
        .map(|change| match change {
            HostChange::WentSilent { since_ms } => {
                assert_eq!(Some(*since_ms), expected_since, "{ctx}");
                "WentSilent"
            }
            HostChange::WentDown => "WentDown",
            HostChange::Returned { from } => {
                assert_eq!(*from, before, "{ctx}");
                "Returned"
            }
        })
        .collect();
    assert_eq!(names, s.host_effects, "{ctx}: ordered changes");
}

#[test]
fn host_contact_replays_return_then_observation() {
    replay(include_str!(
        "../../../tests/fixtures/host-contact/returns.itf.json"
    ));
}

#[test]
fn host_contact_replays_expiry_then_late_reply() {
    replay(include_str!(
        "../../../tests/fixtures/host-contact/expires.itf.json"
    ));
}

#[test]
fn host_contact_replays_restart_then_return() {
    replay(include_str!(
        "../../../tests/fixtures/host-contact/restarts.itf.json"
    ));
}

#[test]
fn host_contact_replays_restart_then_expiry() {
    replay(include_str!(
        "../../../tests/fixtures/host-contact/restartExpires.itf.json"
    ));
}

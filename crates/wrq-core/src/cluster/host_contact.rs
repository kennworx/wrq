//! The host state machine of a lost host, as pure code over state values (book: `operating/state-and-restarts.md`).
//!
//! A host is `Up` while its runner answers. A runner that stops answering is marked `Silent` once
//! `silent_after` has passed since its last answer, and `Down` once it has stayed silent for
//! `down_after`. A running job on a host that went silent is kept as `LostContact` for a grace
//! period. A tick at or after the deadline can end the job `error: host lost`; if a runner
//! answer is processed first, the job is settled from what its containers and files show.
//! The order of events decides even at equal timestamps.
//! Legacy host-loss handling never leads back to a start.

use crate::UnixMillis;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The host-config times of a lost host. All three count from the moment the host was
/// marked silent, except `silent_after`, which counts from the runner's last answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactPolicy {
    /// How long a runner may go without answering before the host is marked silent.
    #[serde(with = "crate::policy::duration_text")]
    pub silent_after: Duration,
    /// How long a silent host stays silent before it is marked down.
    #[serde(with = "crate::policy::duration_text")]
    pub down_after: Duration,
    /// Grace before a lost-contact job can end while its host is silent or down.
    #[serde(with = "crate::policy::duration_text")]
    pub lost_grace: Duration,
}

impl Default for ContactPolicy {
    fn default() -> Self {
        Self {
            silent_after: Duration::from_secs(30),
            down_after: Duration::from_mins(2),
            lost_grace: Duration::from_mins(10),
        }
    }
}

// Contact has always capped configured delays at the range of its millisecond clock.
fn contact_delay(duration: Duration) -> Duration {
    duration.min(Duration::from_millis(u64::MAX))
}

/// Where a host stands. `since` is when it was marked silent; a down host
/// keeps it, because the grace period counts from there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostState {
    /// The runner answers.
    Up,
    /// The runner stopped answering.
    Silent {
        /// When the host was marked silent.
        #[serde(rename = "since_ms")]
        since: UnixMillis,
    },
    /// The runner has been silent for `down_after`: its queued jobs go elsewhere.
    Down {
        /// When the host was marked silent.
        #[serde(rename = "since_ms")]
        since: UnixMillis,
    },
}

impl HostState {
    /// The state's name as `wrq status` shows it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Silent { .. } => "silent",
            Self::Down { .. } => "down",
        }
    }

    /// Whether the runner answers.
    pub fn is_up(self) -> bool {
        self == Self::Up
    }
}

/// What a host's runner did, or the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostEvent {
    /// The runner answered a request.
    Answered,
    /// Time passed with nothing heard.
    Tick,
}

/// A change of a host's state, which the coordinator reacts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostChange {
    /// The host was marked silent.
    WentSilent {
        /// When it was marked silent.
        since_ms: u64,
    },
    /// The host was marked down.
    WentDown,
    /// The host answered again after being silent or down.
    Returned {
        /// The state it returned from.
        from: HostState,
    },
}

/// A host's state and when its runner last answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostContact {
    #[serde(rename = "last_seen_ms")]
    last_seen: UnixMillis,
    state: HostState,
}

impl HostContact {
    /// A host that answered at `now_ms`.
    pub fn up(now_ms: u64) -> Self {
        Self::up_at(UnixMillis::from_millis(now_ms))
    }

    pub(crate) fn up_at(now: UnixMillis) -> Self {
        Self {
            last_seen: now,
            state: HostState::Up,
        }
    }

    /// Where the host stands.
    pub fn state(&self) -> HostState {
        self.state
    }

    pub(crate) fn is_up(&self) -> bool {
        self.state.is_up()
    }

    /// Apply `event` at `now_ms`; the changes it caused, in order. A tick later than its due time
    /// still marks the host silent at the due time (`last_seen + silent_after`), so the outcome
    /// does not depend on how often ticks come.
    pub fn step(
        &mut self,
        event: HostEvent,
        now_ms: u64,
        policy: &ContactPolicy,
    ) -> Vec<HostChange> {
        self.step_at(event, UnixMillis::from_millis(now_ms), policy)
    }

    pub(crate) fn step_at(
        &mut self,
        event: HostEvent,
        now: UnixMillis,
        policy: &ContactPolicy,
    ) -> Vec<HostChange> {
        let mut changes = Vec::new();
        match event {
            HostEvent::Answered => {
                self.last_seen = now;
                if !self.is_up() {
                    changes.push(HostChange::Returned { from: self.state() });
                    self.state = HostState::Up;
                }
            }
            HostEvent::Tick => {
                let silent_after = contact_delay(policy.silent_after);
                let idle = now.saturating_duration_since(self.last_seen);
                if self.is_up() && idle >= silent_after {
                    let since_ms = self.last_seen.saturating_add(silent_after);
                    self.state = HostState::Silent { since: since_ms };
                    changes.push(HostChange::WentSilent {
                        since_ms: since_ms.as_millis(),
                    });
                }
                if let HostState::Silent { since: since_ms } = self.state {
                    let silent_for = now.saturating_duration_since(since_ms);
                    if silent_for >= contact_delay(policy.down_after) {
                        self.state = HostState::Down { since: since_ms };
                        changes.push(HostChange::WentDown);
                    }
                }
            }
        }
        changes
    }
}

/// Where a job that runs on a host stands with respect to contact.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobContact {
    /// Observed as usual.
    #[default]
    Running,
    /// Its host went silent; the job is kept, not killed, until the grace passes.
    LostContact {
        /// When the grace started: host silence or the most recent coordinator restart.
        #[serde(rename = "since", with = "crate::utc_millis")]
        since_ms: u64,
    },
    /// It ended `error: host lost`. Nothing leads out of this state: wrq never re-runs it.
    HostLost,
}

/// What the coordinator does with a running job after [`job_contact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobAction {
    /// Nothing changes.
    Keep,
    /// Show the job as `lost contact`; its containers are left alone.
    MarkLostContact,
    /// End the job `error: host lost` with [`host_lost_message`].
    EndHostLost,
    /// Take back a placement after its last issued lease and post-expiry grace.
    EndExpiredPlacement,
    /// The host returned before expiry: settle the job from what its containers and files show.
    Settle,
}

/// The next contact state of a running job and the action it takes, given its host's `state`.
/// The coordinator calls it on every tick while the host is not up, so the grace is judged in
/// time: a `LostContact` job whose host is up again is settled whatever `now_ms` says.
pub fn job_contact(
    job: JobContact,
    host: HostState,
    now_ms: u64,
    policy: &ContactPolicy,
) -> (JobContact, JobAction) {
    let now = UnixMillis::from_millis(now_ms);
    let grace = contact_delay(policy.lost_grace);
    let grace_over =
        |since_ms| now.saturating_duration_since(UnixMillis::from_millis(since_ms)) >= grace;
    match (job, host) {
        (JobContact::HostLost, _) => (JobContact::HostLost, JobAction::Keep),
        (JobContact::Running, HostState::Up) => (JobContact::Running, JobAction::Keep),
        (JobContact::LostContact { .. }, HostState::Up) => (JobContact::Running, JobAction::Settle),
        (JobContact::Running, HostState::Silent { since } | HostState::Down { since }) => {
            let since_ms = since.as_millis();
            if grace_over(since_ms) {
                (JobContact::HostLost, JobAction::EndHostLost)
            } else {
                (
                    JobContact::LostContact { since_ms },
                    JobAction::MarkLostContact,
                )
            }
        }
        (JobContact::LostContact { since_ms }, _) => {
            if grace_over(since_ms) {
                (JobContact::HostLost, JobAction::EndHostLost)
            } else {
                (job, JobAction::Keep)
            }
        }
    }
}

/// The error line of a job that ended `error: host lost`, with the hint to resubmit.
pub fn host_lost_message(host: &str) -> String {
    format!("host lost: {host} stopped answering and did not return in time; resubmit it")
}

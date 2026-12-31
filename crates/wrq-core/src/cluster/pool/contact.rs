//! Pool host contact transitions and waiting-job outlook.
//! Keeps unavailable hosts out of placement while retaining pinned jobs.

use super::{HostChange, HostContact, HostEvent, HostState, JobId, Outlook, Pool};
use crate::UnixMillis;

impl Pool {
    /// Where `host` stands; a host not yet observed counts as up. `None` for an unknown host.
    pub fn host_state(&self, host: &str) -> Option<HostState> {
        self.hosts.get(host)?;
        Some(
            self.contacts
                .get(host)
                .map_or(HostState::Up, HostContact::state),
        )
    }

    /// Apply a contact `event` to `host` at `now_ms` with that host's config times, and keep
    /// `available` in line: an answer makes the host available, leaving up makes it unavailable.
    /// A host observed for the first time starts its clock at `now_ms`.
    pub fn contact(&mut self, host: &str, event: HostEvent, now_ms: u64) -> Vec<HostChange> {
        self.contact_at(host, event, UnixMillis::from_millis(now_ms))
    }

    fn contact_at(&mut self, host: &str, event: HostEvent, now: UnixMillis) -> Vec<HostChange> {
        let Some(entry) = self.hosts.get_mut(host) else {
            return Vec::new();
        };
        let policy = entry.ledger.config().contact;
        let tracker = self
            .contacts
            .entry(host.to_owned())
            .or_insert_with(|| HostContact::up_at(now));
        let changes = tracker.step_at(event, now, &policy);
        if event == HostEvent::Answered {
            entry.available = true;
        } else if !tracker.is_up() {
            entry.available = false;
        }
        changes
    }

    /// Tick every host's clock at `now_ms`; the changes, with the host they happened on.
    pub fn tick(&mut self, now_ms: u64) -> Vec<(String, HostChange)> {
        let now = UnixMillis::from_millis(now_ms);
        let names: Vec<String> = self.hosts.keys().cloned().collect();
        names
            .into_iter()
            .flat_map(|name| {
                self.contact_at(&name, HostEvent::Tick, now)
                    .into_iter()
                    .map(move |change| (name.clone(), change))
            })
            .collect()
    }

    /// Where a waiting job can go now. A job whose hosts are down is placed on another eligible
    /// host as soon as one answers; a job pinned to a host never moves, so it waits for that host;
    /// a job with no other eligible host stays queued, and the reason names the hosts it waits for.
    pub fn outlook(&self, id: &JobId) -> Option<Outlook> {
        let job = self.waiting.iter().find(|job| &job.request.id == id)?;
        let suited: Vec<_> = self
            .hosts
            .values()
            .filter(|host| host.eligible(job) && host.suits(job))
            .collect();
        if suited.is_empty()
            && self
                .hosts
                .values()
                .any(|host| host.accept_exclusion(job).is_some())
        {
            return self.no_host_reason(job).map(Outlook::Waits);
        }
        let answering: Vec<String> = suited
            .iter()
            .filter(|host| {
                host.available
                    && !self.draining.contains(&host.name)
                    && self.host_state(&host.name) == Some(HostState::Up)
            })
            .map(|host| host.name.clone())
            .collect();
        if !answering.is_empty() {
            return Some(Outlook::Placeable(answering));
        }
        let silent: Vec<String> = suited
            .iter()
            .map(|host| {
                let state = self.host_state(&host.name).unwrap_or(HostState::Up);
                let name = if self.draining.contains(&host.name) {
                    "draining"
                } else if state.is_up() {
                    "unavailable"
                } else {
                    state.name()
                };
                format!("{} {name}", host.name)
            })
            .collect();
        let all_draining =
            !suited.is_empty() && suited.iter().all(|host| self.draining.contains(&host.name));
        Some(Outlook::Waits(match (&job.pinned, silent.is_empty()) {
            (_, true) => "no host fits kind, platforms, pin and capacity".into(),
            (Some(pinned), false) if all_draining => format!(
                "pinned to {pinned}, which is draining ({})",
                silent.join(", ")
            ),
            (Some(pinned), false) => format!(
                "pinned to {pinned}, which is not answering ({})",
                silent.join(", ")
            ),
            (None, false) if all_draining => {
                format!("all eligible hosts are draining: {}", silent.join(", "))
            }
            (None, false) => format!("no eligible host answers: {}", silent.join(", ")),
        }))
    }
}

//! Shared CPU grant confirmation and expired-start recovery.
//! Keeps original queue entries until a start is confirmed or proven closed.

use super::{JobId, Ledger};
use crate::UnixMillis;
use std::collections::BTreeSet;
use std::time::Duration;

impl Ledger {
    /// Whether the coordinator still awaits a start confirmation subject to a deadline.
    #[must_use]
    pub fn awaits_start_confirmation(&self, id: &JobId) -> bool {
        self.start_confirm_deadlines.contains_key(id)
    }

    /// Anchor a pooled grant to its commit time rather than the trial scan's load clock.
    pub fn commit_start_confirmation(&mut self, id: &JobId, now_ms: u64) {
        if let Some(start) = self.start_confirm_deadlines.get_mut(id) {
            let granted_at = UnixMillis::from_millis(now_ms);
            self.pool_granted_at.insert(id.clone(), granted_at);
            let timeout = Duration::from_secs(u64::from(start.secs));
            start.deadline_ms = granted_at.saturating_add(timeout);
        }
    }

    /// Accept a start receipt without settling a lent cpuset move or restarting its ramp.
    pub fn disarm_start_confirmation(&mut self, id: &JobId) -> bool {
        self.start_confirm_deadlines.remove(id).is_some()
    }

    /// The reporting deadline of an outstanding grant, in Unix milliseconds.
    #[must_use]
    pub fn start_confirmation_deadline(&self, id: &JobId) -> Option<u64> {
        self.start_confirm_deadlines
            .get(id)
            .map(|start| start.deadline_ms.as_millis())
    }

    /// Outstanding grants that are due for runner proof.
    pub fn due_start_confirmations(&self, now_ms: u64) -> impl Iterator<Item = (&JobId, u64)> {
        let now = UnixMillis::from_millis(now_ms);
        self.start_confirm_deadlines
            .iter()
            .filter_map(move |(id, start)| {
                (now >= start.deadline_ms).then_some((id, start.deadline_ms.as_millis()))
            })
    }

    /// Whether a report received now would miss the grant's confirmation deadline.
    pub fn start_confirmation_expired(&self, id: &JobId, now_ms: u64) -> bool {
        self.start_confirmation_expired_at(id, UnixMillis::from_millis(now_ms))
    }

    fn start_confirmation_expired_at(&self, id: &JobId, now: UnixMillis) -> bool {
        self.start_confirm_deadlines
            .get(id)
            .is_some_and(|start| now >= start.deadline_ms)
    }

    /// Release proven-closed expired local grants and put their jobs at the tail of their priority.
    pub fn requeue_expired_starts(
        &mut self,
        now_ms: u64,
        proved: impl Fn(&JobId) -> bool,
    ) -> Vec<(JobId, u32)> {
        self.abandon_expired_starts(UnixMillis::from_millis(now_ms), true, proved)
    }

    pub(crate) fn abandon_expired_starts(
        &mut self,
        now: UnixMillis,
        local: bool,
        proved: impl Fn(&JobId) -> bool,
    ) -> Vec<(JobId, u32)> {
        let mut expired = Vec::new();
        self.start_confirm_deadlines.retain(|id, start| {
            if now < start.deadline_ms || !proved(id) {
                return true;
            }
            expired.push((id.clone(), start.secs));
            if local {
                let mut entry = start.waiting.clone();
                entry.first = false;
                entry.seq = self.next_seq;
                self.next_seq += 1;
                self.waiting.push(entry);
            }
            false
        });
        if !expired.is_empty() {
            let ids: BTreeSet<_> = expired.iter().map(|(id, _)| id).collect();
            self.running.retain(|job| !ids.contains(&job.id));
            self.frozen.retain(|job| !ids.contains(&job.admission.id));
            for id in ids {
                self.forget_finished(id);
            }
            self.update_load_brake_at(self.load_at);
            self.record_overbooking_at(now);
        }
        expired
    }

    /// Confirm the start and begin settling at receipt of the runner's observation.
    pub fn confirm_pool_start(&mut self, id: &JobId, now_ms: u64) -> bool {
        let now = UnixMillis::from_millis(now_ms);
        if self.start_confirmation_expired_at(id, now) {
            return false;
        }
        let lent = self.pool_members(true).any(|job| &job.id == id);
        let Some((start @ None, overbooked)) = self.pool_starts.get_mut(id) else {
            return false;
        };
        *start = Some(now);
        self.start_confirm_deadlines.remove(id);
        self.direct_lent_starts.remove(id);
        if *overbooked {
            if lent {
                self.last_lent_overbooked_ms = Some(now);
            } else {
                self.last_overbooked_ms = Some(now);
            }
        }
        true
    }

    /// Confirm a start from runner observation, which does not prove the lent move succeeded.
    pub fn confirm_tests_start(&mut self, id: &JobId, now_ms: u64) -> bool {
        !self.pool_members(true).any(|job| &job.id == id) && self.confirm_pool_start(id, now_ms)
    }

    /// A reclaim attempt may have moved some or all of a borrower's containers to tests CPUs.
    pub fn note_borrower_may_be_on_tests(&mut self, id: &JobId) -> bool {
        use std::collections::btree_map::Entry;
        let direct = self.direct_lent_starts.remove(id);
        match self.pool_starts.entry(id.clone()) {
            Entry::Occupied(mut entry) => {
                if let Some(at) = entry.get_mut().0.take() {
                    self.ramp_starts_before_reclaim
                        .entry(id.clone())
                        .or_insert(at);
                    true
                } else {
                    direct
                }
            }
            Entry::Vacant(entry) => {
                entry.insert((None, false));
                true
            }
        }
    }
}

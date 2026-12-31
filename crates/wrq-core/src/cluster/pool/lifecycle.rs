//! Pool start recovery, retired placements, and job controls.
//! Retains queue identity across refused starts and fenced host loss.

use super::{JobId, Pool, PoolError, QueueHold, RetiredPlacement};
use crate::UnixMillis;

impl Pool {
    pub(super) fn number_waiting(&mut self) {
        for job in &self.waiting {
            self.fifo.entry(job.request.id.clone()).or_insert_with(|| {
                let key = self.next_fifo;
                self.next_fifo += 1;
                key
            });
        }
    }

    /// Restore placement inputs and release a reservation after a proven start refusal.
    pub fn retry_refused_start(&mut self, id: &JobId) -> bool {
        let Some((job, first)) = self.pending_starts.remove(id) else {
            return false;
        };
        self.hosts.values_mut().any(|host| host.ledger.finish(id));
        if first {
            self.first.insert(id.clone());
        }
        self.waiting.push(job);
        self.waiting
            .sort_by_key(|job| self.fifo.get(&job.request.id).copied().unwrap_or(u64::MAX));
        true
    }

    /// Release proven-closed expired grants on their owning hosts and append their queue entries.
    pub fn requeue_expired_starts(
        &mut self,
        now_ms: u64,
        proved: impl Fn(&JobId) -> bool,
    ) -> Result<Vec<(JobId, u32)>, PoolError> {
        let now = UnixMillis::from_millis(now_ms);
        let expired: Vec<_> = self
            .hosts
            .values_mut()
            .flat_map(|host| host.ledger.abandon_expired_starts(now, false, &proved))
            .collect();
        if !expired.is_empty() {
            self.number_waiting();
        }
        for (id, _) in &expired {
            let (job, _) = self.pending_starts.remove(id).ok_or_else(|| {
                PoolError(format!("missing placement inputs for expired grant {id}"))
            })?;
            self.first.remove(id);
            self.fifo.insert(id.clone(), self.next_fifo);
            self.next_fifo += 1;
            self.waiting.push(job);
        }
        Ok(expired)
    }

    /// Requeue the original entry while retaining the old attempt's reservation for cleanup.
    pub fn retry_lost_placement(
        &mut self,
        id: &JobId,
        attempt: String,
        retired: RetiredPlacement,
        launch: &[crate::CpuId],
    ) -> bool {
        if !self.pending_starts.contains_key(id) {
            return false;
        }
        let old = self.hosts.get_mut(&retired.host).expect("placed host");
        old.ledger
            .retire_lost_capacity(id, RetiredPlacement::reservation(&attempt), launch);
        old.available = false;
        self.retired_placements.insert(attempt, retired);
        self.retry_refused_start(id)
    }

    /// Release only the old reservation after the caller validates cleanup proof.
    pub fn release_retired_placement(&mut self, attempt: &str) {
        let retired = self
            .retired_placements
            .remove(attempt)
            .expect("retired placement");
        self.hosts
            .get_mut(&retired.host)
            .expect("retired host")
            .ledger
            .finish(&RetiredPlacement::reservation(attempt));
    }

    /// Whether the host has a requeued placement whose cleanup is unproven.
    pub fn has_retired_placement(&self, host: &str) -> bool {
        self.retired_placements
            .values()
            .any(|retired| retired.host == host)
    }

    /// Release a completed job's reservation; false if no host holds it.
    pub fn finish(&mut self, id: &JobId) -> bool {
        self.pending_starts.remove(id);
        self.fifo.remove(id);
        self.critical.remove(id);
        self.hosts.values_mut().any(|host| host.ledger.finish(id))
    }

    /// Hold the whole queue: nothing is placed on any host until [`Pool::release_queue`].
    pub fn hold_queue(&mut self, hold: QueueHold) {
        self.queue_hold = Some(hold);
    }

    /// Keep deploy holds separate so an older reader cannot restore one as a manual hold.
    pub fn hold_for_deploy(&mut self, hold: QueueHold) {
        self.deploy_hold = Some(hold);
    }

    /// End the hold of the queue; the hold that ended, or none when there was none.
    pub fn release_queue(&mut self) -> Option<QueueHold> {
        self.deploy_hold.take().or_else(|| self.queue_hold.take())
    }

    /// The hold of the whole queue, if one is in force.
    pub fn queue_hold(&self) -> Option<&QueueHold> {
        self.queue_hold.as_ref().or(self.deploy_hold.as_ref())
    }

    /// Remove a waiting job; false for an unknown or admitted id.
    pub fn withdraw(&mut self, id: &JobId) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|job| &job.request.id != id);
        if self.waiting.len() != before {
            self.fifo.remove(id);
            self.forget_waiting_notes(id);
        }
        self.first.remove(id);
        self.critical.remove(id);
        self.held.remove(id);
        before != self.waiting.len()
    }

    pub(super) fn forget_waiting_notes(&mut self, id: &JobId) {
        for host in self.hosts.values_mut() {
            host.ledger.forget_waiting_notes(id);
        }
    }

    /// Hold a waiting job: it stays queued but admission skips it. False when no such job waits.
    pub fn hold(&mut self, id: &JobId) -> bool {
        let waits = self.waiting.iter().any(|job| &job.request.id == id);
        if waits {
            self.held.insert(id.clone());
        }
        waits
    }

    /// Release a held job. False when no such job waits.
    pub fn release(&mut self, id: &JobId) -> bool {
        self.held.remove(id);
        self.waiting.iter().any(|job| &job.request.id == id)
    }

    /// Freeze a running job on its host: its CPUs are free, its memory stays counted.
    pub fn freeze(&mut self, id: &JobId) -> bool {
        self.hosts.values_mut().any(|host| {
            if host.ledger.config().lend_tla_as_pool
                || host
                    .ledger
                    .running()
                    .iter()
                    .any(|a| a.tests_pool.as_ref().is_some_and(|share| share.lent))
            {
                host.ledger.freeze_pending(id)
            } else {
                host.ledger.freeze(id)
            }
        })
    }

    /// Ask for a frozen job to run again once its CPU ids are free.
    pub fn unfreeze(&mut self, id: &JobId) -> bool {
        self.hosts.values_mut().any(|host| host.ledger.unfreeze(id))
    }

    /// Whether a host holds the job frozen.
    pub fn is_frozen(&self, id: &JobId) -> bool {
        self.hosts.values().any(|host| host.ledger.is_frozen(id))
    }

    /// Run every unfrozen job whose CPU ids are free again.
    pub fn thaw_ready(&mut self) -> Vec<JobId> {
        self.hosts
            .values_mut()
            .flat_map(|host| host.ledger.thaw_ready())
            .collect()
    }

    /// Change a waiting job's priority while retaining its FIFO position.
    pub fn reprioritize(&mut self, id: &JobId, priority: i32) -> bool {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.request.id == id) {
            job.request.priority = Some(priority);
            true
        } else {
            false
        }
    }
}

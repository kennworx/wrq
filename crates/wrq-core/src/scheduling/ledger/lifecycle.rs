//! Admitted-job lifecycle, queue controls, and freeze transitions.
//! Releases or retains reservations according to confirmed job state.

use super::{move_ci_entry, pool_size, Admission, CpuId, Frozen, JobId, Ledger, Side, Waiting};
use crate::UnixMillis;

impl Ledger {
    /// Admit every job that may start now, in the order they were admitted.
    pub fn admit_all(&mut self) -> Vec<Admission> {
        std::iter::from_fn(|| self.admit_next()).collect()
    }

    /// Hold the admission until cleanup, pinning lent CPUs instead of leaving a movable share.
    /// Load freezes retain their own hold and runner identity.
    pub fn hold_lost_capacity(&mut self, id: &JobId, launch: &[CpuId]) -> bool {
        if self.load_frozen_pct(id).is_some() {
            return false;
        }
        let Some(admission) = self
            .running
            .iter_mut()
            .chain(self.frozen.iter_mut().map(|job| &mut job.admission))
            .find(|admission| &admission.id == id)
        else {
            return false;
        };
        if let Some(share) = admission.tests_pool.as_ref().filter(|share| share.lent) {
            admission.cpus.clone_from(&share.ids);
            admission.cpus.extend_from_slice(launch);
            admission.cpus.sort_unstable();
            admission.cpus.dedup();
            admission.tests_pool = None;
        }
        if let Some(index) = self.frozen.iter().position(|job| &job.admission.id == id) {
            self.running.push(self.frozen.remove(index).admission);
        }
        true
    }

    /// Preserve a lost attempt's reservation under a key distinct from its requeued job.
    pub(crate) fn retire_lost_capacity(&mut self, id: &JobId, retired: JobId, launch: &[CpuId]) {
        self.hold_lost_capacity(id, launch);
        let admission = self
            .running()
            .iter()
            .chain(self.frozen())
            .find(|admission| &admission.id == id)
            .cloned();
        if let Some(mut admission) = admission {
            self.finish(id);
            admission.id = retired;
            // A detached reservation must not be treated as a movable or freeze-ready job.
            if let Some(share) = admission.tests_pool.take() {
                admission.cpus = share.ids;
            }
            self.running.push(admission);
        }
    }

    /// Calculate a smaller CI grant without changing the ledger or freeing capacity.
    /// Keep exclusive whole cores and borrowed CPU sets intact; the runner can still lower their quota.
    pub fn ci_claim_grant(
        &self,
        previous: &Admission,
        id: JobId,
        cpus: u32,
        memory_mib: u64,
    ) -> Option<Admission> {
        if cpus == 0
            || cpus as usize > previous.cpu_count()
            || memory_mib == 0
            || memory_mib < previous.tmpfs_mib
            || memory_mib > previous.memory_mib
        {
            return None;
        }
        let mut grant = previous.clone();
        grant.id = id;
        grant.memory_mib = memory_mib;
        if let Some(share) = &mut grant.tests_pool {
            share.cpus = cpus;
        } else if self.topology.is_none()
            && grant.cpu_rounded_from.is_none()
            && grant.borrowed.is_empty()
        {
            grant.cpus.truncate(cpus as usize);
        }
        Some(grant)
    }

    /// Replace a running CI grant after the runner has applied the new limits. Refuse a stale
    /// grant or a collision with another running or frozen attempt. Leave a different launch
    /// target's subsequent requeue to the forge poll.
    pub fn reconcile_ci_admission(&mut self, previous: &Admission, claimed: Admission) -> bool {
        let cpus = u32::try_from(claimed.cpu_count()).unwrap_or(0);
        let id = &claimed.id.clone();
        let old = &previous.id;
        if self
            .ci_claim_grant(previous, id.clone(), cpus, claimed.memory_mib)
            .as_ref()
            != Some(&claimed)
            || (id != old
                && (self.running.iter().any(|grant| &grant.id == id)
                    || self.frozen.iter().any(|grant| &grant.admission.id == id)))
        {
            return false;
        }
        let Some(current) = self.running.iter_mut().find(|grant| **grant == *previous) else {
            return false;
        };
        *current = claimed;
        if id != old {
            self.withdraw(id);
            move_ci_entry(&mut self.pool_starts, old, id);
            move_ci_entry(&mut self.pool_granted_at, old, id);
            move_ci_entry(&mut self.ramp_starts_before_reclaim, old, id);
            move_ci_entry(&mut self.tests_reclaimed_at, old, id);
            move_ci_entry(&mut self.load_freeze_order, old, id);
            move_ci_entry(&mut self.tests_entry_order, old, id);
            move_ci_entry(&mut self.rounding_notices, old, id);
            if self.direct_lent_starts.remove(old) {
                self.direct_lent_starts.insert(id.clone());
            }
        }
        self.forget_waiting_notes(old);
        self.counted_cpu.remove(old);
        self.counted_memory.remove(old);
        self.cpu_profiles.remove(old);
        self.load_demand.remove(old);
        self.load_profiles.remove(old);
        self.update_load_brake_at(self.load_at);
        true
    }

    /// A running or frozen job has ended: free its CPUs and memory. `false` when no such job runs.
    pub fn finish(&mut self, id: &JobId) -> bool {
        let before = self.running.len() + self.frozen.len();
        self.running.retain(|job| &job.id != id);
        self.frozen.retain(|job| &job.admission.id != id);
        let removed = self.running.len() + self.frozen.len() < before;
        if removed {
            self.forget_finished(id);
            self.update_load_brake_at(self.load_at);
        }
        removed
    }

    pub(super) fn forget_finished(&mut self, id: &JobId) {
        self.rounding_notices.remove(id);
        self.cpu_profiles.remove(id);
        self.counted_cpu.remove(id);
        self.counted_memory.remove(id);
        self.pool_starts.remove(id);
        self.pool_granted_at.remove(id);
        self.start_confirm_deadlines.remove(id);
        self.ramp_starts_before_reclaim.remove(id);
        self.tests_reclaimed_at.remove(id);
        self.load_freeze_order.remove(id);
        self.tests_entry_order.remove(id);
        self.direct_lent_starts.remove(id);
        self.load_demand.remove(id);
        self.load_profiles.remove(id);
    }

    /// Hold a waiting job: it stays queued but admission skips it. `false` when no such job waits.
    pub fn hold(&mut self, id: &JobId) -> bool {
        self.set_held(id, true)
    }

    /// Release a held job. `false` when no such job waits.
    pub fn release(&mut self, id: &JobId) -> bool {
        self.set_held(id, false)
    }

    fn set_held(&mut self, id: &JobId, held: bool) -> bool {
        self.waiting
            .iter_mut()
            .find(|job| &job.id == id)
            .map(|job| job.held = held)
            .is_some()
    }

    /// Freeze a running job: its CPUs are free at once, its memory stays counted. Freezing a job
    /// that is already frozen cancels a pending unfreeze. `false` when no such job runs or is frozen.
    pub fn freeze(&mut self, id: &JobId) -> bool {
        self.freeze_with_confirmation(id, true)
    }

    /// Request a local freeze without offering its CPUs to lent borrowers yet.
    pub fn freeze_pending(&mut self, id: &JobId) -> bool {
        self.freeze_with_confirmation(id, false)
    }

    /// Require fresh runner evidence for saved manual freezes before lending their CPU IDs.
    pub fn reconfirm_manual_freezes(&mut self) {
        for job in &mut self.frozen {
            if job.overload.is_none() {
                job.pause_confirmed = false;
            }
        }
    }

    /// Record the runner's observation of a manual pause.
    pub fn observe_manual_freeze(&mut self, id: &JobId, paused: bool) -> bool {
        self.frozen
            .iter_mut()
            .find(|job| &job.admission.id == id && job.overload.is_none())
            .is_some_and(|job| std::mem::replace(&mut job.pause_confirmed, paused) != paused)
    }

    fn freeze_with_confirmation(&mut self, id: &JobId, pause_confirmed: bool) -> bool {
        if let Some(frozen) = self.frozen.iter_mut().find(|job| &job.admission.id == id) {
            frozen.thaw = false;
            self.reclaim_notes.remove(id);
            return true;
        }
        let Some(index) = self.running.iter().position(|job| &job.id == id) else {
            return false;
        };
        let admission = self.running.remove(index);
        self.frozen.push(Frozen {
            admission,
            thaw: false,
            pause_confirmed,
            overload: None,
            load_pct: None,
            load_hold_since: None,
            load_thaw_requested: false,
            load_runner: None,
            withdrawing: false,
        });
        true
    }

    /// Ask for a frozen job to run again. It takes the same CPU ids back in [`Ledger::thaw_ready`],
    /// as soon as all of them are free. `false` when no such job is frozen.
    pub fn unfreeze(&mut self, id: &JobId) -> bool {
        self.frozen
            .iter_mut()
            .find(|job| &job.admission.id == id)
            .map(|job| job.thaw = true)
            .is_some()
    }

    /// Whether a job is frozen, including one that waits for its CPUs.
    pub fn is_frozen(&self, id: &JobId) -> bool {
        self.frozen.iter().any(|job| &job.admission.id == id)
    }

    /// The frozen jobs' admissions, in the order they were frozen.
    pub fn frozen(&self) -> impl Iterator<Item = &Admission> {
        self.frozen.iter().map(|job| &job.admission)
    }

    /// Tests pool admissions held by overload control, in freeze order.
    pub fn overload_frozen(&self) -> impl Iterator<Item = &Admission> {
        self.frozen
            .iter()
            .filter(|f| f.overload.is_some())
            .map(|f| &f.admission)
    }

    /// Reserve an overload freeze before issuing the runner call.
    pub fn freeze_overload(&mut self, id: &JobId) {
        if !self.is_frozen(id) && self.freeze(id) {
            self.frozen
                .last_mut()
                .expect("new overload freeze")
                .overload = Some(false);
        }
    }

    /// Reserve a load freeze through the same confirmed transition as overload freeze.
    pub fn freeze_by_load(&mut self, id: &JobId, avg10: f64, runner: Option<String>, now: u64) {
        self.freeze_overload(id);
        if let Some(frozen) = self.frozen.last_mut().filter(|f| &f.admission.id == id) {
            frozen.load_pct = Some(avg10);
            frozen.load_hold_since = Some(UnixMillis::from_millis(now));
            frozen.load_runner = runner;
            self.mark_load_transition();
        }
    }

    /// Set the sampler window end associated with the latest observation.
    pub fn note_load_sample_end(&mut self, end: Option<std::time::Instant>) {
        self.load_sample_end = end;
    }

    /// Record which load sample preceded confirmation of a freeze or thaw.
    pub fn mark_load_transition(&mut self) {
        self.load_transition_sample = self.load_sample_end;
    }

    /// Remote samples may be in flight when a control is confirmed. Require a sample
    /// whose window actually ended after the coordinator received confirmation.
    pub fn mark_remote_load_transition(&mut self) {
        self.load_transition_sample = Some(std::time::Instant::now());
    }

    /// Load that triggered this job's freeze, if it is held by load freeze.
    #[must_use]
    pub fn load_frozen_pct(&self, id: &JobId) -> Option<f64> {
        self.frozen.iter().find(|f| &f.admission.id == id)?.load_pct
    }

    /// Record that a load thaw was requested without releasing the admission hold.
    pub fn note_load_thaw_requested(&mut self, id: &JobId) {
        if let Some(frozen) = self
            .frozen
            .iter_mut()
            .find(|f| &f.admission.id == id && f.load_pct.is_some())
        {
            frozen.load_thaw_requested = true;
        }
    }

    /// Fence a disabled load freeze until the runner acknowledges an explicit thaw.
    pub fn withdraw_load_freeze(&mut self, id: &JobId) -> bool {
        self.frozen
            .iter_mut()
            .find(|f| &f.admission.id == id && f.load_pct.is_some())
            .is_some_and(|f| !std::mem::replace(&mut f.withdrawing, true))
    }

    /// Whether this load hold must be explicitly withdrawn even if last seen unfrozen.
    pub fn withdrawing_load_freeze(&self, id: &JobId) -> bool {
        self.frozen
            .iter()
            .any(|f| &f.admission.id == id && f.withdrawing)
    }

    /// The runner instance recorded when the load hold was taken.
    pub fn load_freeze_runner(&self, id: &JobId) -> Option<&str> {
        self.frozen
            .iter()
            .find(|f| &f.admission.id == id)?
            .load_runner
            .as_deref()
    }

    /// The next valid tests-pool reading after a load freeze transition.
    #[must_use]
    pub fn load_freeze_sample(&self, now: u64) -> Option<crate::PoolLoad> {
        if !self.load_overbooking() || self.load_sample_end <= self.load_transition_sample {
            return None;
        }
        self.pool_load(self.config.home(Side::General), now)
    }

    /// The most recent eligible member of the overbooked tests pool.
    pub fn load_freeze_candidate(
        &self,
        mut eligible: impl FnMut(&JobId) -> bool,
    ) -> Option<&JobId> {
        if self.pool_overbooked_cpus() == 0 {
            return None;
        }
        self.shared_members(false)
            .map(|(id, _)| id)
            .filter(|id| eligible(id))
            .max_by_key(|id| {
                (
                    self.tests_entry_order.get(id),
                    self.load_freeze_order.get(id),
                    self.pool_starts.get(id),
                )
            })
    }

    /// Record the current tests-pool freeze diagnostic without changing admission.
    pub fn note_no_freeze_ready(&mut self, missing: bool) {
        self.no_freeze_ready = missing;
    }

    /// Number of confirmed automatic freezes on this host.
    pub fn freezes(&self) -> u64 {
        self.freezes
    }

    /// Record the latest overload transition confirmed by the runner.
    pub fn confirm_overload(&mut self, id: &JobId, frozen: bool) -> bool {
        let Some(index) = self
            .frozen
            .iter()
            .position(|f| &f.admission.id == id && f.overload.is_some())
        else {
            return false;
        };
        if !frozen {
            self.running.push(self.frozen.remove(index).admission);
        } else if self.frozen[index].overload == Some(true) {
            return false;
        } else {
            self.frozen[index].overload = Some(true);
            self.freezes = self.freezes.saturating_add(1);
        }
        true
    }

    /// Run every unfrozen job whose CPU ids are all free again; the others keep waiting. One at a
    /// time, so two frozen jobs on the same CPUs cannot both come back.
    pub fn thaw_ready(&mut self) -> Vec<JobId> {
        let wanted: Vec<JobId> = self
            .frozen
            .iter()
            .filter(|job| job.thaw)
            .map(|job| job.admission.id.clone())
            .collect();
        let mut thawed = Vec::new();
        for id in wanted {
            let busy = self.busy();
            let Some(index) = self.frozen.iter().position(|job| job.admission.id == id) else {
                continue;
            };
            let pool_used = self.pool_counted_cpu();
            if self.frozen.get(index).is_some_and(|job| {
                let room = job.admission.tests_pool.as_ref().is_none_or(|share| {
                    pool_used.saturating_add(self.counted_cpu_for(&job.admission.id, share.cpus))
                        <= u64::from(pool_size(&share.ids)) * 1000
                });
                room && job.admission.cpus.iter().all(|cpu| !busy.contains(cpu))
                    && !self.lent_overlaps(&job.admission.cpus)
            }) {
                self.running.push(self.frozen.remove(index).admission);
                self.reclaim_notes.remove(&id);
                thawed.push(id);
            }
        }
        thawed
    }

    /// Take a waiting job out of the queue. `false` when no such job waits.
    pub fn withdraw(&mut self, id: &JobId) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|job| &job.id != id);
        let removed = self.waiting.len() < before;
        if removed {
            self.cpu_profiles.remove(id);
            self.counted_cpu.remove(id);
            self.counted_memory.remove(id);
            self.load_demand.remove(id);
            self.load_profiles.remove(id);
            self.forget_waiting_notes(id);
        }
        removed
    }

    /// Change a waiting job's priority without changing its FIFO sequence. Returns false when
    /// the job is running, finished or unknown.
    pub fn reprioritize(&mut self, id: &JobId, priority: i32) -> bool {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.id == id) {
            job.priority = priority;
            true
        } else {
            false
        }
    }

    /// The waiting jobs in the order they are considered: priority, then first in first out.
    pub(super) fn order(&self) -> Vec<&Waiting> {
        let mut order: Vec<&Waiting> = self.waiting.iter().collect();
        order.sort_by_key(|job| job.order_key());
        order
    }
}

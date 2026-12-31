//! Lent-pool reclaim plans and borrower CPU-set changes.
//! Keeps model jobs waiting until borrower moves can be applied safely.

use super::{
    Admission, AdmissionLimit, CpuId, JobId, Ledger, ReclaimPlan, Side, SmallestBlocked, Waiting,
};
use crate::UnixMillis;
use std::collections::BTreeSet;

impl Ledger {
    /// Backfill tests entry order for confirmed reclaims using their saved move times, if known.
    /// Keep existing ranks in order. Place a recovered borrower ahead in freeze priority only
    /// where the saved timestamps show that the ranked job had already joined tests.
    pub fn restore_reclaimed_load_freeze(
        &mut self,
        reclaimed: &std::collections::BTreeMap<JobId, Option<u64>>,
    ) -> bool {
        if reclaimed
            .keys()
            .all(|id| self.load_freeze_order.contains_key(id))
        {
            return false;
        }
        let mut ranked: Vec<_> = self.load_freeze_order.iter().collect();
        ranked.sort_unstable_by_key(|(_, order)| **order);
        let ranked_time = |id: &JobId| {
            reclaimed.get(id).map_or_else(
                || self.pool_starts.get(id).and_then(|&(at, _)| at),
                |at| at.map(UnixMillis::from_millis),
            )
        };
        let mut missing = Vec::new();
        for (id, &at) in reclaimed {
            if !self.load_freeze_order.contains_key(id) {
                let at = at.map(UnixMillis::from_millis);
                let index = ranked
                    .iter()
                    .position(
                        |(id, _)| !matches!((ranked_time(id), at), (Some(a), Some(b)) if a < b),
                    )
                    .unwrap_or(ranked.len());
                missing.push((index, at, id));
            }
        }
        // Equal or missing times keep ranked jobs newer; break ties among backfills by ID.
        missing.sort_unstable();
        let mut order: Vec<_> = ranked.into_iter().map(|(id, _)| id).collect();
        for (index, _, id) in missing.into_iter().rev() {
            order.insert(index, id);
        }
        self.load_freeze_order = order.into_iter().cloned().zip(1..).collect();
        true
    }

    /// Plan a reclaim without changing the ledger or the running containers.
    #[must_use]
    pub fn reclaim_plan(&self, id: &JobId) -> Option<ReclaimPlan> {
        self.reclaim_plan_with_brake(id, self.brake_holding)
    }

    fn reclaim_plan_with_brake(&self, id: &JobId, brake: bool) -> Option<ReclaimPlan> {
        let (plan, job, memory_mib) = self.reclaim_trial(id, brake)?;
        (self.log_reserve_fits(job) && self.memory_holder(job, memory_mib).is_none())
            .then_some(plan)
    }

    pub(super) fn reclaim_trial(
        &self,
        id: &JobId,
        brake: bool,
    ) -> Option<(ReclaimPlan, &Waiting, u64)> {
        if self.disk_short().is_some()
            || self.queue_hold().is_some()
            || self.pool_overload_hold(false).is_some()
        {
            return None;
        }
        let job = self
            .waiting
            .iter()
            .find(|j| &j.id == id && j.side == Side::Tla && !j.held)?;
        let resolved = job.demand.resolve(&self.config);
        if self.pin_with_brake(job, &resolved, false).is_some() {
            return None;
        }
        let general_cpus = self.config.home(Side::General).to_vec();
        let borrowers: Vec<_> = self
            .running
            .iter()
            .filter(|a| a.tests_pool.as_ref().is_some_and(|s| s.lent))
            .map(|a| a.id.clone())
            .collect();
        if borrowers.is_empty() {
            return None;
        }
        let mut moved = self.clone();
        for admission in &mut moved.running {
            if let Some(share) = admission.tests_pool.as_mut().filter(|s| s.lent) {
                share.ids.clone_from(&general_cpus);
                share.lent = false;
            }
        }
        let admission = moved.pin_with_brake(job, &resolved, brake)?.admission;
        let model_cpus = admission.cpus;
        let overlapping: Vec<_> = self
            .running
            .iter()
            .filter(|a| {
                a.tests_pool
                    .as_ref()
                    .is_some_and(|s| s.lent && s.ids.iter().any(|cpu| model_cpus.contains(cpu)))
            })
            .map(|a| a.id.clone())
            .collect();
        let borrowers = if overlapping.is_empty() {
            borrowers
        } else {
            overlapping
        };
        let lent_cpus = moved
            .idle(Side::Tla)
            .into_iter()
            .filter(|cpu| !model_cpus.contains(cpu))
            .collect();
        let plan = ReclaimPlan {
            job: id.clone(),
            borrowers,
            general_cpus,
            model_cpus,
            lent_cpus,
        };
        Some((plan, job, admission.memory_mib))
    }

    /// The plan of the model job that only the lent pool holds back, chosen as admission chooses:
    /// in queue order, skipping a job that is not smaller than a blocked one of its side. Where an
    /// earlier job could be admitted as it is, there is nothing to reclaim yet.
    #[must_use]
    pub fn next_reclaim(&self) -> Option<ReclaimPlan> {
        self.next_reclaim_matching(&|_| true, self.any_brake())
    }

    pub(crate) fn trial_reclaim(&mut self, ready: &impl Fn(&JobId) -> bool) -> Option<ReclaimPlan> {
        if self.thaw_reclaim().is_some() {
            return None;
        }
        let plan = self.next_reclaim_matching(ready, self.any_brake())?;
        self.apply_reclaim(&plan).then_some(plan)
    }

    /// Choose a reclaim and record any otherwise eligible reclaim held by the brake.
    pub fn select_reclaim(&mut self) -> Option<ReclaimPlan> {
        if let Some(id) = self.brake_blocked_reclaim() {
            self.note_brake_hold(id);
        }
        self.thaw_reclaim().or_else(|| self.next_reclaim())
    }

    pub(super) fn lent_overlaps(&self, cpus: &[CpuId]) -> bool {
        self.pool_members(true).any(|a| {
            a.tests_pool
                .as_ref()
                .is_some_and(|s| s.ids.iter().any(|cpu| cpus.contains(cpu)))
        })
    }

    /// The reclaim needed by the first pending thaw whose original IDs are otherwise free.
    #[must_use]
    pub fn thaw_reclaim(&self) -> Option<ReclaimPlan> {
        let general_cpus = self.config.home(Side::General);
        let busy = self.busy();
        let model = self.frozen.iter().find(|job| {
            let cpus = &job.admission.cpus;
            job.thaw
                && self.lent_overlaps(cpus)
                && cpus
                    .iter()
                    .all(|cpu| !busy.contains(cpu) && !general_cpus.contains(cpu))
        })?;
        let model_cpus = &model.admission.cpus;
        Some(ReclaimPlan {
            job: model.admission.id.clone(),
            borrowers: self.pool_members(true).map(|job| job.id.clone()).collect(),
            general_cpus: general_cpus.to_vec(),
            model_cpus: model_cpus.clone(),
            lent_cpus: self
                .idle(Side::Tla)
                .into_iter()
                .filter(|cpu| !model_cpus.contains(cpu))
                .collect(),
        })
    }

    pub(super) fn note_brake_hold(&mut self, id: JobId) {
        self.brake_held_admissions += u64::from(self.brake_seen.insert(id));
    }

    /// Retain hold observations from a placement trial without retaining its reservations.
    pub(crate) fn record_trial_brake_holds(&mut self, trial: &Self) {
        for id in &trial.brake_seen {
            self.note_brake_hold(id.clone());
        }
    }

    /// Save a pool choice even if this host offered no admission or lost placement.
    pub(crate) fn record_trial_cpu_reservation(
        &mut self,
        trial: &Self,
        admission: Option<&Admission>,
    ) {
        // A trial's admission may not commit; only the actual start clears this choice.
        if !admission.is_some_and(|a| {
            self.cpu_reserved
                .as_ref()
                .is_some_and(|(head, _)| *head == a.id)
        }) {
            self.cpu_reserved.clone_from(&trial.cpu_reserved);
        }
    }

    pub(crate) fn forget_waiting_notes(&mut self, id: &JobId) {
        self.cpu_queue_since.remove(id);
        if self
            .cpu_reserved
            .as_ref()
            .is_some_and(|(head, _)| head == id)
        {
            self.cpu_reserved = None;
        }
        self.brake_seen.remove(id);
        self.reclaim_notes.remove(id);
        self.memory_holds.remove(id);
    }

    /// Keep the live host's waiting notes when committing the winning placement trial.
    pub(crate) fn take_waiting_notes(&mut self, host: &mut Self) {
        self.brake_seen = std::mem::take(&mut host.brake_seen);
        self.brake_held_admissions = host.brake_held_admissions;
        self.reclaim_notes = std::mem::take(&mut host.reclaim_notes);
        self.memory_holds = std::mem::take(&mut host.memory_holds);
        // Draining the trial queue removed its ages. The live queue owns them until commit.
        self.cpu_queue_since = std::mem::take(&mut host.cpu_queue_since);
        self.cpu_reserved = host.cpu_reserved.take();
    }

    pub(super) fn brake_blocked_reclaim(&self) -> Option<JobId> {
        if !self.brake_holding
            || !self
                .running
                .iter()
                .any(|a| a.tests_pool.as_ref().is_some_and(|s| s.lent))
        {
            return None;
        }
        let plan = self.next_reclaim_matching(&|_| true, false)?;
        self.reclaim_plan(&plan.job).is_none().then_some(plan.job)
    }

    fn next_reclaim_matching(
        &self,
        ready: &impl Fn(&JobId) -> bool,
        brake: bool,
    ) -> Option<ReclaimPlan> {
        if self.disk_short().is_some() || self.queue_hold().is_some() {
            return None;
        }
        let mut smallest_blocked = SmallestBlocked::default();
        let (order, reservation) = self.reservation_order();
        let limit = AdmissionLimit::with_brake(brake);
        for job in order {
            let resolved = job.demand.resolve(&self.config);
            if job.held || !self.log_reserve_can_fit(job) || !ready(&job.id) {
                continue;
            }
            if let Some(normal) = self.pin_in_order(job, &resolved, &smallest_blocked, limit) {
                let guard = reservation.as_ref().and_then(|r| r.protects(self, job));
                let Some(pin) = self.pin_preserving_cpu_room(job, &resolved, limit, normal, guard)
                else {
                    continue;
                };
                if self.memory_holder(job, pin.admission.memory_mib).is_some() {
                    continue;
                }
                return None;
            }
            if smallest_blocked.allows_home(job, resolved.cpus) {
                if let Some(plan) = self.reclaim_plan_with_brake(&job.id, brake) {
                    return Some(plan);
                }
            }
            smallest_blocked.record(job, resolved.cpus, &self.config);
        }
        None
    }

    /// How many reclaims have been applied.
    #[must_use]
    pub fn reclaims(&self) -> u64 {
        self.reclaims
    }

    /// Number of unsuccessful reclaim attempts, including retries.
    #[must_use]
    pub fn failed_reclaims(&self) -> u64 {
        self.failed_reclaims
    }

    /// Forget every reclaim failure: nothing is held back by the lent pool any more.
    pub fn clear_reclaim_notes(&mut self) {
        self.reclaim_notes.clear();
    }

    /// Say why a waiting model job's reclaim could not move its borrowers (shown as the job's
    /// waiting reason), or clear it with `None`.
    pub fn note_reclaim(&mut self, id: &JobId, note: Option<String>) {
        match note {
            Some(note) => {
                self.failed_reclaims += 1;
                self.reclaim_notes.insert(id.clone(), note)
            }
            None => self.reclaim_notes.remove(id),
        };
    }

    /// Explain an in-flight reclaim without counting it as a failure.
    pub fn note_reclaim_wait(&mut self, id: &JobId, note: String) {
        self.reclaim_notes.insert(id.clone(), note);
    }

    /// Commit a still-current plan after the runner has moved all borrowers, and count it.
    pub fn apply_reclaim(&mut self, plan: &ReclaimPlan) -> bool {
        self.apply_reclaim_timed(plan, self.load_at)
    }

    /// Commit a reclaim with the coordinator time by which all moves were confirmed.
    pub fn apply_reclaim_at(&mut self, plan: &ReclaimPlan, now_ms: u64) -> bool {
        self.apply_reclaim_timed(plan, UnixMillis::from_millis(now_ms))
    }

    fn apply_reclaim_timed(&mut self, plan: &ReclaimPlan, moved_at: UnixMillis) -> bool {
        if self.thaw_reclaim().as_ref() != Some(plan)
            && self.reclaim_plan(&plan.job).as_ref() != Some(plan)
        {
            return false;
        }
        self.reclaims += 1;
        for admission in &mut self.running {
            if plan.borrowers.contains(&admission.id) {
                if let Some(share) = admission.tests_pool.as_mut() {
                    share.ids.clone_from(&plan.general_cpus);
                    share.lent = false;
                    self.tests_reclaimed_at
                        .insert(admission.id.clone(), moved_at);
                }
            }
        }
        // Keep the original ramp clock, but don't carry lent settling to tests.
        for id in &plan.borrowers {
            self.note_borrower_may_be_on_tests(id);
            self.pool_starts.insert(id.clone(), (None, false));
            self.note_tests_entry(id, true);
        }
        true
    }

    /// The lent pool's present CPU ids, including existing borrowers after lending is disabled.
    pub fn lent_pool_ids(&self) -> Vec<CpuId> {
        if self.config.lend_tla_as_pool {
            return self.idle(Side::Tla);
        }
        self.running
            .iter()
            .filter_map(|job| job.tests_pool.as_ref().filter(|share| share.lent))
            .flat_map(|share| share.ids.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Record each borrower's eligible growth before moving any containers. The name lookup
    /// supplies the declaration name used for CPU policy overrides. Return only changed cpusets.
    pub fn grow_lent_pool<'a>(
        &mut self,
        name: impl Fn(&JobId) -> Option<&'a str>,
    ) -> Vec<(JobId, Vec<CpuId>)> {
        let idle = self.idle(Side::Tla);
        let mut changed = Vec::new();
        for admission in &mut self.running {
            let Some(share) = admission
                .tests_pool
                .as_mut()
                .filter(|share| share.lent && share.ids.iter().all(|id| idle.contains(id)))
            else {
                continue;
            };
            let policy = Self::cpu_policy(&self.config, name(&admission.id)).kind_policy();
            let ids: Vec<_> = idle
                .iter()
                .copied()
                .filter(|id| {
                    share.ids.contains(id)
                        || Self::lent_cpu_fits(policy, self.topology.as_ref(), *id)
                })
                .collect();
            if ids.len() > share.ids.len() {
                share.ids.clone_from(&ids);
                changed.push((admission.id.clone(), ids));
            }
        }
        changed
    }
}

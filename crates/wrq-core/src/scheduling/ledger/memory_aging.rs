//! Aging memory reservations and the queue ages shared with CPU reservations.
//! Uses a caller-supplied clock and keeps expired entries from renewing.

use super::{gib, AdmissionLimit, Ledger, Resolved, Waiting};
use crate::{JobId, UnixMillis};

impl Ledger {
    /// Refresh CPU queue ages and activate memory reservations with the same queue ages.
    /// Returns true if the durable memory reservation record changed.
    pub fn refresh_reservations(
        &mut self,
        now: u64,
        queued_since: impl Fn(&JobId) -> Option<u64>,
    ) -> bool {
        self.refresh_reservation_ages(now, &queued_since, &queued_since)
    }

    /// Refresh CPU queue ages and eligible memory reservations independently.
    /// Returns true if the durable memory reservation record changed.
    pub fn refresh_reservation_ages(
        &mut self,
        now: u64,
        cpu_since: impl Fn(&JobId) -> Option<u64>,
        memory_since: impl Fn(&JobId) -> Option<u64>,
    ) -> bool {
        self.refresh_reservation_ages_at(
            UnixMillis::from_millis(now),
            |id| cpu_since(id).map(UnixMillis::from_millis),
            |id| memory_since(id).map(UnixMillis::from_millis),
        )
    }

    pub(crate) fn refresh_reservation_ages_at(
        &mut self,
        now: UnixMillis,
        cpu_since: impl Fn(&JobId) -> Option<UnixMillis>,
        memory_since: impl Fn(&JobId) -> Option<UnixMillis>,
    ) -> bool {
        self.reservation_now = now;
        self.cpu_queue_since.clear();
        if self.cpu_reservations_enabled() {
            self.cpu_queue_since.extend(
                self.waiting
                    .iter()
                    .filter_map(|job| Some((job.id.clone(), cpu_since(&job.id)?))),
            );
        }
        let Some(policy) = &self.config.admission else {
            return false;
        };
        if self.queue_hold().is_some() || self.disk_short().is_some() {
            return false;
        }
        let order = self.order();
        let until = now.saturating_add(policy.reserve_max);
        let activated: Vec<_> = order
            .iter()
            .filter(|job| !job.held && !self.memory_holds.contains_key(&job.id))
            .filter(|job| {
                memory_since(&job.id).is_some_and(|since| {
                    now.saturating_duration_since(since) > policy.reserve_after
                })
            })
            .filter(|job| self.blocked_only_by_memory(job, &order))
            .map(|job| (job.id.clone(), until))
            .collect();
        let changed = !activated.is_empty();
        self.memory_holds.extend(activated);
        changed
    }

    fn blocked_only_by_memory(&self, job: &Waiting, order: &[&Waiting]) -> bool {
        let demand = job.demand.resolve(&self.config);
        if self.pin(job, &demand).is_some() {
            return false;
        }
        let limit = AdmissionLimit::with_brake(self.any_brake());
        self.pin_ordered(job, &demand.without_memory(), order, limit)
            .is_some_and(|pin| {
                let quota = if pin.admission.tests_pool.is_some() {
                    demand.memory_mib
                } else {
                    demand.exclusive_memory_mib
                };
                quota <= self.config.usable_memory_mib()
            })
    }

    /// Whether `id` currently holds a durable memory reservation on this ledger.
    #[must_use]
    pub fn memory_reservation_active(&self, id: &JobId) -> bool {
        self.memory_holds.contains_key(id)
    }

    pub(crate) fn take_reservations(&mut self, trial: Self) {
        self.memory_holds = trial.memory_holds;
        self.reservation_now = trial.reservation_now;
        self.cpu_queue_since = trial.cpu_queue_since;
    }

    pub(in crate::scheduling::ledger) fn memory_holder(
        &self,
        candidate: &Waiting,
        memory_mib: u64,
    ) -> Option<&Waiting> {
        self.config.admission.as_ref()?;
        self.waiting.iter().find(|holder| {
            !holder.held
                && self.log_reserve_can_fit(holder)
                && holder.seq < candidate.seq
                && self
                    .memory_holds
                    .get(&holder.id)
                    .is_some_and(|until| self.reservation_now < *until)
                && self.withholds_memory(holder, candidate, memory_mib)
        })
    }

    fn withholds_memory(&self, holder: &Waiting, candidate: &Waiting, memory_mib: u64) -> bool {
        if candidate.critical && !holder.critical {
            return false;
        }
        if holder.side == candidate.side {
            return true;
        }
        let demand = holder.demand.resolve(&self.config);
        if candidate.demand.resolve(&self.config).cpus >= demand.cpus {
            return false;
        }
        let (quota, pool) = self.holder_memory(holder, &demand);
        let Some(mut memory) = pool else {
            return quota > self.free_memory_mib().saturating_sub(memory_mib);
        };
        // Here the holder is in the general class and the candidate is a model job,
        // whose entire quota counts without adding to the overrun margin.
        memory.held = memory.held.saturating_add(memory_mib);
        !memory.fits(self.config.usable_memory_mib())
    }

    fn holder_memory(
        &self,
        holder: &Waiting,
        demand: &Resolved,
    ) -> (u64, Option<super::PoolMemory>) {
        self.waiting_memory(holder, demand, self.waiting_uses_pool(holder, demand))
    }

    pub(crate) fn memory_hold_reason(&self, id: &JobId) -> Option<String> {
        if self.memory_holds.is_empty()
            || self.queue_hold().is_some()
            || self.disk_short().is_some()
        {
            return None;
        }
        let candidate = self.waiting.iter().find(|job| &job.id == id && !job.held)?;
        let memory_mib = self
            .pin(candidate, &candidate.demand.resolve(&self.config))
            .map(|pin| pin.admission.memory_mib)
            .or_else(|| {
                self.reclaim_trial(id, self.any_brake())
                    .map(|(_, _, memory_mib)| memory_mib)
            })?;
        let holder = self.memory_holder(candidate, memory_mib)?;
        let (quota, pool) = self.holder_memory(holder, &holder.demand.resolve(&self.config));
        let (needs, free) = pool.map_or_else(
            || (quota, self.free_memory_mib()),
            |m| {
                (
                    m.needs.saturating_add(m.margin),
                    self.config.usable_memory_mib().saturating_sub(m.held),
                )
            },
        );
        Some(format!(
            "held for {}: needs {} GiB, {} free",
            holder.id,
            gib(needs),
            gib(free)
        ))
    }
}

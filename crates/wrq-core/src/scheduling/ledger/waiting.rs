//! Waiting-job resource snapshots, start estimates, and blockers.
//! Reads the ledger using the same resource and ordering rules as admission.

use super::{
    gib, Admission, AdmissionLimit, Demand, JobId, Ledger, LoadWait, PoolMemory, Resolved, Side,
    Size, Waiting,
};

impl Ledger {
    /// The declared CPUs of a waiting container job, if it remains queued.
    pub fn waiting_declared_cpus(&self, id: &JobId) -> Option<u32> {
        let job = self.waiting.iter().find(|job| &job.id == id)?;
        match job.demand {
            Demand::Declared { .. } => Some(job.demand.resolve(&self.config).cpus),
            _ => None,
        }
    }

    /// The quota a waiting container job would have in a pool, for memory history.
    pub fn waiting_declared_memory_mib(&self, id: &JobId) -> Option<u64> {
        let job = self.waiting.iter().find(|job| &job.id == id)?;
        match job.demand {
            Demand::Declared { .. } => Some(job.demand.resolve(&self.config).memory_mib),
            _ => None,
        }
    }

    /// The full queued memory demand of a container job with tmpfs, in MiB.
    pub fn queued_tmpfs_memory_mib(&self, id: &JobId) -> Option<u64> {
        self.queued_memory_split(id)
            .map(crate::MemorySplit::total_mib)
    }

    /// The declared memory and tmpfs reservation of a waiting container job with tmpfs.
    pub fn queued_memory_split(&self, id: &JobId) -> Option<crate::MemorySplit> {
        let job = self.waiting.iter().find(|job| &job.id == id)?;
        match job.demand {
            Demand::Declared {
                memory_mib,
                tmpfs_mib,
                ..
            } if tmpfs_mib != 0 => Some(crate::MemorySplit {
                memory_mib,
                tmpfs_mib,
            }),
            _ => None,
        }
    }

    /// Preview the cap for a container job. A waiting job may get a different grant by admission.
    pub fn preview_container_cap(&self, id: &JobId, declared_mib: u64) -> Option<crate::MemoryCap> {
        let pool_cap = self.config.container_memory_cap_mib();
        let exclusive_cap = self.config.exclusive_container_memory_cap_mib();
        if declared_mib
            <= pool_cap
                .unwrap_or(u64::MAX)
                .min(exclusive_cap.unwrap_or(u64::MAX))
        {
            return None;
        }
        let waiting = self.waiting.iter().find(|job| &job.id == id);
        if waiting.is_some_and(
            |job| matches!(job.demand, Demand::Declared { tmpfs_mib, .. } if tmpfs_mib != 0),
        ) {
            return None;
        }
        let exclusive = waiting
            .is_some_and(|job| !self.waiting_uses_pool(job, &job.demand.resolve(&self.config)));
        let pool_alternative_mib =
            waiting.and_then(|job| self.pool_alternative(job, &job.demand.resolve(&self.config)));
        let cap_mib = if exclusive { exclusive_cap } else { pool_cap }
            .unwrap_or(declared_mib)
            .min(declared_mib);
        (cap_mib < declared_mib || pool_alternative_mib.is_some()).then_some(crate::MemoryCap {
            declared_mib,
            cap_mib,
            exclusive_cpu: Some(exclusive),
            pool_alternative_mib,
        })
    }

    // A full tests pool could still start the job at its lower quota, even if exclusive
    // CPUs are already free and would need more memory.
    fn pool_alternative(&self, job: &Waiting, resolved: &Resolved) -> Option<u64> {
        let pool = self.config.home(Side::General);
        let free = self.free_memory_mib();
        if job.side != Side::General
            || resolved.memory_mib >= resolved.exclusive_memory_mib
            || resolved.exclusive_memory_mib <= free
            || resolved.cpus as usize > pool.len()
            || self.shared_cpu_fits(
                &job.id,
                resolved.cpus,
                pool,
                false,
                AdmissionLimit::with_brake(self.load_overbooking() && self.brake_holding),
            )
        {
            return None;
        }
        let fits_pool = self
            .pool_memory(job, resolved)
            .map_or(resolved.memory_mib <= free, |memory| {
                memory.fits(self.config.usable_memory_mib())
            });
        (fits_pool
            && self
                .pin(job, &resolved.without_memory())
                .is_some_and(|p| p.admission.tests_pool.is_none()))
        .then_some(resolved.memory_mib)
    }

    pub(super) fn waiting_uses_pool(&self, job: &Waiting, resolved: &Resolved) -> bool {
        if job.side != Side::General
            || resolved.memory_mib > self.config.usable_memory_mib()
            || self.exceeded_tmpfs_cap(resolved, true).is_some()
        {
            return false;
        }
        // When there is no feasible grant now, ignore host memory pressure but keep each
        // route's cap. If CPUs are also unavailable, use the pool quota if it could share.
        self.pin(job, resolved)
            .or_else(|| self.pin(job, &resolved.without_host_memory()))
            .map_or_else(
                || {
                    let (shared, _) = self.cpu_limits(
                        job.side,
                        resolved.may_borrow,
                        self.excludes_from_lent(job),
                    );
                    resolved.cpus as usize <= shared
                },
                |pin| pin.admission.tests_pool.is_some(),
            )
    }

    pub(super) fn waiting_memory(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        shared: bool,
    ) -> (u64, Option<PoolMemory>) {
        if shared {
            (resolved.memory_mib, self.pool_memory(job, resolved))
        } else {
            (resolved.exclusive_memory_mib, None)
        }
    }

    /// The selected size retained by a queued TLA or Quint demand. Unknown ids and declared
    /// container demands return none; this preserves admission policy across snapshot upgrades.
    pub fn queued_size(&self, id: &JobId) -> Option<Size> {
        match &self.waiting.iter().find(|job| &job.id == id)?.demand {
            Demand::Sized(size)
            | Demand::SizedMemory { size, .. }
            | Demand::Checkpointed { size, .. } => Some(*size),
            Demand::Declared { .. } => None,
        }
    }

    /// Compute one waiting job's resource snapshot without consulting the clock.
    /// `holders` gives timing for running admissions; absent timing is left unknown.
    #[must_use]
    pub fn waiting_numbers(
        &self,
        id: &JobId,
        holders: &[crate::HolderInfo],
    ) -> Option<crate::WaitingNumbers> {
        let order = self.order();
        let position = order.iter().position(|job| &job.id == id)?;
        let job = *order.get(position)?;
        let resolved = job.demand.resolve(&self.config);
        let free_memory = self.free_memory_mib();
        let cpu_only = resolved.without_memory();
        let shared = self.waiting_uses_pool(job, &resolved);
        let show_overbooking = shared && self.load_overbooking();
        let general = self.config.home(Side::General);
        let free_general = general.len().saturating_sub(self.pool_used() as usize);
        let cpu_wait = self.pin_with_brake(job, &cpu_only, false).is_none();
        let (quota, pool_memory) = self.waiting_memory(job, &resolved, shared);
        let usable = self.config.usable_memory_mib();
        let memory_wait = pool_memory
            .as_ref()
            .map_or(quota > free_memory, |m| !m.fits(usable));
        let cpu_holder = |a: &&Admission| {
            (job.side == Side::General && a.tests_pool.is_some())
                || a.cpus
                    .iter()
                    .any(|cpu| self.config.home(job.side).contains(cpu))
                || (job.side == Side::General
                    && a.borrowed
                        .iter()
                        .any(|cpu| self.config.home(Side::Tla).contains(cpu)))
        };
        let cpu_holders = self
            .running
            .iter()
            .filter(|a| {
                (job.side == Side::General && a.tests_pool.is_some())
                    || a.cpus
                        .iter()
                        .any(|cpu| self.config.home(job.side).contains(cpu))
            })
            .count();
        let mut first_end = None;
        let mut complete = !(memory_wait && self.frozen.iter().any(|f| f.admission.memory_mib > 0));
        for admission in self
            .running
            .iter()
            .filter(|a| (cpu_wait && cpu_holder(a)) || (memory_wait && a.memory_mib > 0))
        {
            if let Some(holder) = holders.iter().find(|holder| holder.id == admission.id) {
                if first_end.as_ref().is_none_or(|first: &&crate::HolderInfo| {
                    holder.cap_secs.saturating_sub(holder.elapsed_secs)
                        < first.cap_secs.saturating_sub(first.elapsed_secs)
                }) {
                    first_end = Some(holder);
                }
            } else {
                complete = false;
            }
        }
        let first_end = first_end
            .filter(|_| complete)
            .map(|holder| crate::FirstEnd {
                cap_secs: holder.cap_secs,
                elapsed_secs: holder.elapsed_secs,
                in_secs: Some(holder.cap_secs.saturating_sub(holder.elapsed_secs)),
            });
        let shared_reason = self
            .cpu_reservation_reason(job, &resolved, &order)
            .map(LoadWait::Plain)
            .or_else(|| self.shared_pool_wait(job, &resolved));
        let separate_load_blocker = shared_reason.is_none();
        let load_reason = shared_reason.or_else(|| self.load_wait(job, &resolved, &order));
        Some(crate::WaitingNumbers {
            needs_cpus: cpu_only.cpus,
            cpu_side: job.side,
            free_tla: self.idle(Side::Tla).len(),
            total_tla: self.config.home(Side::Tla).len(),
            free_general,
            total_general: general.len(),
            lent_tla: self
                .running
                .iter()
                .flat_map(|a| &a.borrowed)
                .filter(|cpu| self.config.home(Side::Tla).contains(cpu))
                .count(),
            lending_cap: self.config.borrow_tla_max_cpus as usize,
            lent_holders: self
                .running
                .iter()
                .filter(|a| {
                    a.borrowed
                        .iter()
                        .any(|cpu| self.config.home(Side::Tla).contains(cpu))
                })
                .count(),
            needs_memory_mib: pool_memory.as_ref().map_or(quota, |m| m.needs),
            free_memory_mib: pool_memory
                .as_ref()
                .map_or(free_memory, |m| usable.saturating_sub(m.held)),
            total_memory_mib: usable,
            counted_memory: pool_memory.as_ref().map(|m| crate::WaitingCountedMemory {
                declared_mib: quota,
                margin_mib: m.margin,
            }),
            cpu_holders,
            memory_holders: self.running.iter().filter(|a| a.memory_mib > 0).count()
                + self
                    .frozen
                    .iter()
                    .filter(|a| a.admission.memory_mib > 0)
                    .count(),
            first_end,
            position: position + 1,
            total_waiting: order.len(),
            higher_priority: order
                .iter()
                .take(position)
                .filter(|other| other.priority > job.priority)
                .count(),
            hold: self.queue_hold().cloned(),
            estimate: None,
            counted_cpus: self.waiting_counted_cpus(job, &cpu_only),
            brake_reason: separate_load_blocker
                .then(|| self.brake_reason(job, &resolved, &order))
                .flatten(),
            pool_declared_cpus: show_overbooking.then(|| self.pool_used()),
            pool_overbooked_cpus: show_overbooking.then(|| self.pool_overbooked_cpus()),
            settle_secs: separate_load_blocker
                .then(|| self.settling_wait(job, &resolved, &order))
                .flatten(),
            load_reason_has_room: matches!(load_reason, Some(LoadWait::Room(_))),
            load_reason: load_reason.map(LoadWait::into_text),
            pool_state: self.waiting_pool_state(job),
            waits_for_cpus: cpu_wait,
            waits_for_memory: memory_wait,
            pool_alternative_mib: self.pool_alternative(job, &resolved),
        })
    }

    /// Compute waiting numbers and their first-position estimate using the same ledger snapshot.
    #[must_use]
    pub fn waiting_numbers_with_estimate(
        &self,
        id: &JobId,
        holders: &[crate::HolderInfo],
        timings: &[crate::EstimateTiming],
    ) -> Option<crate::WaitingNumbers> {
        let mut numbers = self.waiting_numbers(id, holders)?;
        numbers.estimate = self
            .expected_start(id, timings)
            .map(|result| crate::WaitingEstimate {
                result,
                interchangeable_cpus: true,
                ignores_lending: true,
                ignores_shares: true,
                first_position_only: true,
            });
        Some(numbers)
    }

    /// Estimate the first-position resource release for a waiting job using caller-supplied
    /// holder history. The estimate treats home CPUs as interchangeable and ignores lending.
    /// Shared CPU pools have no release-time estimate; held jobs and queues have none either.
    #[must_use]
    pub fn expected_start(
        &self,
        id: &JobId,
        timings: &[crate::EstimateTiming],
    ) -> Option<crate::StartEstimate> {
        let job = self.waiting.iter().find(|job| &job.id == id)?;
        if self.queue_hold().is_some() {
            return Some(crate::StartEstimate::Unavailable {
                reason: "queue held".into(),
            });
        }
        if job.held {
            return Some(crate::StartEstimate::Unavailable {
                reason: "job held".into(),
            });
        }
        if self.disk_short().is_some() {
            return Some(crate::StartEstimate::Unavailable {
                reason: "disk space".into(),
            });
        }
        if job.side == Side::General {
            return Some(crate::StartEstimate::Unavailable {
                reason: "expected start unavailable for shared CPU pools".into(),
            });
        }
        let demand = job.demand.resolve(&self.config);
        let home = self.config.home(job.side);
        let holders: Vec<_> = self
            .running
            .iter()
            .map(|admission| {
                let timing = timings.iter().find(|timing| timing.id == admission.id);
                let typical_secs = timing.and_then(|timing| {
                    crate::typical_wait_holder_duration(&timing.durations_secs, timing.cap_secs)
                        .ok()
                });
                crate::EstimateHolder {
                    name: timing.map_or_else(String::new, |timing| timing.name.clone()),
                    cpus: u32::try_from(
                        admission
                            .cpus
                            .iter()
                            .filter(|cpu| home.contains(cpu))
                            .count(),
                    )
                    .unwrap_or(u32::MAX),
                    memory_mib: admission.memory_mib,
                    elapsed_secs: timing.map_or(0, |timing| timing.elapsed_secs),
                    timing_available: timing.is_some(),
                    typical_secs,
                    samples: timing.map_or(0, |timing| timing.durations_secs.len()),
                }
            })
            .collect();
        Some(crate::estimate_start(&crate::EstimateInput {
            needs_cpus: demand.cpus,
            needs_memory_mib: demand.exclusive_memory_mib,
            free_cpus: u32::try_from(self.idle(job.side).len()).unwrap_or(u32::MAX),
            free_memory_mib: self.free_memory_mib(),
            holders: &holders,
        }))
    }

    /// The current obstacle to admitting a waiting job. This uses the same memory, pinning,
    /// lending and skip-ahead rules as admission. Frozen jobs can report a pending thaw reclaim.
    pub fn waiting_reason(&self, id: &JobId) -> Option<String> {
        if self.is_frozen(id) {
            return self.reclaim_notes.get(id).cloned();
        }
        if let Some(reason) = self.memory_hold_reason(id) {
            return Some(reason);
        }
        let reason = self.obstacle(id)?;
        let reason = if self.brake_holding && reason.starts_with("pool load ") {
            reason
        } else {
            self.reclaim_notes.get(id).cloned().unwrap_or(reason)
        };
        let job = self.waiting.iter().find(|job| &job.id == id)?;
        Some(match self.waiting_pool_state(job) {
            Some(state) => format!("{reason}; {state}"),
            None => reason,
        })
    }

    /// Maximum engine log memory held by running and frozen jobs, in MiB.
    pub fn held_log_reserve_mib(&self) -> u64 {
        self.running
            .iter()
            .chain(self.frozen())
            .fold(0, |sum, admission| {
                let charge = admission.log_reserve_mib;
                sum.saturating_add(if charge == u64::MAX {
                    self.config.reserve_memory_mib()
                } else {
                    charge
                })
            })
    }

    pub(super) fn log_reserve_fits(&self, job: &Waiting) -> bool {
        job.log_reserve_mib
            <= self
                .config
                .reserve_memory_mib()
                .saturating_sub(self.held_log_reserve_mib())
    }

    pub(super) fn log_reserve_can_fit(&self, job: &Waiting) -> bool {
        job.log_reserve_mib <= self.config.reserve_memory_mib()
    }

    /// Engine log memory blocker for a waiting job, before ordinary resource numbers.
    pub fn log_reserve_wait(&self, id: &JobId) -> Option<String> {
        let job = self.waiting.iter().find(|job| &job.id == id && !job.held)?;
        if self.queue_hold().is_some() {
            return None;
        }
        self.log_reserve_reason(job)
    }

    fn storage_wait(&self, job: &Waiting) -> Option<String> {
        self.disk_short()
            .map(|_| "disk space".into())
            .or_else(|| self.log_reserve_reason(job))
    }

    fn log_reserve_reason(&self, job: &Waiting) -> Option<String> {
        if job.log_reserve_mib == u64::MAX {
            return Some("memory (logs reserve unknown; saved Compose graph unavailable)".into());
        }
        (!self.log_reserve_fits(job)).then(|| {
            format!(
                "memory (logs {} MiB of the reserve needed, {} MiB already held of {} MiB)",
                job.log_reserve_mib,
                self.held_log_reserve_mib(),
                self.config.reserve_memory_mib()
            )
        })
    }

    fn obstacle(&self, id: &JobId) -> Option<String> {
        let order = self.order();
        let job = order.iter().find(|job| &job.id == id)?;
        if self.queue_hold().is_some() {
            return Some("queue held".into());
        }
        if job.held {
            return Some("job held".into());
        }
        if let Some(reason) = self.storage_wait(job) {
            return Some(reason);
        }
        let resolved = job.demand.resolve(&self.config);
        if let Some(reason) = self.cpu_reservation_reason(job, &resolved, &order) {
            return Some(reason);
        }
        if let Some(reason) = self.shared_pool_wait(job, &resolved) {
            return Some(reason.into_text());
        }
        if let Some(reason) = self.brake_reason(job, &resolved, &order) {
            return Some(reason);
        }
        if let Some(seconds) = self.settling_wait(job, &resolved, &order) {
            return Some(format!("settling ({seconds} s)"));
        }
        if let Some(reason) = self.load_wait(job, &resolved, &order) {
            return Some(reason.into_text());
        }
        if let Some(reason) = self.memory_wait_reason(job, &resolved) {
            return Some(reason);
        }
        if self.pin_with_brake(job, &resolved, false).is_none() {
            if job.side == Side::Tla {
                let borrowers: Vec<_> = self
                    .running
                    .iter()
                    .filter_map(|running| {
                        let count = running
                            .borrowed
                            .iter()
                            .filter(|cpu| self.config.home(Side::Tla).contains(cpu))
                            .count();
                        (count > 0).then_some((&running.id, count))
                    })
                    .collect();
                let idle = self.idle(Side::Tla).len();
                if !borrowers.is_empty()
                    && idle < resolved.cpus as usize
                    && idle + borrowers.iter().map(|(_, count)| count).sum::<usize>()
                        >= resolved.cpus as usize
                {
                    let ids = borrowers
                        .iter()
                        .map(|(id, _)| id.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let label = if borrowers.len() == 1 {
                        "a container job"
                    } else {
                        "container jobs"
                    };
                    return Some(format!("TLA CPUs, held by {label} ({ids})"));
                }
            }
            return Some(if job.side == Side::General {
                self.pool_wait_reason(self.config.home(Side::General).len())
            } else {
                "CPUs".into()
            });
        }
        Some(self.admission_wait_reason(job, &resolved, &order).into())
    }

    /// Why `job` has too little memory now, if it has: by counted use for a job joining the tests
    /// pool under `admit_by_history.memory`, else by quotas.
    pub(super) fn memory_wait_reason(&self, job: &Waiting, resolved: &Resolved) -> Option<String> {
        if let Some(error) = self
            .tmpfs_cap_blocker(job, resolved, AdmissionLimit::with_brake(self.any_brake()))
            .or_else(|| self.check_tmpfs_cap(job, resolved).err())
        {
            return Some(error.to_string());
        }
        if let Some(pool) = self.pool_alternative(job, resolved) {
            return Some(crate::waiting_numbers::pool_or_exclusive(
                pool,
                resolved.exclusive_memory_mib,
                self.free_memory_mib(),
            ));
        }
        let split = resolved.memory_split();
        let room = |mib| {
            if split.is_some() {
                format!("{mib} MiB")
            } else {
                format!("{} GiB", gib(mib))
            }
        };
        let need = |mib| split.map_or_else(|| room(mib), |memory| memory.to_string());
        let usable = self.config.usable_memory_mib();
        let limit = split.map_or_else(String::new, |_| format!(" of {usable} MiB"));
        let (quota, pool_memory) =
            self.waiting_memory(job, resolved, self.waiting_uses_pool(job, resolved));
        if let Some(memory) = pool_memory {
            return (!memory.fits(usable)).then(|| {
                format!(
                    "memory ({} counted plus {} overrun margin, {} free{limit})",
                    need(memory.needs),
                    room(memory.margin),
                    room(usable.saturating_sub(memory.held))
                )
            });
        }
        let free = self.free_memory_mib();
        (quota > free).then(|| {
            format!(
                "memory ({} needed, {} free{limit})",
                need(quota),
                room(free)
            )
        })
    }
}

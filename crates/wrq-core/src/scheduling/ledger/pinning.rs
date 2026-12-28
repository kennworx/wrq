//! Ordered CPU selection for tests, lent, and exclusive admissions.
//! Applies skip-ahead, caps, and core kind policy to candidate grants.

use super::{
    pick_dedicated, Admission, AdmissionLimit, CpuId, Ledger, PinResult, Resolved, Side,
    SmallestBlocked, TestsShare, Waiting,
};

impl Ledger {
    pub(super) fn admission_wait_reason(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
    ) -> &'static str {
        if self.fits_in_order(
            job,
            resolved,
            order,
            AdmissionLimit::with_brake(self.any_brake()),
        ) {
            "admission"
        } else {
            "earlier queued job"
        }
    }

    pub(super) fn fits_in_order(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
        limit: AdmissionLimit,
    ) -> bool {
        self.pin_ordered(job, resolved, order, limit).is_some()
    }

    pub(super) fn pin_ordered(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
        limit: AdmissionLimit,
    ) -> Option<PinResult> {
        let mut blocked = SmallestBlocked::default();
        for earlier in order.iter().take_while(|earlier| earlier.id != job.id) {
            let demand = earlier.demand.resolve(&self.config);
            if earlier.side == job.side
                && demand.cpus <= resolved.cpus
                && !earlier.held
                && self.log_reserve_can_fit(earlier)
                && self
                    .pin_in_order(earlier, &demand, &blocked, limit)
                    .is_none()
            {
                blocked.record(earlier, demand.cpus, &self.config);
            }
        }
        self.pin_in_order(job, resolved, &blocked, limit)
    }

    pub(super) fn pin_in_order(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        blocked: &SmallestBlocked,
        limit: AdmissionLimit,
    ) -> Option<PinResult> {
        if !self.log_reserve_fits(job) {
            return None;
        }
        if blocked.allows_home(job, resolved.cpus) {
            return self.pin_with_limit(job, resolved, limit);
        }
        // A blocked job that cannot join the lent pool (e.g. CI with lend_ci_as_pool off)
        // must not keep a lent-eligible container off an idle lent pool.
        if job.side == Side::General
            && self.config.lend_tla_as_pool
            && (!job.ci || self.config.lend_ci_as_pool)
            && blocked.allows_lent(job, resolved.cpus)
        {
            if let Some(pin) = self.pin_with_limit(job, resolved, limit) {
                if pin.admission.tests_pool.as_ref().is_some_and(|s| s.lent) {
                    return Some(pin);
                }
            }
        }
        None
    }

    fn host_declared_fits(&self, cpus: u32) -> bool {
        let held: usize = self
            .running
            .iter()
            .map(|a| {
                a.cpu_rounded_from
                    .map_or_else(|| a.cpu_count(), |n| n as usize)
            })
            .sum();
        held + cpus as usize
            <= self.config.home(Side::General).len() + self.config.home(Side::Tla).len()
    }

    pub(super) fn pool_braked(&self, lent: bool) -> bool {
        if lent {
            self.lent_brake_holding
        } else {
            self.brake_holding
        }
    }

    pub(super) fn excludes_from_lent(&self, job: &Waiting) -> bool {
        job.ci && !self.config.lend_ci_as_pool
    }

    fn pin_lent_pool(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        limit: AdmissionLimit,
    ) -> Option<PinResult> {
        if !self.config.lend_tla_as_pool
            || self.excludes_from_lent(job)
            || self
                .waiting
                .iter()
                .any(|w| w.side == Side::Tla && !w.held && (!job.critical || w.critical))
            || !self.pool_memory_fits(job, resolved)
        {
            return None;
        }
        let ids = self.idle(Side::Tla);
        if !self.lent_kind_fits(job, &ids)
            || !self.shared_cpu_fits(&job.id, resolved.cpus, &ids, true, limit)
        {
            return None;
        }
        Some(PinResult {
            rounding_notice: None,
            admission: Admission {
                id: job.id.clone(),
                cpu_rounded_from: None,
                cpus: Vec::new(),
                borrowed: Vec::new(),
                memory_mib: resolved.memory_mib,
                tmpfs_mib: resolved.tmpfs_mib,
                log_reserve_mib: job.log_reserve_mib,
                tools_max_bytes: self.config.tools.max_size_bytes,
                tests_pool: Some(TestsShare {
                    ids,
                    cpus: resolved.cpus,
                    lent: true,
                }),
            },
        })
    }

    pub(super) fn lent_kind_fits(&self, job: &Waiting, ids: &[CpuId]) -> bool {
        let policy = Self::cpu_policy(&self.config, job.name.as_deref()).kind_policy();
        ids.iter()
            .all(|&id| Self::lent_cpu_fits(policy, self.topology.as_ref(), id))
    }

    pub(super) fn lent_cpu_fits(
        policy: crate::KindPolicy,
        topology: Option<&crate::CpuTopology>,
        id: CpuId,
    ) -> bool {
        match (policy, topology) {
            (crate::KindPolicy::Require(kind), Some(topology))
                if topology.source != crate::CpuTopologySource::Unknown =>
            {
                topology
                    .cpus
                    .iter()
                    .any(|cpu| cpu.id == id && cpu.kind == kind)
            }
            _ => true,
        }
    }

    /// Where `job` would run now: its CPUs and memory must be free, its home CPUs first and then,
    /// where it may, the other side's idle CPUs.
    pub(super) fn pin(&self, job: &Waiting, resolved: &Resolved) -> Option<PinResult> {
        self.pin_with_brake(job, resolved, self.any_brake())
    }

    pub(super) fn pin_with_brake(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        brake: bool,
    ) -> Option<PinResult> {
        self.pin_with_limit(job, resolved, AdmissionLimit::with_brake(brake))
    }

    pub(super) fn pin_with_limit(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        limit: AdmissionLimit,
    ) -> Option<PinResult> {
        self.pin_with_limited_pools(job, resolved, limit, None)
    }

    pub(super) fn pin_with_limited_pools(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        limit: AdmissionLimit,
        excluded_lent: Option<bool>,
    ) -> Option<PinResult> {
        let brake = limit == AdmissionLimit::Brake && self.brake_holding;
        if job.side == Side::General && excluded_lent != Some(false) {
            let pool = self.config.home(Side::General);
            if excluded_lent != Some(true) {
                if let Some(lent) = self.lent_before_tests_overbooking(job, resolved, pool, limit) {
                    return Some(lent);
                }
            }
            if self.pool_memory_fits(job, resolved)
                && self.shared_cpu_fits(&job.id, resolved.cpus, pool, false, limit)
            {
                return Some(PinResult {
                    rounding_notice: None,
                    admission: Admission {
                        id: job.id.clone(),
                        cpu_rounded_from: None,
                        cpus: Vec::new(),
                        borrowed: Vec::new(),
                        memory_mib: resolved.memory_mib,
                        tmpfs_mib: resolved.tmpfs_mib,
                        log_reserve_mib: job.log_reserve_mib,
                        tools_max_bytes: self.config.tools.max_size_bytes,
                        tests_pool: Some(TestsShare {
                            ids: pool.to_vec(),
                            cpus: resolved.cpus,
                            lent: false,
                        }),
                    },
                });
            }
        }
        if job.side == Side::General && self.config.lend_tla_as_pool {
            return (excluded_lent != Some(true))
                .then(|| self.pin_lent_pool(job, resolved, limit))?;
        }
        if resolved.exclusive_memory_mib > self.free_memory_mib()
            || self.exceeded_tmpfs_cap(resolved, false).is_some()
            || (brake && !self.host_declared_fits(resolved.cpus))
        {
            return None;
        }
        self.pin_exclusive(job, resolved)
    }

    fn lent_before_tests_overbooking(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        tests_ids: &[CpuId],
        limit: AdmissionLimit,
    ) -> Option<PinResult> {
        if !self.load_overbooking() || self.pool_declaration_fits(resolved.cpus, tests_ids, false) {
            return None;
        }
        let lent = self.pin_lent_pool(job, resolved, limit)?;
        let share = lent.admission.tests_pool.as_ref()?;
        self.pool_declaration_fits(resolved.cpus, &share.ids, true)
            .then_some(lent)
    }

    fn pin_exclusive(&self, job: &Waiting, resolved: &Resolved) -> Option<PinResult> {
        let need = resolved.cpus as usize;
        let (cpus, borrowed) = if job.side == Side::Tla {
            let mut idle = self.idle(Side::Tla);
            idle.retain(|cpu| !self.lent_overlaps(&[*cpu]));
            if idle.len() < need {
                return None;
            }
            (pick_dedicated(&idle, need), Vec::new())
        } else {
            if !resolved.may_borrow || self.waiting.iter().any(|waiting| waiting.side == Side::Tla)
            {
                return None;
            }
            if let Some(loan) = self.topology_loan(job, resolved) {
                let pick = loan.ok()?;
                let notice = pick.rounding_notice();
                return Some(self.exclusive_pin(job, resolved, pick.ids.clone(), pick.ids, notice));
            }
            let mut idle = self.idle(Side::Tla);
            idle.retain(|cpu| !self.lent_overlaps(&[*cpu]));
            if idle.len() < need
                || self.borrowed_tla_cpus() + need > self.config.borrow_tla_max_cpus as usize
            {
                return None;
            }
            let cpus = pick_dedicated(&idle, need);
            (cpus.clone(), cpus)
        };
        Some(self.exclusive_pin(job, resolved, cpus, borrowed, None))
    }

    fn exclusive_pin(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        cpus: Vec<CpuId>,
        borrowed: Vec<CpuId>,
        rounding_notice: Option<String>,
    ) -> PinResult {
        PinResult {
            rounding_notice,
            admission: Admission {
                id: job.id.clone(),
                cpu_rounded_from: None,
                cpus,
                borrowed,
                memory_mib: resolved.exclusive_memory_mib,
                tmpfs_mib: resolved.tmpfs_mib,
                log_reserve_mib: job.log_reserve_mib,
                tools_max_bytes: self.config.tools.max_size_bytes,
                tests_pool: None,
            },
        }
    }
}

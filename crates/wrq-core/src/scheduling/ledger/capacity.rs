//! Host capacity checks and exclusive CPU availability.
//! Validates declarations, memory caps, and topology-aware TLA loans.

use super::{
    demand_of, AdmissionLimit, CpuId, Demand, HostConfig, JobRequest, Ledger, QueuePolicy,
    Resolved, Side, SubmitError, Waiting,
};
use std::collections::BTreeSet;

impl QueuePolicy<'_> {
    pub(super) fn entry(
        self,
        request: JobRequest,
        demand: Demand,
        first: bool,
        seq: u64,
    ) -> Waiting {
        Waiting {
            first,
            critical: false,
            side: request.kind.side(),
            priority: request
                .priority
                .unwrap_or_else(|| request.kind.default_priority()),
            seq,
            id: request.id,
            name: self.name.map(str::to_owned),
            demand,
            held: false,
            ci: self.ci,
            log_reserve_mib: self.log_reserve_mib,
        }
    }
}

impl Ledger {
    /// Upper bounds for a shared or exclusive grant on an otherwise empty host.
    pub(super) fn cpu_limits(&self, side: Side, may_borrow: bool, no_lend: bool) -> (usize, usize) {
        let home = self.config.home(side).len();
        if side == Side::General {
            if self.config.lend_tla_as_pool {
                let lent = self.config.home(Side::Tla).len();
                return (if no_lend { home } else { home.max(lent) }, 0);
            }
            let borrowed = if may_borrow {
                self.config.borrow_tla_max_cpus as usize
            } else {
                0
            };
            (home, borrowed)
        } else {
            (0, home)
        }
    }

    pub(crate) fn empty_for_capacity(&self) -> Self {
        let mut empty = Self::new(self.config.clone());
        empty.topology.clone_from(&self.topology);
        empty
    }

    /// Check the empty host without copying the queue entry on ordinary probes.
    pub(crate) fn check_capacity(
        &self,
        request: &JobRequest,
        policy: QueuePolicy<'_>,
    ) -> Result<(), SubmitError> {
        self.checked_demand(request, policy).map(drop)
    }

    /// Refuse a job the host could not run even when empty.
    pub(super) fn checked_demand(
        &self,
        request: &JobRequest,
        policy: QueuePolicy<'_>,
    ) -> Result<Demand, SubmitError> {
        let demand = demand_of(request, policy.tmpfs_mib)?;
        let resolved = demand.resolve(&self.config);
        // Only a route-dependent cap needs to simulate pinning a waiting entry.
        let probe = || policy.entry(request.clone(), demand.clone(), false, self.next_seq);
        if self.exceeds_any_tmpfs_cap(&resolved) {
            self.check_tmpfs_cap(&probe(), &resolved)?;
        }
        let (shared, exclusive) = self.cpu_limits(
            request.kind.side(),
            resolved.may_borrow,
            self.excludes_from_lent(policy.ci),
        );
        let cpus = shared.max(exclusive);
        let need = resolved.cpus as usize;
        let memory = match (need <= shared, need <= exclusive) {
            (true, true) => resolved.memory_mib.min(resolved.exclusive_memory_mib),
            (true, false) => resolved.memory_mib,
            _ => resolved.exclusive_memory_mib,
        };
        let usable = self.config.usable_memory_mib();
        let larger = resolved.memory_mib.max(resolved.exclusive_memory_mib);
        // If fitting depends on the grant, verify that grant with the actual CPU rules,
        // not just the logical CPU bounds (whole cores, kind policy, and lent-pool eligibility).
        let memory = if memory <= usable
            && larger > usable
            && self.empty_for_capacity().pin(&probe(), &resolved).is_none()
        {
            larger
        } else {
            memory
        };
        let limits = [
            ("cpus", "CPUs", u64::from(resolved.cpus), cpus as u64),
            ("memory", "MiB", memory, usable),
            (
                "logs reserve",
                "MiB for logs reserve",
                policy.log_reserve_mib,
                self.config.reserve_memory_mib(),
            ),
        ];
        match limits
            .into_iter()
            .find(|(_, _, asked, available)| asked > available)
        {
            Some((field, unit, asked, available)) => {
                if let ("memory", Some(memory)) = (field, resolved.memory_split()) {
                    return Err(SubmitError::TmpfsCap {
                        id: request.id.clone(),
                        memory,
                        cap_name: "host memory",
                        cap_mib: available,
                    });
                }
                Err(SubmitError::NeverFits {
                    id: request.id.clone(),
                    field,
                    unit,
                    asked,
                    available,
                })
            }
            None => Ok(demand),
        }
    }

    /// If no cap permits a grant, name the cap on the CPU route the job would otherwise use.
    pub(super) fn check_tmpfs_cap(
        &self,
        job: &Waiting,
        resolved: &Resolved,
    ) -> Result<(), SubmitError> {
        if !self.exceeds_any_tmpfs_cap(resolved) {
            return Ok(());
        }
        // Capacity on an empty host does not depend on a live load sample.
        self.empty_for_capacity()
            .tmpfs_cap_blocker(job, resolved, AdmissionLimit::IgnoreLoad)
            .map_or(Ok(()), Err)
    }

    fn exceeds_any_tmpfs_cap(&self, resolved: &Resolved) -> bool {
        self.exceeded_tmpfs_cap(resolved, true).is_some()
            || self.exceeded_tmpfs_cap(resolved, false).is_some()
    }

    // Isolate the cap from host memory pressure. Report it only if CPUs could be granted
    // without the cap and no currently available CPU route respects its cap.
    pub(super) fn tmpfs_cap_blocker(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        limit: AdmissionLimit,
    ) -> Option<SubmitError> {
        if !self.exceeds_any_tmpfs_cap(resolved)
            || self
                .pin_with_limit(job, &resolved.without_host_memory(), limit)
                .is_some()
        {
            return None;
        }
        let cpu_only = self.pin_with_limit(job, &resolved.without_memory(), limit)?;
        let shared = cpu_only.admission.tests_pool.is_some();
        Some(SubmitError::TmpfsCap {
            id: job.id.clone(),
            memory: resolved.memory_split()?,
            cap_name: if shared { "pool" } else { "exclusive" },
            cap_mib: self.exceeded_tmpfs_cap(resolved, shared)?,
        })
    }

    pub(super) fn exceeded_tmpfs_cap(&self, resolved: &Resolved, shared: bool) -> Option<u64> {
        let cap = if shared {
            self.config.container_memory_cap_mib()
        } else {
            self.config.exclusive_container_memory_cap_mib()
        };
        cap.filter(|&cap| resolved.tmpfs_mib != 0 && resolved.declared_memory_mib > cap)
    }

    /// The CPU ids held by running jobs.
    pub(super) fn busy(&self) -> BTreeSet<CpuId> {
        self.running
            .iter()
            .flat_map(|job| job.cpus.iter().copied())
            .collect()
    }

    /// The ids of `home` that no running job holds.
    /// Lengths of contiguous free CPU ID runs on `side`, sorted ascending.
    #[must_use]
    pub fn free_runs(&self, side: Side) -> Vec<usize> {
        let mut ids = self.idle(side);
        ids.sort_unstable();
        let mut runs = Vec::new();
        let mut run = 0usize;
        let mut prev: Option<CpuId> = None;
        for id in ids {
            if prev.is_some_and(|p| id == p.saturating_add(1)) {
                run += 1;
            } else {
                if run > 0 {
                    runs.push(run);
                }
                run = 1;
            }
            prev = Some(id);
        }
        if run > 0 {
            runs.push(run);
        }
        runs.sort_unstable();
        runs
    }

    /// General-side CPU pressure in thousandths, using counted/measured use when available.
    #[must_use]
    pub fn general_cpu_pressure(&self) -> u64 {
        let general = self.config.home(Side::General);
        let cap_millis = (general.len() as u64).saturating_mul(1000);
        if cap_millis == 0 {
            return 1000;
        }
        let used_millis: u64 = self
            .running
            .iter()
            .filter(|admission| {
                admission.tests_pool.as_ref().is_some_and(|s| !s.lent)
                    || admission.cpus.iter().any(|cpu| general.contains(cpu))
            })
            .map(|admission| {
                if let Some(share) = admission.tests_pool.as_ref() {
                    if self.config.admit_by_history.cpu {
                        self.counted_cpu_for(&admission.id, share.cpus)
                    } else {
                        u64::from(share.cpus).saturating_mul(1000)
                    }
                } else {
                    (admission.cpus.len() as u64).saturating_mul(1000)
                }
            })
            .sum();
        used_millis
            .saturating_mul(1000)
            .checked_div(cap_millis)
            .unwrap_or(1000)
    }

    /// TLA-side CPU pressure in thousandths.
    #[must_use]
    pub fn tla_cpu_pressure(&self) -> u64 {
        let tla = self.config.home(Side::Tla);
        if tla.is_empty() {
            return 1000;
        }
        let idle = self.idle(Side::Tla).len();
        let used = tla.len().saturating_sub(idle);
        (used as u64)
            .saturating_mul(1000)
            .checked_div(tla.len() as u64)
            .unwrap_or(1000)
    }

    pub(super) fn idle(&self, side: Side) -> Vec<CpuId> {
        let mut busy = self.busy();
        if side == Side::Tla
            && (self.config.lend_tla_as_pool || self.pool_members(true).next().is_some())
        {
            busy.extend(
                self.frozen
                    .iter()
                    .filter(|job| !job.pause_confirmed)
                    .flat_map(|job| &job.admission.cpus),
            );
        }
        self.config
            .home(side)
            .iter()
            .copied()
            .filter(|cpu| !busy.contains(cpu))
            .collect()
    }

    pub(super) fn cpu_policy(config: &HostConfig, name: Option<&str>) -> crate::CpuPolicy {
        name.and_then(|name| config.cpu_jobs.get(name))
            .copied()
            .unwrap_or(config.cpu_policy)
    }

    pub(super) fn borrowed_tla_cpus(&self) -> usize {
        self.running
            .iter()
            .flat_map(|admission| &admission.borrowed)
            .filter(|cpu| self.config.home(Side::Tla).contains(cpu))
            .count()
    }

    /// Topology-aware exclusive loans take only complete performance cores within the cap.
    pub(super) fn topology_loan(
        &self,
        job: &Waiting,
        resolved: &Resolved,
    ) -> Option<Result<crate::CpuPick, crate::WaitReason>> {
        let topology = self
            .topology
            .as_ref()
            .filter(|topology| topology.source != crate::CpuTopologySource::Unknown)?;
        let other: BTreeSet<_> = self
            .idle(Side::Tla)
            .into_iter()
            .filter(|cpu| !self.lent_overlaps(&[*cpu]))
            .collect();
        let mut left =
            (self.config.borrow_tla_max_cpus as usize).saturating_sub(self.borrowed_tla_cpus());
        let mut cores: Vec<_> = topology
            .cpus
            .iter()
            .filter(|cpu| {
                cpu.kind == crate::CpuKind::Performance
                    && other.contains(&cpu.id)
                    && cpu.siblings.iter().all(|id| other.contains(id))
            })
            .map(|cpu| {
                let mut siblings = cpu.siblings.clone();
                siblings.sort_unstable();
                (cpu.core_id, siblings)
            })
            .collect();
        cores.sort_unstable();
        cores.dedup();
        let mut lendable = BTreeSet::new();
        for (_, siblings) in cores {
            if siblings.len() <= left {
                left -= siblings.len();
                lendable.extend(siblings);
            }
        }
        Some(crate::pick_cpus(
            topology,
            &lendable,
            resolved.cpus,
            Self::cpu_policy(&self.config, job.name.as_deref()).kind_policy(),
            false, // Loans only contain complete performance cores.
        ))
    }
}

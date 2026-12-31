//! Shared-pool counted CPU, profile, and memory capacity.
//! Combines pool membership and measured demand while preserving hard quotas.

use super::{
    pool_size, Admission, AdmissionLimit, CpuId, JobId, Ledger, PoolMemory, Resolved, Side,
    TestsShare, Waiting,
};
use crate::cpu_profile::{profile_fits_timed, TimedProfileDemand};
use std::time::Duration;

impl Ledger {
    pub(super) fn profile_demand<'a>(
        &'a self,
        id: &JobId,
        declared: u32,
    ) -> TimedProfileDemand<'a> {
        let observation = self.cpu_profiles.get(id);
        let declared = u64::from(declared) * 1000;
        TimedProfileDemand {
            profile: observation.and_then(|o| o.profile.as_deref()),
            declared,
            elapsed: observation.map_or(Duration::ZERO, |o| o.elapsed),
            live: observation.map_or(0, |o| o.live.min(declared)),
        }
    }

    pub(super) fn pool_memory_fits(&self, job: &Waiting, resolved: &Resolved) -> bool {
        self.exceeded_tmpfs_cap(resolved, true).is_none()
            && self.pool_memory(job, resolved).map_or_else(
                || resolved.memory_mib <= self.free_memory_mib(),
                |m| m.fits(self.config.usable_memory_mib()),
            )
    }

    pub(super) fn share_without(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
        limit: AdmissionLimit,
    ) -> Option<TestsShare> {
        if !self.load_overbooking()
            || job.held
            || self.queue_hold().is_some()
            || self.disk_short().is_some()
            || self.fits_in_order(job, resolved, order, AdmissionLimit::Normal)
        {
            return None;
        }
        self.pin_ordered(job, resolved, order, limit)?
            .admission
            .tests_pool
    }

    pub(super) fn shared_cpu_fits(
        &self,
        id: &JobId,
        cpus: u32,
        ids: &[CpuId],
        lent: bool,
        limit: AdmissionLimit,
    ) -> bool {
        !ids.is_empty()
            && (limit != AdmissionLimit::Brake || !self.pool_braked(lent))
            && if self.load_overbooking() {
                self.load_cpu_fits(cpus, ids, lent, limit)
            } else {
                self.pool_cpu_fits(id, cpus, lent, u64::from(pool_size(ids)) * 1000)
            }
    }

    pub(super) fn load_cpu_fits(
        &self,
        cpus: u32,
        ids: &[CpuId],
        lent: bool,
        limit: AdmissionLimit,
    ) -> bool {
        let size = pool_size(ids);
        if self.pool_overload_hold(lent).is_some() || cpus > size {
            return false;
        }
        if limit == AdmissionLimit::IgnoreLoad {
            return true;
        }
        let Some(load) = self.admission_load(lent) else {
            return self.running.is_empty() && self.pool_declaration_fits(cpus, ids, lent);
        };
        if self.pool_declaration_fits(cpus, ids, lent) {
            return true;
        }
        let high = load.avg10.max(load.avg60);
        if high >= f64::from(self.config.admit_by_load.target_load_pct) {
            return false;
        }
        let actual_busy = high * f64::from(size) / 100.0;
        let ramp = self.warmup_ramp_cpus(lent, actual_busy);
        actual_busy + ramp + f64::from(cpus) <= f64::from(size)
            && (limit == AdmissionLimit::IgnoreSettling || !self.pool_settling(lent))
    }

    pub(super) fn pool_declaration_fits(&self, cpus: u32, ids: &[CpuId], lent: bool) -> bool {
        self.pool_used_by(lent).saturating_add(cpus) <= pool_size(ids)
    }

    pub(super) fn pool_cpu_fits(&self, id: &JobId, declared: u32, lent: bool, size: u64) -> bool {
        if self.pool_overload_hold(lent).is_some() {
            return false;
        }
        let members: Vec<_> = self
            .running
            .iter()
            .filter_map(|admission| {
                let share = admission
                    .tests_pool
                    .as_ref()
                    .filter(|share| share.lent == lent)?;
                Some((admission, share))
            })
            .collect();
        if self.config.admit_by_history.cpu_profile {
            let running: Vec<_> = members
                .iter()
                .map(|(a, s)| self.profile_demand(&a.id, s.cpus))
                .collect();
            profile_fits_timed(
                &running.iter().copied(),
                self.profile_demand(id, declared),
                self.config.admit_by_history.cpu_profile_horizon,
                size,
            )
        } else {
            members
                .iter()
                .fold(self.counted_cpu_for(id, declared), |sum, (a, s)| {
                    sum.saturating_add(self.counted_cpu_for(&a.id, s.cpus))
                })
                <= size
        }
    }

    pub(super) fn counted_cpu_for(&self, id: &JobId, declared: u32) -> u64 {
        let declared = u64::from(declared) * 1000;
        if self.config.admit_by_history.cpu {
            self.counted_cpu
                .get(id)
                .map_or(declared, |&counted| counted.min(declared))
        } else {
            declared
        }
    }

    /// Report admitted or counted CPUs in the pool the job is waiting for.
    pub(super) fn pool_wait_reason(&self, size: usize) -> String {
        if self.config.admit_by_history.cpu {
            format!(
                "the tests pool ({} of {size} CPUs counted)",
                crate::waiting_numbers::tenths(self.pool_counted_cpu(), true)
            )
        } else {
            format!(
                "the tests pool ({} of {size} CPUs admitted)",
                self.pool_used()
            )
        }
    }

    /// A waiting pool job's counted CPUs and what the pool has left, when admission is by history.
    pub(super) fn waiting_counted_cpus(
        &self,
        job: &Waiting,
        resolved: &Resolved,
    ) -> Option<crate::WaitingCountedCpus> {
        if job.side != Side::General || !self.config.admit_by_history.cpu {
            return None;
        }
        let size = u64::from(pool_size(self.config.home(Side::General)));
        let held = self.pool_counted_cpu();
        Some(crate::WaitingCountedCpus {
            needs_milli_cpus: self.counted_cpu_for(&job.id, resolved.cpus),
            free_milli_cpus: (size * 1000).saturating_sub(held),
            pool_cpus: size,
            held_milli_cpus: held,
        })
    }

    /// A pool job's observed counted memory, in MiB, capped at its quota; its quota when nothing
    /// was observed. Callers ask only with `admit_by_history.memory` on.
    pub(super) fn counted_memory_for(&self, id: &JobId, quota_mib: u64) -> u64 {
        self.counted_memory
            .get(id)
            .map_or(quota_mib, |counted| (*counted).min(quota_mib))
    }

    /// What `job` counts to join the tests pool by history, when it may: a container job on a
    /// host with a tests pool and `admit_by_history.memory` on. Frozen jobs keep their memory and
    /// may run again, so they count like running ones.
    pub(super) fn pool_memory(&self, job: &Waiting, resolved: &Resolved) -> Option<PoolMemory> {
        if !self.config.admit_by_history.memory || job.side != Side::General {
            return None;
        }
        // Observations already include shmem, so they cannot separate tmpfs from base memory.
        // Keep the full grant counted when a job has tmpfs instead of discounting its reservation.
        let needs = if resolved.tmpfs_mib == 0 {
            self.counted_memory_for(&job.id, resolved.memory_mib)
        } else {
            resolved.memory_mib
        };
        let mut memory = PoolMemory {
            needs,
            held: 0,
            margin: resolved.memory_mib.saturating_sub(needs),
        };
        for admission in self
            .running
            .iter()
            .chain(self.frozen.iter().map(|frozen| &frozen.admission))
        {
            memory.include(self, admission);
        }
        Some(memory)
    }

    pub(super) fn pool_counted_cpu(&self) -> u64 {
        self.running
            .iter()
            .filter(|job| job.tests_pool.as_ref().is_some_and(|share| !share.lent))
            .filter_map(|job| {
                job.tests_pool
                    .as_ref()
                    .map(|share| self.counted_cpu_for(&job.id, share.cpus))
            })
            .fold(0, u64::saturating_add)
    }

    /// The declared CPUs of the running jobs in the tests pool.
    pub(super) fn pool_used(&self) -> u32 {
        self.pool_used_by(false)
    }

    pub(super) fn pool_members(&self, lent: bool) -> impl Iterator<Item = &Admission> {
        self.running
            .iter()
            .filter(move |job| job.tests_pool.as_ref().is_some_and(|s| s.lent == lent))
    }

    pub(super) fn pool_used_by(&self, lent: bool) -> u32 {
        self.pool_members(lent)
            .filter_map(|job| job.tests_pool.as_ref())
            .map(|s| s.cpus)
            .sum()
    }

    pub(super) fn pool_overbooked_cpus(&self) -> u32 {
        self.pool_used()
            .saturating_sub(pool_size(self.config.home(Side::General)))
    }

    /// The usable memory no running or frozen job holds. It is what is left, not a sum of two
    /// limits, so it cannot overflow; after a reload that shrank the usable memory below what runs,
    /// nothing is left.
    pub(super) fn free_memory_mib(&self) -> u64 {
        self.config
            .usable_memory_mib()
            .saturating_sub(self.held_memory_mib())
    }
}

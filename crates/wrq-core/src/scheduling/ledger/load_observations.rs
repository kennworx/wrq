//! Load observations and brake accounting for host admission.
//! Updates measured demand and profiles without changing admitted quotas.

use super::{load_accounting::accumulate_millis, JobId, Ledger, LoadProfile, Side};
use crate::UnixMillis;
use std::time::Duration;

impl Ledger {
    /// Update per-CPU load and the hysteretic admission brake.
    pub fn observe_cpu_loads(&mut self, loads: crate::CpuLoads, now_ms: u64) {
        let now = UnixMillis::from_millis(now_ms);
        self.observe_cpu_loads_timed(loads, now, now);
    }

    /// Store when the window ended, but advance the brake at the time of observation.
    pub fn observe_cpu_loads_at(&mut self, loads: crate::CpuLoads, sampled_ms: u64, now_ms: u64) {
        self.observe_cpu_loads_timed(
            loads,
            UnixMillis::from_millis(sampled_ms),
            UnixMillis::from_millis(now_ms),
        );
    }

    pub(super) fn observe_cpu_loads_timed(
        &mut self,
        loads: crate::CpuLoads,
        sampled: UnixMillis,
        now: UnixMillis,
    ) {
        self.cpu_loads = Some((sampled, loads));
        self.update_load_brake_at(now);
    }

    pub(super) fn admission_load(&self, lent: bool) -> Option<crate::PoolLoad> {
        if lent {
            self.pool_load_at(&self.lent_pool_ids(), self.load_at)
        } else {
            self.pool_load_at(self.config.home(Side::General), self.load_at)
        }
    }

    pub(super) fn any_brake(&self) -> bool {
        self.brake_holding || self.lent_brake_holding
    }

    /// Refresh the brake at `now_ms`, even without a new sample, so old readings expire.
    pub fn update_load_brake(&mut self, now_ms: u64) {
        self.update_load_brake_at(UnixMillis::from_millis(now_ms));
    }

    pub(super) fn update_load_brake_at(&mut self, now: UnixMillis) {
        let settings = &self.config.admit_by_load;
        if self.any_brake() {
            accumulate_millis(
                &mut self.brake_held,
                now.saturating_duration_since(self.load_at),
            );
        }
        self.load_at = now;
        let holding = |lent, was_holding| {
            settings.enabled
                && self.admission_load(lent).is_some_and(|p| {
                    let hold = f64::from(settings.hold_pressure_pct);
                    p.avg10 >= hold
                        || (was_holding
                            && (p.avg10 > f64::from(settings.resume_pressure_pct)
                                || p.avg60 >= hold))
                })
        };
        let lent = self.config.lend_tla_as_pool && holding(true, self.lent_brake_holding);
        self.brake_holding = holding(false, self.brake_holding);
        self.lent_brake_holding = lent;
        if !self.any_brake() {
            self.brake_seen.clear();
        }
    }

    /// Whether to refresh measured use and ramp history for load-aware admission.
    #[must_use]
    pub fn load_history_enabled(&self) -> bool {
        // Declared fits can use actual room even above the overbooking threshold.
        let below = f64::from(self.config.admit_by_load.target_load_pct);
        self.load_overbooking()
            && (self.frozen.iter().any(|f| f.load_pct.is_some())
                || [false, true].into_iter().any(|lent| {
                    (!lent || self.config.lend_tla_as_pool)
                        && self
                            .admission_load(lent)
                            .is_some_and(|p| p.avg10.max(p.avg60) < below)
                }))
    }

    /// Replace the (typical, burst) estimates in milli-CPUs, retaining those of admitted jobs.
    pub fn observe_load_demand(&mut self, demand: std::collections::BTreeMap<JobId, (u64, u64)>) {
        self.load_demand
            .retain(|id, _| self.pool_starts.contains_key(id));
        self.load_demand.extend(demand);
        self.load_profiles
            .retain(|id, _| self.running.iter().any(|a| &a.id == id));
    }

    /// Whether the unconfirmed start launches directly on its reserved lent CPUs.
    #[must_use]
    pub fn starts_on_lent_cpus(&self, id: &JobId) -> bool {
        self.direct_lent_starts.contains(id)
    }

    /// Record clean usage history, measured aggregate CPU in milli-CPUs, and a display name.
    /// Profile buckets use attempt time when known; the grant bounds the ramp reservation.
    pub fn observe_load_profile(
        &mut self,
        id: JobId,
        name: String,
        started_ms: Option<u64>,
        buckets: Option<Vec<Option<u64>>>,
        measured_millis: Option<u64>,
    ) {
        let started_at = started_ms.map(UnixMillis::from_millis);
        let cap = Duration::from_secs(self.config.admit_by_load.ramp_max_secs);
        let duration = buckets
            .as_deref()
            .map(|b| crate::cpu_profile::ramp_duration(b, cap));
        let quiet_ramp_ended = self
            .load_profiles
            .get(&id)
            .is_some_and(|previous| previous.started_at == started_at && previous.quiet_ramp_ended);
        self.load_profiles.insert(
            id,
            LoadProfile {
                name,
                started_at,
                buckets,
                duration,
                measured_millis,
                recent_peak: measured_millis,
                quiet_ramp_ended,
            },
        );
    }
}

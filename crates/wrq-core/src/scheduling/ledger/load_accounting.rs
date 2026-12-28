//! Brake and overbooking totals for the metric store.
//! Explains load-braked admissions using the same ordered fit checks.

use super::{pool_size, AdmissionLimit, Ledger, Resolved, Side, Waiting};

impl Ledger {
    /// Cumulative milliseconds engaged and admissions held back (once per job per engagement).
    #[must_use]
    pub fn brake_totals(&self) -> (u64, u64) {
        (self.brake_held_ms, self.brake_held_admissions)
    }

    /// Account for time at the last pool allocation, then record the current allocation.
    /// Call after changing pool membership or capacity and before publishing Stats.
    pub fn record_overbooking(&mut self, now_ms: u64) {
        let now_ms = if let Some(since) = self.overbooked_since_ms {
            self.overbooked_ms += now_ms.saturating_sub(since);
            now_ms.max(since)
        } else {
            now_ms
        };
        let lent_overbooked = self.pool_used_by(true) > pool_size(&self.lent_pool_ids());
        self.overbooked_since_ms =
            (self.pool_overbooked_cpus() > 0 || lent_overbooked).then_some(now_ms);
    }

    /// Cumulative milliseconds overbooked and number of overbooked admissions.
    #[must_use]
    pub fn overbooking_totals(&self) -> (u64, u64) {
        (self.overbooked_ms, self.overbooked_admissions)
    }

    pub(super) fn brake_reason(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
    ) -> Option<String> {
        if !self.any_brake() {
            return None;
        }
        if job.held
            || self.queue_hold().is_some()
            || self.disk_short().is_some()
            || self.fits_in_order(job, resolved, order, AdmissionLimit::Brake)
        {
            return None;
        }
        let lent = match self.pin_ordered(job, resolved, order, AdmissionLimit::Normal) {
            Some(pin) => {
                self.lent_brake_holding && pin.admission.tests_pool.is_some_and(|s| s.lent)
            }
            None if job.side == Side::Tla
                && self.brake_blocked_reclaim().as_ref() == Some(&job.id) =>
            {
                false
            }
            None => return None,
        };
        let load = self.admission_load(lent)?;
        let settings = &self.config.admit_by_load;
        Some(format!(
            "{}pool load {:.1}% (holding at {}%, releasing at {}%)",
            if lent { "lent " } else { "" },
            load.avg10,
            settings.hold_pressure_pct,
            settings.resume_pressure_pct
        ))
    }
}

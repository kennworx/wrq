//! Brake and overbooking totals for the metric store.
//! Explains load-braked admissions using the same ordered fit checks.

use super::{pool_size, AdmissionLimit, Ledger, Resolved, Side, Waiting};
use crate::UnixMillis;
use std::time::Duration;

// Snapshots and Stats can represent only u64 milliseconds.
pub(super) fn accumulate_millis(total: &mut Duration, elapsed: Duration) {
    *total = total
        .saturating_add(elapsed)
        .min(Duration::from_millis(u64::MAX));
}

fn metric_millis(span: Duration) -> u64 {
    u64::try_from(span.as_millis()).unwrap_or(u64::MAX)
}

pub(super) mod duration_millis {
    use super::{metric_millis, Duration};
    use serde::{Deserialize, Deserializer, Serializer};

    pub(in crate::scheduling::ledger) fn serialize<S: Serializer>(
        span: &Duration,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(metric_millis(*span))
    }

    pub(in crate::scheduling::ledger) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Duration, D::Error> {
        u64::deserialize(deserializer).map(Duration::from_millis)
    }
}

impl Ledger {
    /// Cumulative milliseconds engaged and admissions held back (once per job per engagement).
    #[must_use]
    pub fn brake_totals(&self) -> (u64, u64) {
        (metric_millis(self.brake_held), self.brake_held_admissions)
    }

    /// Account for time at the last pool allocation, then record the current allocation.
    /// Call after changing pool membership or capacity and before publishing Stats.
    pub fn record_overbooking(&mut self, now_ms: u64) {
        self.record_overbooking_at(UnixMillis::from_millis(now_ms));
    }

    pub(super) fn record_overbooking_at(&mut self, now: UnixMillis) {
        let now = if let Some(since) = self.overbooked_since {
            accumulate_millis(&mut self.overbooked, now.saturating_duration_since(since));
            now.max(since)
        } else {
            now
        };
        let lent_overbooked = self.pool_used_by(true) > pool_size(&self.lent_pool_ids());
        self.overbooked_since = (self.pool_overbooked_cpus() > 0 || lent_overbooked).then_some(now);
    }

    /// Cumulative milliseconds overbooked and number of overbooked admissions.
    #[must_use]
    pub fn overbooking_totals(&self) -> (u64, u64) {
        (metric_millis(self.overbooked), self.overbooked_admissions)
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

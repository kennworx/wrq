//! Actual CPU room under load-aware pool admission.
//! Combines busy CPUs, ramp reservations, and staged borrowers.

use super::{CpuRoom, JobId, Ledger};
use std::time::Duration;

impl Ledger {
    pub(super) fn load_overbooking(&self) -> bool {
        self.config.admit_by_load.enabled
    }

    /// Record the latest sampled peak for a running pool job.
    pub fn observe_recent_load_use(
        &mut self,
        id: &JobId,
        _declared: u32,
        window: Option<(u64, bool)>,
    ) {
        if let Some(profile) = self.load_profiles.get_mut(id) {
            profile.recent_peak = window.map(|(peak, _)| peak);
        }
    }

    fn is_warming_up(&self, id: &JobId) -> bool {
        let warmup = Duration::from_secs(u64::from(self.config.admit_by_load.warmup_secs));
        if warmup.is_zero() {
            return false;
        }
        let start = if let Some(&at) = self.ramp_starts_before_reclaim.get(id) {
            at
        } else {
            match self.pool_starts.get(id) {
                Some(&(None, _)) => return true,
                Some(&(Some(at), _)) => at,
                None => return false,
            }
        };
        self.load_at.saturating_duration_since(start) < warmup
    }

    pub(super) fn warmup_ramp_cpus(&self, lent: bool, actual_busy: f64) -> f64 {
        let mut unmeasured = 0.0;
        let mut declared_sum = 0.0;
        for (job, share) in self
            .pool_members(lent)
            .filter_map(|job| Some((job, job.tests_pool.as_ref()?)))
        {
            if !self.is_warming_up(&job.id) {
                continue;
            }
            let declared = f64::from(share.cpus);
            let measured = self
                .load_profiles
                .get(&job.id)
                .and_then(|profile| profile.measured_millis)
                .map_or(0.0, |millis| {
                    (f64::from(u32::try_from(millis).unwrap_or(u32::MAX)) / 1000.0).min(declared)
                });
            unmeasured += declared - measured;
            declared_sum += declared;
        }
        let effective_busy = (actual_busy + unmeasured).max(declared_sum);
        (effective_busy - actual_busy).max(0.0)
    }

    pub(super) fn actual_room(&self, size: u32, lent: bool) -> Option<CpuRoom> {
        let load = self.admission_load(lent)?;
        let high = load.avg10.max(load.avg60);
        let actual_busy = high * f64::from(size) / 100.0;
        let (busy, ramp) = if high >= f64::from(self.config.admit_by_load.target_load_pct) {
            (f64::from(self.pool_used_by(lent)).max(actual_busy), 0.0)
        } else {
            (actual_busy, self.warmup_ramp_cpus(lent, actual_busy))
        };
        Some(CpuRoom {
            target: f64::from(size),
            busy,
            ramp,
            ..CpuRoom::default()
        })
    }

    pub(super) fn actual_room_reason(&self, size: u32, lent: bool) -> String {
        self.actual_room(size, lent).map_or_else(
            || format!("actual room unknown of {size}"),
            |room| format!(
                "actual room {:.1} of {size} [target {:.1} CPUs - busy {:.1} CPUs - ramp {:.1} CPUs - staged borrowers {:.1} CPUs]",
                room.available(), room.target, room.busy, room.ramp, room.staged,
            ),
        )
    }

    pub(super) fn target_load_wait(&self, lent: bool) -> Option<String> {
        let load = self.admission_load(lent)?;
        let high = load.avg10.max(load.avg60);
        let target = self.config.admit_by_load.target_load_pct;
        (high >= f64::from(target))
            .then(|| format!("pool load {high:.1}% (admitting below {target}%)"))
    }

    pub(super) fn best_pool_room(&self, need: u32, sizes: [Option<u32>; 2]) -> String {
        let eligible = sizes.map(|size| size.filter(|&size| size >= need));
        if eligible == [None, None] {
            return format!("needs {need}, no eligible pool has that many CPU IDs");
        }
        let best = [false, true]
            .into_iter()
            .zip(eligible)
            .filter_map(|(lent, size)| Some((self.actual_room(size?, lent)?.available(), lent)))
            .max_by(|(a, _), (b, _)| a.total_cmp(b));
        best.map_or_else(
            || format!("needs {need}, pool room unknown"),
            |(room, lent)| {
                let name = if lent { "lent" } else { "tests" };
                format!("needs {need}, best pool has {room:.1} CPUs ({name} pool)")
            },
        )
    }
}

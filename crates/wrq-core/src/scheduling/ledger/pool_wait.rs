//! Shared-pool load, settling, and freeze waiting reasons.
//! Reports pool-specific blockers and pending start transitions.

use super::{
    pool_size, AdmissionLimit, CpuId, Frozen, JobId, Ledger, LoadWait, Resolved, Side, Waiting,
};
use crate::UnixMillis;
use std::time::Duration;

/// Round partial seconds up for settling messages and waiting numbers.
pub(super) fn settling_display_secs(remaining: Duration) -> u64 {
    remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
}

impl Ledger {
    pub(super) fn shared_pool_wait(&self, job: &Waiting, resolved: &Resolved) -> Option<LoadWait> {
        let explain_cpu = self.config.lend_tla_as_pool || self.no_freeze_ready;
        if job.side != Side::General
            || (!explain_cpu && resolved.tmpfs_mib == 0)
            || self.queue_hold.is_some()
        {
            return None;
        }
        if self.disk_short().is_some() {
            return Some(LoadWait::Plain("disk space".into()));
        }
        if let Some(reason) = self.memory_wait_reason(job, resolved) {
            return Some(LoadWait::Plain(reason));
        }
        if !explain_cpu {
            return None;
        }
        let compact = self.load_overbooking() && self.config.lend_tla_as_pool;
        let tests_wait = self.shared_cpu_wait(
            job,
            resolved,
            self.config.home(Side::General),
            false,
            compact,
        )?;
        let explain = if self.load_overbooking() {
            LoadWait::Room
        } else {
            LoadWait::Plain
        };
        if !self.config.lend_tla_as_pool {
            return Some(explain(format!("tests pool: {tests_wait}")));
        }
        let lent_ids = self.lent_pool_ids();
        let ineligible = self.lent_ineligible(job, &lent_ids);
        let lent_wait = match ineligible {
            Some(reason) => reason.into(),
            None => self.shared_cpu_wait(job, resolved, &lent_ids, true, compact)?,
        };
        if compact {
            let need = resolved.cpus;
            let room = self.best_pool_room(
                need,
                [
                    Some(pool_size(self.config.home(Side::General))),
                    ineligible.is_none().then(|| pool_size(&lent_ids)),
                ],
            );
            return Some(LoadWait::Plain(Self::with_pool_blockers(
                room,
                [Some(tests_wait), Some(lent_wait)],
            )));
        }
        Some(explain(format!(
            "tests pool: {tests_wait}; lent pool: {lent_wait}"
        )))
    }

    pub(super) fn with_pool_blockers(mut room: String, blockers: [Option<String>; 2]) -> String {
        use std::fmt::Write as _;
        for (pool, reason) in ["tests", "lent"].into_iter().zip(blockers) {
            if let Some(reason) = reason.filter(|reason| !reason.is_empty()) {
                write!(room, "; {pool} pool: {reason}").expect("writing to a string");
            }
        }
        room
    }

    pub(super) fn lent_ineligible(&self, job: &Waiting, ids: &[CpuId]) -> Option<&'static str> {
        if self.excludes_from_lent(job.ci) {
            Some("CI lending disabled")
        } else if !self.lent_kind_fits(job, ids) {
            Some("CPU kind not eligible")
        } else {
            None
        }
    }

    pub(super) fn shared_cpu_wait(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        ids: &[CpuId],
        lent: bool,
        compact: bool,
    ) -> Option<String> {
        if self.shared_cpu_fits(&job.id, resolved.cpus, ids, lent, AdmissionLimit::Brake) {
            return None;
        }
        let size = pool_size(ids);
        let declared = self.pool_used_by(lent);
        let reason = if let Some(frozen) = self.pool_overload_hold(lent) {
            self.overload_hold_reason(frozen, self.load_at)
        } else if compact && resolved.cpus > size {
            format!("only {size} eligible CPU IDs")
        } else if size == 0 || (self.load_overbooking() && resolved.cpus > size) {
            format!("needs {} CPUs, {size} available", resolved.cpus)
        } else if !lent && self.no_freeze_ready {
            "pool saturated, no freeze-ready job".into()
        } else if self.pool_braked(lent) {
            let load = self.admission_load(lent)?.avg10;
            format!("admission brake holding at {load:.1}% load")
        } else if self.load_overbooking() {
            self.target_load_wait(lent)
                .or_else(|| {
                    (!self.pool_declaration_fits(resolved.cpus, ids, lent))
                        .then(|| self.settle_reason(lent))
                        .flatten()
                })
                .unwrap_or_default()
        } else if self.config.admit_by_history.cpu {
            format!("counted CPU demand exceeds {size} CPUs")
        } else {
            format!("needs {} CPUs", resolved.cpus)
        };
        if compact {
            return Some(reason);
        }
        let declared = format!("{declared} of {size} CPUs declared");
        if self.load_overbooking() {
            let room = self.actual_room_reason(size, lent);
            let detail = if reason.is_empty() {
                declared
            } else {
                format!("{declared}; {reason}")
            };
            return Some(format!("{room} ({detail})"));
        }
        Some(format!("{reason} ({declared})"))
    }

    fn settle_reason(&self, lent: bool) -> Option<String> {
        if let Some(id) = self.pool_members(lent).find_map(|job| {
            matches!(self.pool_starts.get(&job.id), Some(&(None, _))).then_some(&job.id)
        }) {
            return Some(format!("waiting for {id} start confirmation"));
        }
        let remaining = self.settling_remaining(lent);
        (!remaining.is_zero()).then(|| format!("settling ({} s)", settling_display_secs(remaining)))
    }

    pub(super) fn pool_overload_hold(&self, lent: bool) -> Option<&Frozen> {
        self.frozen.iter().rev().find(|f| {
            f.overload.is_some()
                && f.admission
                    .tests_pool
                    .as_ref()
                    .is_some_and(|share| share.lent == lent)
        })
    }

    /// Explain the load hold and its thaw threshold for the job page.
    #[must_use]
    pub fn load_freeze_reason(&self, id: &JobId, now: u64) -> Option<String> {
        let frozen = self
            .frozen
            .iter()
            .find(|f| &f.admission.id == id && f.load_pct.is_some())?;
        Some(format!(
            "tests pool: {}",
            self.overload_hold_reason(frozen, UnixMillis::from_millis(now))
        ))
    }

    fn overload_hold_reason(&self, frozen: &Frozen, now: UnixMillis) -> String {
        let Some(pct) = frozen.load_pct else {
            return "job frozen on overload".into();
        };
        let age = frozen.load_hold_since.map_or_else(String::new, |since| {
            let held = now.saturating_duration_since(since);
            format!("; load hold {} s", held.as_secs())
        });
        let thaw = if frozen.load_thaw_requested
            || frozen.withdrawing
            || !self.config.admit_by_load.enabled
        {
            "awaiting runner thaw confirmation".into()
        } else {
            let load = self
                .pool_load_at(self.config.home(Side::General), now)
                .map_or_else(
                    || "waiting for a fresh reading".into(),
                    |p| format!("now {:.1}%", p.avg10),
                );
            format!(
                "thaws at avg10 {}%, {load}",
                self.config.admit_by_load.resume_pressure_pct
            )
        };
        format!("job frozen by load at avg10 {pct:.1}%{age}; {thaw}")
    }

    pub(super) fn load_wait(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
    ) -> Option<LoadWait> {
        if job.side == Side::General && !self.config.lend_tla_as_pool {
            if let Some(frozen) = self
                .pool_overload_hold(false)
                .filter(|_| self.pin(job, resolved).is_none())
            {
                let reason = self.overload_hold_reason(frozen, self.load_at);
                return Some(LoadWait::Plain(format!("tests pool: {reason}")));
            }
        }
        if let Some(share) =
            self.share_without(job, resolved, order, AdmissionLimit::IgnoreSettling)
        {
            return self.settle_reason(share.lent).map(LoadWait::Plain);
        }
        let share = self.share_without(job, resolved, order, AdmissionLimit::IgnoreLoad)?;
        let size = pool_size(&share.ids);
        let room = self.actual_room_reason(size, share.lent);
        let pool = if share.lent { "lent" } else { "tests" };
        let detail = self
            .target_load_wait(share.lent)
            .map_or_else(String::new, |reason| format!("; {reason}"));
        Some(LoadWait::Room(format!(
            "needs {}; {pool} pool: {room}{detail}",
            resolved.cpus
        )))
    }

    pub(super) fn shared_members(&self, lent: bool) -> impl Iterator<Item = (&JobId, u32)> {
        self.pool_members(lent).filter_map(|a| {
            let share = a.tests_pool.as_ref()?;
            Some((&a.id, share.cpus))
        })
    }

    pub(super) fn waiting_pool_state(&self, job: &Waiting) -> Option<String> {
        if job.side != Side::General || !self.config.lend_tla_as_pool || self.load_overbooking() {
            return None;
        }
        let load = |lent| {
            self.admission_load(lent).map_or_else(
                || "load unknown".into(),
                |load| format!("{:.1}%", load.avg10.max(load.avg60)),
            )
        };
        Some(format!(
            "tests pool {}, lent pool {}, {} free lent CPUs",
            load(false),
            load(true),
            self.lent_pool_ids().len(),
        ))
    }

    fn pending_overbooked_start(&self, lent: bool) -> bool {
        self.pool_members(lent)
            .any(|job| matches!(self.pool_starts.get(&job.id), Some(&(None, _))))
    }

    pub(super) fn pool_settling(&self, lent: bool) -> bool {
        self.pending_overbooked_start(lent) || !self.settling_remaining(lent).is_zero()
    }

    fn settling_remaining(&self, lent: bool) -> Duration {
        let last_overbooked = if lent {
            self.last_lent_overbooked_ms
        } else {
            self.last_overbooked_ms
        };
        let last_member = self
            .pool_members(lent)
            .filter_map(|job| self.pool_starts.get(&job.id).and_then(|&(start, _)| start))
            .max();
        let last = match (last_overbooked, last_member) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        last.map_or(Duration::ZERO, |last| {
            let settle = Duration::from_secs(self.config.admit_by_load.settle_secs);
            let now = self.load_at.max(last);
            last.saturating_add(settle).saturating_duration_since(now)
        })
    }

    pub(super) fn settling_wait(
        &self,
        job: &Waiting,
        resolved: &Resolved,
        order: &[&Waiting],
    ) -> Option<Duration> {
        let share = self.share_without(job, resolved, order, AdmissionLimit::IgnoreSettling)?;
        let remaining = self.settling_remaining(false);
        (!share.lent && !self.pending_overbooked_start(false) && !remaining.is_zero())
            .then_some(remaining)
    }
}

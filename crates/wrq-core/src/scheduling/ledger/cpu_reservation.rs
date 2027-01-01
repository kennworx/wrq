//! CPU reservations for the oldest eligible general-side queue entries.
//! Protects the head's preferred pool and any shared resources necessary to fit it.

use super::{
    pool_size, Admission, AdmissionLimit, Ledger, PinResult, PoolMemory, Resolved, Waiting,
};
use crate::{JobId, Side};
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) struct ReservedCpuRoom {
    tests: bool,
    lent: bool,
    need: u32,
    fitting: Option<FittingRoute>,
}

#[derive(Clone, Copy)]
struct FittingRoute {
    lent: bool,
    memory: PoolMemory,
    log_room_mib: u64,
}

impl ReservedCpuRoom {
    pub(super) fn permits(
        self,
        ledger: &Ledger,
        admission: &Admission,
        share: &crate::TestsShare,
    ) -> bool {
        if let Some(route) = self.fitting {
            // Even a grant with CPU room to spare can take host-wide resources.
            if !route.leaves_shared_room(ledger, admission) {
                return false;
            }
            if route.lent != share.lent {
                return route.still_fits(ledger, self.need);
            }
        }
        let protects = if share.lent { self.lent } else { self.tests };
        if !protects {
            return true;
        }
        ledger
            .actual_room(pool_size(&share.ids), share.lent)
            .is_some_and(|room| room.available() >= f64::from(self.need) + f64::from(share.cpus))
    }
}

impl FittingRoute {
    fn leaves_shared_room(mut self, ledger: &Ledger, admission: &Admission) -> bool {
        self.memory.include(ledger, admission);
        admission.log_reserve_mib <= self.log_room_mib
            && self.memory.fits(ledger.config.usable_memory_mib())
    }

    fn still_fits(self, ledger: &Ledger, need: u32) -> bool {
        let lent_ids;
        let ids = if self.lent {
            lent_ids = ledger.lent_pool_ids();
            &lent_ids[..]
        } else {
            ledger.config.home(Side::General)
        };
        !ledger.pool_braked(self.lent)
            && ledger.load_cpu_fits(need, ids, self.lent, AdmissionLimit::Normal)
    }
}

pub(super) struct CpuReservation<'a> {
    head: &'a Waiting,
    age: Duration,
    pools: ReservedCpuRoom,
    preferred_lent: bool,
}

impl<'a> CpuReservation<'a> {
    pub(super) fn protects(&self, ledger: &Ledger, job: &Waiting) -> Option<ReservedCpuRoom> {
        // Critical jobs ignore non-critical CPU reservations so they run ASAP.
        if job.critical && !self.head.critical {
            return None;
        }
        // Entries excluded from CPU aging keep their normal place, including a probe ahead
        // of the reserved job. Every other general-side job must leave the reserved room
        // on the single preferred pool (without holding the other pool hostage).
        (job.side == Side::General
            && job.id != self.head.id
            && (ledger.cpu_queue_since.contains_key(&job.id)
                || job.order_key() > self.head.order_key()))
        .then_some(self.pools)
    }

    fn promote(&self, ledger: &Ledger, order: &mut [&'a Waiting]) {
        // Room alone does not prevent starvation: a fresh job may fit with room to spare.
        // Move the head ahead of the jobs it guards against, leaving other slots untouched.
        let mut displaced = self.head;
        for job in order {
            if job.id == self.head.id {
                *job = displaced;
                break;
            }
            if self.protects(ledger, job).is_some() {
                std::mem::swap(job, &mut displaced);
            }
        }
    }

    pub(super) fn choice(&self) -> (JobId, bool) {
        (self.head.id.clone(), self.preferred_lent)
    }
}

impl Ledger {
    pub(crate) fn cpu_reservations_enabled(&self) -> bool {
        self.load_overbooking() && !self.cpu_reserve_after().is_zero()
    }

    fn cpu_reserve_after(&self) -> Duration {
        Duration::from_secs(u64::from(self.config.admit_by_load.reserve_after_secs))
    }

    pub(super) fn reservation_order(&self) -> (Vec<&Waiting>, Option<CpuReservation<'_>>) {
        let mut order = self.order();
        let reservation = self.cpu_reservation(&order);
        if let Some(reservation) = &reservation {
            reservation.promote(self, &mut order);
        }
        (order, reservation)
    }

    fn cpu_reservation<'a>(&'a self, order: &[&'a Waiting]) -> Option<CpuReservation<'a>> {
        if !self.cpu_reservations_enabled() {
            return None;
        }
        order
            .iter()
            .copied()
            .filter(|job| job.side == Side::General && !job.held)
            .filter_map(|job| self.reservation_for(job))
            .min_by_key(|r| {
                (
                    std::cmp::Reverse(r.age),
                    std::cmp::Reverse(r.head.priority),
                    r.head.seq,
                )
            })
            .map(|mut reservation| {
                if let Some(route) = self.fitting_route(reservation.head) {
                    reservation.preferred_lent = route.lent;
                    reservation.pools.tests = !route.lent;
                    reservation.pools.lent = route.lent;
                    reservation.pools.fitting = Some(route);
                }
                reservation
            })
    }

    fn fitting_route(&self, head: &Waiting) -> Option<FittingRoute> {
        // The ordinary pin is independent of the first image check.
        let demand = head.demand.resolve(&self.config);
        let share = self.pin(head, &demand)?.admission.tests_pool?;
        Some(FittingRoute {
            lent: share.lent,
            memory: self
                .pool_memory(head, &demand)
                .unwrap_or_else(|| PoolMemory {
                    needs: demand.memory_mib,
                    held: self.held_memory_mib(),
                    margin: 0,
                }),
            log_room_mib: self
                .config
                .reserve_memory_mib()
                .saturating_sub(self.held_log_reserve_mib())
                .saturating_sub(head.log_reserve_mib),
        })
    }

    fn reservation_for<'a>(&self, head: &'a Waiting) -> Option<CpuReservation<'a>> {
        let since = *self.cpu_queue_since.get(&head.id)?;
        let age = self.reservation_now.saturating_duration_since(since);
        if age <= self.cpu_reserve_after() {
            return None;
        }
        let demand = head.demand.resolve(&self.config);
        if !self.log_reserve_fits(head)
            || !self.pool_memory_fits(head, &demand)
            || self.memory_holder(head, demand.memory_mib).is_some()
        {
            return None;
        }
        let tests_size = self.reservable_pool_size(head, demand.cpus, false);
        let lent_size = self.reservable_pool_size(head, demand.cpus, true);
        let candidate = |lent| {
            let size = if lent { lent_size } else { tests_size }?;
            Some((
                lent,
                self.actual_room(size, lent).map(|room| room.available()),
            ))
        };
        let previous = self.cpu_reserved.as_ref().filter(|(id, _)| *id == head.id);
        let (lent, _) = previous
            .and_then(|&(_, lent)| candidate(lent))
            .or_else(|| {
                // Even a fitting head can be deferred for its first image probe. Keep its room
                // until it actually starts. Compare pools on activation or loss of eligibility.
                [true, false]
                    .into_iter()
                    .filter_map(candidate)
                    .filter_map(|(lent, room)| Some((lent, room?)))
                    .max_by(|(_, a), (_, b)| a.total_cmp(b))
                    .map(|(lent, room)| (lent, Some(room)))
            })?;
        Some(CpuReservation {
            head,
            age,
            pools: ReservedCpuRoom {
                tests: !lent,
                lent,
                need: demand.cpus,
                fitting: None,
            },
            preferred_lent: lent,
        })
    }

    fn reservable_pool_size(&self, head: &Waiting, cpus: u32, lent: bool) -> Option<u32> {
        let lent_ids;
        let ids = if lent {
            if !self.config.lend_tla_as_pool || self.excludes_from_lent(head.ci) {
                return None;
            }
            lent_ids = self.lent_pool_ids();
            if !self.lent_kind_fits(head, &lent_ids) {
                return None;
            }
            &lent_ids
        } else {
            self.config.home(Side::General)
        };
        let size = pool_size(ids);
        (cpus <= size).then_some(size)
    }

    pub(super) fn pin_preserving_cpu_room(
        &self,
        job: &Waiting,
        demand: &Resolved,
        limit: AdmissionLimit,
        normal: PinResult,
        reservation: Option<ReservedCpuRoom>,
    ) -> Option<PinResult> {
        if let Some((pools, share)) = reservation.zip(normal.admission.tests_pool.as_ref()) {
            if !pools.permits(self, &normal.admission, share) {
                return self
                    .pin_with_limited_pools(job, demand, limit, Some(share.lent))
                    .filter(|pin| {
                        pin.admission
                            .tests_pool
                            .as_ref()
                            .is_none_or(|s| pools.permits(self, &pin.admission, s))
                    });
            }
        }
        Some(normal)
    }

    pub(super) fn cpu_reservation_reason(
        &self,
        job: &Waiting,
        demand: &Resolved,
        order: &[&Waiting],
    ) -> Option<String> {
        let reservation = self.cpu_reservation(order)?;
        let need = reservation.pools.need;
        let summary = if job.id == reservation.head.id {
            if reservation.pools.fitting.is_some() {
                return None;
            }
            let pools = [false, true].map(|lent| self.reservable_pool_size(job, need, lent));
            let room = self.best_pool_room(need, pools);
            let tests =
                self.shared_cpu_wait(job, demand, self.config.home(Side::General), false, true);
            let lent = self
                .config
                .lend_tla_as_pool
                .then(|| self.lent_pool_ids())
                .and_then(|ids| {
                    self.lent_ineligible(job, &ids)
                        .map(str::to_owned)
                        .or_else(|| self.shared_cpu_wait(job, demand, &ids, true, true))
                });
            Self::with_pool_blockers(format!("reserving: {room}"), [tests, lent])
        } else {
            let limit = AdmissionLimit::with_brake(self.any_brake());
            let normal = self.pin_ordered(job, demand, order, limit)?;
            let guard = reservation.protects(self, job)?;
            if self
                .pin_preserving_cpu_room(job, demand, limit, normal, Some(guard))
                .is_some()
            {
                return None;
            }
            let age = crate::waiting_numbers::duration(reservation.age);
            format!("held for {} (waiting {age})", reservation.head.id)
        };
        Some(summary)
    }
}

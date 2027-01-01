//! Job submission and ordered admission on one host.
//! Commits CPU and memory grants together with pool-start bookkeeping.

use super::{
    cpu_reservation, pool_size, Admission, AdmissionLimit, JobId, JobRequest, Ledger, PinResult,
    QueuePolicy, ReservedCpuRoom, SmallestBlocked, StartConfirmation, SubmitError, TestsShare,
    UnstartedAdmission, Waiting,
};
use crate::UnixMillis;
use std::time::Duration;

impl Ledger {
    /// Restore a missing job-file name on an older waiting record.
    pub fn restore_waiting_name(&mut self, id: &JobId, name: &str) {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.id == id) {
            if job.name.is_none() {
                job.name = Some(name.to_owned());
            }
        }
    }

    /// Restore the charge for a job saved before the ledger recorded engine log reservations.
    pub fn restore_log_reserve(&mut self, id: &JobId, mib: impl Fn() -> u64) {
        for job in self.waiting.iter_mut().filter(|job| &job.id == id) {
            if job.log_reserve_mib == 0 {
                job.log_reserve_mib = mib();
            }
        }
        for admission in self
            .running
            .iter_mut()
            .chain(self.frozen.iter_mut().map(|job| &mut job.admission))
        {
            if &admission.id == id && admission.log_reserve_mib == 0 {
                admission.log_reserve_mib = mib();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn waiting_name(&self, id: &JobId) -> Option<&str> {
        self.waiting
            .iter()
            .find(|job| &job.id == id)?
            .name
            .as_deref()
    }

    /// Put a job in the queue, or refuse it.
    pub fn submit(&mut self, request: JobRequest) -> Result<(), SubmitError> {
        self.submit_named(request, None)
    }

    /// Submit with its job-file name for per-job host policy.
    pub fn submit_named(
        &mut self,
        request: JobRequest,
        name: Option<&str>,
    ) -> Result<(), SubmitError> {
        self.submit_inner(
            request,
            QueuePolicy {
                name,
                ..QueuePolicy::default()
            },
            false,
        )
    }

    /// Submit a named container job with memory reserved for its tmpfs mounts.
    pub fn submit_with_tmpfs(
        &mut self,
        request: JobRequest,
        name: &str,
        tmpfs_mib: u64,
    ) -> Result<(), SubmitError> {
        self.submit_with_log_reserve(request, name, tmpfs_mib, 0)
    }

    /// Queue a job with its cgroup tmpfs grant and separate host log reserve charge.
    pub fn submit_with_log_reserve(
        &mut self,
        request: JobRequest,
        name: &str,
        tmpfs_mib: u64,
        log_reserve_mib: u64,
    ) -> Result<(), SubmitError> {
        self.submit_inner(
            request,
            QueuePolicy {
                name: Some(name),
                ci: false,
                tmpfs_mib,
                log_reserve_mib,
            },
            false,
        )
    }

    pub(crate) fn submit_inner(
        &mut self,
        request: JobRequest,
        policy: QueuePolicy<'_>,
        first: bool,
    ) -> Result<(), SubmitError> {
        let known = |id: &JobId| {
            self.waiting.iter().any(|job| &job.id == id)
                || self.running.iter().any(|job| &job.id == id)
                || self.frozen.iter().any(|job| &job.admission.id == id)
        };
        if known(&request.id) {
            return Err(SubmitError::DuplicateId(request.id));
        }
        let demand = self.checked_demand(&request, policy)?;
        self.waiting
            .push(policy.entry(request, demand, first, self.next_seq));
        self.next_seq += 1;
        Ok(())
    }

    /// Mark a queued job as critical so it bypasses numeric priority, non-critical
    /// reservations, and skip-ahead.
    pub fn mark_critical(&mut self, id: &JobId) {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.id == id) {
            job.critical = true;
        }
    }

    /// Queue a CI job, excluded from the lent pool unless the host opts in.
    pub fn submit_ci(
        &mut self,
        request: JobRequest,
        name: Option<&str>,
    ) -> Result<(), SubmitError> {
        self.submit_inner(
            request,
            QueuePolicy {
                name,
                ci: true,
                tmpfs_mib: 0,
                log_reserve_mib: crate::ENGINE_LOG_CAP_MIB,
            },
            false,
        )
    }

    /// Restore the CI marker for a queued job from an older ledger.
    pub fn mark_ci(&mut self, id: &JobId) {
        if let Some(job) = self.waiting.iter_mut().find(|job| &job.id == id) {
            job.ci = true;
        }
    }

    /// Requeue an explicit checkpoint recovery ahead of ordinary waiting jobs. Admission still
    /// obeys CPU, memory, home CPU and lending constraints; running jobs are never interrupted.
    pub fn submit_first(&mut self, request: JobRequest) -> Result<(), SubmitError> {
        self.submit_inner(request, QueuePolicy::default(), true)
    }

    /// Requeue a named checkpoint recovery ahead of ordinary waiting jobs.
    pub fn submit_first_named(
        &mut self,
        request: JobRequest,
        name: Option<&str>,
    ) -> Result<(), SubmitError> {
        self.submit_inner(
            request,
            QueuePolicy {
                name,
                log_reserve_mib: crate::ENGINE_LOG_CAP_MIB,
                ..QueuePolicy::default()
            },
            true,
        )
    }

    /// Admit the first waiting job that may start, if any.
    pub fn admit_next(&mut self) -> Option<Admission> {
        self.admit_matching(|_| true)
    }

    /// Admit the first eligible job accepted by `ready`, leaving other jobs queued. Their home
    /// CPUs remain protected by the normal lending rules.
    pub fn admit_matching(&mut self, ready: impl Fn(&JobId) -> bool) -> Option<Admission> {
        let now = self.load_at;
        self.admit_for_start_timed(ready, |_| true, || (None, now))
            .map(|(admission, _)| admission)
    }

    /// Check a fitting candidate, then read pool load and time before reserving tests pool CPUs.
    pub fn admit_if(
        &mut self,
        ready: impl Fn(&JobId) -> bool,
        selected: impl FnMut(&JobId) -> bool,
        observe: impl FnOnce() -> (Option<crate::CpuLoads>, u64),
    ) -> Option<Admission> {
        self.admit_for_start(ready, selected, observe)
            .map(|(admission, _)| admission)
    }

    /// Admit a fitting candidate, retaining its original queue entry for a proven non-start.
    pub fn admit_for_start(
        &mut self,
        ready: impl Fn(&JobId) -> bool,
        selected: impl FnMut(&JobId) -> bool,
        observe: impl FnOnce() -> (Option<crate::CpuLoads>, u64),
    ) -> Option<(Admission, UnstartedAdmission)> {
        self.admit_for_start_timed(ready, selected, || {
            let (loads, now_ms) = observe();
            (loads, UnixMillis::from_millis(now_ms))
        })
    }

    fn admit_for_start_timed(
        &mut self,
        ready: impl Fn(&JobId) -> bool,
        mut selected: impl FnMut(&JobId) -> bool,
        observe: impl FnOnce() -> (Option<crate::CpuLoads>, UnixMillis),
    ) -> Option<(Admission, UnstartedAdmission)> {
        if self.disk_short().is_some() || self.queue_hold().is_some() {
            return None;
        }
        let mut smallest_blocked = SmallestBlocked::default();
        let mut chosen = None;
        let mut held = Vec::new();
        let brake = self.any_brake();
        let mut unbraked = SmallestBlocked::default();
        let (order, reservation) = self.reservation_order();
        let limit = AdmissionLimit::with_brake(brake);
        for job in order {
            if job.held || !self.log_reserve_can_fit(job) || !ready(&job.id) {
                continue;
            }
            let resolved = job.demand.resolve(&self.config);
            let fits_without_brake = brake
                && self
                    .pin_in_order(job, &resolved, &unbraked, AdmissionLimit::Normal)
                    .is_some();
            if brake && !fits_without_brake {
                unbraked.record(job, resolved.cpus, &self.config);
            }
            let guard = reservation.as_ref().and_then(|r| r.protects(self, job));
            let pin = self.pin_in_order(job, &resolved, &smallest_blocked, limit);
            let pin = if let Some(normal) = pin {
                let Some(allowed) =
                    self.pin_preserving_cpu_room(job, &resolved, limit, normal, guard)
                else {
                    continue;
                };
                Some(allowed)
            } else {
                None
            };
            match pin {
                Some(admission)
                    if self
                        .memory_holder(job, admission.admission.memory_mib)
                        .is_some() => {}
                Some(admission) if selected(&job.id) => {
                    chosen = Some((
                        admission,
                        resolved.cpus,
                        guard,
                        UnstartedAdmission(job.clone()),
                    ));
                    break;
                }
                Some(_) => (),
                None => {
                    if fits_without_brake {
                        held.push(job.id.clone());
                    }
                    smallest_blocked.record(job, resolved.cpus, &self.config);
                }
            }
        }
        self.cpu_reserved = reservation
            .as_ref()
            .map(cpu_reservation::CpuReservation::choice);
        for id in held {
            self.note_brake_hold(id);
        }
        let (result, requested, guard, unstarted) = chosen?;
        let PinResult {
            mut admission,
            rounding_notice,
        } = result;
        let pool_time = if let Some(share) = admission.tests_pool.as_ref() {
            let (loads, now) = observe();
            if let Some(loads) = loads {
                self.observe_cpu_loads_timed(loads, now, now);
            } else {
                self.update_load_brake_at(now);
            }
            if !self.confirm_pool_load(&admission, share, guard) {
                return None;
            }
            Some(now)
        } else {
            None
        };
        if let Some(notice) = rounding_notice {
            admission.cpu_rounded_from = Some(requested);
            self.rounding_notices.insert(admission.id.clone(), notice);
        }
        self.forget_waiting_notes(&admission.id);
        self.running.push(admission.clone());
        if let Some((granted_at, share)) = pool_time.zip(admission.tests_pool.as_ref()) {
            self.note_pool_admission(&admission.id, share, granted_at);
            self.set_start_confirmation(&unstarted.0, granted_at);
        }
        self.waiting.retain(|job| job.id != admission.id);
        self.update_load_brake_at(self.load_at);
        Some((admission, unstarted))
    }

    fn confirm_pool_load(
        &mut self,
        admission: &Admission,
        share: &TestsShare,
        reservation: Option<ReservedCpuRoom>,
    ) -> bool {
        let fits = !self.load_overbooking()
            || (self.load_cpu_fits(share.cpus, &share.ids, share.lent, AdmissionLimit::Normal)
                && reservation.is_none_or(|pool| pool.permits(self, admission, share)));
        let held = self.pool_braked(share.lent);
        if fits && held {
            self.note_brake_hold(admission.id.clone());
        }
        fits && !held
    }

    fn set_start_confirmation(&mut self, waiting: &Waiting, granted_at: UnixMillis) {
        let secs = self.config.admit_by_load.start_confirm_secs;
        // Forgejo claims an existing grant through a separate protocol.
        if secs != 0 && !waiting.ci {
            let timeout = Duration::from_secs(u64::from(secs));
            self.start_confirm_deadlines.insert(
                waiting.id.clone(),
                StartConfirmation {
                    waiting: waiting.clone(),
                    deadline_ms: granted_at.saturating_add(timeout),
                    secs,
                },
            );
        }
    }

    fn note_pool_admission(&mut self, id: &JobId, share: &TestsShare, granted_at: UnixMillis) {
        self.record_overbooking_at(granted_at);
        let overbooked =
            self.load_overbooking() && self.pool_used_by(share.lent) > pool_size(&share.ids);
        self.pool_starts.insert(id.clone(), (None, overbooked));
        self.pool_granted_at.insert(id.clone(), granted_at);
        if share.lent {
            self.direct_lent_starts.insert(id.clone());
        }
        self.overbooked_admissions += u64::from(overbooked);
        if !share.lent {
            self.note_tests_entry(id, overbooked);
        }
    }

    pub(super) fn note_tests_entry(&mut self, id: &JobId, legacy_eligible: bool) {
        // Fallback builds use presence in load_freeze_order as eligibility, not just rank.
        let order = self.tests_entry_order.values().copied().max().unwrap_or(0) + 1;
        self.tests_entry_order.insert(id.clone(), order);
        if legacy_eligible {
            let order = self.load_freeze_order.values().copied().max().unwrap_or(0) + 1;
            self.load_freeze_order.insert(id.clone(), order);
        }
    }
}

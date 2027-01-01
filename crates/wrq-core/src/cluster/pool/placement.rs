//! Host-local reservation refresh and global job placement.
//! Selects eligible hosts and commits the chosen admission.

use super::{Admission, HostState, JobId, JobKind, Ledger, Pool, PoolAdmission};
use crate::UnixMillis;
use std::collections::{BTreeMap, BTreeSet};

impl Pool {
    /// Refresh reservations against each host's eligible portion of the queue.
    /// Returns true if a durable memory reservation changed.
    pub fn refresh_reservations(
        &mut self,
        now: u64,
        eligible: impl Fn(&JobId, &str) -> bool,
        ready_since: impl Fn(&JobId, &str) -> Option<u64>,
    ) -> bool {
        self.refresh_reservation_ages(now, eligible, &ready_since, &ready_since)
    }

    /// Refresh CPU queue ages and eligible memory reservations independently on each host.
    /// Returns true if a durable memory reservation changed.
    pub fn refresh_reservation_ages(
        &mut self,
        now: u64,
        eligible: impl Fn(&JobId, &str) -> bool,
        cpu_since: impl Fn(&JobId, &str) -> Option<u64>,
        memory_since: impl Fn(&JobId, &str) -> Option<u64>,
    ) -> bool {
        let now = UnixMillis::from_millis(now);
        let queue_held = self.queue_hold().is_some();
        // Pick at most one target host per waiting job for memory reservation, preferring a host
        // that already holds a reservation for it, else the eligible host with the most free memory.
        let mut memory_target: BTreeMap<JobId, String> = BTreeMap::new();
        if !queue_held {
            for job in &self.waiting {
                let id = &job.request.id;
                let target = self
                    .hosts
                    .values()
                    .filter(|host| {
                        host.available
                            && !self.draining.contains(&host.name)
                            && host.ledger.config().admission.is_some()
                            && host.eligible(job)
                            && eligible(id, &host.name)
                    })
                    .max_by_key(|host| {
                        let already_holds = host.ledger.memory_reservation_active(id);
                        let free_mem = host
                            .ledger
                            .config()
                            .usable_memory_mib()
                            .saturating_sub(host.ledger.held_memory_mib());
                        (already_holds, free_mem, std::cmp::Reverse(&host.name))
                    })
                    .map(|host| host.name.clone());
                if let Some(name) = target {
                    memory_target.insert(id.clone(), name);
                }
            }
        }
        let mut changed = false;
        for host in self.hosts.values_mut().filter(|host| {
            host.ledger.config().admission.is_some() || host.ledger.cpu_reservations_enabled()
        }) {
            let mut ledger = host.ledger.clone();
            if host.available && !self.draining.contains(&host.name) && !queue_held {
                for job in self
                    .waiting
                    .iter()
                    .filter(|job| host.eligible(job) && eligible(&job.request.id, &host.name))
                {
                    let id = &job.request.id;
                    if job
                        .submit_to(
                            &mut ledger,
                            self.first.contains(id),
                            self.critical.contains(id),
                        )
                        .is_ok()
                        && self.held.contains(id)
                    {
                        ledger.hold(id);
                    }
                }
            }
            changed |= ledger.refresh_reservation_ages_at(
                now,
                |id| cpu_since(id, &host.name).map(UnixMillis::from_millis),
                |id| {
                    (memory_target.get(id).map(String::as_str) == Some(host.name.as_str()))
                        .then(|| memory_since(id, &host.name))
                        .flatten()
                        .map(UnixMillis::from_millis)
                },
            );
            host.ledger.take_reservations(ledger);
        }
        changed
    }

    /// Consider the global queue through each host's normal ledger rules. A deferred kind still
    /// protects its home CPUs, just as it does in a single-host ledger.
    pub fn admit_next(&mut self, ready: impl Fn(&JobId) -> bool) -> Option<PoolAdmission> {
        let (host, admission, ledger, _) = self.select(ready, |_, _| true, |_| false)?;
        self.commit_admission(host, admission, ledger, false)
    }

    /// Check readiness only after normal placement has selected a host. A deferred job
    /// keeps that host but does not commit its prospective reservations.
    pub fn admit_selected(
        &mut self,
        ready: impl FnMut(&JobId, &str) -> bool,
    ) -> Option<PoolAdmission> {
        self.admit_selected_on(|_, _| true, ready)
    }

    /// Filter candidate hosts before choosing a host for the readiness check.
    pub fn admit_selected_on(
        &mut self,
        eligible: impl Fn(&JobId, &str) -> bool,
        ready: impl FnMut(&JobId, &str) -> bool,
    ) -> Option<PoolAdmission> {
        self.admit_on(
            eligible,
            ready,
            None::<fn(&str, &mut Ledger, &crate::ReclaimPlan) -> bool>,
            &mut BTreeSet::new(),
        )
    }

    /// Place ready jobs in order, refreshing before each selection and trying at most one
    /// unconfirmed reclaim per host per pass.
    pub fn admit_reclaiming_on(
        &mut self,
        mut refresh: impl FnMut(&mut Self),
        eligible: impl Fn(&JobId, &str) -> bool,
        mut ready: impl FnMut(&JobId, &str) -> bool,
        mut confirm: impl FnMut(&str, &mut Ledger, &crate::ReclaimPlan) -> bool,
    ) -> Vec<PoolAdmission> {
        let mut waiting_for_reclaim = BTreeSet::new();
        std::iter::from_fn(|| {
            refresh(self);
            self.admit_on(
                &eligible,
                &mut ready,
                Some(&mut confirm),
                &mut waiting_for_reclaim,
            )
        })
        .collect()
    }

    fn admit_on(
        &mut self,
        eligible: impl Fn(&JobId, &str) -> bool,
        mut ready: impl FnMut(&JobId, &str) -> bool,
        mut confirm: Option<impl FnMut(&str, &mut Ledger, &crate::ReclaimPlan) -> bool>,
        waiting_for_reclaim: &mut BTreeSet<String>,
    ) -> Option<PoolAdmission> {
        let mut deferred = BTreeSet::new();
        loop {
            let (host, admission, ledger, reclaim) = self.select(
                |id| !deferred.contains(id),
                &eligible,
                |host| confirm.is_some() && !waiting_for_reclaim.contains(host),
            )?;
            let ready = ready(&admission.id, &host);
            if ready {
                if let Some(plan) = &reclaim {
                    let live = &mut self.hosts.get_mut(&host)?.ledger;
                    if !confirm.as_mut()?(&host, live, plan) {
                        waiting_for_reclaim.insert(host);
                        deferred.insert(admission.id);
                        continue;
                    }
                }
                return self.commit_admission(host, admission, ledger, true);
            }
            // Image preparation belongs to the selected host, but the job has
            // not acquired runtime resources. Don't rescore it on the next pass.
            let job = self
                .waiting
                .iter_mut()
                .find(|job| job.request.id == admission.id)?;
            if job.request.kind == JobKind::Container && !job.ci && job.pinned.is_none() {
                self.last_selected_host.clone_from(&host);
                job.pinned = Some(host);
            }
            deferred.insert(admission.id);
        }
    }

    /// The queued job's pinned host, if any.
    pub fn pinned_host(&self, id: &JobId) -> Option<&str> {
        self.waiting
            .iter()
            .find(|job| &job.request.id == id)?
            .pinned
            .as_deref()
    }

    /// Whether `host` is present, up, not draining, and still accepts waiting job `id`.
    pub fn host_accepts_waiting(&self, host: &str, id: &JobId) -> bool {
        self.host_state(host).is_some_and(HostState::is_up)
            && !self.draining.contains(host)
            && self.hosts.get(host).is_some_and(|entry| {
                self.waiting
                    .iter()
                    .find(|job| &job.request.id == id)
                    .is_some_and(|job| entry.accept_exclusion(job).is_none())
            })
    }

    /// Release image placements only when the selected host can no longer run
    /// the job. A busy host or one awaiting its first reply after restart keeps it.
    pub fn release_ineligible_image_pins(&mut self) -> Vec<JobId> {
        let mut released = Vec::new();
        for job in &mut self.waiting {
            let Some(name) = job.pinned.as_deref() else {
                continue;
            };
            if job.request.kind != JobKind::Container || job.ci {
                continue;
            }
            if self.draining.contains(name)
                || self
                    .contacts
                    .get(name)
                    .is_some_and(|contact| !contact.is_up())
                || !self.hosts.get(name).is_some_and(|host| {
                    host.eligible(job) && job.check_capacity(&host.ledger).is_ok()
                })
            {
                job.pinned = None;
                released.push(job.request.id.clone());
            }
        }
        released
    }

    fn select(
        &mut self,
        ready: impl Fn(&JobId) -> bool,
        eligible: impl Fn(&JobId, &str) -> bool,
        reclaim: impl Fn(&str) -> bool,
    ) -> Option<(String, Admission, Ledger, Option<crate::ReclaimPlan>)> {
        if self.queue_hold().is_some() {
            return None;
        }
        let order = Self::ordered(&self.waiting, &self.first, &self.critical);
        let mut candidates = Vec::new();
        for host in self
            .hosts
            .values_mut()
            .filter(|host| host.available && !self.draining.contains(&host.name))
        {
            let mut ledger = host.ledger.clone();
            for job in &self.waiting {
                if host.eligible(job) && eligible(&job.request.id, &host.name) {
                    let _fit = job.submit_to(
                        &mut ledger,
                        self.first.contains(&job.request.id),
                        self.critical.contains(&job.request.id),
                    );
                    // A held job takes no admission and protects no home CPUs.
                    if self.held.contains(&job.request.id) {
                        ledger.hold(&job.request.id);
                    }
                }
            }
            let plan = if reclaim(&host.name) {
                ledger.trial_reclaim(&ready)
            } else {
                None
            };
            let admission = ledger.admit_matching(|id| {
                plan.as_ref()
                    .map_or_else(|| ready(id), |plan| id == &plan.job)
            });
            host.ledger.record_trial_brake_holds(&ledger);
            if plan.is_none() {
                host.ledger
                    .record_trial_cpu_reservation(&ledger, admission.as_ref());
            }
            if let Some(admission) = admission {
                let position = order
                    .iter()
                    .position(|job| job.request.id == admission.id)?;
                candidates.push((position, host.name.clone(), admission, ledger, plan));
            }
        }
        let position = candidates.iter().map(|entry| entry.0).min()?;
        let job = *order.get(position)?;
        candidates.retain(|entry| entry.0 == position);
        let least = candidates
            .iter()
            .filter_map(|entry| self.hosts.get(&entry.1))
            .map(|host| host.score_for(job).0)
            .min()?;
        // Candidates are already in host name order. Prefer those past the
        // cursor, then wrap to the first eligible host on equal scores.
        let (_, name, admission, ledger, reclaim) = candidates.into_iter().min_by_key(|entry| {
            let host = self.hosts.get(&entry.1);
            let score = host.map_or((u64::MAX, u64::MAX), |host| host.score_for(job));
            let warm = job.request.kind == JobKind::Container
                && !job.volumes.is_empty()
                && score.0 <= least.saturating_add(self.volume_margin)
                && host.is_some_and(|host| job.volumes.is_subset(&host.volumes));
            (!warm, score, entry.1 <= self.last_selected_host)
        })?;
        Some((name, admission, ledger, reclaim))
    }

    fn commit_admission(
        &mut self,
        name: String,
        admission: Admission,
        mut ledger: Ledger,
        retain_start: bool,
    ) -> Option<PoolAdmission> {
        let retain = retain_start || ledger.awaits_start_confirmation(&admission.id);
        if retain {
            self.number_waiting();
        }
        let index = self
            .waiting
            .iter()
            .position(|job| job.request.id == admission.id)?;
        let job = self.waiting.remove(index);
        // Only a new host choice rotates the cursor. Image preparation already
        // made that choice, and a pre-pinned job never had a tie to break.
        if job.pinned.is_none() {
            self.last_selected_host.clone_from(&name);
        }
        if retain {
            let id = admission.id.clone();
            let first = self.first.contains(&id);
            self.pending_starts.insert(id, (job, first));
        }
        // Only the global queue owns waiting jobs. Host ledgers persist reservations alone.
        for id in ledger.waiting_ids() {
            ledger.withdraw(&id);
        }
        let host = &mut self.hosts.get_mut(&name)?.ledger;
        ledger.take_waiting_notes(host);
        *host = ledger;
        self.first.remove(&admission.id);
        self.forget_waiting_notes(&admission.id);
        Some(PoolAdmission {
            host: name,
            admission,
        })
    }
}

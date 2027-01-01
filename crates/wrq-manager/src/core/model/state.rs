//! Restores durable queue state and applies ledger-wide lifecycle changes.
//! Reconciles saved jobs with local and pool reservations without runner I/O.

use super::{
    confirmed_reclaim_time, memory_cap_for, queued_reason, waiting_for, BTreeMap, Deserialize,
    HostViewInput, Job, Ledger, Phase, Serialize,
};

stored_record! {
    {
        /// The coordinator's queue and placement state.
        #[derive(Debug, Clone)]
    }
    pub struct State as StateRecord : "State" {
        /// Bounded recent container durations; missing in older state files.
        #[serde(default)]
        pub(crate) duration_history: crate::duration_history::DurationHistory,
        #[serde(default)]
        pub pool: Option<wrq_core::Pool>,
        pub ledger: Ledger,
        ~[serde(skip)]
        pub jobs: crate::jobs::Jobs,
        /// Service-level admission obstacles from the last pass, not durable policy.
        #[serde(skip)]
        pub(crate) service_waits: BTreeMap<wrq_core::JobId, String>,
        /// The Forgejo handles already placed, kept in the snapshot that holds their jobs.
        #[serde(default)]
        pub ci_handles: BTreeMap<String, CiHandle>,
        /// Runtime-enrolled elastic hosts persisted across coordinator restarts.
        #[serde(
            default,
            skip_serializing_if = "crate::enrollment::EnrolledHosts::is_empty"
        )]
        pub enrolled_hosts: crate::enrollment::EnrolledHosts,
        #[serde(
            default,
            skip_serializing_if = "crate::forge_adapter::LegacyCi::unassigned"
        )]
        pub(crate) legacy_ci: crate::forge_adapter::LegacyCi,
        /// The disk the run history uses, filled in the snapshot handed to the HTTP readers and
        /// never stored.
        #[serde(skip)]
        pub history: Option<crate::HistoryDisk>,
        /// Latest dry-run elastic group sizing targets, never stored.
        #[serde(skip)]
        pub elastic_targets: Vec<wrq_api::types::ElasticGroupTarget>,
        /// Latest read-only cached peer queues from allowlisted peer sites, never stored.
        #[serde(skip)]
        pub peer_queues: Vec<wrq_api::types::PeerQueueView>,
        /// Durable steal placeholders, accepted peer attempts, refusals, and retained completions.
        #[serde(default)]
        ~[serde(with = "crate::db_records")]
        pub peer_executor: crate::peer_executor::PeerExecutorState,
        /// Durable owner-side stolen-job hand-over and reconnect reconciliation state.
        #[serde(default)]
        ~[serde(with = "crate::db_records")]
        pub peer_owner: crate::peer_owner::PeerOwnerState,
    }
}

/// A placed Forgejo handle: its job and the UTC time a poll last saw it waiting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiHandle {
    pub job: String,
    pub last_seen_ms: u64,
    /// The Job was evicted after a complete poll withdrew it before admission.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) poll_withdrawn: bool,
}

/// How many ended container jobs the ledger keeps: the newest by their end. The ledger is held whole
/// in memory and written whole at each save, so it is bounded; an ended model check is never
/// dropped, since its id is its content and its result is the cache.
pub(crate) const ENDED_KEPT: usize = 500;

/// Test-only override, shared with the service thread in the memory scenario.
#[cfg(test)]
pub(crate) static TEST_ENDED_KEPT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(ENDED_KEPT);

pub(crate) fn ended_kept() -> usize {
    #[cfg(test)]
    {
        TEST_ENDED_KEPT.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(test))]
    {
        ENDED_KEPT
    }
}

impl State {
    /// Recover waiting metadata from Job records when opening an older ledger.
    pub(crate) fn restore_waiting_metadata(&mut self) {
        for job in self.jobs.values() {
            let id = wrq_core::JobId::new(&job.id);
            self.ledger.restore_waiting_name(&id, &job.name);
            if job.phase != Phase::Ended || job.host_lost_cpu_hold {
                let saved = std::cell::OnceCell::new();
                let mib = || *saved.get_or_init(|| job.legacy_log_reserve_mib());
                self.ledger.restore_log_reserve(&id, mib);
                if let Some(pool) = &mut self.pool {
                    pool.restore_log_reserve(&id, mib);
                }
            }
            if job.is_ci() {
                self.ledger.mark_ci(&id);
            }
            if let Some(pool) = &mut self.pool {
                pool.restore_waiting_name(&id, &job.name);
                if job.is_ci() {
                    pool.restore_ci(&id);
                }
                if matches!(job.phase, Phase::Queued | Phase::Running | Phase::Stopping) {
                    pool.update_job_source(&id, job.pool_source(self.legacy_ci.name()));
                }
            }
        }
    }

    /// Restore live pool allocations and invalidate pre-restart lent placement evidence.
    pub(crate) fn restore_pool_allocations(&mut self) -> bool {
        let mut changed = false;
        let local = self.pool.is_none().then_some((None, &mut self.ledger));
        let ledgers = self
            .pool
            .iter_mut()
            .flat_map(|pool| {
                pool.hosts
                    .iter_mut()
                    .map(|(name, host)| (Some(name.as_str()), &mut host.ledger))
            })
            .chain(local);
        for (host, ledger) in ledgers {
            let mut reclaimed = BTreeMap::new();
            for admission in ledger.running().iter().chain(ledger.frozen()) {
                let Some(share) = &admission.tests_pool else {
                    continue;
                };
                let Some(job) = self.jobs.get_mut(&admission.id.to_string()) else {
                    continue;
                };
                if !matches!(job.phase, Phase::Running | Phase::Stopping)
                    || host.is_some_and(|name| job.host.as_deref() != Some(name))
                {
                    continue;
                }
                // The engine may have applied a move after the last saved result.
                // Keep the historical move, but don't trust it until a move succeeds here.
                if share.lent && job.lent_move.is_some() {
                    job.pool_placement_stale
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                if let Some(at) = confirmed_reclaim_time(job, share) {
                    reclaimed.insert(admission.id.clone(), (at > 0).then_some(at));
                }
                if let Some(admitted) = &mut job.admitted {
                    if admitted.pool_lent != share.lent {
                        admitted.pool_lent = share.lent;
                        changed = true;
                    }
                }
            }
            changed |= ledger.restore_reclaimed_load_freeze(&reclaimed);
        }
        changed
    }

    /// Last 20 recorded container durations for this job name, oldest first.
    #[must_use]
    pub fn recent_durations(&self, name: &str) -> &[std::time::Duration] {
        self.duration_history.recent_durations(name)
    }

    pub(crate) fn host_view_input(&self) -> HostViewInput<'_> {
        HostViewInput {
            pool: self.pool.as_ref(),
            ledger: &self.ledger,
            service_waits: &self.service_waits,
            holders: &[],
            estimate_timings: None,
        }
    }

    pub(super) fn job_holds_running_reservation(&self, job: &Job, host: Option<&str>) -> bool {
        host.is_none_or(|name| job.host.as_deref() == Some(name))
            && (matches!(job.phase, Phase::Running | Phase::Stopping)
                || (job.phase == Phase::Ended
                    && (job.host_lost_cpu_hold || self.retains_lost_load_hold(job))))
    }

    /// Release single-host active ledger entries (running or frozen) with no live owning job.
    pub(crate) fn reap_orphaned_ledger_entries(&mut self) -> bool {
        let orphans: Vec<wrq_core::JobId> = self
            .ledger
            .running()
            .iter()
            .chain(self.ledger.frozen())
            .filter(|admission| {
                let key = admission.id.to_string();
                !self
                    .jobs
                    .get(&key)
                    .is_some_and(|job| self.job_holds_running_reservation(job, None))
            })
            .map(|admission| admission.id.clone())
            .collect();
        let mut reaped = false;
        for id in orphans {
            eprintln!("wrq: releasing orphaned running reservation {id}");
            reaped |= self.ledger.finish(&id);
        }
        reaped
    }

    pub(super) fn pool_reservation_is_live(
        &self,
        pool: &wrq_core::Pool,
        key: &str,
        host: Option<&str>,
    ) -> bool {
        self.jobs
            .get(key)
            .is_some_and(|job| self.job_holds_running_reservation(job, host))
            || key
                .strip_prefix("steal:")
                .and_then(|pid| self.peer_executor.placeholders.get(pid))
                .is_some_and(|placeholder| {
                    host.is_none_or(|name| placeholder.host == name)
                        && placeholder.stage.holds_capacity()
                })
            || key
                .strip_prefix("!lost:")
                .and_then(|attempt| pool.retired_placements.get(attempt))
                .is_some_and(|retired| host.is_none_or(|name| retired.host == name))
    }

    /// Release pool host active ledger entries (running or frozen) with no live job, steal
    /// placeholder, or retired placement on that host.
    pub(crate) fn reap_orphaned_pool_entries(&mut self) -> bool {
        let Some(pool) = &self.pool else {
            return false;
        };
        let mut orphans = Vec::new();
        for (name, host) in &pool.hosts {
            let active = host.ledger.running().iter().chain(host.ledger.frozen());
            for admission in active {
                let key = admission.id.to_string();
                if !self.pool_reservation_is_live(pool, &key, Some(name)) {
                    let keep_pool_queue = self.pool_reservation_is_live(pool, &key, None)
                        || self
                            .jobs
                            .get(&key)
                            .is_some_and(|job| job.phase == Phase::Queued);
                    orphans.push((name.clone(), admission.id.clone(), keep_pool_queue));
                }
            }
        }
        if orphans.is_empty() {
            return false;
        }
        let pool = self.pool.as_mut().expect("pool checked above");
        let mut reaped = false;
        for (name, id, keep_pool_queue) in orphans {
            eprintln!("wrq: host {name}: releasing orphaned running reservation {id}");
            if let Some(host) = pool.hosts.get_mut(&name) {
                reaped |= host.ledger.finish(&id);
            }
            if !keep_pool_queue {
                pool.finish(&id);
            }
        }
        reaped
    }

    /// Drop the oldest ended container jobs beyond `keep`; how many went.
    pub(crate) fn forget_ended_beyond(
        &mut self,
        keep: usize,
        root: Option<&std::path::Path>,
    ) -> usize {
        let active_ids: std::collections::HashSet<String> = self
            .ledger
            .running()
            .iter()
            .chain(self.ledger.frozen())
            .map(|a| a.id.to_string())
            .chain(self.pool.iter().flat_map(|pool| {
                pool.hosts.values().flat_map(|host| {
                    host.ledger
                        .running()
                        .iter()
                        .chain(host.ledger.frozen())
                        .map(|a| a.id.to_string())
                })
            }))
            .collect();
        let mut ended: Vec<(u64, &str)> = self
            .jobs
            .values()
            .filter(|job| {
                job.phase == Phase::Ended
                    && job.tla.is_none()
                    && !job.host_lost_cpu_hold
                    && !self.retains_lost_load_hold(job)
                    && !active_ids.contains(&job.id)
            })
            .map(|job| (job.ended_ms.unwrap_or(0), job.id.as_str()))
            .collect();
        let Some(surplus) = ended.len().checked_sub(keep).filter(|n| *n > 0) else {
            return 0;
        };
        ended.sort_unstable();
        let old: Vec<String> = ended
            .into_iter()
            .take(surplus)
            .filter(|(_, id)| {
                // Do not discard the coordinator's proof before the local directory expires.
                self.pool.is_some()
                    || root.is_none_or(|root| {
                        let job = &self.jobs[*id];
                        let numbers = job
                            .attempts
                            .iter()
                            .map(|row| u64::from(row.attempt))
                            .chain([job.attempt_number]);
                        !numbers
                            .map(|n| root.join("attempts").join(job.attempt_id_at(n)))
                            .any(|path| !matches!(path.try_exists(), Ok(false)))
                    })
            })
            .map(|(_, id)| id.to_owned())
            .collect();
        let forgotten = old.len();
        let withdrawn: std::collections::BTreeSet<_> = old
            .into_iter()
            .filter(|id| {
                self.jobs
                    .remove(id)
                    .is_some_and(|job| job.forgejo_poll_withdrawn)
            })
            .collect();
        if !withdrawn.is_empty() {
            for handle in self.ci_handles.values_mut() {
                handle.poll_withdrawn |= withdrawn.contains(&handle.job);
            }
        }
        forgotten
    }

    pub(crate) fn waiting_ids(&self) -> Vec<wrq_core::JobId> {
        self.host_view_input().waiting_ids()
    }

    /// What a waiting job cannot get yet: the ledger's reason on a single host, and on a pool
    /// the reason on each host that has one.
    pub(crate) fn waiting_for(&self, id: &wrq_core::JobId) -> Option<String> {
        let selected = self
            .pool
            .as_ref()
            .and_then(|_| self.jobs.get(&id.to_string())?.image_host());
        waiting_for(&self.ledger, self.pool.as_ref(), id, None, selected)
    }

    pub(crate) fn queued_reason(&self, job: &Job) -> Option<String> {
        queued_reason(&self.ledger, self.pool.as_ref(), &self.service_waits, job)
    }

    pub(crate) fn queued_tmpfs_memory_mib(&self, job: &Job) -> Option<u64> {
        let id = wrq_core::JobId::new(&job.id);
        self.pool.as_ref().map_or_else(
            || self.ledger.queued_tmpfs_memory_mib(&id),
            |pool| pool.queued_tmpfs_memory_mib(&id),
        )
    }

    /// What the host's container memory cap did to `job`: `None` for a TLA or Quint job, a job within
    /// the cap and a host without one. A job that started keeps the limit it started with, so a
    /// reload of the cap does not rewrite what it ran under.
    pub(crate) fn memory_cap(&self, job: &Job) -> Option<wrq_core::MemoryCap> {
        memory_cap_for(&self.ledger, self.pool.as_ref(), job)
    }

    pub(crate) fn withdraw(&mut self, id: &wrq_core::JobId) {
        if let Some(pool) = &mut self.pool {
            pool.withdraw(id);
        } else {
            self.ledger.withdraw(id);
        }
    }

    /// A terminal host-lost job still owns its load hold until runner cleanup is confirmed.
    pub(crate) fn retains_lost_load_hold(&self, job: &Job) -> bool {
        job.contact == wrq_core::JobContact::HostLost
            && self
                .pool
                .as_ref()
                .and_then(|pool| pool.hosts.get(job.host.as_deref()?))
                .is_some_and(|host| {
                    host.ledger
                        .load_frozen_pct(&wrq_core::JobId::new(&job.id))
                        .is_some()
                })
    }

    pub(crate) fn finish(&mut self, id: &wrq_core::JobId) {
        if let Some(pool) = &mut self.pool {
            pool.finish(id);
        } else if self.ledger.finish(id) {
            self.ledger.record_overbooking(crate::service::now());
        }
    }

    /// Hold a waiting job, wherever the queue is.
    pub(crate) fn hold(&mut self, id: &wrq_core::JobId, held: bool) -> bool {
        match (&mut self.pool, held) {
            (Some(pool), true) => pool.hold(id),
            (Some(pool), false) => pool.release(id),
            (None, true) => self.ledger.hold(id),
            (None, false) => self.ledger.release(id),
        }
    }

    /// The hold of the whole queue, wherever the queue is.
    pub(crate) fn queue_hold(&self) -> Option<&wrq_core::QueueHold> {
        self.pool
            .as_ref()
            .map_or_else(|| self.ledger.queue_hold(), wrq_core::Pool::queue_hold)
    }

    /// Hold the whole queue (`Some`) or release it (`None`).
    pub(crate) fn set_queue_hold(&mut self, hold: Option<wrq_core::QueueHold>) {
        self.ledger.deploy_hold_limit_minutes = None;
        match (&mut self.pool, hold) {
            (Some(pool), Some(hold)) => pool.hold_queue(hold),
            (Some(pool), None) => drop(pool.release_queue()),
            (None, Some(hold)) => self.ledger.hold_queue(hold),
            (None, None) => drop(self.ledger.release_queue()),
        }
    }

    /// Freeze (or ask to unfreeze) a job on the host that runs it.
    pub(crate) fn freeze(&mut self, id: &wrq_core::JobId, frozen: bool) -> bool {
        match (&mut self.pool, frozen) {
            (Some(pool), true) => pool.freeze(id),
            (Some(pool), false) => pool.unfreeze(id),
            (None, true) => self.ledger.freeze_pending(id),
            (None, false) => self.ledger.unfreeze(id),
        }
    }

    /// The jobs that took their CPUs again.
    pub(crate) fn thaw_ready(&mut self) -> Vec<wrq_core::JobId> {
        self.pool
            .as_mut()
            .map_or_else(|| self.ledger.thaw_ready(), wrq_core::Pool::thaw_ready)
    }

    pub(crate) fn reprioritize(&mut self, id: &wrq_core::JobId, priority: i32) -> bool {
        self.pool.as_mut().map_or_else(
            || self.ledger.reprioritize(id, priority),
            |pool| pool.reprioritize(id, priority),
        )
    }
}

pub(crate) fn image_reports(
    ledger: &Ledger,
    pool: Option<&wrq_core::Pool>,
    host: &str,
) -> std::collections::BTreeMap<String, wrq_core::ImageReport> {
    let mut reports = std::collections::BTreeMap::new();
    if let Some(report) = &ledger.image_report {
        reports.insert(host.to_owned(), report.clone());
    }
    if let Some(pool) = pool {
        reports.extend(
            pool.hosts
                .iter()
                .filter_map(|(name, host)| Some((name.clone(), host.ledger.image_report.clone()?))),
        );
    }
    reports
}

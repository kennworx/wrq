//! Pure request decisions over durable state. Runner work is driven separately by the service.
use crate::forge_adapter::ForgeStartup;
use crate::{ArchiveLimits, Job, Progress, Request, Response, State, Store};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use wrq_core::{HostConfig, JobId, Ledger, UnixMillis};
use wrq_runner::{Attempt, Outcome, Pause, PauseKind, Phase};

mod listing;
use listing::in_scope;
pub(crate) use listing::{listing_main_service, snapshot_ls, snapshot_status};
mod images;
pub(crate) use images::{check_image_host, image_pool_host};
mod controls;
mod observations;
mod requests;
mod retention;

#[derive(Debug, thiserror::Error)]
#[error("load the ledger in {}: {source:#}", root.display())]
struct LedgerLoadError {
    root: PathBuf,
    source: anyhow::Error,
}

#[cfg(test)]
#[path = "tests/handle_measurement_tests.rs"]
mod handle_measurement_tests;

#[cfg(test)]
thread_local! { pub(crate) static TEST_CLONES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
thread_local! { pub(crate) static TEST_STATE_SERIALIZATIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }

pub(crate) fn check_protocol(version: u32) -> Result<()> {
    ensure!(
        wrq_core::accepts(version),
        "protocol mismatch: client {}, coordinator {}; update the {} to protocol {}",
        version,
        wrq_core::PROTOCOL_VERSION,
        if version > wrq_core::PROTOCOL_VERSION {
            "coordinator"
        } else {
            "client"
        },
        version.max(wrq_core::PROTOCOL_VERSION)
    );
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("only a queued job can change priority")]
pub(crate) struct PriorityConflict;

#[derive(Default)]
pub(crate) struct LeaseDeadlines(HashMap<(String, String), UnixMillis>);

impl LeaseDeadlines {
    pub(crate) fn renew_until(&mut self, id: &str, lease: &str, deadline: UnixMillis) {
        self.0.insert((id.to_owned(), lease.to_owned()), deadline);
    }

    pub(crate) fn deadline(&self, id: &str, lease: &str) -> Option<UnixMillis> {
        self.0.get(&(id.to_owned(), lease.to_owned())).copied()
    }

    pub(crate) fn remove(&mut self, id: &str, lease: &str) {
        self.0.remove(&(id.to_owned(), lease.to_owned()));
    }
}

/// The sole writer of queue state. Each successful mutating request has committed before reply.
pub struct Manager<S> {
    /// Last committed snapshot.
    pub state: State,
    pub(crate) store: crate::store_metrics::SaveMetrics<S>,
    pub(crate) root: PathBuf,
    pub(crate) lease_grace: Duration,
    pub(crate) lease_deadlines: LeaseDeadlines,
    pub(crate) lease_revision: u64,
    pub(crate) base_preview: std::sync::Weak<()>,
    pub(crate) base_prune_apply: std::sync::Weak<()>,
    pub(crate) job_image_apply: std::sync::Weak<()>,
    pub(crate) job_image_task: crate::image_sweep::JobImageTask,
    pub(crate) local_runner: Option<std::sync::Arc<wrq_runner::Runner>>,
    pub(crate) pool_fence: crate::pool_image_fence::PoolFence,
    pub(crate) elastic_dry_run: crate::elastic_dry_run::ElasticDryRunTracker,
    pub(crate) pool_reclaims: crate::pool_reclaim::Reclaims,
    pub(crate) reclaim_deadlines: crate::lend_reclaim::Deadlines,
    pub(crate) deferred_intake: Option<crate::pool_image_fence::Deferred<S>>,
    /// Limits enforced independently of the submitting client.
    pub limits: ArchiveLimits,
    /// Pool runner clients shared by operator requests and the scheduling loop.
    pub(crate) runners: crate::runner_transport::Runners,
    /// Excludes combined-service admission from image removal and maintenance.
    pub(crate) admission_lock: std::sync::Arc<std::sync::RwLock<()>>,
    pub(crate) upkeep_admission_used: bool,
    pub(crate) admission_wait: Option<crate::service::AdmissionWait>,
    pub(crate) upkeep_controls: std::collections::BTreeSet<String>,
    // A dispatched start holds a clone even before its thread acquires admission_lock.
    pub(crate) dispatched_starts: std::sync::Arc<()>,
    pub(crate) switch_backup_guard: Option<std::fs::File>,
    pub(crate) image_checks: crate::image_admission::Checks,
    pub(crate) last_sample_refresh_ms: Option<UnixMillis>,
    pub(crate) background_wake: Option<std::sync::mpsc::Sender<()>>,
    /// Authenticated delivery hints, never job data or authority to start a job.
    pub(crate) forge_wakes: std::collections::BTreeSet<String>,
    pub(crate) inventory: BTreeMap<String, crate::pool_service::Inventory>,
    pub(crate) queued_image_epoch: std::sync::Arc<std::sync::Mutex<u64>>,
    /// Host served by the combined service, when configured.
    pub(crate) local_host: Option<String>,
    /// Runner answers a request met while it ran, as (host, time): contact outlives a request that
    /// is refused and rolled back.
    pub(crate) answered: Vec<(String, u64)>,
    /// Per host, the last `runner-retain` reply's coverage. Kept in memory only: after a restart
    /// the first snapshot of each host carries none.
    pub(crate) coverage: BTreeMap<String, wrq_runner::Coverage>,
    last_archive_sweep: Option<retention::IdleSweep>,
    /// Jobs version of a complete idle retention pass and whether every candidate
    /// had a cached version. Only reusable while the dispatched snapshots still match.
    pub(crate) retention_scan: Option<(u64, bool)>,
    /// Last dispatched retention snapshot per host, invalidated on failed delivery.
    pub(crate) last_retention: BTreeMap<
        String,
        (
            std::time::Instant,
            std::sync::Arc<crate::runner_transport::RunnerRequest>,
        ),
    >,
    /// Instance and model fence support from the host's last valid info reply.
    pub(crate) model_runners: BTreeMap<String, (Option<String>, bool)>,
    /// Lease-capable instance and fenced successor support from the last valid info reply.
    pub(crate) lease_runners: BTreeMap<String, (String, bool)>,
    /// Capable runner instances from the last valid info reply per host.
    pub(crate) start_fence_runners: BTreeMap<String, String>,
    pub(crate) start_proofs: crate::start_confirmation::ProofCalls,
    /// Runner instances observed while an info probe could still be in flight.
    pub(crate) model_info_contact: BTreeMap<String, std::collections::BTreeSet<String>>,
    /// Most recently verified policies, discarded on a failed contact or restart.
    pub(crate) retention_policies: BTreeMap<String, crate::historical_log::RetentionPolicy>,
    /// Runner versions or observed absence by host and cached attempt, rebuilt after restart.
    pub(crate) cached_attempts:
        BTreeMap<String, BTreeMap<String, crate::runner_transport::AttemptVersion>>,
    /// Last job id considered in the rotating pool retention batch.
    pub(crate) retention_after: Option<String>,
    /// The host config file a `reload` reads again; none when the service has no single one.
    pub(crate) config_path: Option<PathBuf>,
    /// While the start reconciles the running jobs with Docker: how many it checks. Requests are
    /// answered meanwhile, with this said; nothing is admitted until it is `None`.
    pub recovering: Option<usize>,
    pub(crate) recovery_checked: Option<usize>,
    /// The service's shared queue publisher, once the working ledger is public.
    pub(crate) list_snapshots: Option<std::sync::Arc<std::sync::Mutex<crate::http::ListSnapshots>>>,
    /// Private recovery cannot prune files that the committed ledger may still reference.
    pub(crate) defer_artifact_pruning: bool,
    /// The cpuset each lent borrower's containers were last moved to, and why the last try failed,
    /// kept only in memory: a borrower not listed, or listed with a failure, is moved again.
    pub(crate) lent_moves: BTreeMap<String, (Vec<wrq_core::CpuId>, Option<String>)>,
    /// Starts staged by this process. Only these have known move history for skipping updates.
    pub(crate) lent_starts: std::collections::BTreeSet<String>,
    /// Last observed Forgejo repository lookup status, kept only in memory.
    pub(crate) forgejo_status: Option<String>,
    pub(crate) forge: &'static dyn crate::forge_adapter::ForgeLifecycle,
    pub(crate) forgejo_ends: crate::forgejo_conclusion::Pending,
    /// The newer version a `reload` found in the volume: the service stops and switches to it.
    pub(crate) switching_to: Option<String>,
    /// History keys awaiting the ledger commit that makes receipt eviction safe.
    pub(crate) pending_history: Vec<crate::RunKey>,
    /// Poll observations that changed the state and are not saved yet: [`Manager::save_when_due`]
    /// saves them within [`SAVE_POLLS_EVERY`], and any save clears it.
    pub(crate) unsaved: bool,
    /// A non-progress change, or a failed save, needs a retry on the next loop pass.
    pub(crate) urgent_unsaved: bool,
    /// When the state was last saved by the loop, in Unix milliseconds.
    pub(crate) saved_ms: UnixMillis,
    /// Counts the saves and the requests that may change the queue, so a copy of the state taken
    /// at an earlier count is known to be old.
    pub(crate) revision: u64,
    /// The metric store beside the coordinator's store; none when it cannot be opened.
    pub(crate) samples: Option<std::sync::Mutex<crate::sample_store::SqliteSampleStore>>,
}

/// How long a poll observation that moved no phase, fault or level may wait to be saved. The state
/// is one JSON document, so a save costs in proportion to every job the ledger holds; a
/// crash within this time can lose progress; transitions are saved immediately.
pub(crate) const SAVE_POLLS_EVERY: Duration = Duration::from_secs(60);

impl<S: Store> Manager<S> {
    pub(crate) fn runner_client(
        &self,
        host: &str,
    ) -> Result<&std::sync::Arc<dyn crate::runner_transport::RunnerClient>> {
        self.runners
            .get(host)
            .with_context(|| format!("no runner registered for host {host}"))
    }

    /// Last verified policy for a reachable host, or unknown for older or unreachable runners.
    #[cfg(test)]
    pub(crate) fn retention_policy(
        &self,
        host: &str,
    ) -> Option<&crate::historical_log::RetentionPolicy> {
        self.retention_policies.get(host)
    }

    pub(crate) fn job_by_id(&self, id: &str) -> Result<Option<std::sync::Arc<Job>>> {
        self.store.job_by_id(id, self.state.jobs.shared(id))
    }

    /// Open durable state. The configured host limits apply to future admissions after restart.
    pub fn open(store: S, root: PathBuf, config: HostConfig, grace_ms: u64) -> Result<Self> {
        Self::open_with_forge(store, root, config.into(), grace_ms)
    }

    pub(crate) fn open_with_forge(
        store: S,
        root: PathBuf,
        startup: ForgeStartup<HostConfig>,
        grace_ms: u64,
    ) -> Result<Self> {
        Self::open_with_samples(
            store,
            root,
            startup,
            grace_ms,
            crate::sample_store::open_beside,
        )
    }

    pub(crate) fn open_with_samples(
        store: S,
        root: PathBuf,
        startup: ForgeStartup<HostConfig>,
        grace_ms: u64,
        open_samples: impl FnOnce(
            &Path,
        )
            -> Option<std::sync::Mutex<crate::sample_store::SqliteSampleStore>>,
    ) -> Result<Self> {
        let ForgeStartup { config, forge } = startup;
        let mut state = store
            .load()
            .map_err(|source| LedgerLoadError {
                root: root.clone(),
                source,
            })?
            .unwrap_or_else(|| State {
                duration_history: crate::duration_history::DurationHistory::default(),
                pool: None,
                ledger: Ledger::new(config.clone()),
                jobs: crate::jobs::Jobs::default(),
                ci_handles: BTreeMap::new(),
                enrolled_hosts: Default::default(),
                elastic_targets: Vec::new(),
                peer_queues: Vec::new(),
                peer_executor: Default::default(),
                peer_owner: Default::default(),
                legacy_ci: crate::forge_adapter::LegacyCi::Unassigned,
                history: None,
                service_waits: Default::default(),
            });
        state.assign_legacy_ci();
        let mut forgot = false;
        if state.pool.is_none() {
            forgot |= state.reap_orphaned_ledger_entries();
        }
        let config_changed = crate::reload::validate_launch_cpus(&state, &config).map_or_else(
            |error| {
                eprintln!("wrq: startup config refused; keeping saved config: {error}");
                false
            },
            |()| state.ledger.config() != &config,
        );
        let revoked = if state.pool.is_none() && config_changed {
            crate::github::revoked_kvm_jobs(&state, |_| Some((&config, None)))
        } else {
            Vec::new()
        };
        if config_changed {
            state.ledger.reload(config);
            state.assign_legacy_ci();
        }
        state.restore_waiting_metadata();
        for id in state.waiting_ids() {
            if let Some(job) = state.jobs.get_mut(&id.to_string()) {
                crate::image_admission::forget_build_wait(job);
            }
        }
        let sizes: Vec<_> = state
            .jobs
            .iter()
            .filter_map(|(id, job)| {
                (job.size.is_none() && job.tla.is_some())
                    .then(|| state.ledger.queued_size(&JobId::new(&job.id)))
                    .flatten()
                    .map(|size| (id.clone(), size))
            })
            .collect();
        let changed_sizes = !sizes.is_empty();
        for (id, size) in sizes {
            if let Some(job) = state.jobs.get_mut(&id) {
                job.size = Some(size);
            }
        }
        forgot |= state.forget_ended_beyond(crate::model::ended_kept(), Some(&root)) > 0;
        forgot |= state.restore_pool_allocations();
        forgot |= crate::level_facts::restore(&store, &mut state)?;
        // An attempt that ended before its lines were counted: count them once, here.
        let counts: Vec<_> = state
            .jobs
            .iter()
            .filter_map(|(id, job)| {
                (job.phase == Phase::Ended
                    && job.attempt.as_ref().is_some_and(|a| a.log_lines.is_none()))
                .then(|| crate::http_logs::count(&root, &job.attempt_id()))
                .flatten()
                .map(|count| (id.clone(), count))
            })
            .collect();
        for (id, count) in counts {
            if let Some(attempt) = state.jobs.get_mut(&id).and_then(|job| job.attempt.as_mut()) {
                attempt.log_lines = Some(count);
                forgot = true;
            }
        }
        crate::store_metrics::report_breakdown(&state);
        let mut lease_deadlines = LeaseDeadlines::default();
        let now = crate::service::now_unix();
        let lease_grace = Duration::from_millis(grace_ms);
        // Refreshes from unchanged polls may not have reached disk. Give every handle a full
        // grace after restart, accepting that a gone handle can be kept ten minutes longer.
        for handle in state.ci_handles.values_mut() {
            handle.last_seen_ms = now.as_millis();
        }
        for job in state
            .jobs
            .values()
            .filter(|job| !matches!(job.phase, Phase::Ended | Phase::Paused | Phase::Stopping))
        {
            if let Some(lease) = &job.lease {
                let window = Duration::from_millis(job.lease_window_ms.unwrap_or_default());
                lease_deadlines.renew_until(
                    &job.id,
                    lease,
                    now.saturating_add(lease_grace.max(window)),
                );
            }
        }
        let samples = open_samples(&root);
        let mut manager = Self {
            state,
            store: crate::store_metrics::SaveMetrics::new(store),
            samples,
            root,
            lease_grace,
            lease_deadlines,
            lease_revision: 0,
            base_preview: Default::default(),
            base_prune_apply: Default::default(),
            job_image_apply: Default::default(),
            job_image_task: Default::default(),
            local_runner: None,
            pool_fence: Default::default(),
            elastic_dry_run: Default::default(),
            pool_reclaims: Default::default(),
            reclaim_deadlines: Default::default(),
            deferred_intake: None,
            limits: ArchiveLimits::default(),
            runners: crate::runner_transport::Runners::new(),
            admission_lock: std::sync::Arc::new(std::sync::RwLock::new(())),
            upkeep_admission_used: false,
            admission_wait: None,
            upkeep_controls: Default::default(),
            dispatched_starts: std::sync::Arc::default(),
            switch_backup_guard: None,
            image_checks: Default::default(),
            last_sample_refresh_ms: None,
            queued_image_epoch: Default::default(),
            local_host: None,
            answered: Vec::new(),
            coverage: BTreeMap::new(),
            last_archive_sweep: None,
            retention_scan: None,
            last_retention: BTreeMap::new(),
            background_wake: None,
            forge_wakes: std::collections::BTreeSet::new(),
            inventory: BTreeMap::new(),
            model_runners: BTreeMap::new(),
            lease_runners: BTreeMap::new(),
            start_fence_runners: BTreeMap::new(),
            start_proofs: BTreeMap::new(),
            model_info_contact: BTreeMap::new(),
            retention_policies: BTreeMap::new(),
            cached_attempts: BTreeMap::new(),
            retention_after: None,
            config_path: None,
            recovering: None,
            recovery_checked: None,
            list_snapshots: None,
            defer_artifact_pruning: false,
            lent_moves: BTreeMap::new(),
            lent_starts: std::collections::BTreeSet::new(),
            forgejo_status: None,
            forge,
            forgejo_ends: Default::default(),
            switching_to: None,
            pending_history: Vec::new(),
            unsaved: forgot || config_changed || changed_sizes,
            urgent_unsaved: forgot || config_changed || changed_sizes,
            saved_ms: UnixMillis::default(),
            revision: 0,
        };
        manager.withdraw_revoked_kvm_jobs(revoked, now)?;
        Ok(manager)
    }

    /// Save the state now.
    pub(crate) fn save_now(&mut self, now: u64, cause: &'static str) -> Result<()> {
        self.state
            .forget_ended_beyond(crate::model::ended_kept(), Some(&self.root));
        self.urgent_unsaved = true;
        self.unsaved = true;
        let timing = self
            .admission_wait
            .as_ref()
            .map(|_| crate::upkeep_journal::Timing::start("state save during admission wait"));
        let saved = self.store.save_as(&self.state, cause);
        if let Some(timing) = timing {
            timing.finish(0);
        }
        saved?;
        self.revision += 1;
        self.unsaved = false;
        self.urgent_unsaved = false;
        self.saved_ms = UnixMillis::from_millis(now);
        // A failed save leaves these keys for the next successful save, including a timer retry.
        while let Some(key) = self.pending_history.pop() {
            if let Err(error) = self.retain_history(&key) {
                // Maintenance cannot roll back a committed settlement.
                self.pending_history.push(key);
                eprintln!("wrq: could not trim run history: {error:#}");
                break;
            }
        }
        Ok(())
    }

    /// Save when the loop changed something that cannot wait (`urgent`), or when poll observations
    /// have waited [`SAVE_POLLS_EVERY`]; otherwise leave the store alone.
    pub(crate) fn save_when_due(&mut self, urgent: bool, now: u64) -> Result<()> {
        self.store.report(now);
        if urgent
            || self.urgent_unsaved
            || (self.unsaved
                && UnixMillis::from_millis(now).saturating_duration_since(self.saved_ms)
                    >= SAVE_POLLS_EVERY)
        {
            self.save_now(now, if urgent { "admission" } else { "timer" })?;
            self.evict_old_ended_jobs(crate::store::MAX_IN_MEMORY_ENDED);
        }
        if !self.unsaved {
            if let Err(error) = crate::image_fence::intake(self, false) {
                eprintln!("wrq: could not release image intake reservation: {error:#}");
            }
        }
        Ok(())
    }
}

pub(crate) fn valid_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "invalid job id"
    );
    Ok(())
}

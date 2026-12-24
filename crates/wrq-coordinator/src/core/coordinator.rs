//! Pure request decisions over durable state. Runner work is driven separately by the service.
use crate::forge_adapter::ForgeStartup;
use crate::{ArchiveLimits, Job, Progress, Request, Response, State, Store};
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    time::Instant,
};
use wrq_core::{HostConfig, JobId, Ledger};
use wrq_runner::{Attempt, Outcome, Pause, PauseKind, Phase};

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

fn in_scope(job: &Job, request: &Request) -> bool {
    (request.verb != "ls-active"
        || matches!(job.phase, Phase::Queued | Phase::Running | Phase::Stopping))
        && request.id.as_ref().is_none_or(|id| id == &job.id)
        && request.worktree.as_ref().is_none_or(|worktree| {
            worktree == &job.source.worktree
                || job
                    .references
                    .iter()
                    .any(|reference| worktree == &reference.source.worktree)
        })
}

const STATUS_LEVEL_LIMIT: usize = 32;
const STATUS_LEVEL_BYTES: usize = 32 * 1024;

fn bound_status_series(reply: &mut Response) -> Result<()> {
    for job in &mut reply.jobs {
        if let Some(attempt) = &mut job.attempt {
            let mut bytes = 2_usize;
            let mut kept = 0;
            for level in attempt.level_series.iter().rev().take(STATUS_LEVEL_LIMIT) {
                let cost = serde_json::to_vec(level)?.len() + 1;
                if bytes.saturating_add(cost) > STATUS_LEVEL_BYTES {
                    break;
                }
                bytes += cost;
                kept += 1;
            }
            let omitted = attempt.level_series.len() - kept;
            if omitted > 0 {
                attempt.level_series.drain(..omitted);
                reply.truncated = true;
            }
        }
    }
    Ok(())
}

fn order_list_jobs(jobs: &mut Vec<&Job>, request: &Request, reply: &mut Response) {
    if request.bounded_status {
        let mut counts = std::collections::BTreeMap::new();
        for job in jobs.iter() {
            let phase = match job.reported_phase() {
                wrq_runner::Phase::Queued => "queued",
                wrq_runner::Phase::Running => "running",
                wrq_runner::Phase::Stopping => "stopping",
                wrq_runner::Phase::Paused => "paused",
                wrq_runner::Phase::Ended => "ended",
            };
            *counts.entry(phase.to_owned()).or_insert(0) += 1;
        }
        reply.job_counts = Some(counts);
        jobs.sort_by_key(|job| {
            (
                job.phase == wrq_runner::Phase::Ended,
                std::cmp::Reverse(job.ended_ms.unwrap_or(job.submitted_ms)),
                job.id.clone(),
            )
        });
        let active = jobs
            .iter()
            .take_while(|job| job.phase != wrq_runner::Phase::Ended)
            .count();
        jobs.truncate(active.saturating_add(100));
    } else {
        jobs.sort_by_key(|job| {
            (
                job.submitted_in(request.worktree.as_deref()),
                job.id.clone(),
            )
        });
    }
}

fn finish_status(request: &Request, reply: &mut Response) -> Result<()> {
    if request.http_status {
        bound_status_series(reply)?;
    }
    if request.bounded_status {
        // Leave room for the generated response envelope; never discard an active job.
        let mut bytes = serde_json::to_vec(reply)?.len();
        while bytes > 1_000_000
            && reply
                .jobs
                .last()
                .is_some_and(|job| job.phase == wrq_runner::Phase::Ended)
        {
            let job = reply.jobs.pop().expect("last job exists");
            bytes = bytes.saturating_sub(serde_json::to_vec(&job)?.len() + 1);
        }
    }
    Ok(())
}

pub(crate) fn listing_main_service(job: &Job) -> String {
    wrq_core::JobFile::parse_saved(&job.job_file)
        .ok()
        .and_then(|file| file.job(&job.name).ok().cloned())
        .filter(|job| !job.sidecars.is_empty())
        .map_or_else(String::new, |job| job.service)
}

fn listed_public(
    job: &Job,
    request: &Request,
    pool: Option<&wrq_core::Pool>,
    ledger: &wrq_core::Ledger,
) -> Job {
    let mut public = job.public();
    public.original_selection = job.saved_selection();
    public.lent_placement = job.lent_placement(ledger).map(str::to_owned);
    if request.verb == "ls" && request.id.is_some() {
        public.main_service = Some(listing_main_service(job));
    }
    public.host_state = job.host.as_ref().and_then(|host| {
        pool.map_or_else(
            || Some("up".to_owned()),
            |pool| pool.host_state(host).map(|state| state.name().to_owned()),
        )
    });
    if let Some(reference) = job
        .references
        .iter()
        .filter(|reference| request.worktree.as_deref() == Some(reference.source.worktree.as_str()))
        .max_by_key(|reference| reference.submitted_ms.unwrap_or(job.submitted_ms))
    {
        public.source = job.source.with_reference(&reference.source);
        public.name.clone_from(&reference.name);
    }
    public
}

pub(crate) fn snapshot_ls(
    snapshot: &crate::jobs::ListSnapshot,
    request: &Request,
) -> Result<Response> {
    check_protocol(request.version)?;
    let mut jobs: Vec<_> = snapshot
        .client_jobs
        .iter()
        .filter(|job| in_scope(job, request))
        .collect();
    jobs.sort_by_key(|job| {
        (
            job.submitted_in(request.worktree.as_deref()),
            job.id.clone(),
        )
    });
    let mut response = Response {
        version: request.version,
        snapshot_age_ms: Some(snapshot.age_ms()),
        queue_hold: snapshot
            .pool
            .as_ref()
            .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
            .cloned(),
        jobs: jobs
            .into_iter()
            .map(|job| {
                let mut public =
                    listed_public(job, request, snapshot.pool.as_ref(), &snapshot.ledger);
                if request.id.is_some() && job.phase == Phase::Queued {
                    public.progress = Some(snapshot.queued_progress(job));
                }
                public
            })
            .collect(),
        ..Response::default()
    };
    crate::client_waiting::attach(
        &mut response,
        &snapshot.waiting,
        snapshot.pool.as_ref(),
        crate::client_waiting::RESPONSE_LIMIT,
    )?;
    Ok(response)
}

pub(crate) fn snapshot_status(
    snapshot: &crate::jobs::ListSnapshot,
    request: &Request,
    host: &str,
) -> Result<Response> {
    check_protocol(request.version)?;
    let mut reply = Response {
        version: request.version,
        snapshot_age_ms: Some(snapshot.age_ms()),
        queue_hold: snapshot
            .pool
            .as_ref()
            .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
            .cloned(),
        recovering: snapshot.recovering,
        recovery_checked: snapshot.recovery_checked,
        image_reports: crate::model::image_reports(&snapshot.ledger, snapshot.pool.as_ref(), host),
        ..Response::default()
    };
    let ledger = &snapshot.ledger;
    let pool = snapshot.pool.as_ref();
    let mut jobs: Vec<_> = snapshot
        .client_jobs
        .iter()
        .map(AsRef::as_ref)
        .filter(|job| in_scope(job, request))
        .collect();
    order_list_jobs(&mut jobs, request, &mut reply);
    reply.jobs = jobs
        .into_iter()
        .map(|job| {
            let mut public = listed_public(job, request, pool, ledger);
            public.forgejo = snapshot
                .forge_names
                .source(job.forgejo.as_ref(), request.id.is_some());
            let mut progress = if job.phase == Phase::Queued {
                snapshot.queued_progress(job)
            } else {
                Progress::default()
            };
            progress.memory_cap = crate::model::memory_cap_for(ledger, pool, job);
            crate::progress::running_tla_progress(job, ledger, pool, &mut progress);
            public.progress = Some(progress);
            public
        })
        .collect();
    finish_status(request, &mut reply)?;
    crate::client_waiting::attach(
        &mut reply,
        &snapshot.waiting,
        pool,
        crate::client_waiting::RESPONSE_LIMIT,
    )?;
    Ok(reply)
}

#[derive(Debug, thiserror::Error)]
#[error("only a queued job can change priority")]
pub(crate) struct PriorityConflict;

#[derive(Default)]
pub(crate) struct LeaseDeadlines(HashMap<(String, String), u64>);

impl LeaseDeadlines {
    pub(crate) fn renew(&mut self, id: &str, lease: &str, now: u64, window: u64) {
        self.0.insert(
            (id.to_owned(), lease.to_owned()),
            now.saturating_add(window),
        );
    }

    pub(crate) fn deadline(&self, id: &str, lease: &str) -> Option<u64> {
        self.0.get(&(id.to_owned(), lease.to_owned())).copied()
    }

    pub(crate) fn remove(&mut self, id: &str, lease: &str) {
        self.0.remove(&(id.to_owned(), lease.to_owned()));
    }
}

/// The sole writer of queue state. Each successful mutating request has committed before reply.
pub struct Coordinator<S> {
    /// Last committed snapshot.
    pub state: State,
    pub(crate) store: crate::store_metrics::SaveMetrics<S>,
    pub(crate) root: PathBuf,
    pub(crate) grace_ms: u64,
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
    /// The pool's runner clients, for the calls a request makes itself; a host without one is
    /// reached through its Docker context.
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
    pub(crate) last_sample_refresh_ms: Option<u64>,
    pub(crate) queued_image_epoch: std::sync::Arc<std::sync::Mutex<u64>>,
    /// Host served by the combined service, when configured.
    pub(crate) local_host: Option<String>,
    /// Runner answers a request met while it ran, as (host, time): contact outlives a request that
    /// is refused and rolled back.
    pub(crate) answered: Vec<(String, u64)>,
    /// Per host, the last `runner-retain` reply's coverage. Kept in memory only: after a restart
    /// the first snapshot of each host carries none.
    pub(crate) coverage: BTreeMap<String, wrq_runner::Coverage>,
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
    /// Poll observations that changed the state and are not saved yet: [`Coordinator::save_when_due`]
    /// saves them within [`SAVE_POLLS_EVERY_MS`], and any save clears it.
    pub(crate) unsaved: bool,
    /// A non-progress change, or a failed save, needs a retry on the next loop pass.
    pub(crate) urgent_unsaved: bool,
    /// When the state was last saved by the loop, in Unix milliseconds.
    pub(crate) saved_ms: u64,
    /// Counts the saves and the requests that may change the queue, so a copy of the state taken
    /// at an earlier count is known to be old.
    pub(crate) revision: u64,
    /// The metric store beside the coordinator's store; none when it cannot be opened.
    pub(crate) samples: Option<std::sync::Mutex<crate::sample_store::SqliteSampleStore>>,
}

/// How long a poll observation that moved no phase, fault or level may wait to be saved. The state
/// is one JSON document, so a save costs in proportion to every job the ledger holds; a
/// crash within this time can lose progress; transitions are saved immediately.
pub(crate) const SAVE_POLLS_EVERY_MS: u64 = 60_000;

pub(crate) fn image_pool_host<'a>(
    pool: &'a wrq_core::Pool,
    request: &'a Request,
) -> Result<&'a str> {
    let names = || pool.hosts.keys().cloned().collect::<Vec<_>>().join(", ");
    if let Some(host) = request.host.as_deref() {
        ensure!(
            pool.hosts.contains_key(host),
            "unknown host {host}; hosts: {}",
            names()
        );
        Ok(host)
    } else {
        ensure!(pool.hosts.len() == 1, "select a host; hosts: {}", names());
        Ok(pool.hosts.keys().next().context("pool has no host")?)
    }
}

pub(crate) fn check_image_host(
    reply: &crate::runner_transport::RunnerReply,
    expected: &str,
) -> Result<()> {
    let actual = reply
        .host
        .as_deref()
        .context("unsupported: runner did not identify its host")?;
    anyhow::ensure!(
        actual == expected,
        "runner host mismatch: expected {expected}, actual {actual}"
    );
    Ok(())
}

impl<S: Store> Coordinator<S> {
    /// Read an image inventory on the named pool host's runner.
    pub fn inventory_from_runner(&self, name: &str) -> Result<wrq_runner::ImageInventory> {
        let pool = self
            .state
            .pool
            .as_ref()
            .context("coordinator has no pool")?;
        let host = pool.hosts.get(name).with_context(|| {
            format!(
                "unknown host {name}; hosts: {}",
                pool.hosts.keys().cloned().collect::<Vec<_>>().join(", ")
            )
        })?;
        let client =
            self.runners.get(name).cloned().unwrap_or_else(|| {
                std::sync::Arc::new(crate::runner_transport::Remote::from(host))
            });
        let reply = client.call(&crate::runner_transport::RunnerRequest::new(
            "runner-images-inventory",
            "images",
        ))?;
        check_image_host(&reply, name)?;
        reply
            .image_inventory
            .context("unsupported: runner returned no image inventory")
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
        let now = crate::service::now();
        // Refreshes from unchanged polls may not have reached disk. Give every handle a full
        // grace after restart, accepting that a gone handle can be kept ten minutes longer.
        for handle in state.ci_handles.values_mut() {
            handle.last_seen_ms = now;
        }
        for job in state
            .jobs
            .values()
            .filter(|job| !matches!(job.phase, Phase::Ended | Phase::Paused | Phase::Stopping))
        {
            if let Some(lease) = &job.lease {
                lease_deadlines.renew(
                    &job.id,
                    lease,
                    now,
                    grace_ms.max(job.lease_window_ms.unwrap_or(0)),
                );
            }
        }
        let samples = open_samples(&root);
        Ok(Self {
            state,
            store: crate::store_metrics::SaveMetrics::new(store),
            samples,
            root,
            grace_ms,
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
            model_runners: BTreeMap::new(),
            lease_runners: BTreeMap::new(),
            start_fence_runners: BTreeMap::new(),
            start_proofs: BTreeMap::new(),
            model_info_contact: BTreeMap::new(),
            retention_policies: BTreeMap::new(),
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
            unsaved: forgot || config_changed || changed_sizes,
            urgent_unsaved: forgot || config_changed || changed_sizes,
            saved_ms: 0,
            revision: 0,
        })
    }

    /// Execute one versioned request. Invalid requests leave the committed queue unchanged.
    pub fn handle(&mut self, request: &Request, now: u64) -> Result<Response> {
        check_protocol(request.version)?;
        if request.verb == "pool-runner-address" {
            return self.pool_runner_address(request);
        }
        let mut response = self.handle_inner(request, now)?;
        for job in &mut response.jobs {
            if let Some(original) = self.state.jobs.get(&job.id) {
                job.lease_until = self.public_lease_deadline(original);
            }
        }
        Ok(response)
    }

    pub(crate) fn public_lease_deadline(&self, job: &Job) -> u64 {
        if matches!(job.phase, Phase::Ended | Phase::Paused | Phase::Stopping) {
            return 0;
        }
        job.lease.as_ref().map_or(0, |lease| {
            self.lease_deadlines
                .deadline(&job.id, lease)
                .unwrap_or(job.lease_until)
        })
    }

    pub(crate) fn snapshot_with_leases(&self) -> State {
        let mut state = self.state.clone();
        for (id, job) in self.state.jobs.iter().filter(|(_, job)| {
            job.lease.is_some()
                && !matches!(job.phase, Phase::Ended | Phase::Paused | Phase::Stopping)
        }) {
            if let Some(copy) = state.jobs.get_mut(id) {
                copy.lease_until = self.public_lease_deadline(job);
            }
        }
        state
    }

    fn pool_runner_address(&self, request: &Request) -> Result<Response> {
        let host = self
            .state
            .pool
            .as_ref()
            .and_then(|pool| pool.hosts.get(request.id.as_deref()?))
            .context("unknown pool runner")?;
        Ok(Response {
            version: request.version,
            pool_runner_address: Some([host.context.clone(), host.container.clone()]),
            ..Response::default()
        })
    }

    fn handle_inner(&mut self, request: &Request, now: u64) -> Result<Response> {
        let deploy_started =
            (request.verb == "deploy-reload" && request.id.is_some()).then(Instant::now);
        if matches!(request.verb.as_str(), "deploy-reload" | "deploy-release") {
            self.expire_deploy_hold(now)?;
        }
        if matches!(
            request.verb.as_str(),
            "cancel" | "cancel-all" | "pause" | "resume"
        ) {
            if self.manager_authorized(request) {
                return self.manager_control(request, now);
            }
            ensure!(
                request.verb != "cancel-all",
                "cancel --all requires a Manager credential\nManager credential absent or invalid"
            );
        }
        if matches!(request.verb.as_str(), "runs" | "series") {
            // Reads of the history leave the queue alone: nothing to clone back or save.
            return self.read_history(request);
        }
        if matches!(
            request.verb.as_str(),
            "queue-status"
                | "images-plan"
                | "images-inventory"
                | "images-adopt-preview"
                | "images-adopt-host"
        ) {
            return self.read_queue_or_images(request, now);
        }
        if matches!(
            request.verb.as_str(),
            "ls" | "ls-active" | "status" | "versions" | "version" | "capabilities"
        ) || (request.verb == "wait" && request.lease.is_none())
        {
            // These reads do not mutate the ledger or need a rollback snapshot.
            return self.decide(request, now).map(|reply| Response {
                version: request.version,
                ..reply
            });
        }
        if request.verb == "wait" && request.lease.is_some() {
            self.check_control_ownership(request)?;
            return self.decide(request, now).map(|reply| Response {
                version: request.version,
                ..reply
            });
        }
        if (request.verb == "queue-release" && self.state.queue_hold().is_none())
            || (request.verb == "queue-hold" && self.state.queue_hold().is_some())
            || (request.verb == "unfreeze"
                && request
                    .id
                    .as_ref()
                    .and_then(|id| self.state.jobs.get(id))
                    .is_some_and(|job| {
                        job.tla.is_some() && job.phase == Phase::Running && !job.frozen
                    }))
        {
            return self.decide(request, now).map(|reply| Response {
                version: request.version,
                ..reply
            });
        }
        if matches!(request.verb.as_str(), "submit" | "submit-from" | "cancel") {
            return self.handle_targeted(request, now);
        }
        #[cfg(test)]
        TEST_CLONES.set(TEST_CLONES.get() + 1);
        let before = self.state.clone();
        #[cfg(test)]
        TEST_STATE_SERIALIZATIONS.set(TEST_STATE_SERIALIZATIONS.get() + 1);
        let before_json = serde_json::to_vec(&before)?;
        let reload = matches!(request.verb.as_str(), "reload" | "reload-version")
            || (request.verb == "deploy-reload" && request.id.is_some());
        let reload_runner = reload.then(|| self.local_runner.clone()).flatten();
        let mut images = reload_runner
            .as_ref()
            .map(|runner| runner.try_reload_images())
            .transpose()?;
        let planned = reload.then(|| self.switching_to.clone());
        let mut expired_at = None;
        let result = self
            .check_control_ownership(request)
            .and_then(|()| self.decide(request, now))
            .and_then(|mut reply| {
                #[cfg(test)]
                TEST_STATE_SERIALIZATIONS.set(TEST_STATE_SERIALIZATIONS.get() + 1);
                let changed = serde_json::to_vec(&self.state)? != before_json;
                // Compatibility validation can block the loop, including its expiry pass.
                if let Some((at, minutes)) =
                    self.deploy_expired_after_validation(now, deploy_started)
                {
                    expired_at = Some(at);
                    bail!(crate::deploy_hold::note(None, Some(minutes), at));
                }
                if changed {
                    self.store.save_as(&self.state, "decision")?;
                    self.revision += 1;
                }
                reply.version = request.version;
                Ok(reply)
            });
        if let Some(planned) = planned.filter(|_| result.is_err()) {
            self.undo_reload_switch(planned, crate::handover::supervised());
        }
        self.end_request(before, result.is_err());
        if result.is_ok() {
            self.publish_image_config(images.as_deref_mut());
        }
        if let Some(at) = expired_at {
            // Expiry is durable, independent of the refused reload's config changes.
            self.expire_deploy_hold(at)?;
        }
        result
    }

    fn finish_targeted(&mut self, request: &Request, now: u64) {
        if request.verb == "submit" {
            if let Some(submission) = &request.submission {
                if let Some(lease) = &submission.lease {
                    if let Some(job) = self.state.jobs.get(&submission.id).filter(|job| {
                        job.phase != Phase::Ended && job.lease.as_ref() == Some(lease)
                    }) {
                        let grace = self.grace_ms.max(job.lease_window_ms.unwrap_or(0));
                        self.lease_deadlines
                            .renew(&submission.id, lease, now, grace);
                    }
                }
            }
        }
        if request.verb == "cancel" {
            if let Some(id) = &request.id {
                if let Some(lease) = self.state.jobs.get(id).and_then(|job| job.lease.as_ref()) {
                    self.lease_deadlines.remove(id, lease);
                }
            }
            self.drop_ended_inputs();
        }
    }

    fn handle_targeted(&mut self, request: &Request, now: u64) -> Result<Response> {
        let id = if request.verb == "submit" {
            request
                .submission
                .as_ref()
                .map(|submission| submission.id.clone())
        } else {
            request.id.clone().or_else(|| self.latest_id(request))
        };
        let job = id.as_ref().map(|id| self.state.jobs.checkpoint(id));
        let ledger = self.state.ledger.clone();
        let pool = self.state.pool.clone();
        let mut changed = false;
        let result = self
            .targeted_decision(request, now, &mut changed)
            .and_then(|mut reply| {
                if changed {
                    self.store.save_as(&self.state, "decision")?;
                    self.revision += 1;
                }
                reply.version = request.version;
                Ok(reply)
            });
        if result.is_err() || !changed {
            self.state.ledger = ledger;
            self.state.pool = pool;
            if let (Some(id), Some(job)) = (id, job) {
                self.state.jobs.restore(id, job);
            }
        }
        self.apply_answers();
        if result.is_ok() {
            self.finish_targeted(request, now);
        }
        result
    }

    fn targeted_decision(
        &mut self,
        request: &Request,
        now: u64,
        changed: &mut bool,
    ) -> Result<Response> {
        if request.verb != "submit-from" {
            self.check_control_ownership(request)?;
            return self.decide_changed(request, now, changed);
        }
        let id = request
            .id
            .as_deref()
            .context("replacement requires a job id")?;
        let job = self.job_by_id(id)?.context("unknown job id")?;
        let worktree = request
            .worktree
            .as_deref()
            .context("replacement requires the current worktree")?;
        Self::check_job_ownership(&job, worktree)?;
        let size = request
            .replacement_size
            .context("replacement requires a smaller size")?;
        let (replacement, accepted) = self.replace_model(&job, size, now)?;
        *changed = accepted;
        Ok(Response {
            jobs: vec![replacement.public()],
            ..Response::default()
        })
    }

    fn read_pool_images(&self, pool: &wrq_core::Pool, request: &Request) -> Result<Response> {
        if request.verb == "images-adopt-host" && request.host.is_none() {
            anyhow::bail!("preview has no host: regenerate the preview with this client");
        }
        let host = image_pool_host(pool, request)?;
        if request.verb == "images-inventory" {
            let inventory = self
                .inventory_from_runner(host)
                .map_err(|error| anyhow::anyhow!("{error}: host {host}"))?;
            let min_age = request.min_age_s.unwrap_or(86_400);
            let mut preview = inventory.preview(min_age, request.dangling);
            preview.host = Some(host.to_owned());
            return Ok(Response {
                version: request.version,
                host: Some(host.to_owned()),
                image_inventory: Some(inventory.render(min_age, request.dangling)),
                adoption_preview: Some(preview),
                ..Response::default()
            });
        }
        if request.verb == "images-plan" {
            let pool_host = pool.hosts.get(host).context("pool host disappeared")?;
            let client = self.runners.get(host).cloned().unwrap_or_else(|| {
                std::sync::Arc::new(crate::runner_transport::Remote::from(pool_host))
            });
            let reply = client
                .call(&crate::runner_transport::RunnerRequest::new(
                    "runner-images-plan",
                    "images",
                ))
                .map_err(|error| anyhow::anyhow!("{error}: host {host}"))?;
            check_image_host(&reply, host)?;
            let plan = reply.image_plan.with_context(|| {
                format!("unsupported: runner does not support image plan: host {host}")
            })?;
            return Ok(Response {
                version: request.version,
                host: Some(host.to_owned()),
                image_plan: Some(plan),
                ..Response::default()
            });
        }
        if request.verb == "images-adopt-host" {
            let ids = request
                .image_ids
                .as_ref()
                .context("adoption requires preview image identities")?;
            let pool_host = pool.hosts.get(host).context("pool host disappeared")?;
            let client = self.runners.get(host).cloned().unwrap_or_else(|| {
                std::sync::Arc::new(crate::runner_transport::Remote::from(pool_host))
            });
            let mut operation = crate::runner_transport::RunnerRequest::new(
                "runner-adopt-unlabelled-host",
                "images",
            );
            operation.expected_host = Some(host.to_owned());
            operation.image_ids.clone_from(ids);
            operation.min_age_s = request.min_age_s.unwrap_or(86_400);
            operation.dangling = request.dangling;
            let reply = client
                .call(&operation)
                .map_err(|error| anyhow::anyhow!("{error}: host {host}"))?;
            check_image_host(&reply, host)?;
            let report = reply.adopt_report.with_context(|| {
                format!(
                    "unsupported: runner does not support unlabelled image adoption: host {host}"
                )
            })?;
            return Ok(Response {
                version: request.version,
                host: Some(host.to_owned()),
                adopt_report: Some(report),
                ..Response::default()
            });
        }
        anyhow::bail!("unsupported: regenerate the preview with this client");
    }

    fn read_queue_or_images(&self, request: &Request, now: u64) -> Result<Response> {
        if request.verb == "queue-status" {
            return self.queue_status(request, now);
        }
        if let Some(pool) = &self.state.pool {
            return self.read_pool_images(pool, request);
        }
        if let Some(host) = &request.host {
            let local = self
                .local_host
                .as_deref()
                .context("combined service host is unknown")?;
            anyhow::ensure!(host == local, "unknown host {host}; host: {local}");
        }
        if request.verb == "images-adopt-preview" {
            anyhow::bail!("unsupported: regenerate the preview with this client");
        }
        if request.verb == "images-adopt-host" && request.host.is_none() {
            anyhow::bail!("preview has no host: regenerate the preview with this client");
        }
        let ci = self
            .state
            .ledger
            .config()
            .forges
            .values()
            .flat_map(wrq_core::ForgeConfig::image_names)
            .map(str::to_owned)
            .collect();
        let protected = crate::runner_service::protected_image_names(ci);
        if matches!(
            request.verb.as_str(),
            "images-inventory" | "images-adopt-host"
        ) {
            let min_age = request.min_age_s.unwrap_or(86_400);
            if request.verb == "images-adopt-host" {
                let ids = request
                    .image_ids
                    .as_ref()
                    .context("adoption requires preview image identities")?;
                let report = wrq_runner::adopt_unlabelled(
                    ids,
                    now,
                    min_age.saturating_mul(1000),
                    request.dangling,
                    &self.admission_lock,
                    &protected,
                )?;
                return Ok(Response {
                    version: request.version,
                    adopt_report: Some(report),
                    ..Response::default()
                });
            }
            let inventory = wrq_runner::image_inventory()?;
            return Ok(Response {
                version: request.version,
                host: self.local_host.clone(),
                image_inventory: Some(inventory.render(min_age, request.dangling)),
                adoption_preview: Some(inventory.preview(min_age, request.dangling)),
                ..Response::default()
            });
        }
        Ok(Response {
            version: request.version,
            host: self.local_host.clone(),
            image_plan: Some(wrq_runner::preview_images(
                &crate::switch::running_version(),
                &protected,
            )?),
            ..Response::default()
        })
    }

    fn decide(&mut self, request: &Request, now: u64) -> Result<Response> {
        if request.verb.starts_with("deploy-") {
            return self.decide_deploy(request, now);
        }
        self.decide_changed(request, now, &mut false)
    }

    fn decide_changed(
        &mut self,
        request: &Request,
        now: u64,
        changed: &mut bool,
    ) -> Result<Response> {
        let mut reply = Response {
            version: wrq_core::PROTOCOL_VERSION,
            ..Response::default()
        };
        match request.verb.as_str() {
            "reload" | "reload-version" | "version" | "versions" => {
                self.answer_about_the_build(request, &mut reply)?
            }
            "capabilities" => reply.tla_policy = Some(self.state.ledger.config().tla.clone()),
            "resume" => reply.jobs.push(self.resume_tla(request, now)?.public()),
            "submit" => {
                let submission = request
                    .submission
                    .as_ref()
                    .context("submit requires a submission")?;
                let (job, did_change) = self.submit_changed(submission, now)?;
                *changed |= did_change;
                reply.jobs.push(job.public());
            }
            "queue-hold" | "queue-release" => {
                anyhow::ensure!(
                    request.verb != "queue-release" || self.job_image_apply.strong_count() == 0,
                    "cannot release the queue during job image cleanup"
                );
                reply.queue_hold = self.control_queue(request, now).cloned();
            }
            "ls" | "ls-active" | "status" => self.list_jobs(request, &mut reply)?,
            "priority" => {
                let id = request.id.as_ref().context("priority requires a job id")?;
                let priority = request.priority.context("priority requires a number")?;
                if !self.state.reprioritize(&JobId::new(id), priority) {
                    return Err(PriorityConflict.into());
                }
                let job = self.state.jobs.get_mut(id).context("unknown job id")?;
                job.priority = Some(priority);
                reply.jobs.push(job.public());
            }
            "pause" | "freeze" | "unfreeze" | "hold" | "release" => {
                reply.jobs.push(self.control(request)?.public());
            }
            "wait" | "cancel" => {
                let id = if let Some(id) = &request.id {
                    id.clone()
                } else {
                    ensure!(request.verb == "cancel", "wait requires a job id");
                    self.latest_id(request).context("no job in this scope")?
                };
                if request.verb == "cancel" {
                    *changed |= self.cancel(&id, now)?;
                }
                let waiting = self.state.waiting_ids();
                let progress = self.progress_of(
                    self.state.jobs.get(&id).context("unknown job id")?,
                    &waiting,
                )?;
                self.renew_wait_lease(&id, request, now)?;
                let job = self.state.jobs.get(&id).context("unknown job id")?;
                reply.progress = progress.line(job, now);
                let mut public = job.public();
                public.original_selection = (request.verb == "wait")
                    .then(|| job.saved_selection())
                    .flatten();
                public.progress = Some(progress);
                reply.jobs.push(public);
            }
            _ => bail!("unknown vm verb {}", request.verb),
        }
        Ok(reply)
    }

    fn renew_wait_lease(&mut self, id: &str, request: &Request, now: u64) -> Result<()> {
        if let Some(lease) = &request.lease {
            let job = self.state.jobs.get(id).context("unknown job id")?;
            ensure!(
                job.lease.as_ref() == Some(lease),
                "foreground lease does not match"
            );
            if request.verb == "wait" && job.phase != Phase::Ended {
                let grace = self.grace_ms.max(job.lease_window_ms.unwrap_or(0));
                self.lease_deadlines.renew(id, lease, now, grace);
                self.lease_revision = self.lease_revision.wrapping_add(1);
            }
        }
        Ok(())
    }

    fn manager_authorized(&self, request: &Request) -> bool {
        use sha2::{Digest as _, Sha256};
        use subtle::ConstantTimeEq as _;
        request.manager_credential.as_ref().is_some_and(|given| {
            self.state
                .ledger
                .config()
                .manager_credential_file
                .as_deref()
                .and_then(crate::model::ManagerCredential::read)
                .is_some_and(|expected| {
                    bool::from(
                        Sha256::digest(given.0.as_bytes())
                            .ct_eq(&Sha256::digest(expected.0.as_bytes())),
                    )
                })
        })
    }

    fn manager_control(&mut self, request: &Request, now: u64) -> Result<Response> {
        let before = self.state.clone();
        let result = self
            .apply_manager_control(request, now)
            .and_then(|(jobs, note)| {
                if jobs.iter().any(|(_, changed)| *changed) {
                    self.store.save_as(&self.state, "decision")?;
                    self.revision += 1;
                }
                for (job, _) in jobs.iter().filter(|(_, changed)| *changed) {
                    eprintln!("audit job={:?}: {note}", job.id);
                    if request.verb.starts_with("cancel") {
                        if let Some(lease) = self
                            .state
                            .jobs
                            .get(&job.id)
                            .and_then(|job| job.lease.as_ref())
                        {
                            self.lease_deadlines.remove(&job.id, lease);
                        }
                    }
                }
                if request.verb.starts_with("cancel") {
                    self.drop_ended_inputs();
                }
                Ok(Response {
                    version: request.version,
                    jobs: jobs.into_iter().map(|(job, _)| job).collect(),
                    ..Response::default()
                })
            });
        self.end_request(before, result.is_err());
        result
    }

    fn apply_manager_control(
        &mut self,
        request: &Request,
        now: u64,
    ) -> Result<(Vec<(Job, bool)>, &'static str)> {
        let (note, model_changed) = match request.verb.as_str() {
            "pause" => {
                let pending = request
                    .id
                    .as_ref()
                    .and_then(|id| self.state.jobs.get(id))
                    .is_some_and(|job| job.pause_requested);
                self.control(request)?;
                ("paused by the Manager", !pending)
            }
            "resume" => {
                self.resume_tla(request, now)?;
                ("resumed by the Manager", true)
            }
            _ => ("cancelled by the Manager", false),
        };
        let ids = if request.verb == "cancel-all" {
            ensure!(
                request.id.is_none()
                    && matches!((&request.worktree, &request.cancel_project), (Some(scope), None) | (None, Some(scope)) if !scope.is_empty()),
                "cancel --all requires exactly one worktree or project scope"
            );
            self.state
                .jobs
                .values()
                .filter(|job| {
                    !matches!(job.phase, Phase::Ended | Phase::Stopping)
                        && in_scope(job, request)
                        && request.cancel_project.as_ref().is_none_or(|project| {
                            job.forgejo.as_ref().map_or_else(
                                || {
                                    project == &job.source.project
                                        || job
                                            .references
                                            .iter()
                                            .any(|reference| project == &reference.source.project)
                                },
                                |source| project == &source.project,
                            )
                        })
                })
                .map(|job| job.id.clone())
                .collect()
        } else {
            vec![request
                .id
                .clone()
                .or_else(|| {
                    request
                        .worktree
                        .as_ref()
                        .and_then(|_| self.latest_id(request))
                })
                .context("no job in this scope")?]
        };
        let mut jobs = Vec::new();
        for id in ids {
            let changed = if request.verb.starts_with("cancel") {
                self.cancel(&id, now)?
            } else {
                model_changed
            };
            let job = self.state.jobs.get_mut(&id).context("unknown job id")?;
            if changed {
                job.manager_note = Some(note.into());
            }
            jobs.push((job.public(), changed));
        }
        Ok((jobs, note))
    }

    fn check_control_ownership(&self, request: &Request) -> Result<()> {
        if request.verb == "submit" {
            if let Some(submission) = request.submission.as_ref().filter(|s| s.lease.is_some()) {
                if let Some(job) = self
                    .state
                    .jobs
                    .get(&submission.id)
                    .filter(|job| job.phase != Phase::Ended)
                {
                    Self::check_job_ownership(job, &submission.source.worktree)?;
                }
            }
        } else if matches!(
            request.verb.as_str(),
            "cancel" | "priority" | "pause" | "resume"
        ) || (request.verb == "wait" && request.lease.is_some())
        {
            let credential_required = self.state.ledger.config().manager_credential_file.is_some()
                && matches!(request.verb.as_str(), "cancel" | "pause" | "resume");
            let worktree = request
                .worktree
                .as_deref()
                .or(credential_required.then_some(""));
            if let (Some(id), Some(worktree)) = (&request.id, worktree) {
                let job = self.state.jobs.get(id).context("unknown job id")?;
                Self::check_job_ownership(job, worktree).map_err(|error| {
                    if credential_required || request.manager_credential.is_some() {
                        anyhow::anyhow!("{error}\nManager credential absent or invalid")
                    } else {
                        error
                    }
                })?;
            }
            ensure!(
                !credential_required || request.worktree.is_some(),
                "no job in this scope\nManager credential absent or invalid"
            );
        }
        Ok(())
    }

    fn check_job_ownership(job: &Job, worktree: &str) -> Result<()> {
        ensure!(
            job.source.worktree == worktree
                || job
                    .references
                    .iter()
                    .any(|reference| reference.source.worktree == worktree),
            "job {} belongs to worktree {}",
            job.id,
            job.source.worktree
        );
        Ok(())
    }

    pub(crate) fn client_waiting(
        &self,
        now: u64,
    ) -> std::collections::BTreeMap<String, Vec<crate::ClientWaiting>> {
        let drain = crate::drain_view::DrainSnapshot::capture(&self.state)
            .map_err(|error| error.to_string());
        crate::client_waiting::capture(
            &self.state,
            self.local_host.as_deref().unwrap_or("local"),
            &drain,
            now,
        )
    }

    /// The reply of `ls`, `ls-active` and `status`: the jobs of the request's scope in order, and
    /// the queue hold; `status` adds each job's progress and the disk the run history uses.
    fn list_jobs(&self, request: &Request, reply: &mut Response) -> Result<()> {
        reply.queue_hold = self.state.queue_hold().cloned();
        if request.verb == "status" {
            reply.forgejo_status.clone_from(&self.forgejo_status);
            reply.image_reports = crate::model::image_reports(
                &self.state.ledger,
                self.state.pool.as_ref(),
                self.local_host.as_deref().unwrap_or("local"),
            );
        }
        let mut jobs = self.scoped(request);
        order_list_jobs(&mut jobs, request, reply);
        let waiting = self.state.waiting_ids();
        let disk = if request.verb == "status" {
            Some(self.history_disk()?)
        } else {
            None
        };
        reply.jobs = jobs
            .into_iter()
            .map(|job| self.listed(job, request, &waiting, disk))
            .collect::<Result<_>>()?;
        if matches!(request.verb.as_str(), "ls" | "ls-active") {
            let waiting = self.client_waiting(crate::service::now());
            crate::client_waiting::attach(
                reply,
                &waiting,
                self.state.pool.as_ref(),
                crate::client_waiting::RESPONSE_LIMIT,
            )?;
        }
        finish_status(request, reply)
    }

    /// `job` as `ls` and `status` list it: its host's state, for `status` its progress, and the
    /// name and source it was submitted under from the requesting worktree.
    fn listed(
        &self,
        job: &Job,
        request: &Request,
        waiting: &[JobId],
        disk: Option<crate::HistoryDisk>,
    ) -> Result<Job> {
        let mut public = listed_public(job, request, self.state.pool.as_ref(), &self.state.ledger);
        if job.forgejo.is_some() {
            public.forgejo = crate::forge_adapter::ForgeNames::capture(&self.state)
                .source(job.forgejo.as_ref(), request.id.is_some());
        }
        if request.verb == "status" {
            let mut progress = self.progress_of(job, waiting)?;
            progress.history = disk.filter(|_| job.tla.is_some());
            public.progress = Some(progress);
        } else if request.verb == "ls" && request.id.is_some() && job.phase == Phase::Queued {
            let mut progress = self.progress_of(job, waiting)?;
            progress.memory_cap = None;
            progress.waiting_for = progress.waiting_for.map(crate::jobs::bound_waiting_reason);
            public.progress = Some(progress);
        }
        Ok(public)
    }

    fn latest_id(&self, request: &Request) -> Option<String> {
        self.scoped(request)
            .into_iter()
            .max_by_key(|job| (job.submitted_in(request.worktree.as_deref()), &job.id))
            .map(|job| job.id.clone())
    }

    fn scoped<'a>(&'a self, request: &Request) -> Vec<&'a Job> {
        if let Some(id) = &request.id {
            return self
                .state
                .jobs
                .get(id)
                .filter(|job| in_scope(job, request))
                .into_iter()
                .collect();
        }
        self.state
            .jobs
            .values()
            .filter(|job| in_scope(job, request))
            .collect()
    }

    pub(crate) fn cancel(&mut self, id: &str, now: u64) -> Result<bool> {
        let job = self.state.jobs.get(id).context("unknown job id")?;
        if job.phase == Phase::Queued {
            let id = JobId::new(id);
            if job.is_ci() {
                self.forge.cancel_queued(&mut self.state, &id);
            } else {
                self.state.withdraw(&id);
            }
        }
        let job = self.state.jobs.get_mut(id).context("unknown job id")?;
        let changed = std::mem::take(&mut job.forgejo_poll_withdrawn)
            || job.held.is_some()
            || matches!(job.phase, Phase::Queued | Phase::Paused)
            || (job.phase != Phase::Ended
                && (job.phase != Phase::Stopping || job.stopping_ms.is_none()));
        job.held = None;
        if matches!(job.phase, Phase::Queued | Phase::Paused) {
            job.phase = Phase::Ended;
            job.outcome = Some(Outcome::Cancelled);
            job.ended_ms = Some(now);
            job.checkpoint = None;
            job.checkpoint_bytes = None;
        } else if job.phase != Phase::Ended {
            if job.is_ci() {
                self.forge.cancel_running(job, now);
            } else {
                job.phase = Phase::Stopping;
                job.stopping_ms.get_or_insert(now);
            }
        }
        Ok(changed)
    }

    /// Foreground clients that have not renewed within the grace period.
    pub fn expired(&self, now: u64) -> Vec<String> {
        self.state
            .jobs
            .values()
            .filter(|j| {
                !matches!(j.phase, Phase::Ended | Phase::Paused | Phase::Stopping)
                    && !self.forgejo_ends.contains_key(&j.id)
                    && j.lease.as_ref().is_some_and(|lease| {
                        now >= self
                            .lease_deadlines
                            .deadline(&j.id, lease)
                            .unwrap_or(j.lease_until)
                    })
            })
            .map(|j| j.id.clone())
            .collect()
    }

    fn accept_observation(&mut self, id: &str, result: &Result<Attempt>) -> Result<bool> {
        if self.fault_stale_level_facts(id, result)? {
            return Ok(false);
        }
        if self.state.pool.is_some() {
            return Ok(true);
        }
        let now = crate::service::now();
        let bound = self
            .state
            .jobs
            .get(id)
            .is_some_and(|job| job.start_confirmation_instance.is_some());
        let id = JobId::new(id);
        let ledger = &mut self.state.ledger;
        if ledger.start_confirmation_expired(&id, now) {
            if bound {
                return Ok(false);
            }
            ledger.disarm_start_confirmation(&id);
        }
        if result.is_ok() {
            self.unsaved |= if ledger.starts_on_lent_cpus(&id) {
                ledger.disarm_start_confirmation(&id)
            } else {
                ledger.confirm_tests_start(&id, now)
            };
        }
        Ok(true)
    }

    pub(crate) fn receive_observation(
        &mut self,
        id: &str,
        result: Result<Attempt>,
        safe_to_release: bool,
    ) -> Result<()> {
        if result
            .as_ref()
            .is_ok_and(|attempt| self.rejects_start_observation(id, attempt))
            || self.forgejo_ends.contains_key(id)
            || self
                .state
                .jobs
                .get(id)
                .is_some_and(|job| job.is_ci() && job.phase == Phase::Ended)
        {
            return Ok(());
        }
        match result {
            Ok(attempt)
                if self.state.jobs.get(id).is_some_and(|job| {
                    crate::forgejo_conclusion::needs_conclusion(job, &attempt)
                }) =>
            {
                self.await_forgejo(id, attempt)
            }
            result => self.observed(id, result, safe_to_release),
        }
    }

    fn observe_manual_freeze(&mut self, id: &str, result: &Result<Attempt>) {
        if let Ok(attempt) = result {
            let ledger = match &mut self.state.pool {
                Some(pool) => {
                    &mut pool
                        .hosts
                        .get_mut(&attempt.host)
                        .expect("observed host")
                        .ledger
                }
                None => &mut self.state.ledger,
            };
            self.unsaved |= ledger.observe_manual_freeze(&JobId::new(id), attempt.frozen);
        }
    }

    pub(crate) fn observed(
        &mut self,
        id: &str,
        mut result: Result<Attempt>,
        safe_to_release: bool,
    ) -> Result<()> {
        if !self.accept_observation(id, &result)? {
            return Ok(());
        }
        // Samples go to the metric store, never into the saved state.
        let samples = result
            .as_mut()
            .map(|attempt| std::mem::take(&mut attempt.usage.samples))
            .unwrap_or_default();
        let levels = self.observe_levels(id, &result)?;
        self.observe_manual_freeze(id, &result);
        crate::overload_freeze::acknowledge_withdrawal(self, id, &result);
        let job = self
            .state
            .jobs
            .get_mut(id)
            .context("unknown observed job")?;
        let sample_host = result.as_ref().ok().map(|attempt| attempt.host.as_str());
        crate::sample_store::keep(self.samples.as_ref(), job, sample_host, &samples);
        let history = self
            .state
            .pool
            .as_ref()
            .and_then(|pool| job.host.as_ref().and_then(|host| pool.hosts.get(host)))
            .map_or(&self.state.ledger, |host| &host.ledger)
            .config();
        crate::sample_store::finish_observed(
            self.samples.as_ref(),
            job,
            &result,
            &history.admit_by_history,
        );
        crate::forgejo_ci::observe_log_result(job, &result);
        let (phase_before, fault_before, ends_before) =
            (job.phase, job.fault.clone(), job.attempts.len());
        job.record_observed_attempt(&result);
        match result {
            Ok(attempt) if attempt.phase == Phase::Ended && !attempt.cleaned => {
                // Snapshot reads can see a saved outcome before Docker cleanup succeeds.
                // Keep its CPUs and memory reserved until the runner confirms cleanup.
                job.fault = Some(crate::model::ATTEMPT_CLEANUP_PENDING.into());
                job.cleaning_up = true;
            }
            Ok(attempt) => {
                job.fault = None;
                job.cleaning_up = false;
                if job.phase != Phase::Stopping || attempt.phase == Phase::Ended {
                    job.phase = attempt.phase;
                }
                job.outcome.clone_from(&attempt.outcome);
                job.ended_ms = attempt.ended_ms;
                if attempt.checkpoint.is_some() {
                    job.checkpoint.clone_from(&attempt.checkpoint);
                    job.checkpoint_bytes = attempt.checkpoint_bytes;
                }
                if attempt.phase == Phase::Ended {
                    job.record_attempt_bytes(phase_before, &attempt);
                    if matches!(attempt.outcome, Some(Outcome::Error(_) | Outcome::Timeout))
                        && job.resume.is_some()
                        && job.checkpoint.is_some()
                    {
                        let reason = if let Some(Outcome::Error(reason)) = &attempt.outcome {
                            reason.as_str()
                        } else {
                            "reached its time cap"
                        };
                        job.outcome = Some(Outcome::Paused(Pause::new(
                            PauseKind::ResumeFailed,
                            format!("after resume failed: {reason}"),
                        )));
                    }
                    if matches!(job.outcome, Some(Outcome::Paused(_)))
                        || (job.outcome == Some(Outcome::Oom) && job.checkpoint.is_some())
                    {
                        job.phase = Phase::Paused;
                    } else {
                        // Only a paused job keeps a checkpoint: nobody can resume an ended one.
                        job.checkpoint = None;
                        job.checkpoint_bytes = None;
                    }
                }
                // A stop the runner began (time cap, memory) counts from when it was first seen; leaving Stopping resets it.
                job.stopping_ms = (job.phase == Phase::Stopping)
                    .then(|| job.stopping_ms.unwrap_or_else(crate::service::now));
                let mut status: crate::AttemptStatus = (&attempt).into();
                crate::level_facts::publish(&mut status, levels, job.attempt.as_mut());
                let sampled_at = attempt.usage.cpu_sampled_at_ms;
                if let Some(at) = sampled_at.filter(|at| *at > job.meter.used_at_ms) {
                    job.meter
                        .used(at, attempt.usage.cpu_millis, attempt.usage.memory);
                }
                status.record_usage(
                    job.attempt.as_mut(),
                    sampled_at,
                    job.phase == Phase::Running,
                );
                status.log_lines = ended_lines(&self.root, job);
                job.attempt_lines = (job.attempt_number > 0)
                    .then(|| attempt.replay_line_count())
                    .flatten();
                job.attempt = Some(status);
            }
            Err(error) => {
                // Docker or storage can fail while a sibling container still runs. Never return
                // its reservation to the ledger until the attempt was settled by the runner.
                job.fault = Some(error.to_string());
                job.invalidate_cpu_inventory();
                if safe_to_release {
                    job.cleaning_up = false;
                    if job.resume.is_some() && job.checkpoint.is_some() {
                        job.phase = Phase::Paused;
                        job.outcome = Some(Outcome::Paused(Pause::new(
                            PauseKind::ResumeFailed,
                            format!("after resume failed: {error}"),
                        )));
                    } else {
                        job.phase = Phase::Ended;
                        job.outcome = Some(Outcome::Error(error.to_string()));
                    }
                    job.ended_ms = Some(crate::service::now());
                }
            }
        }
        self.state
            .duration_history
            .record_settled(job, phase_before);
        let settled =
            job.phase != phase_before && matches!(job.phase, Phase::Ended | Phase::Paused);
        if matches!(job.phase, Phase::Ended | Phase::Paused) {
            job.frozen = false;
            job.pause_requested = false;
            self.state.finish(&JobId::new(id));
        }
        self.record_settled(id)?;
        self.save_observed(id, &(phase_before, fault_before, ends_before))?;
        self.remove_settled_lease(id);
        self.mark_ended(id, phase_before);
        if settled {
            self.publish_settlement();
        }
        self.drop_input_of_ended(id);
        Ok(())
    }

    /// Make the saved terminal state visible before cleanup or more work in this pass.
    pub(crate) fn publish_settlement(&mut self) {
        if let Some(snapshots) = self.list_snapshots.clone() {
            crate::http::publish_list_snapshot(&snapshots, self);
        }
    }

    pub(crate) fn remove_settled_lease(&mut self, id: &str) {
        if let Some(job) = self.state.jobs.get(id) {
            if matches!(job.phase, Phase::Ended | Phase::Paused) {
                if let Some(lease) = &job.lease {
                    self.lease_deadlines.remove(id, lease);
                }
            }
        }
    }

    fn mark_ended(&self, id: &str, phase_before: Phase) {
        if phase_before != Phase::Ended
            && self
                .state
                .jobs
                .get(id)
                .is_some_and(|job| job.phase == Phase::Ended)
        {
            eprintln!(
                "phase job={id} name=coordinator_ended ms={}",
                crate::service::now()
            );
        }
    }

    /// Save what observing job `id` changed, at once if it moved the job's phase or fault (the
    /// `before` the observation); usage and level facts wait for the loop's next save.
    fn save_observed(&mut self, id: &str, before: &(Phase, Option<String>, usize)) -> Result<()> {
        let job = self.state.jobs.get(id).context("unknown observed job")?;
        let urgent =
            job.phase != before.0 || job.fault != before.1 || job.attempts.len() != before.2;
        if urgent {
            self.save_now(crate::service::now(), "poll")
        } else {
            self.unsaved = true;
            Ok(())
        }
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
        self.saved_ms = now;
        Ok(())
    }

    /// Save when the loop changed something that cannot wait (`urgent`), or when poll observations
    /// have waited [`SAVE_POLLS_EVERY_MS`]; otherwise leave the store alone.
    pub(crate) fn save_when_due(&mut self, urgent: bool, now: u64) -> Result<()> {
        self.store.report(now);
        if urgent
            || self.urgent_unsaved
            || (self.unsaved && now.saturating_sub(self.saved_ms) >= SAVE_POLLS_EVERY_MS)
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

    /// Evict oldest ended jobs above `keep` from in-memory `state.jobs` (SQLite retains them).
    pub(crate) fn evict_old_ended_jobs(&mut self, keep: usize) {
        let mut ended: Vec<(u64, String)> = self
            .state
            .jobs
            .values()
            .filter(|job| job.phase == Phase::Ended)
            .map(|job| (job.ended_ms.unwrap_or(job.submitted_ms), job.id.clone()))
            .collect();
        if ended.len() <= keep {
            return;
        }
        ended.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let drop_count = ended.len() - keep;
        for (_, id) in ended.into_iter().take(drop_count) {
            self.state.jobs.remove(&id);
            self.store.forget_ended_cache(&id);
        }
    }

    /// Remove the inputs of ended jobs once job `id` has ended and its ending was saved.
    fn drop_input_of_ended(&self, id: &str) {
        if self
            .state
            .jobs
            .get(id)
            .is_some_and(|job| job.phase == Phase::Ended)
        {
            self.drop_ended_inputs();
        }
    }

    /// The trees and archives of the jobs that have not ended: a queued, running or paused job
    /// still starts or resumes from its input, an ended job never does. Identical inputs share one
    /// tree, so it stays until the last job that names it has ended.
    fn needed_inputs(&self) -> std::collections::BTreeSet<std::path::PathBuf> {
        let mut needed = std::collections::BTreeSet::new();
        for job in self
            .state
            .jobs
            .values()
            .filter(|job| job.phase != Phase::Ended)
        {
            needed.insert(job.tree.clone());
            needed.insert(job.tree.with_extension("tar.gz"));
        }
        for tree in self.image_checks.inputs() {
            needed.insert(tree.clone());
            needed.insert(tree.with_extension("tar.gz"));
        }
        needed
    }

    /// Remove the input of every job that has ended. Call it only after the state that ended the
    /// job was saved, so a crash in between never leaves a paused job without its input. A failure
    /// is logged: the next maintenance pass repeats it.
    pub(crate) fn drop_ended_inputs(&self) {
        if self.defer_artifact_pruning {
            return;
        }
        if let Err(error) = self.retain_input_archives().map(|removed| {
            if let Some(line) =
                crate::archive::report_sweep(Some(crate::archive::Removed::default()), removed)
            {
                eprintln!("{line}");
            }
        }) {
            eprintln!("wrq: removing the input of an ended job failed: {error:#}");
        }
    }

    /// Cancel the foreground jobs whose lease ran out, then save and drop what that ended.
    pub(crate) fn cancel_expired(&mut self, now: u64) -> Result<()> {
        self.expire_deploy_hold(now)?;
        let expired = self.expired(now);
        for id in &expired {
            self.cancel(id, now)?;
            self.state
                .jobs
                .get_mut(id)
                .expect("expired job")
                .lease_expired = true;
        }
        if !expired.is_empty() {
            self.store.save_as(&self.state, "lease")?;
            for id in &expired {
                if let Some(lease) = self.state.jobs.get(id).and_then(|job| job.lease.as_ref()) {
                    self.lease_deadlines.remove(id, lease);
                }
            }
            self.drop_ended_inputs();
        }
        Ok(())
    }

    /// Startup retention may have evicted logs after recovery published the outcome.
    pub(crate) fn invalidate_expired_logs(&mut self) -> Result<()> {
        let expired = self.root.join("attempts/expired");
        let mut changed = self
            .state
            .forget_ended_beyond(crate::model::ended_kept(), Some(&self.root))
            != 0;
        for job in self.state.jobs.values_mut() {
            let marker = expired.join(job.attempt_id());
            let Some(attempt) = job.attempt.as_mut() else {
                continue;
            };
            if attempt.log_lines.is_some() && marker.try_exists()? {
                attempt.log_lines = None;
                changed = true;
            }
        }
        if changed {
            self.save_now(crate::service::now(), "startup retention")?;
        }
        Ok(())
    }

    fn retain_input_archives(&self) -> Result<crate::archive::Removed> {
        crate::archive::prune_archives(
            &self.root,
            &self.needed_inputs(),
            std::time::SystemTime::now(),
            std::time::Duration::from_secs(self.state.ledger.config().retention.archives),
        )
    }

    /// Sweep expired state on the coordinator, which can confirm local attempts synchronously.
    pub(crate) fn retain_archives(&mut self) -> Result<()> {
        if self.defer_artifact_pruning {
            return Ok(());
        }
        let timing = crate::upkeep_journal::Timing::start("retention tail");
        let mut lock_ms = 0;
        let retained = self.retain_artifacts(&mut lock_ms);
        timing.finish(lock_ms);
        retained
    }

    fn retain_artifacts(&mut self, lock_ms: &mut u128) -> Result<()> {
        let archives = self.retain_input_archives()?;
        let (attempts, held_ms) = self.retain_local_attempts(crate::service::now());
        *lock_ms = held_ms;
        let pruned = attempts.entries != 0;
        if let Some(line) = crate::archive::report_sweep(Some(attempts), archives) {
            eprintln!("{line}");
        }
        if pruned {
            self.invalidate_expired_logs()?;
        }
        crate::archive::prune_checkpoints(&self.root, |name| {
            self.state.jobs.values().any(|job| {
                (!matches!(job.phase, Phase::Ended | Phase::Paused)
                    && name == job.attempt_id().as_str())
                    || job
                        .kept_checkpoint()
                        .is_some_and(|checkpoint| name == checkpoint.attempt.as_str())
            })
        })
    }

    pub(crate) fn retain_local_attempts(&self, now: u64) -> (crate::archive::Removed, u128) {
        let mut removed = crate::archive::Removed::default();
        let Some(runner) = &self.local_runner else {
            return (removed, 0);
        };
        let Ok(attempt_writes) = self.admission_lock.try_write() else {
            return (removed, 0);
        };
        let acquired = std::time::Instant::now();
        let age = u64::try_from(runner.config().retention_age.as_millis()).unwrap_or(u64::MAX);
        let old = |ended: u64| now.checked_sub(ended).is_some_and(|elapsed| elapsed >= age);
        // The coordinator loop owns job state; no submit or recovery settlement can interleave
        // these checks and removal. The runner also verifies the exact on-disk attempt.
        for job in self.state.jobs.values() {
            if job.phase != Phase::Ended || !job.ended_ms.is_some_and(old) {
                continue;
            }
            let history = job.attempts.iter().filter_map(|row| {
                row.ended_at
                    .filter(|ended| old(*ended))
                    .map(|ended| (u64::from(row.attempt), ended))
            });
            let current = job
                .attempt
                .as_ref()
                .and_then(|attempt| attempt.ended_ms)
                .filter(|ended| old(*ended))
                .map(|ended| (job.attempt_number, ended));
            for (number, ended) in history
                .filter(|(number, _)| *number < job.attempt_number)
                .chain(current)
            {
                let id = job.attempt_id_at(number);
                match runner.prune_attempt(&id, now, || {
                    self.state.jobs.get(&job.id).is_some_and(|current| {
                        current.phase == Phase::Ended
                            && current.attempt_number == job.attempt_number
                            && current.ended_ms.is_some_and(old)
                            && if number == current.attempt_number {
                                current
                                    .attempt
                                    .as_ref()
                                    .and_then(|attempt| attempt.ended_ms)
                                    == Some(ended)
                            } else {
                                current.attempts.iter().any(|row| {
                                    u64::from(row.attempt) == number && row.ended_at == Some(ended)
                                })
                            }
                    })
                }) {
                    Ok(Some(bytes)) => removed.add(bytes),
                    Ok(None) => (),
                    Err(error) => eprintln!("wrq: state retention left attempt {id}: {error}"),
                }
            }
        }
        drop(attempt_writes);
        (removed, acquired.elapsed().as_millis())
    }
}

/// The lines of an ended job's log, counted from its attempt's file.
fn ended_lines(root: &std::path::Path, job: &crate::Job) -> Option<u64> {
    (job.phase == Phase::Ended)
        .then(|| crate::http_logs::count(root, &job.attempt_id()))
        .flatten()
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

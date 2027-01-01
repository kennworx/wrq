//! Publishes job-list snapshots and serves paged client listings.
//! Each read reuses a single published view.
use super::{ContextData, HttpInbox};
use crate::{Manager, Store};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicUsize},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

impl ContextData {
    pub(super) fn new(
        root: &Path,
        host: &str,
        list_snapshots: &Mutex<ListSnapshots>,
        historical: Arc<dyn crate::http_attempt_log::HistoricalLogSource>,
        figures_store: Option<Mutex<crate::sample_store::SqliteSampleStore>>,
    ) -> Result<(Arc<Self>, HttpInbox)> {
        let (send, operations) = mpsc::channel();
        let (update_switch, update_switches) = mpsc::sync_channel(1);
        let (fleet_action, fleet_actions) = mpsc::sync_channel(4);
        let (wake_send, wake) = mpsc::channel();
        let (host_snapshot, wait_changes, idle) = {
            let snapshots = list_snapshots
                .lock()
                .map_err(|_poison| anyhow::anyhow!("list snapshot lock poisoned"))?;
            (
                Arc::clone(&snapshots.snapshot),
                Arc::clone(&snapshots.wait_changes),
                Arc::clone(&snapshots.idle),
            )
        };
        let context = Arc::new(Self {
            root: root.into(),
            ended_reader: Arc::new(crate::storage::SqliteEndedJobReader::new(root.into())),
            historical,
            figures_store,
            idle,
            figures_error_logged: AtomicBool::new(false),
            host: host.into(),
            host_snapshot,
            live_runner: std::sync::OnceLock::new(),
            pool_remotes: Arc::new(Mutex::new(crate::runner_transport::Runners::new())),
            pending_restart: Arc::new(Mutex::new(None)),
            update_checks: Arc::default(),
            update_switch,
            fleet_action,
            loaded_ms: crate::service::now_unix(),
            send,
            wake: wake_send,
            forge_wakes: Mutex::default(),
            stop: AtomicBool::new(false),
            recovering: AtomicUsize::new(0),
            #[cfg(test)]
            page_now: Mutex::new(None),
            poll_clock: crate::http_replay::PollClock::default(),
            replay_indexes: crate::replay_index::ReplayIndexes::default(),
            #[cfg(test)]
            handler_ids: Arc::new(Mutex::new(std::collections::HashSet::new())),
            #[cfg(test)]
            handler_barrier: Mutex::new(None),
            #[cfg(test)]
            ask_count: Arc::new(AtomicUsize::new(0)),
            active_http: Arc::default(),
            replay_dispatch: Arc::default(),
            replay_tick: Arc::new(tokio::sync::Semaphore::new(64)),
            replay_reads: Arc::new(tokio::sync::Semaphore::new(
                crate::replay_listener::REPLAY_READS,
            )),
            wait_slots: Arc::new(tokio::sync::Semaphore::new(
                crate::replay_listener::WAIT_SLOTS,
            )),
            lease_slots: Arc::new(tokio::sync::Semaphore::new(32)),
            cancel_slots: Arc::new(tokio::sync::Semaphore::new(32)),
            wait_changes,
            auth: Arc::new(arc_swap::ArcSwapOption::empty()),
            #[cfg(test)]
            status_count: Arc::new(AtomicUsize::new(0)),
        });
        Ok((
            context,
            HttpInbox {
                operations,
                update_switches,
                fleet_actions,
                wake,
            },
        ))
    }

    pub(crate) fn attach_client_waiting(&self, response: &mut crate::Response) -> Result<()> {
        let Some(snapshot) = self.host_snapshot.load_full() else {
            return Ok(());
        };
        let base_bytes = serde_json::to_vec(response)?.len() + response.jobs.len() * 32;
        crate::client_waiting::attach(
            response,
            &snapshot.waiting,
            snapshot.pool.as_ref(),
            crate::client_waiting::RESPONSE_LIMIT.saturating_sub(base_bytes),
        )
    }

    /// Active jobs precede ended jobs newest first. The default page holds up to 50 jobs;
    /// explicit limits use the same order and a maximum of 200. Every omitted job is reachable
    /// via `next`. A page also
    /// stops before 900 KiB of encoded jobs (the first job always goes in), so it can be shorter.
    pub(crate) fn client_ls(
        &self,
        request: &crate::Request,
        limit: Option<&str>,
        before: Option<&str>,
    ) -> Result<wrq_api::types::ClientLs> {
        let limit = limit.map_or(Ok(50), str::parse::<usize>)?.min(200);
        anyhow::ensure!(limit > 0, "limit must be positive");
        let snapshot = self
            .host_snapshot
            .load_full()
            .ok_or_else(|| anyhow::anyhow!("job snapshot not yet available"))?;
        let read_snapshot = self.ended_reader.open_snapshot()?;
        let jobs = read_snapshot
            .list_rows(
                &snapshot,
                crate::ended_list::Filter::Client(request),
                before,
                limit + 1,
            )?
            .ok_or_else(|| anyhow::anyhow!("unknown job cursor: {}", before.unwrap_or_default()))?;
        let mut reply = client_list_envelope(&snapshot)?;
        let (mut bytes, total) = (serde_json::to_vec(&reply)?.len(), jobs.len());
        let mut append = |encoded: wrq_api::types::ClientJobSummary, index| -> Result<bool> {
            let job_bytes = serde_json::to_vec(&encoded)?.len() + 1;
            let next_bytes = serde_json::to_vec(&encoded.id)?.len() + 8;
            if !reply.jobs.is_empty() && bytes + job_bytes + next_bytes >= 900 * 1024 {
                reply.next = reply.jobs.last().map(|job| job.id.clone());
                return Ok(false);
            }
            bytes += job_bytes;
            reply.next = (index + 1 < total).then(|| encoded.id.clone());
            reply.jobs.push(encoded);
            Ok(true)
        };
        for (index, entry) in jobs.into_iter().enumerate().take(limit) {
            let Some(job) = entry.job.as_deref() else {
                let encoded = read_snapshot.read_client_job(&snapshot, request, &entry.id)?;
                if !append(encoded, index)? {
                    break;
                }
                continue;
            };
            let scope = request.worktree.as_deref();
            let host_state = job.host.as_ref().and_then(|host| {
                snapshot.pool.as_ref().map_or_else(
                    || Some("up".to_owned()),
                    |pool| pool.host_state(host).map(|state| state.name().to_owned()),
                )
            });
            let reference = job
                .references
                .iter()
                .filter(|r| scope == Some(r.source.worktree.as_str()))
                .max_by_key(|r| r.submitted_ms.unwrap_or(job.submitted_ms));
            let progress = if request.id.is_some() && job.phase == wrq_runner::Phase::Queued {
                Some(snapshot.queued_progress(job))
            } else {
                job.progress.clone()
            };
            let source = reference.map(|r| job.source.with_reference(&r.source));
            let waiting = (job.phase == wrq_runner::Phase::Queued)
                .then(|| snapshot.waiting.get(&job.id))
                .flatten();
            let truncated = waiting.is_some_and(|records| {
                crate::client_waiting::hosts_omitted(snapshot.pool.as_ref(), records)
            });
            let mut value = serde_json::json!({
                "id": job.id, "name": reference.map_or(&job.name, |r| &r.name),
                "source": source.as_ref().unwrap_or(&job.source),
                "forgejo": snapshot.forge_names.source(job.forgejo.as_ref(), request.id.is_some()),
                "phase": job.reported_phase(), "outcome": job.outcome, "submitted_at": wrq_core::UnixMillis::from_millis(job.submitted_ms).to_utc_text(),
                "original_selection": (job.phase != wrq_runner::Phase::Ended).then(|| job.saved_selection()).flatten(),
                "next_steps": job.paused_report(),
                "ended_at": job.ended_at().and_then(wrq_core::UnixMillis::to_utc_text), "host": job.host, "host_state": host_state,
                "admitted": job.admitted, "privileged_services": job.privileged_services,
                "main_service": request.id.as_ref().map(|_| crate::manager::listing_main_service(job)),
                "image_build_warning": job.image_build_warning,
                "attempt": job.attempt.as_ref().map(|a| serde_json::json!({"last_output_at": a.last_output_at.and_then(wrq_core::UnixMillis::to_utc_text), "written_bytes": a.usage.written_bytes, "scratch_dir": a.scratch_dir})),
                "priority": job.priority, "held": job.held, "frozen": job.frozen,
                "pause_requested": job.pause_requested, "progress": progress,
                "waiting": waiting,
                "waiting_truncated": truncated.then_some(true),
                "contact": job.contact, "grace_left_secs": job.grace_left_secs
            });
            if job.is_cleaning_up() {
                value["cleaning_up"] = serde_json::json!(true);
            }
            let paused = job.pause_kind().is_some();
            if paused {
                value["size"] = serde_json::json!(job.size);
                value["checkpoint_workers"] =
                    serde_json::json!(job.tlc_checkpoint_cpus().ok().flatten());
            }
            if paused || job.attempt_number > 0 {
                value["attempts"] = serde_json::json!(job.attempts);
                if let Some(attempt) = &job.attempt {
                    value["attempt"]["started_at"] =
                        serde_json::json!(attempt.started_at().to_utc_text());
                    value["attempt"]["ended_at"] = serde_json::json!(attempt
                        .ended_at()
                        .and_then(wrq_core::UnixMillis::to_utc_text));
                }
            }
            if job.attempt_number > 0 {
                let lines = if job.attempt.is_none() {
                    Some(0)
                } else {
                    job.attempt_lines
                };
                if let Some(lines) = lines {
                    value["attempt_lines"] = serde_json::json!(lines);
                }
                value["attempt_number"] = serde_json::json!(job.attempt_number);
            }
            let mut encoded: wrq_api::types::ClientJobSummary = serde_json::from_value(value)?;
            encoded.archive_sha256 = job.archive_sha256.clone();
            encoded.source_tree_sha256 = job.source_tree_sha256.clone();
            encoded.written_bytes = job.written_bytes.map(i64::try_from).transpose()?.map(Some);
            encoded.log_bytes = job.log_bytes;
            if !append(encoded, index)? {
                break;
            }
        }
        Ok(reply)
    }
}

fn client_list_envelope(snapshot: &crate::jobs::ListSnapshot) -> Result<wrq_api::types::ClientLs> {
    let envelope = crate::Response {
        version: wrq_core::PROTOCOL_VERSION,
        queue_hold: snapshot
            .pool
            .as_ref()
            .map_or_else(|| snapshot.ledger.queue_hold(), wrq_core::Pool::queue_hold)
            .cloned(),
        recovering: snapshot.recovering,
        recovery_checked: snapshot.recovery_checked,
        snapshot_age_ms: Some(snapshot.age_ms()),
        ..crate::Response::default()
    };
    Ok(serde_json::from_value(serde_json::to_value(&envelope)?)?)
}

pub(crate) struct ListSnapshots {
    cache: crate::jobs::ListViewCache,
    host: String,
    retention_policies: BTreeMap<String, crate::historical_log::RetentionPolicy>,
    pub(crate) snapshot: Arc<arc_swap::ArcSwapOption<crate::jobs::ListSnapshot>>,
    pub(crate) idle: Arc<crate::telemetry::idle::History>,
    pub(super) wait_changes: Arc<tokio::sync::watch::Sender<()>>,
    last_revision: Option<(u64, u64, u64)>,
    last_published: Option<Instant>,
    #[cfg(test)]
    pub(crate) publications: usize,
}

impl ListSnapshots {
    pub(crate) fn shared(host: &str) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            cache: crate::jobs::ListViewCache::default(),
            host: host.to_owned(),
            retention_policies: BTreeMap::new(),
            snapshot: Arc::new(arc_swap::ArcSwapOption::empty()),
            idle: Arc::default(),
            wait_changes: Arc::new(tokio::sync::watch::channel(()).0),
            last_revision: None,
            last_published: None,
            #[cfg(test)]
            publications: 0,
        }))
    }

    pub(crate) fn retention_policy(
        &self,
        host: &str,
    ) -> Option<crate::historical_log::RetentionPolicy> {
        self.retention_policies.get(host).cloned()
    }

    pub(super) fn publish_if_due<S: Store>(&mut self, coordinator: &mut Manager<S>) -> bool {
        let rev = (
            coordinator.revision,
            coordinator.lease_revision,
            coordinator.state.jobs.version(),
        );
        if self.last_revision == Some(rev) && !coordinator.state.jobs.has_dirty() {
            if self
                .last_published
                .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
            {
                return false;
            }
            if let Some(previous) = self
                .snapshot
                .load_full()
                .filter(|s| !s.has_work() && s.replay_jobs.is_empty())
            {
                // Keep host readings and the snapshot age live without scanning retained jobs
                // or notifying clients waiting for a job phase change.
                let mut snapshot =
                    self.cache
                        .capture(&coordinator.state, &self.host, Some(&previous));
                self.refresh_metadata(coordinator, &mut snapshot);
                self.snapshot.store(Some(Arc::new(snapshot)));
                return true;
            }
        }
        self.publish(coordinator);
        true
    }

    pub(super) fn publish<S: Store>(&mut self, coordinator: &mut Manager<S>) {
        self.last_revision = Some((
            coordinator.revision,
            coordinator.lease_revision,
            coordinator.state.jobs.version(),
        ));
        let mut snapshot = self.cache.publish(&mut coordinator.state, &self.host);
        for job in Arc::get_mut(&mut snapshot.client_jobs).expect("new job rows") {
            if job.lease.is_some()
                && !matches!(
                    job.phase,
                    wrq_runner::Phase::Ended
                        | wrq_runner::Phase::Paused
                        | wrq_runner::Phase::Stopping
                )
            {
                let deadline = coordinator.public_lease_deadline(job);
                Arc::make_mut(job).lease_until = deadline;
            }
        }
        let durable = |job: &Arc<crate::Job>| coordinator.store.durable_ended(job);
        snapshot.http_indices = snapshot.client_jobs.iter().position(durable).map(|first| {
            (0..first)
                .chain(
                    snapshot
                        .client_jobs
                        .iter()
                        .enumerate()
                        .skip(first + 1)
                        .filter_map(|(index, job)| (!durable(job)).then_some(index)),
                )
                .collect()
        });
        self.refresh_metadata(coordinator, &mut snapshot);
        let snapshot = Arc::new(snapshot);
        let previous = self.snapshot.swap(Some(Arc::clone(&snapshot)));
        publish_attempt_views(&coordinator.root, previous.as_deref(), &snapshot);
        let _sent = self.wait_changes.send(());
        #[cfg(test)]
        {
            self.publications += 1;
        }
    }

    fn refresh_metadata<S: Store>(
        &mut self,
        coordinator: &Manager<S>,
        snapshot: &mut crate::jobs::ListSnapshot,
    ) {
        self.last_published = Some(Instant::now());
        self.retention_policies
            .clone_from(&coordinator.retention_policies);
        snapshot.recovering = coordinator.recovering;
        snapshot.recovery_checked = coordinator.recovery_checked;
        self.idle.published(snapshot);
    }
}

#[cfg(test)]
#[path = "../tests/http_tests/idle_snapshots.rs"]
mod idle_snapshots;

fn publish_attempt_views(
    root: &Path,
    previous: Option<&crate::jobs::ListSnapshot>,
    current: &crate::jobs::ListSnapshot,
) {
    for (id, job) in &current.replay_jobs {
        if job.attempt.is_some()
            && previous
                .and_then(|view| view.replay_jobs.get(id))
                .is_none_or(|old| old.attempt.is_none() || old.attempt_number != job.attempt_number)
        {
            wrq_runner::publish_log(&crate::http_replay::attempt_view_key(root, id), 1);
        }
    }
}

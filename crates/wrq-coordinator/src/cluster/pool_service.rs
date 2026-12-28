//! Pool coordinator: commit placement, then issue one bounded operation per attempt. The runner
//! owns Docker and original logs; atomic local snapshots preserve the existing HTTP log API.
use crate::forge_adapter::ForgeStartup;
use crate::{
    controls::Step,
    runner_transport::{Remote, RunnerClient, RunnerFault, RunnerReply, RunnerRequest, Runners},
    ArchiveLimits, Coordinator, Job, SqliteStore, Store,
};
use anyhow::{Context, Error, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use fs2::FileExt;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::net::UnixListener,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use wrq_runner::Phase;

pub(crate) type Tasks = BTreeMap<String, JoinHandle<Result<RunnerReply>>>;

/// Optional iroh listener settings for accepting remote and cloud runner connections.
#[derive(Clone)]
pub struct IrohPoolOptions {
    /// Coordinator's private mgr key (`[mgr] key_file`).
    pub secret_key: iroh_base::SecretKey,
    /// Relay configuration (`default`, self-hosted URL, or `disabled` in tests).
    pub relay: crate::pool_config::IrohRelayConfig,
    /// Configured static runner endpoint identities mapped to host names.
    pub host_identities: BTreeMap<iroh_base::EndpointId, String>,
    /// Optional runtime elastic enrollment authority (when `[[elastic]]` groups are configured).
    pub enrollment: Option<Arc<crate::enrollment::EnrollmentAuthority>>,
}

/// Optional QUIC/iroh listener settings for accepting outbound runner connections in pool mode.
#[derive(Clone)]
pub struct QuicPoolOptions {
    /// Optional local UDP address to bind the manager `noq` QUIC hub on.
    pub listen_addr: Option<std::net::SocketAddr>,
    /// Optional iroh listener settings on ALPN `wrq/runner/1`.
    pub iroh: Option<IrohPoolOptions>,
    /// Shared secret token required in every runner's `Hello`.
    pub auth_token: String,
}

/// Serve the global queue for configured remote runners. Clients use the same coordinator
/// socket and Docker-context transport as the combined single-host service.
pub fn serve_pool(
    root: &Path,
    pool: wrq_core::Pool,
    grace_ms: u64,
    limits: ArchiveLimits,
    shutdown: &AtomicBool,
) -> Result<()> {
    serve_pool_with_quic(root, pool, grace_ms, limits, None, shutdown)
}

pub(crate) fn start_quic_hub(
    opts: QuicPoolOptions,
    label: &str,
) -> Result<Arc<crate::runner_quic::QuicRunnerHub>> {
    let runtime = wrq_runner::io_runtime();
    let hub = runtime.block_on(async {
        match (opts.listen_addr, opts.iroh) {
            (Some(addr), Some(iroh)) => {
                let mut hub = crate::runner_quic::QuicRunnerHub::bind(
                    addr,
                    label.to_owned(),
                    opts.auth_token.clone(),
                )?;
                let id = hub
                    .attach_iroh_with_enrollment(
                        iroh.secret_key,
                        iroh.relay,
                        iroh.host_identities,
                        iroh.enrollment,
                        label.to_owned(),
                        opts.auth_token,
                    )
                    .await?;
                eprintln!("wrq: iroh runner hub listening as {id}");
                Ok::<_, Error>(hub)
            }
            (Some(addr), None) => {
                crate::runner_quic::QuicRunnerHub::bind(addr, label.to_owned(), opts.auth_token)
            }
            (None, Some(iroh)) => {
                let hub = crate::runner_quic::QuicRunnerHub::bind_iroh_with_enrollment(
                    iroh.secret_key,
                    iroh.relay,
                    iroh.host_identities,
                    iroh.enrollment,
                    label.to_owned(),
                    opts.auth_token,
                )
                .await?;
                if let Some(id) = hub.iroh_endpoint_id() {
                    eprintln!("wrq: iroh runner hub listening as {id}");
                }
                Ok(hub)
            }
            (None, None) => {
                anyhow::bail!("runner hub requires a QUIC listen address or iroh config")
            }
        }
    })?;
    if opts.listen_addr.is_some() {
        let fp: String = hub
            .cert_sha256()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        eprintln!(
            "wrq: QUIC runner hub listening on {} (cert sha256 {fp})",
            hub.local_addr()
        );
    }
    Ok(Arc::new(hub))
}

pub(crate) fn build_remotes(
    pool: &wrq_core::Pool,
    hub: Option<&Arc<crate::runner_quic::QuicRunnerHub>>,
) -> Runners {
    pool.hosts
        .iter()
        .map(|(name, host)| {
            let remote = Remote::from(host);
            let client: Arc<dyn RunnerClient> = match hub {
                Some(hub) => Arc::new(crate::runner_transport::QuicRemote {
                    host: name.clone(),
                    hub: Arc::clone(hub),
                    fallback: remote,
                }),
                None => Arc::new(remote),
            };
            (name.clone(), client)
        })
        .collect()
}

/// Sync dynamically self-registered QUIC runners into the coordinator's pool and remote map.
pub(crate) fn sync_registered_runners<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &mut Runners,
    hub: &Arc<crate::runner_quic::QuicRunnerHub>,
    last_epoch: &mut u64,
) -> Result<usize> {
    let epoch = hub.registration_epoch();
    if epoch == *last_epoch {
        return Ok(0);
    }
    let Some(pool) = coordinator.state.pool.as_mut() else {
        return Ok(0);
    };
    let mut synced = 0usize;
    for runner in hub.connected_hosts() {
        let Some(host_config) = runner.host_config else {
            continue;
        };
        let platform = Some(runner.platform)
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "linux/amd64".to_owned());
        let kinds = Some(runner.kinds)
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| {
                vec![
                    wrq_core::JobKind::Container,
                    wrq_core::JobKind::Tla,
                    wrq_core::JobKind::Quint,
                ]
            });
        let host_name = runner.host.clone();
        let enrolled_phase = coordinator
            .state
            .enrolled_hosts
            .hosts
            .get(&host_name)
            .map(crate::enrollment::EnrolledHost::effective_phase);
        if matches!(
            enrolled_phase,
            Some(
                crate::enrollment::ElasticHostPhase::Departed
                    | crate::enrollment::ElasticHostPhase::Lost
                    | crate::enrollment::ElasticHostPhase::Removable
            )
        ) {
            continue;
        }
        pool.register_or_update_host(wrq_core::PoolHost {
            name: host_name.clone(),
            context: host_name.clone(),
            container: "wrq-runner".to_owned(),
            platform,
            kinds,
            accept: None,
            ledger: wrq_core::Ledger::new(host_config),
            volumes: std::collections::BTreeSet::new(),
            available: true,
        });
        if enrolled_phase == Some(crate::enrollment::ElasticHostPhase::Draining) {
            let _ = pool.start_drain(&host_name);
        }
        remotes.entry(host_name.clone()).or_insert_with(|| {
            Arc::new(crate::runner_transport::QuicRemote {
                host: host_name.clone(),
                hub: Arc::clone(hub),
                fallback: Remote {
                    context: host_name,
                    container: "wrq-runner".to_owned(),
                },
            })
        });
        synced += 1;
    }
    let mut enrollment_changed = false;
    if let Some(snapshot) = hub.enrollment_snapshot() {
        for (name, incoming) in snapshot.hosts {
            match coordinator.state.enrolled_hosts.hosts.get_mut(&name) {
                Some(existing) => {
                    if incoming.effective_phase() == crate::enrollment::ElasticHostPhase::Departed
                        && existing.effective_phase()
                            != crate::enrollment::ElasticHostPhase::Departed
                    {
                        existing.departed = true;
                        existing.phase = crate::enrollment::ElasticHostPhase::Departed;
                        enrollment_changed = true;
                    }
                }
                None => {
                    coordinator
                        .state
                        .enrolled_hosts
                        .hosts
                        .insert(name, incoming);
                    enrollment_changed = true;
                }
            }
        }
    }
    if synced > 0 || enrollment_changed {
        coordinator.runners.clone_from(remotes);
        coordinator.store.save(&coordinator.state)?;
    }
    *last_epoch = epoch;
    Ok(synced)
}

fn is_departed_elastic_host<S: Store>(coordinator: &Coordinator<S>, host: &str) -> bool {
    coordinator
        .state
        .enrolled_hosts
        .hosts
        .get(host)
        .is_some_and(|h| h.effective_phase() == crate::enrollment::ElasticHostPhase::Departed)
}

/// Returns `Ok(true)` if `name` is in `pool.hosts`, `Ok(false)` if `name` is a departed elastic
/// host (clearing its start-fence entry), or an error if `name` is genuinely unknown.
fn update_runner_capabilities<S: Store>(
    coordinator: &mut Coordinator<S>,
    name: &str,
    result: &Result<RunnerReply>,
) {
    let Ok(reply) = result else {
        return;
    };
    if reply.host.as_deref() != Some(name) {
        return;
    }
    // A miss is not evidence that an eligible host lost its capability.
    coordinator.start_fence_runners.remove(name);
    if let Some(instance) = reply
        .instance
        .as_ref()
        .filter(|_| reply.start_confirmation_fence)
    {
        coordinator
            .start_fence_runners
            .insert(name.into(), instance.clone());
    }
    if let Some(instance) = reply
        .instance
        .as_ref()
        .filter(|_| reply.placement_settlement && reply.placement_prepare_launch)
    {
        coordinator
            .lease_runners
            .insert(name.into(), (instance.clone(), reply.placement_successors));
    }
    if !reply.model_dispatch_fence || reply.instance.is_some() {
        coordinator.model_runners.insert(
            name.into(),
            (reply.instance.clone(), reply.model_dispatch_fence),
        );
    }
    if let Some(policy) = &reply.retention_policy {
        coordinator
            .retention_policies
            .insert(name.into(), policy.clone());
    }
}

fn ensure_observed_host_present<S: Store>(
    coordinator: &mut Coordinator<S>,
    name: &str,
) -> Result<bool> {
    if coordinator
        .state
        .pool
        .as_ref()
        .is_some_and(|pool| pool.hosts.contains_key(name))
    {
        return Ok(true);
    }
    coordinator.start_fence_runners.remove(name);
    if is_departed_elastic_host(coordinator, name) {
        return Ok(false);
    }
    anyhow::bail!("unknown runner host");
}

fn job_is_live_on_host(job: &crate::Job, host: &str) -> bool {
    if job.host.as_deref() != Some(host) {
        return false;
    }
    let active_attempt = matches!(job.phase, Phase::Running | Phase::Stopping)
        || (job.cleaning_up && job.phase != Phase::Ended);
    let unsettled_placement = (job.placement_preparation.is_some()
        || job.placement_lease.is_some())
        && matches!(job.phase, Phase::Queued | Phase::Running | Phase::Stopping);
    let pinned_checkpoint =
        job.phase == Phase::Paused || (job.phase != Phase::Ended && job.checkpoint.is_some());
    active_attempt || unsettled_placement || pinned_checkpoint
}

fn job_blocks_host_removal(job: &crate::Job, host: &str) -> bool {
    job_is_live_on_host(job, host)
        || (job.host.as_deref() == Some(host) && (job.cleaning_up || job.host_lost_cpu_hold))
}

impl<S: Store> Coordinator<S> {
    /// Configure `[[elastic]]` groups for dry-run demand and sizing evaluation.
    pub fn set_elastic_groups(&mut self, groups: Vec<crate::pool_config::ElasticGroupConfig>) {
        self.elastic_dry_run.set_groups(groups);
    }

    /// Mark the named `[[elastic]]` groups as backed by a live cloud provider (`dry_run = false`).
    pub fn set_live_elastic_groups(&mut self, live: std::collections::BTreeSet<String>) {
        self.elastic_dry_run.set_live_groups(live);
    }

    /// Configure the pool's `spill_order` governing whether waiting jobs spill to elastic groups.
    pub fn set_spill_order(&mut self, spill_order: Vec<crate::pool_config::SpillDestination>) {
        self.elastic_dry_run.set_spill_order(spill_order);
    }

    /// Evaluate dry-run sizing targets for all configured `[[elastic]]` groups at `now_ms`.
    #[must_use]
    pub fn evaluate_elastic_dry_run(&self, now_ms: u64) -> Vec<wrq_api::types::ElasticGroupTarget> {
        self.elastic_dry_run.evaluate(
            self.state.pool.as_ref(),
            &self.state.jobs,
            &self.state.enrolled_hosts,
            &self.state.peer_owner,
            now_ms,
        )
    }

    /// Update idle and daily host-hour accounting, recompute dry-run targets, and log target changes.
    pub fn tick_elastic_dry_run(&mut self, now_ms: u64) {
        let active_hosts: std::collections::BTreeSet<String> = self
            .state
            .enrolled_hosts
            .hosts
            .keys()
            .filter(|host| self.host_has_active_work(host))
            .cloned()
            .collect();
        self.elastic_dry_run.record_tick(
            &self.state.enrolled_hosts,
            |host| active_hosts.contains(host),
            now_ms,
        );
        let targets = self.evaluate_elastic_dry_run(now_ms);
        self.elastic_dry_run.log_changes(&targets);
        self.state.elastic_targets = targets;
    }

    /// Whether `host` still owns live jobs (running/stopping attempts, unsettled placements, or
    /// pinned checkpoints) that have not yet been fenced or settled.
    #[must_use]
    pub fn host_has_live_jobs(&self, host: &str) -> bool {
        self.state
            .jobs
            .values()
            .any(|job| job_is_live_on_host(job, host))
    }

    /// Whether `host` still owns active attempts, unsettled placements, or pinned checkpoints.
    #[must_use]
    pub fn host_has_active_work(&self, host: &str) -> bool {
        self.state
            .pool
            .as_ref()
            .is_some_and(|pool| pool.host_has_active_work(host))
            || self
                .state
                .jobs
                .values()
                .any(|job| job_blocks_host_removal(job, host))
    }

    /// Put `host` into drain so it receives zero new placements while running attempts finish.
    pub fn start_drain_host(
        &mut self,
        hub: Option<&Arc<crate::runner_quic::QuicRunnerHub>>,
        host: &str,
    ) -> Result<()> {
        anyhow::ensure!(
            self.state
                .pool
                .as_ref()
                .context("cannot drain host without a pool")?
                .hosts
                .contains_key(host),
            "unknown pool host `{host}`"
        );
        if self.state.enrolled_hosts.hosts.contains_key(host) {
            self.state.enrolled_hosts.start_drain(host)?;
            if let Some(hub) = hub {
                hub.sync_enrolled_phase(host, crate::enrollment::ElasticHostPhase::Draining);
            }
        }
        let pool = self
            .state
            .pool
            .as_mut()
            .context("cannot drain host without a pool")?;
        let _ = pool.start_drain(host);
        let released = pool.clear_direct_container_pins();
        clear_host_image_checks(self, host, &released);
        self.store.save_as(&self.state, "host_drain")?;
        self.unsaved = false;
        Ok(())
    }

    /// Cancel draining on `host` so it can accept placements again when demand returns.
    pub fn cancel_drain_host(
        &mut self,
        hub: Option<&Arc<crate::runner_quic::QuicRunnerHub>>,
        host: &str,
    ) -> Result<()> {
        anyhow::ensure!(
            self.state
                .pool
                .as_ref()
                .context("cannot cancel drain without a pool")?
                .hosts
                .contains_key(host),
            "unknown pool host `{host}`"
        );
        if self.state.enrolled_hosts.hosts.contains_key(host) {
            self.state.enrolled_hosts.cancel_drain(host)?;
            if let Some(hub) = hub {
                hub.sync_enrolled_phase(host, crate::enrollment::ElasticHostPhase::Serving);
            }
        }
        let pool = self
            .state
            .pool
            .as_mut()
            .context("cannot cancel drain without a pool")?;
        let _ = pool.cancel_drain(host);
        self.store.save_as(&self.state, "host_undrain")?;
        self.unsaved = false;
        Ok(())
    }

    /// Transition a draining elastic host to `Removable` only when it has zero active attempts,
    /// zero unsettled placements, and zero pinned checkpoints. Returns `Ok(false)` if work remains.
    pub fn try_mark_host_removable(
        &mut self,
        hub: Option<&Arc<crate::runner_quic::QuicRunnerHub>>,
        host: &str,
    ) -> Result<bool> {
        let entry = self
            .state
            .enrolled_hosts
            .hosts
            .get(host)
            .with_context(|| format!("unknown enrolled host `{host}`"))?;
        anyhow::ensure!(
            entry.effective_phase() == crate::enrollment::ElasticHostPhase::Draining,
            "cannot mark elastic host `{host}` removable from phase {:?}",
            entry.effective_phase()
        );
        if self.host_has_active_work(host) {
            return Ok(false);
        }
        self.state.enrolled_hosts.mark_removable(host)?;
        if let Some(hub) = hub {
            hub.sync_enrolled_phase(host, crate::enrollment::ElasticHostPhase::Removable);
        }
        self.store.save_as(&self.state, "host_removable")?;
        self.unsaved = false;
        Ok(true)
    }

    /// Transition a `Serving`, `Draining`, or `Removable` elastic host to `Lost` after preemption
    /// or contact loss, blocking placements and releasing pinned container image builds.
    pub fn mark_host_lost(
        &mut self,
        hub: Option<&Arc<crate::runner_quic::QuicRunnerHub>>,
        host: &str,
    ) -> Result<()> {
        self.state.enrolled_hosts.mark_lost(host)?;
        if let Some(hub) = hub {
            hub.sync_enrolled_phase(host, crate::enrollment::ElasticHostPhase::Lost);
        }
        let mut released = Vec::new();
        if let Some(pool) = self.state.pool.as_mut() {
            if let Some(entry) = pool.hosts.get_mut(host) {
                entry.available = false;
            }
            let _ = pool.start_drain(host);
            released = pool.clear_direct_container_pins();
        }
        clear_host_image_checks(self, host, &released);
        self.store.save_as(&self.state, "host_lost")?;
        self.unsaved = false;
        Ok(())
    }

    /// Cleanly depart a `Removable`, `Lost`, or already-`Departed` elastic host: revoke its iroh
    /// identity, close its active connection, mark it departed in durable state, and remove it from
    /// active pool placement. Enforces `inv_delete_only_from_removable_or_lost` and `inv_deleted_is_empty`.
    pub fn depart_enrolled_host(
        &mut self,
        hub: Option<&Arc<crate::runner_quic::QuicRunnerHub>>,
        host: &str,
    ) -> Result<()> {
        let phase = self
            .state
            .enrolled_hosts
            .hosts
            .get(host)
            .with_context(|| format!("unknown enrolled host `{host}`"))?
            .effective_phase();
        anyhow::ensure!(
            matches!(
                phase,
                crate::enrollment::ElasticHostPhase::Removable
                    | crate::enrollment::ElasticHostPhase::Lost
                    | crate::enrollment::ElasticHostPhase::Departed
            ),
            "cannot depart elastic host `{host}` from phase {phase:?}; drain and mark removable or lost first"
        );
        if phase == crate::enrollment::ElasticHostPhase::Removable {
            anyhow::ensure!(
                !self.host_has_active_work(host),
                "cannot depart elastic host `{host}` while active work remains"
            );
        } else if phase == crate::enrollment::ElasticHostPhase::Lost {
            anyhow::ensure!(
                !self.host_has_live_jobs(host),
                "cannot depart lost elastic host `{host}` before its jobs are fenced or settled"
            );
        }
        if phase == crate::enrollment::ElasticHostPhase::Lost {
            for job in self.state.jobs.values_mut() {
                if job.host.as_deref() == Some(host) && job.phase == Phase::Ended {
                    if job.host_lost_cpu_hold {
                        job.host_lost_cpu_hold = false;
                        job.fault = None;
                    }
                    job.cleaning_up = false;
                }
            }
        }
        let _ = self.state.enrolled_hosts.depart(host)?;
        if let Some(hub) = hub {
            hub.revoke_host(host);
        }
        self.runners.remove(host);
        if let Some(pool) = self.state.pool.as_mut() {
            let _ = pool.cancel_drain(host);
            pool.hosts.remove(host);
            pool.retired_placements
                .retain(|_, retired| retired.host != host);
        }
        self.store.save_as(&self.state, "enroll_depart")?;
        self.unsaved = false;
        Ok(())
    }
}

pub(crate) fn sync_hub_if_present<S: Store>(
    hub: Option<&Arc<crate::runner_quic::QuicRunnerHub>>,
    coordinator: &mut Coordinator<S>,
    remotes: &mut Runners,
    last_epoch: &mut u64,
) -> Result<()> {
    if let Some(hub) = hub {
        sync_registered_runners(coordinator, remotes, hub, last_epoch)?;
    }
    Ok(())
}

pub(crate) fn init_elastic_dry_run_from_hub<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<crate::runner_quic::QuicRunnerHub>>,
    now_ms: u64,
) -> crate::elastic_reconciler::ElasticReconciler {
    let Some(hub) = hub else {
        return crate::elastic_reconciler::ElasticReconciler::new();
    };
    let groups = hub.elastic_groups();
    if groups.is_empty() {
        return crate::elastic_reconciler::ElasticReconciler::new();
    }
    let reconciler = crate::elastic_reconciler::ElasticReconciler::for_groups(&groups);
    let live = reconciler.live_group_names(&groups);
    coordinator.set_spill_order(hub.spill_order());
    coordinator.set_elastic_groups(groups);
    coordinator.set_live_elastic_groups(live);
    coordinator.tick_elastic_dry_run(now_ms);
    reconciler
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal pool tick helper threading hub, reconciler, peer runtime, remotes, and tasks"
)]
fn sync_and_tick<S: Store>(
    hub: Option<&Arc<crate::runner_quic::QuicRunnerHub>>,
    last_epoch: &mut u64,
    coordinator: &mut Coordinator<S>,
    remotes: &mut Runners,
    tasks: &mut Tasks,
    elastic_reconciler: &mut crate::elastic_reconciler::ElasticReconciler,
    peer_runtime: Option<&mut crate::peer_runtime::PeerRuntime>,
    now: u64,
) -> Result<()> {
    sync_hub_if_present(hub, coordinator, remotes, last_epoch)?;
    let result = tick(coordinator, remotes, tasks, now);
    coordinator.tick_elastic_dry_run(now);
    let _ = elastic_reconciler.poll_async(coordinator, hub, now);
    if let Some(peer) = peer_runtime {
        peer.tick(coordinator, now);
    }
    result
}

/// Serve the global queue, optionally accepting outbound `noq` QUIC runner connections in addition
/// to the configured Docker-context fallback transport.
pub fn serve_pool_with_quic(
    root: &Path,
    pool: wrq_core::Pool,
    grace_ms: u64,
    limits: ArchiveLimits,
    quic: Option<QuicPoolOptions>,
    shutdown: &AtomicBool,
) -> Result<()> {
    serve_pool_with_options(root, pool, grace_ms, limits, quic, None, shutdown)
}

/// Serve the global queue with optional QUIC/iroh runner hub and optional live `PeerLink` runtime.
pub fn serve_pool_with_options(
    root: &Path,
    pool: wrq_core::Pool,
    grace_ms: u64,
    limits: ArchiveLimits,
    quic: Option<QuicPoolOptions>,
    peer: Option<crate::peer_runtime::PeerRuntimeConfig>,
    shutdown: &AtomicBool,
) -> Result<()> {
    struct HubGuard(Arc<crate::runner_quic::QuicRunnerHub>);
    impl Drop for HubGuard {
        fn drop(&mut self) {
            self.0.shutdown();
        }
    }

    fs::create_dir_all(root)?;
    let label = pool
        .hosts
        .keys()
        .next()
        .cloned()
        .unwrap_or_else(|| "manager".to_owned());
    anyhow::ensure!(
        !pool.hosts.is_empty() || quic.is_some(),
        "pool requires at least one host or --listen-runners"
    );
    anyhow::ensure!(
        quic.as_ref().and_then(|q| q.iroh.as_ref()).is_none() || peer.is_none(),
        "cannot start both iroh runner hub and peer runtime on the same coordinator"
    );
    crate::service::name_tick();
    let hub = quic
        .map(|opts| start_quic_hub(opts, &label).map(HubGuard))
        .transpose()?;
    let mut peer_runtime = peer
        .map(crate::peer_runtime::PeerRuntime::start)
        .transpose()?;
    let snapshots = crate::http::ListSnapshots::shared(&label);
    let remotes = build_remotes(&pool, hub.as_ref().map(|guard| &guard.0));
    let history = crate::http_attempt_log::RemoteHistory::new(
        root.to_path_buf(),
        remotes.clone(),
        Arc::clone(&snapshots),
    );
    let auth_config = pool
        .hosts
        .values()
        .find_map(|host| host.ledger.config().auth.clone());
    let http = crate::http::HttpServer::bind_with_source(
        &std::env::var("WRQ_HTTP_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into()),
        root,
        &label,
        snapshots,
        Arc::new(history),
    )?
    .with_auth(auth_config)?
    .with_replay(crate::replay_listener::configured()?)?;
    let result = serve_inner_with_peer(
        root,
        pool,
        grace_ms,
        limits,
        shutdown,
        Some(http),
        &remotes,
        hub.as_ref().map(|guard| Arc::clone(&guard.0)),
        peer_runtime.as_mut(),
    );
    if let Some(mut peer) = peer_runtime {
        peer.shutdown();
    }
    drop(hub);
    result
}

#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "internal pool loop entry threading optional QUIC hub alongside existing test params"
)]
pub(crate) fn serve_inner(
    root: &Path,
    startup: impl Into<ForgeStartup<wrq_core::Pool>>,
    grace_ms: u64,
    limits: ArchiveLimits,
    shutdown: &AtomicBool,
    http: Option<crate::http::HttpServer>,
    initial_remotes: &Runners,
    quic_hub: Option<Arc<crate::runner_quic::QuicRunnerHub>>,
) -> Result<()> {
    serve_inner_with_peer(
        root,
        startup,
        grace_ms,
        limits,
        shutdown,
        http,
        initial_remotes,
        quic_hub,
        None,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal pool loop entry threading optional QUIC hub and peer runtime"
)]
pub(crate) fn serve_inner_with_peer(
    root: &Path,
    startup: impl Into<ForgeStartup<wrq_core::Pool>>,
    grace_ms: u64,
    limits: ArchiveLimits,
    shutdown: &AtomicBool,
    mut http: Option<crate::http::HttpServer>,
    initial_remotes: &Runners,
    quic_hub: Option<Arc<crate::runner_quic::QuicRunnerHub>>,
    mut peer_runtime: Option<&mut crate::peer_runtime::PeerRuntime>,
) -> Result<()> {
    let mut remotes = initial_remotes.clone();
    let mut last_reg_epoch = 0u64;
    let startup = startup.into();
    fs::create_dir_all(root)?;
    let absolute = fs::canonicalize(root)?;
    let root = absolute.as_path();
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join("coordinator.lock"))?;
    lock.try_lock_exclusive()
        .context("another coordinator owns this state directory")?;
    let sampling = crate::thread_cpu::start(crate::thread_cpu::INTERVAL);
    let path = root.join("coordinator.sock");
    if path.exists() {
        fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    let pool = &startup.config;
    let host = pool.hosts.keys().next().context("pool requires a host")?;
    let snapshots = crate::http::list_snapshots(http.as_ref(), host);
    let allocation_host = host.clone();
    let mut coordinator = Coordinator::open_pool_with_forge(
        SqliteStore::open(&root.join("state.sqlite"))?,
        root.into(),
        startup,
        grace_ms,
    )?;
    coordinator.limits = limits;
    coordinator.runners.clone_from(&remotes);
    let mut elastic_reconciler =
        init_elastic_dry_run_from_hub(&mut coordinator, quic_hub.as_ref(), crate::service::now());
    let cap = coordinator.limits.compressed.saturating_mul(4).div_ceil(3) + 1024 * 1024;
    coordinator.start_contact_clocks(crate::service::now());
    coordinator.list_snapshots = Some(Arc::clone(&snapshots));
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    if let Some(sampling) = &sampling {
        sampling.record_usage(crate::runner_usage::Recorder::new(
            root,
            &snapshots.lock().unwrap(),
        ));
    }
    let _allocation_recorder = crate::allocation_recorder::start(
        root.join(crate::sample_store::FILE),
        allocation_host,
        Arc::clone(&snapshots.lock().unwrap().snapshot),
    );
    let acceptor = crate::service::SocketAcceptor::with_snapshots(
        listener,
        cap,
        Duration::from_secs(5),
        &snapshots,
    );
    let mut tasks = recover_admissions(&coordinator, &remotes)?;
    let mut inventory_at = 0;
    let mut cpu_load_at = 0;
    let mut cache_maintenance_at = 0;
    let mut metric_maintenance_at = 0;
    let mut metric_maintenance = None;
    let cache_age_ms = crate::http_attempt_log::configured_max_age_ms();
    let mut forge = coordinator.forge.poller();
    let backfill = crate::ended_jobs::Backfill::start(root);
    crate::Startup::report(root, "service up", None);
    while !shutdown.load(Ordering::Relaxed) {
        let mut timing = crate::service::PassTiming::new();
        forge.step(&mut coordinator, crate::service::now());
        if poll_pool_http(&mut http, &mut coordinator, &remotes, shutdown, &mut timing)? {
            break;
        }
        timing.mark("forgejo_and_http");
        let request = match acceptor.receive.try_recv() {
            Ok((socket, command)) => Some(respond_socket(
                &mut coordinator,
                &remotes,
                socket,
                &command,
                &snapshots,
            )),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                anyhow::bail!("socket acceptor stopped")
            }
        };
        timing.mark_request(request);
        let now = crate::service::now();
        sync_and_tick(
            quic_hub.as_ref(),
            &mut last_reg_epoch,
            &mut coordinator,
            &mut remotes,
            &mut tasks,
            &mut elastic_reconciler,
            peer_runtime.as_deref_mut(),
            now,
        )?;
        crate::sample_store::maintain(
            &coordinator,
            now,
            &mut metric_maintenance_at,
            &mut metric_maintenance,
        );
        timing.mark("observe_and_admit");
        if now.saturating_sub(inventory_at) >= 5000 {
            refresh(&mut coordinator, &remotes, &mut tasks)?;
            inventory_at = now;
        }
        refresh_cpu_load(&coordinator, &remotes, &mut tasks, &mut cpu_load_at, now);
        timing.mark("inventory");
        if now.saturating_sub(cache_maintenance_at) >= 60_000 {
            crate::http_attempt_log::maintain_state(root, &coordinator.state, now, cache_age_ms);
            crate::build_log::expire(&coordinator, now);
            cache_maintenance_at = now;
        }
        crate::http::publish_list_snapshot_if_due(&snapshots, &mut coordinator);
        timing.mark("publish_list");
        idle(&mut http, &mut coordinator, &mut timing)?;
        timing.mark("sleep");
    }
    drop(acceptor.stop(|socket, command| {
        respond_socket(&mut coordinator, &remotes, socket, &command, &snapshots);
    })?);
    drop(backfill);
    forge.finish();
    let now = crate::service::now();
    for (id, task) in tasks {
        settle_task(&mut coordinator, &id, join(task), now)?;
    }
    fs::remove_file(path)?;
    Ok(())
}

fn poll_pool_http<S: Store>(
    http: &mut Option<crate::http::HttpServer>,
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    shutdown: &AtomicBool,
    timing: &mut crate::service::PassTiming,
) -> Result<bool> {
    if let Some(http) = http {
        http.sync_pool_remotes(remotes);
        http.poll(coordinator)?;
        http.poll_fleet_restart(coordinator, Some(remotes), shutdown);
        timing.add_requests(http.take_request_costs());
    }
    Ok(shutdown.load(Ordering::Relaxed))
}

pub(crate) fn idle<S: Store>(
    http: &mut Option<crate::http::HttpServer>,
    coordinator: &mut Coordinator<S>,
    timing: &mut crate::service::PassTiming,
) -> Result<()> {
    let duration = Duration::from_millis(100);
    if let Some(http) = http {
        // A wait woken by publication needs its keyed read before the next tick.
        http.poll_pool_idle(coordinator, duration)?;
        timing.add_requests(http.take_request_costs());
    } else {
        thread::sleep(duration);
    }
    Ok(())
}

pub(crate) fn respond_socket<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    socket: std::os::unix::net::UnixStream,
    command: &crate::Request,
    snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
) -> String {
    if command.verb == "submit" {
        return respond_submit(
            coordinator,
            socket,
            command,
            snapshots,
            crate::service::now(),
        );
    }
    let replied = std::cell::RefCell::new(Vec::new());
    let detail = crate::service::respond_parsed(
        coordinator,
        &|job, after| fetch_logs(remotes, job, after, &replied),
        socket,
        command,
        &|coordinator| crate::http::publish_list_snapshot(snapshots, coordinator),
    );
    for host in replied.take() {
        coordinator.host_answered(&host, crate::service::now());
    }
    detail
}

/// Poll load independently of inventory, with headroom before its five-second expiry.
pub(crate) fn refresh_cpu_load<S: Store>(
    coordinator: &Coordinator<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    last: &mut u64,
    now: u64,
) {
    if now.saturating_sub(*last) < 1_000 {
        return;
    }
    *last = now;
    for (name, remote) in remotes {
        if coordinator
            .state
            .pool
            .as_ref()
            .and_then(|pool| pool.hosts.get(name))
            .and_then(|host| host.ledger.config().tests_pool())
            .is_none()
        {
            continue;
        }
        tasks.entry(format!("%load:{name}")).or_insert_with(|| {
            let remote = remote.clone();
            wrq_runner::spawn_named("runner-load", move || {
                let started = std::time::Instant::now();
                let mut reply =
                    remote.call(&RunnerRequest::new(crate::runner_transport::CPU_LOAD, ""))?;
                reply.cpu_load_requested = Some(started);
                Ok(reply)
            })
        });
    }
}

pub(crate) fn respond_submit<S: Store>(
    coordinator: &mut Coordinator<S>,
    socket: std::os::unix::net::UnixStream,
    command: &crate::Request,
    snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
    now: u64,
) -> String {
    let mut result = coordinator.handle(command, now);
    let mut socket = Some(socket);
    if let Err(error) = &mut result {
        if coordinator.defer_intake(error, now, || {
            let socket = socket.take().expect("exec reply socket");
            let command = command.clone();
            let snapshots = Arc::clone(snapshots);
            let version = command.version;
            (
                Box::new(move |coordinator, now| {
                    let mut response = coordinator.handle(&command, now)?;
                    response.recovering = coordinator.recovering;
                    crate::http::publish_list_snapshot(&snapshots, coordinator);
                    Ok(response)
                }),
                Box::new(move |result| crate::service::write_response(socket, result, version)),
            )
        }) {
            return "verb=submit".into();
        }
    }
    reply_submit(
        coordinator,
        socket.expect("immediate reply socket"),
        command,
        snapshots,
        result,
    );
    "verb=submit".into()
}

fn reply_submit<S: Store>(
    coordinator: &mut Coordinator<S>,
    socket: std::os::unix::net::UnixStream,
    command: &crate::Request,
    snapshots: &Arc<std::sync::Mutex<crate::http::ListSnapshots>>,
    result: Result<crate::Response>,
) {
    let version = if wrq_core::accepts(command.version) {
        command.version
    } else {
        wrq_core::PROTOCOL_VERSION
    };
    crate::http::publish_list_snapshot(snapshots, coordinator);
    crate::service::write_response(
        socket,
        result.map(|mut response| {
            response.recovering = coordinator.recovering;
            response
        }),
        version,
    );
}

pub(crate) fn refresh<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
) -> Result<()> {
    for (host, remote) in remotes {
        let key = format!("@{host}");
        if let std::collections::btree_map::Entry::Vacant(entry) = tasks.entry(key) {
            coordinator.model_info_contact.remove(host);
            let mut request = RunnerRequest::new("runner-info", "");
            request.sweep_build_keys = coordinator.image_checks.protected();
            let remote = remote.clone();
            entry.insert(wrq_runner::spawn_named("runner-info", move || {
                remote.call(&request)
            }));
        }
        let key = format!("${host}");
        if let std::collections::btree_map::Entry::Vacant(entry) = tasks.entry(key) {
            let mut request = RunnerRequest::new("runner-retain", "");
            request.checkpoint_refs = runner_checkpoint_refs(coordinator, host);
            request.retired_attempts = retired_attempts(coordinator, host);
            request.live_attempts = runner_live_attempts(coordinator, host);
            request.coverage = coordinator.coverage.get(host).cloned();
            let remote = remote.clone();
            entry.insert(wrq_runner::spawn_named("runner-retain", move || {
                remote.call(&request)
            }));
        }
    }
    refresh_retention(coordinator, remotes, tasks);
    poll_retired_placements(coordinator, remotes, tasks);
    coordinator.retain_archives()
}

fn poll_retired_placements<S: Store>(
    coordinator: &Coordinator<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
) {
    let Some(pool) = &coordinator.state.pool else {
        return;
    };
    for (attempt, retired) in &pool.retired_placements {
        let key = format!("!lost:{attempt}");
        tasks.entry(key).or_insert_with(|| {
            let remote = remotes[&retired.host].clone();
            let mut request = RunnerRequest::new("runner-recover", attempt);
            request.expected_host = Some(retired.host.clone());
            request.placement_cleanup = Some(crate::runner_transport::PlacementGrant {
                instance: retired.instance.clone(),
                deadline_ms: retired.deadline_ms,
            });
            wrq_runner::spawn_named("runner-recover", move || remote.call(&request))
        });
    }
}

pub(crate) fn settle_retired_placement<S: Store>(
    coordinator: &mut Coordinator<S>,
    attempt: &str,
    result: Result<RunnerReply>,
    now: u64,
) -> Result<()> {
    let pool = coordinator.state.pool.as_mut().context("missing pool")?;
    let Some(retired) = pool.retired_placements.get(attempt) else {
        return Ok(());
    };
    let Ok(reply) = result else {
        return Ok(());
    };
    if reply.placement_cleaned
        && reply.host.as_ref() == Some(&retired.host)
        && reply.instance.as_ref() == Some(&retired.instance)
    {
        let host = retired.host.clone();
        pool.release_retired_placement(attempt);
        if reply.engine_stalled_secs.is_none() {
            coordinator.host_answered(&host, now);
        }
        coordinator.urgent_unsaved = true;
    }
    Ok(())
}

// Bound full-record reads both at dispatch and when completed replies settle on the loop.
const RETENTION_BATCH: usize = 32;

fn refresh_retention<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
) {
    let outstanding = tasks.keys().filter(|id| id.starts_with('~')).count();
    let mut slots = RETENTION_BATCH.saturating_sub(outstanding);
    if slots == 0 {
        return;
    }
    // The jobs map gives candidates in id order. Resume after the last tried id, including
    // failures, so retained logs and unreadable rows cannot starve later ids.
    let mut ids = retention_targets(coordinator);
    if let Some(after) = &coordinator.retention_after {
        let split = ids.partition_point(|id| id <= after);
        ids.rotate_left(split);
    }
    for id in ids {
        let key = format!("~{id}");
        if let std::collections::btree_map::Entry::Vacant(entry) = tasks.entry(key) {
            slots -= 1;
            match retention_task(coordinator, remotes, &id) {
                Ok(task) => {
                    entry.insert(task);
                }
                Err(error) => {
                    eprintln!("wrq: cannot dispatch retention refresh for {id}: {error:#}")
                }
            }
            coordinator.retention_after = Some(id);
            if slots == 0 {
                break;
            }
        }
    }
}

fn retention_task<S: Store>(
    coordinator: &Coordinator<S>,
    remotes: &Runners,
    id: &str,
) -> Result<JoinHandle<Result<RunnerReply>>> {
    let job = coordinator
        .job_by_id(id)?
        .context("missing retention job")?;
    let remote = remote_for(remotes, &job)?.clone();
    let request = observing(coordinator, "runner-recover", &job)?;
    Ok(wrq_runner::spawn_named("runner-recover", move || {
        remote.call(&request)
    }))
}

pub(crate) fn retention_targets<S: Store>(coordinator: &Coordinator<S>) -> Vec<String> {
    coordinator
        .state
        .jobs
        .values()
        .filter(|job| {
            matches!(job.phase, Phase::Ended | Phase::Paused)
                && !(job.placement_lease.is_some() && job.contact == wrq_core::JobContact::HostLost)
                && job.attempt.is_some()
                && !job.host_lost_cpu_hold
        })
        .filter(|job| {
            coordinator.state.retains_lost_load_hold(job)
                || wrq_runner::attempt_version_readonly(
                    &coordinator.root.join("attempts"),
                    &job.attempt_id(),
                )
                .is_some()
        })
        .map(|job| job.id.clone())
        .collect()
}

pub(crate) fn runner_live_attempts<S: Store>(
    coordinator: &Coordinator<S>,
    host: &str,
) -> std::collections::BTreeSet<String> {
    coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.host.as_deref() == Some(host))
        .filter(|job| {
            cleanup_held(coordinator, job)
                || !matches!(job.phase, Phase::Ended | Phase::Paused | Phase::Queued)
        })
        .map(crate::Job::attempt_id)
        .chain(coordinator.state.pool.iter().flat_map(|pool| {
            pool.retired_placements
                .iter()
                .filter(move |(_, retired)| retired.host == host)
                .map(|(attempt, _)| attempt.clone())
        }))
        .collect()
}

pub(crate) fn runner_checkpoint_refs<S: Store>(
    coordinator: &Coordinator<S>,
    host: &str,
) -> std::collections::BTreeSet<String> {
    coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.host.as_deref() == Some(host))
        .flat_map(|job| {
            let mut references = std::collections::BTreeSet::new();
            if cleanup_held(coordinator, job) || !matches!(job.phase, Phase::Ended | Phase::Paused)
            {
                references.insert(job.attempt_id());
            }
            if let Some(checkpoint) = job.kept_checkpoint() {
                references.insert(checkpoint.attempt.clone());
            }
            references
        })
        .collect()
}

pub(crate) fn retired_attempts<S: Store>(
    coordinator: &Coordinator<S>,
    host: &str,
) -> std::collections::BTreeSet<String> {
    coordinator
        .state
        .jobs
        .values()
        .filter(|job| job.host.as_deref() == Some(host))
        .flat_map(|job| {
            (0..=job.attempt_number).filter_map(|number| {
                let id = job.attempt_id_at(number);
                let active = number == job.attempt_number
                    && (cleanup_held(coordinator, job)
                        || !matches!(job.phase, Phase::Ended | Phase::Paused));
                let kept = job
                    .kept_checkpoint()
                    .is_some_and(|checkpoint| checkpoint.attempt == id);
                if active || kept {
                    None
                } else {
                    Some(id)
                }
            })
        })
        .collect()
}

pub(crate) fn recover_admissions<S: Store>(
    coordinator: &Coordinator<S>,
    remotes: &Runners,
) -> Result<Tasks> {
    let mut tasks = Tasks::new();
    // Observe committed attempt identities; never replay a start after coordinator restart.
    for job in coordinator.state.jobs.values().filter(|job| {
        cleanup_held(coordinator, job)
            || !matches!(job.phase, Phase::Queued | Phase::Ended | Phase::Paused)
    }) {
        let remote = remote_for(remotes, job)?.clone();
        let request = observing(coordinator, "runner-recover", job)?;
        tasks.insert(
            job.id.clone(),
            wrq_runner::spawn_named("runner-recover", move || remote.call(&request)),
        );
    }
    Ok(tasks)
}

/// A request that observes a job's attempt, acknowledging the level facts already stored.
pub(crate) fn observing<S: Store>(
    coordinator: &Coordinator<S>,
    verb: &str,
    job: &crate::Job,
) -> Result<RunnerRequest> {
    let id = job.attempt_id();
    let mut request = RunnerRequest::new(verb, &id);
    request.acknowledged = coordinator.store.acknowledged(&id)?;
    request.check_lent_create = job.checks_launch_settlement();
    if verb == "runner-recover" {
        request
            .model_dispatch_instance
            .clone_from(&job.model_dispatch_instance);
        if cleanup_held(coordinator, job) {
            request.placement_cleanup = job
                .placement_lease
                .as_ref()
                .map(|issued| issued.grant.clone())
                .or_else(|| {
                    job.placement_preparation.as_ref().map(|pending| {
                        crate::runner_transport::PlacementGrant {
                            instance: pending.instance.clone(),
                            deadline_ms: pending.until_ms,
                        }
                    })
                });
        }
        request.settled_history = job.settled_lease_history();
    }
    bind_expected_host(&mut request, job);
    Ok(request)
}

pub(crate) fn bind_expected_host(request: &mut RunnerRequest, job: &crate::Job) {
    let lent_admission = request
        .admission
        .as_ref()
        .and_then(|admission| admission.tests_pool.as_ref())
        .is_some_and(|share| share.lent);
    if request.image_reservation.is_some()
        || request.placement_cleanup.is_some()
        || request.check_lent_create
        || lent_admission
        || job.direct_lent_launch_cpus.is_some()
        || job.host_lost_cpu_hold
        || request.model_dispatch_instance.is_some()
        || job.start_confirmation_instance.is_some()
    {
        request.expected_host.clone_from(&job.host);
    }
}

fn remote_for<'a>(remotes: &'a Runners, job: &crate::Job) -> Result<&'a Arc<dyn RunnerClient>> {
    remotes
        .get(job.host.as_deref().context("job has no placement")?)
        .context("job host is absent from pool")
}

/// A log page from the job's runner. The host is noted in `replied` when its runner itself replied,
/// so the caller counts it as contact once the request is done. A page from an older runner that
/// names no host is accepted and counted too, with its identity unverified.
pub(crate) fn fetch_logs(
    remotes: &Runners,
    job: &crate::Job,
    after: u64,
    replied: &std::cell::RefCell<Vec<String>>,
) -> Result<wrq_runner::LogPage> {
    let result = remote_for(remotes, job)?.logs_checked(job, after);
    let host = job.host.as_deref().unwrap_or_default();
    if result.as_ref().is_ok_and(|(_, engine_ok)| *engine_ok)
        || result
            .as_ref()
            .err()
            .is_some_and(|e| crate::pool_contact::fault_replied(host, e))
    {
        replied.borrow_mut().push(host.to_owned());
    }
    result.map(|(page, _)| page)
}

pub(crate) fn join(task: JoinHandle<Result<RunnerReply>>) -> Result<RunnerReply> {
    task.join()
        .map_err(|_panic| anyhow::anyhow!("runner operation panicked"))?
}

fn settle_image_release<S: Store>(
    coordinator: &mut Coordinator<S>,
    result: Result<RunnerReply>,
    now: u64,
) -> Result<()> {
    if let Some((id, proved)) = held_release(coordinator, &result, now) {
        // Older runners may close the epoch without reporting whether the start was accepted.
        if !proved {
            return Ok(());
        }
        crate::pool_contact::release_lost_cpu_hold(coordinator, &id);
        // Replay the runner proof after a crash until the ledger release is durable.
        coordinator.save_now(now, "host_loss_image_release")?;
    }
    coordinator.pool_fence.released(&coordinator.root, result)
}

fn held_release<S: Store>(
    coordinator: &Coordinator<S>,
    result: &Result<RunnerReply>,
    now: u64,
) -> Option<(String, bool)> {
    let (attempt, host) = coordinator.pool_fence.release_target()?;
    let job = coordinator.state.jobs.values().find(|job| {
        job.host_lost_cpu_hold
            && job.host.as_deref() == Some(host)
            && job.attempt_id() == attempt
            && !coordinator.start_proof_due(job, now)
    })?;
    let proved = result.as_ref().is_ok_and(|reply| {
        reply.host.as_deref() == Some(host) && reply.error.is_none() && reply.not_accepted
    });
    Some((job.id.clone(), proved))
}

fn rejects_start_reply<S: Store>(
    coordinator: &Coordinator<S>,
    id: &str,
    reply: Option<&RunnerReply>,
) -> bool {
    let Some(job) = coordinator.state.jobs.get(id) else {
        return false;
    };
    let attempt = reply.and_then(|reply| reply.attempt.as_ref());
    if job.placement_successor
        && (job.host.is_none() || attempt.is_some_and(|attempt| attempt.id != job.attempt_id()))
    {
        return true;
    }
    let Some((reply, attempt)) = reply.zip(attempt) else {
        return false;
    };
    coordinator.rejects_start_observation(id, attempt)
        && crate::pool_placement_lease::preparation_status(job, reply).is_none()
}

/// Count a finished runner call as contact, after settling any hold on an ended host-lost job.
pub(crate) fn settle_task<S: Store>(
    coordinator: &mut Coordinator<S>,
    id: &str,
    result: Result<RunnerReply>,
    now: u64,
) -> Result<()> {
    if let Some(key) = id.strip_prefix('^') {
        crate::pool_growth::settle(coordinator, key, result, now);
        return Ok(());
    }
    if let Some(attempt) = id.strip_prefix("!lost:") {
        return settle_retired_placement(coordinator, attempt, result, now);
    }
    if rejects_start_reply(coordinator, id, result.as_ref().ok()) {
        // Do not let an old reply record execution or a fault on the successor.
        return Ok(());
    }
    if id == crate::pool_image_fence::RELEASE_TASK {
        return settle_image_release(coordinator, result, now);
    }
    if let Some(name) = id.strip_prefix("%load:") {
        // A telemetry failure does not change host contact or discard a still-fresh reading.
        if let Ok(reply) = result {
            if let Some(host) = coordinator
                .state
                .pool
                .as_mut()
                .and_then(|pool| pool.hosts.get_mut(name))
            {
                observe_load(&mut host.ledger, name, reply, now, &mut coordinator.unsaved);
            } else if !is_departed_elastic_host(coordinator, name) {
                anyhow::bail!("unknown runner host");
            }
        }
        return Ok(());
    }
    let ended_host_lost = coordinator.ended_host_lost(id);
    let dispatch_refused = result
        .as_ref()
        .is_ok_and(|reply| reply.model_dispatch_refused);
    let retention_job = id.strip_prefix('~').filter(|_| !dispatch_refused);
    if let Some(job_id) = retention_job {
        // Recovery can clear a shared load hold before this answer enables placement.
        settle_lost_load_hold(coordinator, job_id, &result, true);
    }
    let mut cleanup_host = None;
    if let Some((host, answered)) = crate::pool_contact::answer_of(coordinator, id, &result) {
        if answered {
            let instance = match &result {
                Ok(reply) => reply.instance.as_ref(),
                Err(error) => error
                    .downcast_ref::<RunnerFault>()
                    .and_then(|fault| fault.instance.as_ref()),
            };
            if id.starts_with('@') {
                let contact = coordinator.model_info_contact.remove(&host);
                if matches!((&result, contact.as_ref()), (Ok(_), Some(seen)) if seen.iter().any(|seen| instance != Some(seen)))
                {
                    return Ok(());
                }
            } else if let Some(instance) = instance {
                if coordinator
                    .start_fence_runners
                    .get(&host)
                    .is_some_and(|cached| cached != instance)
                {
                    coordinator.start_fence_runners.remove(&host);
                }
                coordinator
                    .model_info_contact
                    .entry(host.clone())
                    .or_default()
                    .insert(instance.clone());
                if coordinator
                    .lease_runners
                    .get(&host)
                    .is_some_and(|(cached, _)| cached != instance)
                {
                    coordinator.lease_runners.remove(&host);
                }
                if coordinator
                    .model_runners
                    .get(&host)
                    .is_some_and(|(cached, _)| cached.as_ref() != Some(instance))
                {
                    coordinator.model_runners.remove(&host);
                }
            }
            if ended_host_lost {
                cleanup_host = Some(host);
            } else {
                coordinator.host_answered(&host, now);
            }
        } else {
            coordinator.retention_policies.remove(&host);
        }
    }
    if coordinator
        .state
        .jobs
        .get(id)
        .is_some_and(|job| coordinator.start_proof_due(job, now))
    {
        return Ok(());
    }
    if ended_host_lost {
        settle_ended_host_lost(coordinator, id, result, dispatch_refused);
        // Use the ledger after cleanup to decide whether this answer enables placement.
        if let Some(host) = cleanup_host {
            coordinator.host_answered(&host, now);
        }
        return Ok(());
    }
    if result
        .as_ref()
        .is_ok_and(|reply| reply.prepared_start_refused)
    {
        return retry_prepared_start(coordinator, id, now);
    }
    if dispatch_refused {
        return coordinator.receive_observation(
            id,
            Err(anyhow::anyhow!(
                "runner refused model start before acceptance"
            )),
            true,
        );
    }
    if let Some(job_id) = retention_job {
        observe_retention(coordinator, job_id, result);
        Ok(())
    } else if let Some((reply, attempt)) = result
        .as_ref()
        .ok()
        .and_then(|reply| Some((reply, reply.placement_cleaning_up.as_deref()?)))
    {
        if coordinator.state.jobs.get(id).is_some_and(|job| {
            crate::pool_placement_lease::cleanup_visible(job, reply, attempt, now)
        }) {
            coordinator
                .state
                .jobs
                .get_mut(id)
                .expect("tracked job")
                .cleaning_up = true;
        }
        Ok(())
    } else {
        observe(coordinator, id, result, now)
    }
}

fn retry_prepared_start<S: Store>(
    coordinator: &mut Coordinator<S>,
    id: &str,
    now: u64,
) -> Result<()> {
    use crate::image_admission::MAX_PREPARED_START_RETRIES;

    let job = coordinator
        .state
        .jobs
        .get_mut(id)
        .context("missing start job")?;
    let stopping = job.phase == Phase::Stopping;
    let retries = job.prepared_start_retries.unwrap_or_default();
    if !stopping && retries >= MAX_PREPARED_START_RETRIES {
        let reason = format!("prepared image claim is stale after {retries} re-preparations");
        eprintln!("wrq: job {id}: {reason}");
        return coordinator.receive_observation(id, Err(anyhow::anyhow!(reason)), true);
    }
    anyhow::ensure!(
        coordinator
            .state
            .pool
            .as_mut()
            .context("missing pool")?
            .retry_refused_start(&wrq_core::JobId::new(id)),
        "missing pending pool start for {id}"
    );
    job.phase = Phase::Queued;
    job.host = None;
    job.admitted = None;
    job.admitted_ms = None;
    job.cpu_ids.clear();
    job.direct_lent_launch_cpus = None;
    job.fault = None;
    job.stopping_ms = None;
    if stopping {
        job.progress = None;
        coordinator.cancel(id, now)?;
    } else {
        let retry = retries + 1;
        job.prepared_start_retries = Some(retry);
        let reason = crate::image_admission::STALE_CLAIM_WAIT;
        eprintln!("wrq: job {id}: {reason} ({retry}/{MAX_PREPARED_START_RETRIES})");
        job.progress = Some(crate::Progress {
            waiting_for: Some(reason.into()),
            ..Default::default()
        });
    }
    // Commit the restored queue entry and released grant together, including during drain.
    coordinator.save_now(now, "retry_prepared_start")
}

/// Cleanup can release a ledger hold but cannot change the terminal outcome.
fn settle_ended_host_lost<S: Store>(
    coordinator: &mut Coordinator<S>,
    id: &str,
    result: Result<RunnerReply>,
    dispatch_refused: bool,
) {
    let Some(job) = coordinator.state.jobs.get(id) else {
        return;
    };
    let held = job.host_lost_cpu_hold;
    if dispatch_refused {
        if held {
            crate::pool_contact::release_lost_cpu_hold(coordinator, id);
        }
        return;
    }
    let placement_owner = job
        .placement_lease
        .as_ref()
        .map(|lease| &lease.grant.instance)
        .or_else(|| {
            job.placement_preparation
                .as_ref()
                .map(|pending| &pending.instance)
        });
    if let Some(instance) = placement_owner {
        if result.is_ok_and(|reply| {
            reply.placement_cleaned
                && reply.host == job.host
                && reply.instance.as_ref() == Some(instance)
        }) {
            if held {
                crate::pool_contact::release_lost_cpu_hold(coordinator, id);
            } else if coordinator.state.retains_lost_load_hold(job)
                && load_hold_runner(coordinator, job).is_none_or(|owner| owner == instance)
            {
                coordinator.state.finish(&wrq_core::JobId::new(id));
                coordinator.urgent_unsaved = true;
            }
        }
        return;
    }
    settle_lost_load_hold(coordinator, id, &result, false);
    if let Ok(reply) = result {
        crate::pool_contact::settle_lost_cpu_hold(coordinator, id, reply);
    } else if held {
        let absence = coordinator.state.jobs.get(id).map(|job| {
            let require_refusal = wrq_core::host_lost_requires_start_refusal(job.attempt.is_some());
            let proved = result.as_ref().is_err_and(|error| {
                proves_absence(
                    job,
                    error,
                    job.model_dispatch_instance.as_deref(),
                    require_refusal,
                )
            });
            let escalate_cancel = !proved
                && job.attempt.is_some()
                && result.as_ref().is_err_and(|error| {
                    error.downcast_ref::<RunnerFault>().is_some_and(|fault| {
                        !fault.safe_to_release
                            && job.host.is_some()
                            && fault.host == job.host
                            && job
                                .model_dispatch_instance
                                .as_deref()
                                .is_none_or(|instance| fault.instance.as_deref() == Some(instance))
                    })
                });
            (proved, escalate_cancel)
        });
        if let Some((true, _)) = absence {
            crate::pool_contact::release_lost_cpu_hold(coordinator, id);
        } else if let Some((_, true)) = absence {
            if let Some(job) = coordinator.state.jobs.get_mut(id) {
                job.cleaning_up = true;
            }
        }
    }
}

fn settle_lost_load_hold<S: Store>(
    coordinator: &mut Coordinator<S>,
    id: &str,
    result: &Result<RunnerReply>,
    recovery: bool,
) {
    let Some(job) = coordinator.state.jobs.get(id) else {
        return;
    };
    let owner = load_hold_runner(coordinator, job);
    let settled = match result {
        Ok(reply) => {
            reply.named_host() == job.host.as_deref()
                && owner.is_none_or(|instance| reply.instance.as_deref() == Some(instance))
                && reply.attempt.as_ref().is_some_and(|attempt| {
                    attempt.phase == Phase::Ended
                        && attempt.cleaned
                        && Some(attempt.host.as_str()) == job.host.as_deref()
                        && attempt.id == job.attempt_id()
                })
        }
        // Only the fresh runner-recover request is bound to the exact lost attempt.
        // An older in-flight control or poll may also return a fault with no snapshot.
        Err(error) => recovery && owner.is_some() && proves_absence(job, error, owner, false),
    };
    if settled && coordinator.state.retains_lost_load_hold(job) {
        coordinator.state.finish(&wrq_core::JobId::new(id));
        coordinator.unsaved = true;
    }
}

fn cleanup_held<S: Store>(coordinator: &Coordinator<S>, job: &Job) -> bool {
    job.host_lost_cpu_hold
        || ((job.placement_lease.is_some() || job.placement_preparation.is_some())
            && coordinator.state.retains_lost_load_hold(job))
}

fn load_hold_runner<'a, S: Store>(
    coordinator: &'a Coordinator<S>,
    job: &crate::Job,
) -> Option<&'a str> {
    coordinator
        .state
        .pool
        .as_ref()?
        .hosts
        .get(job.host.as_deref()?)?
        .ledger
        .load_freeze_runner(&wrq_core::JobId::new(&job.id))
}

fn proves_absence(job: &Job, error: &Error, owner: Option<&str>, require_refusal: bool) -> bool {
    error.downcast_ref::<RunnerFault>().is_some_and(|fault| {
        fault.safe_to_release
            && (!require_refusal || fault.start_refused)
            && job.host.is_some()
            && fault.host == job.host
            && owner.is_none_or(|instance| fault.instance.as_deref() == Some(instance))
    })
}

fn observe_load(
    ledger: &mut wrq_core::Ledger,
    name: &str,
    reply: RunnerReply,
    now: u64,
    unsaved: &mut bool,
) {
    // The runner measured age after we sent the call. Subtracting it from send
    // time gives a conservative lower bound on the window end, even across hosts.
    let end = reply
        .cpu_load_requested
        .zip(reply.cpu_load_age)
        .and_then(|(started, age)| started.checked_sub(age))
        .filter(|_| reply.host.as_deref() == Some(name));
    let lag = end.map_or(0, |end| end.elapsed().as_millis());
    let loads = if reply.host.as_deref() == Some(name) && lag <= 5_000 {
        reply.cpu_loads
    } else {
        wrq_core::CpuLoads::new()
    };
    ledger.note_load_sample_end(end);
    let before = ledger.brake_totals();
    ledger.observe_cpu_loads_at(
        loads,
        now.saturating_sub(u64::try_from(lag).unwrap_or(u64::MAX)),
        now,
    );
    *unsaved |= ledger.brake_totals() != before;
}

fn observe<S: Store>(
    coordinator: &mut Coordinator<S>,
    id: &str,
    result: Result<RunnerReply>,
    now: u64,
) -> Result<()> {
    if let Some(name) = id.strip_prefix('$') {
        match result {
            Ok(reply) => match reply.coverage {
                Some(coverage) => coordinator.coverage.insert(name.into(), coverage),
                None => coordinator.coverage.remove(name),
            },
            Err(error) => {
                eprintln!("wrq: runner {name} retention update: {error}");
                None
            }
        };
        return Ok(());
    }
    if let Some(name) = id.strip_prefix('@') {
        coordinator.retention_policies.remove(name);
        coordinator.model_runners.remove(name);
        coordinator.lease_runners.remove(name);
        if !ensure_observed_host_present(coordinator, name)? {
            return Ok(());
        }
        update_runner_capabilities(coordinator, name, &result);
        let host = coordinator
            .state
            .pool
            .as_mut()
            .and_then(|pool| pool.hosts.get_mut(name))
            .context("unknown runner host")?;
        host.ledger.cpu_pressure = result
            .as_ref()
            .ok()
            .filter(|reply| reply.host.as_deref() == Some(name))
            .and_then(|reply| reply.cpu_pressure);
        host.ledger.state_volume = result
            .as_ref()
            .ok()
            .filter(|reply| reply.host.as_deref() == Some(name))
            .and_then(|reply| reply.state_volume.clone());
        if let Err(error) = &result {
            host.ledger.observe_disk_writes(None, now);
            eprintln!("wrq: runner {name}: {error}");
        }
        if let Ok(reply) = &result {
            if reply.host.as_deref() != Some(name) {
                host.ledger.observe_disk_writes(None, now);
                eprintln!("wrq: runner {name} reports host {:?}", reply.host);
            }
        }
        if let Ok(reply) = result {
            if let Some(error) = &reply.volumes_error {
                eprintln!("wrq: runner {name}: {error}");
            } else {
                let volumes_changed = host.volumes != reply.volumes;
                coordinator.unsaved |= volumes_changed;
                coordinator.urgent_unsaved |= volumes_changed;
                host.volumes = reply.volumes;
            }
            host.ledger.observe_disk(reply.disk);
            if reply.host.as_deref() == Some(name) {
                host.ledger.image_report = reply.image_report;
                host.ledger.observe_disk_writes(reply.disk_writes, now);
                let topology_changed = host.ledger.topology() != reply.topology.as_ref();
                coordinator.unsaved |= topology_changed;
                coordinator.urgent_unsaved |= topology_changed;
                host.ledger.observe_topology(reply.topology);
                if let (Some(version), Some(pool)) =
                    (reply.runner_version, &mut coordinator.state.pool)
                {
                    if pool.runner_versions.get(name) != Some(&version) {
                        pool.runner_versions.insert(name.to_owned(), version);
                        coordinator.unsaved = true;
                        coordinator.urgent_unsaved = true;
                    }
                }
            }
        }
        return Ok(());
    }
    let job = coordinator
        .state
        .jobs
        .get(id)
        .context("observed unknown job")?;
    let preparation = job.placement_preparation.as_ref();
    if let Some(ready) = result
        .as_ref()
        .ok()
        .and_then(|reply| crate::pool_placement_lease::preparation_status(job, reply))
    {
        coordinator
            .state
            .jobs
            .get_mut(id)
            .expect("observed job")
            .placement_preparation
            .as_mut()
            .expect("placement preparation")
            .ready = ready;
        return Ok(());
    }
    let fenced = job.checks_launch_settlement();
    let proof = fenced
        && result
            .as_ref()
            .is_ok_and(|reply| reply.lent_create_settled && reply.host == job.host);
    let owner = load_hold_runner(coordinator, job);
    let model_proof = result
        .as_ref()
        .is_ok_and(|reply| crate::pool_contact::model_non_start(job, reply));
    if model_proof {
        return coordinator.receive_observation(
            id,
            Err(anyhow::anyhow!("runner fenced model attempt before start")),
            true,
        );
    }
    let lease = job.placement_lease.as_ref();
    let awaits_start = job.host.as_deref().is_some_and(|host| {
        coordinator
            .state
            .pool
            .as_ref()
            .and_then(|pool| pool.hosts.get(host))
            .is_some_and(|entry| {
                entry
                    .ledger
                    .awaits_start_confirmation(&wrq_core::JobId::new(id))
            })
    });
    let start_unsettled = awaits_start || job.attempt.is_none();
    let launch_owner = job
        .start_confirmation_instance
        .as_deref()
        .filter(|_| awaits_start)
        .or(job.model_dispatch_instance.as_deref())
        .or_else(|| lease.map(|issued| issued.grant.instance.as_str()))
        .or_else(|| preparation.map(|pending| pending.instance.as_str()));
    let safe = result.as_ref().err().is_some_and(|error| {
        // A bound or unsettled start needs explicit refusal proof from its owning runner.
        proves_absence(
            job,
            error,
            launch_owner.or(owner),
            (fenced && start_unsettled) || launch_owner.is_some(),
        )
    });
    let missing_after_cleanup =
        lease.is_none() && proof && result.as_ref().is_ok_and(|reply| reply.attempt.is_none());
    let mut acknowledged = None;
    let result = result.and_then(|reply| {
        let deadline = crate::pool_placement_lease::observed_deadline(job, &reply, now)?;
        anyhow::ensure!(
            preparation.is_none_or(|pending| reply.instance.as_ref() == Some(&pending.instance)),
            "placement preparation owner mismatch"
        );
        anyhow::ensure!(!fenced || proof, "runner did not settle fenced launch");
        anyhow::ensure!(
            reply.named_host() == job.host.as_deref(),
            "runner host does not match placement"
        );
        anyhow::ensure!(
            owner.is_none_or(|instance| reply.instance.as_deref() == Some(instance)),
            "runner instance does not own the load hold"
        );
        anyhow::ensure!(
            job.start_confirmation_instance
                .as_ref()
                .filter(|_| awaits_start)
                .is_none_or(|owner| reply.instance.as_ref() == Some(owner))
                && crate::pool_contact::model_owner_matches(job, &reply),
            "runner instance does not own the attempt"
        );
        let mut attempt = reply.attempt.context("runner reply missing attempt")?;
        anyhow::ensure!(
            crate::pool_placement_lease::may_report_execution(job, &attempt),
            "execution observation without a placement grant"
        );
        attempt.observed_instance = reply.instance;
        attempt.unfreeze_ack = reply.unfreeze_ack && reply.host == job.host;
        anyhow::ensure!(
            (!fenced && job.model_dispatch_instance.is_none() && lease.is_none())
                || attempt.phase != Phase::Queued,
            "runner start is not confirmed"
        );
        anyhow::ensure!(
            attempt.id == job.attempt_id(),
            "runner returned a different attempt"
        );
        let host = job.host.as_ref().context("observed job without host")?;
        anyhow::ensure!(
            &attempt.host == host,
            "runner host does not match placement"
        );
        cache(&coordinator.root, &attempt, reply.expired)?;
        acknowledged = deadline;
        Ok(attempt)
    });
    if let Some(deadline) = acknowledged {
        coordinator
            .state
            .jobs
            .get_mut(id)
            .expect("observed job")
            .placement_lease
            .as_mut()
            .expect("observed leased job")
            .acknowledged = deadline;
    }
    if let Some(ledger) = result.as_ref().ok().and_then(|attempt| {
        coordinator
            .state
            .pool
            .as_mut()?
            .hosts
            .get_mut(&attempt.host)
            .map(|host| &mut host.ledger)
    }) {
        coordinator.unsaved |= crate::start_confirmation::confirm_pooled(ledger, id, proof, now);
    }
    coordinator.receive_observation(id, result, safe || missing_after_cleanup)
}

pub(crate) fn observe_retention<S: Store>(
    coordinator: &Coordinator<S>,
    id: &str,
    result: Result<RunnerReply>,
) {
    if let Err(error) = refresh_snapshot(coordinator, id, result) {
        eprintln!("wrq: runner retention refresh for {id}: {error}");
    }
}

fn refresh_snapshot<S: Store>(
    coordinator: &Coordinator<S>,
    id: &str,
    result: Result<RunnerReply>,
) -> Result<()> {
    let reply = result?;
    let job = coordinator
        .job_by_id(id)?
        .context("unknown refreshed job")?;
    if let Some(issued) = &job.placement_lease {
        anyhow::ensure!(
            job.settled_lease_history() && reply.instance.as_ref() == Some(&issued.grant.instance),
            "not the settled placement's history"
        );
    }
    let attempt = reply.attempt.context("runner reply missing attempt")?;
    anyhow::ensure!(
        attempt.id == job.attempt_id(),
        "runner returned a different attempt"
    );
    let host = job.host.as_ref().context("refreshed job without host")?;
    anyhow::ensure!(
        &attempt.host == host,
        "runner host does not match placement"
    );
    cache(&coordinator.root, &attempt, reply.expired)
}

pub(crate) fn cache(root: &Path, attempt: &wrq_runner::Attempt, expired: bool) -> Result<()> {
    let attempts = root.join("attempts");
    if expired {
        fs::create_dir_all(attempts.join("expired"))?;
        fs::write(
            attempts.join("expired").join(&attempt.id),
            serde_json::to_vec(attempt)?,
        )?;
        wrq_runner::delete_attempt_from_db(&attempts, &attempt.id)?;
    } else {
        wrq_runner::save_attempt_to_db(&attempts, attempt)?;
        attempt.publish_log(&attempts.join(&attempt.id));
    }
    Ok(())
}

pub(crate) fn image_probe(
    remotes: &Runners,
    host: Option<&str>,
    job: &crate::Job,
    images: Option<wrq_runner::PreparedImages>,
    cursors: crate::build_log::Cursors,
    reservation: Option<String>,
) -> JoinHandle<Result<crate::image_admission::Probe>> {
    use crate::image_admission::Check;
    let remote = host.and_then(|host| remotes.get(host)).cloned();
    let mut request = RunnerRequest::new("runner-image-check", &job.attempt_id());
    request.bind_image_reservation(reservation);
    request.expected_host = host.map(str::to_owned);
    request.images = images;
    request.build_cursors = cursors;
    let tree = job.tree.clone();
    if request.images.is_none() {
        let mut execution = job.clone();
        execution.lease = None;
        // B1 requires both IDs to match for image checks. Keep the claim and
        // project keyed by the attempt, without changing the coordinator's job ID.
        execution.id.clone_from(&request.id);
        request.job = Some(execution);
    }
    wrq_runner::spawn_named("pool-prepare", move || {
        if request.images.is_none() {
            request.archive = Some(STANDARD.encode(fs::read(tree.with_extension("tar.gz"))?));
        } else {
            thread::sleep(Duration::from_millis(250));
        }
        let result = remote.context("missing image build runner")?.call(&request);
        if !crate::pool_contact::replied(
            request.expected_host.as_deref().unwrap_or_default(),
            &result,
        ) {
            return Ok((Check::Miss(request.images), Vec::new(), None));
        }
        let reply = result?;
        let mut check = reply
            .image_check
            .context("runner omitted image readiness")?;
        if let Check::Ready(images) = &mut check {
            images.prepared_by = reply.instance.filter(|_| !images.keys.is_empty());
        }
        Ok((check, reply.build_records, reply.build_retention_age_secs))
    })
}

fn refresh_images<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    now: u64,
) -> Result<bool> {
    let binding = coordinator.pool_fence.bindings();
    crate::image_admission::refresh(
        coordinator,
        |host, job, images, cursors| {
            let token = host.and_then(|host| binding(&job.attempt_id(), host));
            image_probe(remotes, host, job, Some(images), cursors, token)
        },
        now,
    )?;
    coordinator.contact_tick(now)?;
    let pool = coordinator.state.pool.as_mut().context("missing pool")?;
    let released = pool.clear_direct_container_pins();
    let unavailable_hosts: Vec<String> = pool
        .hosts
        .keys()
        .filter(|name| {
            !pool
                .host_state(name)
                .is_some_and(wrq_core::HostState::is_up)
                || pool.is_draining(name)
        })
        .cloned()
        .collect();
    if !released.is_empty() {
        coordinator.unsaved = true;
        coordinator.urgent_unsaved = true;
    }
    let mut cleared_ids: Vec<String> = released.iter().map(ToString::to_string).collect();
    for host in &unavailable_hosts {
        cleared_ids.extend(coordinator.image_checks.release_host(host));
    }
    cleared_ids.extend(
        coordinator
            .image_checks
            .release_ineligible_probes(|id, host| {
                pool.host_accepts_waiting(host, &wrq_core::JobId::new(id))
            }),
    );
    for id in &released {
        coordinator.image_checks.release_placement(&id.to_string());
    }
    for id in &cleared_ids {
        if let Some(job) = coordinator.state.jobs.get_mut(id) {
            job.progress = None;
        }
    }
    Ok(!released.is_empty())
}

fn clear_host_image_checks<S: Store>(
    coordinator: &mut Coordinator<S>,
    host: &str,
    released: &[wrq_core::JobId],
) {
    let mut cleared: Vec<String> = released.iter().map(ToString::to_string).collect();
    for id in released {
        coordinator.image_checks.release_placement(&id.to_string());
    }
    cleared.extend(coordinator.image_checks.release_host(host));
    for id in &cleared {
        if let Some(job) = coordinator.state.jobs.get_mut(id) {
            job.progress = None;
        }
    }
}

pub(crate) fn refresh_reservations(
    pool: &mut wrq_core::Pool,
    jobs: &crate::jobs::Jobs,
    checks: &crate::image_admission::Checks,
    eligible: impl Fn(&wrq_core::JobId, &str) -> bool,
    now: u64,
) -> bool {
    pool.refresh_reservation_ages(
        now,
        eligible,
        |id, _| checks.cpu_queue_age_start(jobs.get(&id.to_string())?),
        |id, host| checks.ready_queue_age_start_on(jobs.get(&id.to_string())?, Some(host)),
    )
}

pub(crate) const SUCCESSOR_WAIT: &str = "waiting for a runner that supports fenced successors";

fn select_admissions(
    pool: &mut wrq_core::Pool,
    jobs: &crate::jobs::Jobs,
    checks: &crate::image_admission::Checks,
    probes: &mut BTreeMap<String, Option<String>>,
    fence: &crate::pool_image_fence::PoolFence,
    compatible: impl Fn(&crate::Job, &str) -> bool,
    reclaim: &mut crate::pool_reclaim::Confirmation<'_>,
    now: u64,
) -> (Vec<wrq_core::PoolAdmission>, bool) {
    let eligible = |id: &wrq_core::JobId, host: &str| {
        jobs.get(&id.to_string())
            .is_some_and(|job| fence.allows(job, host) && compatible(job, host))
    };
    let mut memory_hold_changed = false;
    let admissions = pool.admit_reclaiming_on(
        |pool| memory_hold_changed |= refresh_reservations(pool, jobs, checks, eligible, now),
        eligible,
        |id, host| {
            jobs.get(&id.to_string()).is_some_and(|job| {
                let ready = checks.admission_on(job, Some(host));
                if ready != Some(true) {
                    probes
                        .entry(id.to_string())
                        .or_insert_with(|| ready.is_none().then(|| host.to_owned()));
                }
                ready == Some(true)
            })
        },
        |host, ledger, plan| reclaim.confirm(jobs, host, ledger, plan),
    );
    (admissions, memory_hold_changed)
}

fn dispatch_image_probes<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    probes: BTreeMap<String, Option<String>>,
) -> Result<()> {
    for (id, host) in probes {
        let Some(host) = host else { continue };
        let job = coordinator
            .state
            .jobs
            .get(&id)
            .context("image probe without job")?;
        coordinator.image_checks.track_on(job, Some(&host), || {
            image_probe(
                remotes,
                Some(&host),
                job,
                None,
                crate::image_admission::cursors(&coordinator.root, job),
                coordinator
                    .pool_fence
                    .token(&job.attempt_id(), &host)
                    .map(str::to_owned),
            )
        });
    }
    Ok(())
}

fn settle_finished<S: Store>(
    coordinator: &mut Coordinator<S>,
    tasks: &mut Tasks,
    now: u64,
) -> Result<()> {
    let finished: Vec<_> = tasks
        .iter()
        .filter(|(_, task)| task.is_finished())
        .map(|(id, _)| id.clone())
        .collect();
    for id in finished {
        if let Some(task) = tasks.remove(&id) {
            settle_task(coordinator, &id, join(task), now)?;
        }
    }
    Ok(())
}

fn call_start(remote: &dyn RunnerClient, request: &RunnerRequest) -> Result<RunnerReply> {
    let result = remote.call(request);
    // An ordinary bound dispatch can use its own refusal under the runner's attempt lock.
    // A later absence report cannot stand in for that reply, nor can this replace lent proof.
    if request.verb == "runner-start"
        && request.start_confirmation_instance.is_some()
        && request
            .job
            .as_ref()
            .is_some_and(|job| !job.checks_launch_settlement())
    {
        return result.map_err(|mut error| {
            if let Some(fault) = error.downcast_mut::<RunnerFault>() {
                fault.start_refused |= fault.safe_to_release;
            }
            error
        });
    }
    result
}

fn release_settled<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    now: u64,
) {
    if !coordinator.unsaved {
        coordinator
            .pool_fence
            .release(&coordinator.state.jobs, remotes, tasks, now);
    }
}

pub(crate) fn poll_request<S: Store>(
    coordinator: &Coordinator<S>,
    job: &crate::Job,
) -> Result<RunnerRequest> {
    use crate::runner_transport::{LOAD_FREEZE, LOAD_THAW};
    let host = job.host.as_deref().context("job has no placement")?;
    let ledger = &coordinator
        .state
        .pool
        .as_ref()
        .context("missing pool")?
        .hosts[host]
        .ledger;
    let load_freeze = ledger
        .load_frozen_pct(&wrq_core::JobId::new(&job.id))
        .is_some();
    if job.model_dispatch_instance.is_some() && job.attempt.is_none() {
        return observing(coordinator, "runner-recover", job);
    }
    let verb = match crate::overload_freeze::step(ledger, job) {
        Step::Cancel => "runner-cancel",
        Step::Freeze(true) if load_freeze => LOAD_FREEZE,
        Step::Freeze(false) if load_freeze => LOAD_THAW,
        Step::Freeze(true) => "runner-freeze",
        Step::Freeze(false) => "runner-unfreeze",
        Step::Pause => "runner-pause",
        Step::Poll => "runner-poll",
    };
    let mut request = observing(coordinator, verb, job)?;
    if matches!(verb, LOAD_FREEZE | LOAD_THAW) {
        request.expected_host.clone_from(&job.host);
        request.freeze_revision = Some(
            job.attempt
                .as_ref()
                .and_then(|a| a.overload_freeze.as_ref()?.control_revision)
                .unwrap_or(0),
        );
    }
    Ok(request)
}

pub(crate) fn request_start_proofs<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    now: u64,
) {
    coordinator.request_start_proofs(now, |_, request| {
        let remote = remotes.get(request.expected_host.as_deref()?)?.clone();
        let request = request.clone();
        Some(wrq_runner::spawn_named("runner-close-start", move || {
            remote.call(&request)
        }))
    });
}

pub(crate) fn tick<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    now: u64,
) -> Result<()> {
    tick_at(coordinator, remotes, tasks, now, Instant::now())
}

pub(crate) fn tick_at<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    now: u64,
    reclaim_at: Instant,
) -> Result<()> {
    for id in coordinator.collect_start_proofs(now)? {
        tasks.remove(&id);
    }
    settle_finished(coordinator, tasks, now)?;
    request_start_proofs(coordinator, remotes, now);
    coordinator.collect_forgejo_ends()?;
    coordinator.advance_pool_intake(remotes, now)?;
    coordinator.cancel_expired(now)?;
    let placement_changed = refresh_images(coordinator, remotes, now)?;
    if coordinator
        .last_sample_refresh_ms
        .is_none_or(|last| now.saturating_sub(last) >= 1_000)
    {
        coordinator.last_sample_refresh_ms = Some(now);
        crate::admission_cpu::refresh_pool(coordinator, now);
        crate::admission_memory::refresh_pool_memory(coordinator, now);
    }
    let mut dispatch = crate::pool_reclaim::Dispatch::default();
    let reclaimed =
        crate::pool_reclaim::thaws(coordinator, remotes, now, reclaim_at, &mut dispatch)?;
    let thawed = coordinator.thaw();
    let freeze_changed = crate::overload_freeze::refresh(coordinator, now);
    let pool = coordinator.state.pool.as_mut().context("missing pool")?;
    let brake_holds = |pool: &wrq_core::Pool| -> u64 {
        pool.hosts
            .values()
            .map(|host| host.ledger.brake_totals().1)
            .sum()
    };
    let before = brake_holds(pool);
    let mut probes = BTreeMap::new();
    let mut reclaim = crate::pool_reclaim::Confirmation {
        pending: &mut coordinator.pool_reclaims,
        dispatch: &mut dispatch,
        deadlines: &mut coordinator.reclaim_deadlines,
        at: reclaim_at,
        remotes,
        coverage: &coordinator.coverage,
        applied: Vec::new(),
        changed: false,
    };
    let successor_hosts: BTreeMap<_, _> = coordinator
        .lease_runners
        .iter()
        .filter_map(|(name, (_, successors))| {
            let config = pool.hosts.get(name)?.ledger.config();
            (*successors && pool.placement_lease.lease_secs < config.contact.lost_grace_secs)
                .then_some((name.as_str(), config.storage.scratch_dir.is_some()))
        })
        .collect();
    let successor_compatible = |job: &crate::Job, host: &str| {
        !coordinator
            .image_checks
            .has_prepared_images_on(&job.id, host)
            && coordinator
                .pool_fence
                .token(&job.attempt_id(), host)
                .is_none()
            && successor_hosts
                .get(host)
                .is_some_and(|&scratch| crate::pool_placement_lease::eligible(job, scratch))
    };
    coordinator.state.service_waits = pool
        .waiting_requests()
        .filter_map(|request| {
            let job = coordinator.state.jobs.get(&request.id.to_string())?;
            (job.placement_successor
                && !pool
                    .has_eligible_waiting_host(&request.id, |host| successor_compatible(job, host)))
            .then(|| (request.id.clone(), SUCCESSOR_WAIT.into()))
        })
        .collect();
    let (admissions, memory_hold_changed) = select_admissions(
        pool,
        &coordinator.state.jobs,
        &coordinator.image_checks,
        &mut probes,
        &coordinator.pool_fence,
        |job, host| {
            if job.placement_successor {
                !tasks.contains_key(&job.id)
                    && !tasks.keys().any(|key| {
                        key.starts_with('^')
                            && key.split_once(':').is_some_and(|(_, id)| id == job.id)
                    })
                    && successor_compatible(job, host)
            } else {
                job.tla.is_none() || coordinator.model_runners.contains_key(host)
            }
        },
        &mut reclaim,
        now,
    );
    coordinator.unsaved |= reclaim.changed || brake_holds(pool) != before;
    for plan in reclaim.applied {
        crate::pool_reclaim::record(&mut coordinator.state.jobs, plan, now);
    }
    coordinator.reclaim_deadlines.finish_round();
    for placed in &admissions {
        let job = coordinator
            .state
            .jobs
            .get_mut(&placed.admission.id.to_string())
            .context("admission without job")?;
        job.host = Some(placed.host.clone());
        let size = job.size.and_then(|size| {
            pool.hosts
                .get(&placed.host)
                .map(|host| host.ledger.config().size(size))
        });
        let (cap_secs, disk_cap_mib) = (
            size.map(|size| size.time_cap_secs),
            size.and_then(|size| size.disk_cap_mib),
        );
        job.record_admission(&placed.admission, cap_secs, disk_cap_mib);
        let ledger = &mut pool
            .hosts
            .get_mut(&placed.host)
            .expect("admitted host")
            .ledger;
        ledger.commit_start_confirmation(&placed.admission.id, now);
        crate::start_confirmation::bind_grant(
            ledger,
            job,
            coordinator
                .start_fence_runners
                .get(&placed.host)
                .map(String::as_str),
        );
        crate::lend_reclaim::record_launch_cpus(job, &placed.admission);
        job.model_dispatch_instance = coordinator
            .model_runners
            .get(&placed.host)
            .filter(|(_, capable)| job.tla.is_some() && *capable)
            .and_then(|(instance, _)| instance.clone());
        job.phase = Phase::Running;
        let lease_runner = coordinator.lease_runners.get(&placed.host).filter(|_| {
            !coordinator
                .image_checks
                .has_prepared_images_on(&job.id, &placed.host)
                && coordinator
                    .pool_fence
                    .token(&job.attempt_id(), &placed.host)
                    .is_none()
                && pool.hosts.get(&placed.host).is_some_and(|host| {
                    let config = host.ledger.config();
                    pool.placement_lease.lease_secs < config.contact.lost_grace_secs
                        && crate::pool_placement_lease::eligible(
                            job,
                            config.storage.scratch_dir.is_some(),
                        )
                })
        });
        if let Some((instance, _)) = lease_runner {
            job.placement_preparation = Some(crate::pool_placement_lease::Preparation::new(
                instance.clone(),
                now,
            ));
        }
        eprintln!(
            "phase job={} name=admitted ms={}",
            job.id,
            crate::service::now()
        );
    }
    for id in probes.keys() {
        let job = coordinator
            .state
            .jobs
            .get(id)
            .context("image probe without job")?;
        coordinator.state.service_waits.insert(
            wrq_core::JobId::new(id),
            crate::image_admission::admission_wait(job),
        );
    }
    coordinator.note_waits(now);
    coordinator.save_when_due(
        [
            thawed > 0,
            reclaimed,
            freeze_changed,
            placement_changed,
            memory_hold_changed,
            probes.values().any(Option::is_some),
            !admissions.is_empty(),
            dispatch.needs_save(),
        ]
        .contains(&true),
        now,
    )?;
    // Drop unsent batches on a failed save; a later tick can select them again.
    dispatch.send(&mut coordinator.pool_reclaims);
    release_settled(coordinator, remotes, tasks, now);
    // A first probe may start a build; persist queue/reservation state before dispatch.
    dispatch_image_probes(coordinator, remotes, probes)?;
    for placed in admissions {
        let id = placed.admission.id.to_string();
        let job = coordinator
            .state
            .jobs
            .get(&id)
            .context("admission without job")?;
        let remote = remote_for(remotes, job)?.clone();
        let mut request = RunnerRequest::new("runner-start", &job.attempt_id());
        request.bind_image_reservation(
            coordinator
                .pool_fence
                .token(&request.id, &placed.host)
                .map(str::to_owned),
        );
        if let Some(instance) = &job.model_dispatch_instance {
            request.verb = crate::runner_transport::MODEL_START.into();
            request.model_dispatch_instance = Some(instance.clone());
        }
        if let Some(preparation) = &job.placement_preparation {
            request.verb = crate::runner_transport::PLACEMENT_PREPARE.into();
            request.expected_host.clone_from(&job.host);
            request.placement_prepare_instance = Some(preparation.instance.clone());
            request.placement_prepare_until_ms = Some(preparation.until_ms);
        }
        request.archive = Some(STANDARD.encode(fs::read(job.tree.with_extension("tar.gz"))?));
        request.size = job
            .size
            .map(|size| {
                coordinator
                    .state
                    .pool
                    .as_ref()
                    .and_then(|pool| pool.hosts.get(&placed.host))
                    .map(|host| host.ledger.config().size(size).clone())
                    .context("missing admitted host")
            })
            .transpose()?;
        request.admission = Some(placed.admission);
        bind_expected_host(&mut request, job);
        request.images = coordinator.image_checks.take_on(&id, Some(&placed.host));
        // Runners need the declaration but not the foreground lease or the origin journal.
        let mut execution = job.clone();
        execution.lease = None;
        execution.placement_preparation = None;
        execution.placement_lease = None;
        request.job = Some(execution);
        let owner = job.start_confirmation_instance.clone();
        if request.prepared_start_owner().is_some() {
            request.expected_host.clone_from(&job.host);
        }
        let deadline = coordinator.state.pool.as_ref().expect("pool").hosts[&placed.host]
            .ledger
            .start_confirmation_deadline(&wrq_core::JobId::new(&id));
        tasks.insert(
            id,
            wrq_runner::spawn_named("pool-start", move || {
                crate::start_confirmation::bind_start(
                    &mut request,
                    owner,
                    deadline,
                    crate::service::now(),
                );
                let mut reply = call_start(remote.as_ref(), &request)?;
                // Only this one-shot call can prove its own refusal. Recovery never replays it.
                reply.model_dispatch_refused = request.verb == crate::runner_transport::MODEL_START
                    && reply.not_accepted
                    && reply.attempt.is_none()
                    && request.expected_host == reply.host
                    && reply.instance.is_some();
                reply.prepared_start_refused =
                    request.prepared_start_owner().is_some_and(|owner| {
                        reply.not_accepted
                            && reply.error.is_none()
                            && reply.attempt.is_none()
                            && request.expected_host == reply.host
                            && reply.instance.as_deref() == Some(owner)
                    });
                Ok(reply)
            }),
        );
    }
    crate::pool_growth::refresh(coordinator, remotes, tasks, now)?;
    // Only admit using readiness received this pass. If capacity was taken in the meantime,
    // a fresh probe is required when the job next fits.
    coordinator.image_checks.discard_ready();
    dispatch_observations(coordinator, remotes, tasks, now)
}

fn dispatch_observations<S: Store>(
    coordinator: &mut Coordinator<S>,
    remotes: &Runners,
    tasks: &mut Tasks,
    now: u64,
) -> Result<()> {
    let held = coordinator
        .state
        .jobs
        .values()
        .filter(|job| cleanup_held(coordinator, job));
    let policy = coordinator
        .state
        .pool
        .as_ref()
        .context("missing pool")?
        .placement_lease;
    let mut launches = Vec::new();
    let mut renewals = Vec::new();
    for job in coordinator.pollable_jobs().chain(held) {
        if !tasks.contains_key(&job.id) {
            let remote = remote_for(remotes, job)?.clone();
            let request = if cleanup_held(coordinator, job) {
                let verb = if job.host_lost_cpu_hold && job.attempt.is_some() && job.cleaning_up {
                    "runner-cancel"
                } else {
                    "runner-recover"
                };
                observing(coordinator, verb, job)?
            } else {
                poll_request(coordinator, job)?
            };
            let instance = job
                .host
                .as_ref()
                .and_then(|host| coordinator.lease_runners.get(host))
                .map(|(instance, _)| instance);
            if request.verb == "runner-poll"
                && job.phase == Phase::Running
                && !coordinator.start_proof_due(job, now)
            {
                if let Some((launch, issued)) =
                    crate::pool_placement_lease::authorization(job, instance, policy, now)
                {
                    launches.push((job.id.clone(), remote, launch, issued));
                    continue;
                }
                if let Some(deadline) = job
                    .placement_lease
                    .as_ref()
                    .and_then(|lease| lease.renewal_deadline(job, instance, policy, now))
                {
                    renewals.push((job.id.clone(), remote, request, deadline));
                    continue;
                }
            }
            tasks.insert(
                job.id.clone(),
                wrq_runner::spawn_named("pool-observe", move || remote.call(&request)),
            );
        }
    }
    let mut issuing = false;
    for (id, _, _, issued) in &launches {
        let job = coordinator
            .state
            .jobs
            .get_mut(id)
            .context("missing prepared job")?;
        if job.placement_lease.is_none() {
            job.placement_lease = Some(issued.clone());
            issuing = true;
        }
    }
    // save_when_due already flushed any urgent journal save that failed on a previous tick.
    if issuing {
        coordinator.save_now(now, "placement_launch")?;
    }
    for (id, remote, launch, _) in launches {
        tasks.insert(id, thread::spawn(move || remote.call(&launch)));
    }
    if renewals.is_empty() {
        return Ok(());
    }
    let mut batch = Vec::with_capacity(renewals.len());
    for (id, remote, poll, deadline) in renewals {
        let job = coordinator
            .state
            .jobs
            .get_mut(&id)
            .context("missing renewing job")?;
        let mut request = RunnerRequest::new(crate::runner_transport::PLACEMENT_RENEW, &poll.id);
        request.expected_host.clone_from(&job.host);
        job.placement_lease
            .as_mut()
            .context("missing issued grant")?
            .renew(policy, &mut request, now, deadline);
        batch.push((id, remote, request, poll));
    }
    coordinator.save_now(now, "placement_renew")?;
    for (id, remote, request, poll) in batch {
        tasks.insert(
            id,
            wrq_runner::spawn_named("pool-renew", move || {
                // The poll establishes the actual grant the runner holds, even after a lost reply.
                if let Err(error) = remote.call(&request) {
                    eprintln!("wrq: placement renewal {}: {error}", request.id);
                }
                remote.call(&poll)
            }),
        );
    }
    Ok(())
}

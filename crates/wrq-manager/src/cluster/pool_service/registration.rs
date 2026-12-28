//! Synchronizes connected runners and their advertised host capabilities.
//! Updates pool membership, enrollment phases and per-runner placement support.

use super::{
    clear_host_image_checks, Arc, Context, Error, Manager, Phase, QuicPoolOptions, Remote, Result,
    RunnerClient, RunnerReply, Runners, Store,
};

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
    coordinator: &mut Manager<S>,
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

pub(super) fn is_departed_elastic_host<S: Store>(coordinator: &Manager<S>, host: &str) -> bool {
    coordinator
        .state
        .enrolled_hosts
        .hosts
        .get(host)
        .is_some_and(|h| h.effective_phase() == crate::enrollment::ElasticHostPhase::Departed)
}

/// Returns `Ok(true)` if `name` is in `pool.hosts`, `Ok(false)` if `name` is a departed elastic
/// host (clearing its start-fence entry), or an error if `name` is genuinely unknown.
pub(super) fn update_runner_capabilities<S: Store>(
    coordinator: &mut Manager<S>,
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

pub(super) fn ensure_observed_host_present<S: Store>(
    coordinator: &mut Manager<S>,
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

impl<S: Store> Manager<S> {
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
    coordinator: &mut Manager<S>,
    remotes: &mut Runners,
    last_epoch: &mut u64,
) -> Result<()> {
    if let Some(hub) = hub {
        sync_registered_runners(coordinator, remotes, hub, last_epoch)?;
    }
    Ok(())
}

pub(crate) fn init_elastic_dry_run_from_hub<S: Store>(
    coordinator: &mut Manager<S>,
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

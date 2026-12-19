//! Coordinator-side elastic reconciler connecting [`CloudProvider`] backends to host drain,
//! named deletion, scale-out, and startup `list` reconciliation after coordinator restart.

use crate::{
    cloud_provider::{CloudInstance, CloudInstanceStatus, CloudProvider},
    enrollment::ElasticHostPhase,
    gce_provider::GceProvider,
    pool_config::ElasticGroupConfig,
    runner_quic::QuicRunnerHub,
    Coordinator, Store,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{mpsc, Arc},
    thread,
};

/// Default interval between live cloud provider reconciliation passes in the coordinator loop.
pub const DEFAULT_RECONCILE_INTERVAL_MS: u64 = 10_000;

/// Observable action taken by [`ElasticReconciler`] (used for logging and deterministic tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ElasticReconcileEvent {
    /// Scaled a group out via `CloudProvider::create`.
    ScaledOut {
        /// Elastic group name.
        group: String,
        /// Requested target size passed to `create`.
        desired_size: u32,
    },
    /// Started draining a `Serving` host.
    DrainedHost {
        /// Elastic group name.
        group: String,
        /// Drained host name.
        host: String,
    },
    /// Cancelled drain on a `Draining` host because demand returned.
    CancelledDrain {
        /// Elastic group name.
        group: String,
        /// Host returned to `Serving`.
        host: String,
    },
    /// Transitioned a drained host with zero active work to `Removable`.
    MarkedRemovable {
        /// Elastic group name.
        group: String,
        /// Removable host name.
        host: String,
    },
    /// Marked an enrolled host `Lost` after `list` showed it absent or terminated in the cloud.
    MarkedLost {
        /// Elastic group name.
        group: String,
        /// Missing or terminated host name.
        host: String,
    },
    /// Deleted exact named cloud instances via `CloudProvider::delete`.
    DeletedInstances {
        /// Elastic group name.
        group: String,
        /// Exact instance names deleted.
        instances: Vec<String>,
    },
    /// Departed a `Removable` or `Lost` host from the pool after deletion/absence confirmation.
    DepartedHost {
        /// Elastic group name.
        group: String,
        /// Departed host name.
        host: String,
    },
    /// Provider call failed; logged and retried on the next pass.
    ProviderError {
        /// Elastic group name.
        group: String,
        /// Operation name (`"list"`, `"create"`, or `"delete"`).
        action: &'static str,
        /// Sanitized error message.
        message: String,
    },
}

enum GroupCloudAction {
    Delete {
        to_delete: Vec<String>,
        depart_after: Vec<String>,
    },
    Create {
        desired_size: u32,
    },
}

enum IoRequest {
    List {
        group: ElasticGroupConfig,
        provider: Arc<dyn CloudProvider>,
        is_startup: bool,
    },
    Delete {
        group: ElasticGroupConfig,
        provider: Arc<dyn CloudProvider>,
        instances: Vec<String>,
        depart_after: Vec<String>,
    },
    Create {
        group: ElasticGroupConfig,
        provider: Arc<dyn CloudProvider>,
        desired_size: u32,
    },
}

enum IoReply {
    Listed {
        group: ElasticGroupConfig,
        is_startup: bool,
        result: anyhow::Result<Vec<CloudInstance>>,
    },
    Deleted {
        group: String,
        instances: Vec<String>,
        depart_after: Vec<String>,
        result: anyhow::Result<()>,
    },
    Created {
        group: String,
        desired_size: u32,
        result: anyhow::Result<()>,
    },
}

struct BackgroundIo {
    tx: mpsc::Sender<IoRequest>,
    rx: mpsc::Receiver<IoReply>,
}

impl BackgroundIo {
    fn spawn() -> Self {
        let (req_tx, req_rx) = mpsc::channel::<IoRequest>();
        let (rep_tx, rep_rx) = mpsc::channel::<IoReply>();
        let _ = thread::Builder::new()
            .name("wrq-elastic".into())
            .spawn(move || {
                while let Ok(req) = req_rx.recv() {
                    let reply = match req {
                        IoRequest::List {
                            group,
                            provider,
                            is_startup,
                        } => {
                            let result = provider.list(&group);
                            IoReply::Listed {
                                group,
                                is_startup,
                                result,
                            }
                        }
                        IoRequest::Delete {
                            group,
                            provider,
                            instances,
                            depart_after,
                        } => {
                            let result = provider.delete(&group, &instances);
                            IoReply::Deleted {
                                group: group.name,
                                instances,
                                depart_after,
                                result,
                            }
                        }
                        IoRequest::Create {
                            group,
                            provider,
                            desired_size,
                        } => {
                            let result = provider.create(&group, desired_size);
                            IoReply::Created {
                                group: group.name,
                                desired_size,
                                result,
                            }
                        }
                    };
                    if rep_tx.send(reply).is_err() {
                        break;
                    }
                }
            });
        Self {
            tx: req_tx,
            rx: rep_rx,
        }
    }
}

/// Drives live elastic scaling and startup reconciliation across registered [`CloudProvider`]s.
pub struct ElasticReconciler {
    providers: BTreeMap<String, Arc<dyn CloudProvider>>,
    interval_ms: u64,
    last_reconcile_ms: Option<u64>,
    startup_reconciled: BTreeSet<String>,
    in_flight: BTreeSet<String>,
    io: Option<BackgroundIo>,
}

impl Default for ElasticReconciler {
    fn default() -> Self {
        Self::new()
    }
}

impl ElasticReconciler {
    /// Create an empty reconciler with no registered providers (dry-run only).
    #[must_use]
    pub fn new() -> Self {
        Self {
            providers: BTreeMap::new(),
            interval_ms: DEFAULT_RECONCILE_INTERVAL_MS,
            last_reconcile_ms: None,
            startup_reconciled: BTreeSet::new(),
            in_flight: BTreeSet::new(),
            io: None,
        }
    }

    /// Build a production reconciler for `groups`, attaching [`GceProvider`] whenever any group
    /// configures `provider = "gce"` with a `credentials_file`.
    #[must_use]
    pub fn for_groups(groups: &[ElasticGroupConfig]) -> Self {
        let mut reconciler = Self::new();
        if groups
            .iter()
            .any(|g| g.provider == "gce" && g.credentials_file.is_some())
        {
            reconciler.register_provider("gce", Arc::new(GceProvider::new()));
        }
        reconciler
    }

    /// Register a [`CloudProvider`] backend under `name` (e.g. `"gce"` or `"fake"`).
    pub fn register_provider(&mut self, name: impl Into<String>, provider: Arc<dyn CloudProvider>) {
        self.providers.insert(name.into(), provider);
    }

    /// Whether at least one cloud provider is registered.
    #[must_use]
    pub fn has_providers(&self) -> bool {
        !self.providers.is_empty()
    }

    fn provider_for(&self, group: &ElasticGroupConfig) -> Option<Arc<dyn CloudProvider>> {
        if group.provider == "gce" && group.credentials_file.is_none() {
            return None;
        }
        self.providers.get(&group.provider).cloned()
    }

    /// Names of configured `groups` that have a registered live provider.
    #[must_use]
    pub fn live_group_names(&self, groups: &[ElasticGroupConfig]) -> BTreeSet<String> {
        groups
            .iter()
            .filter(|g| self.provider_for(g).is_some())
            .map(|g| g.name.clone())
            .collect()
    }

    fn is_due(&self, now_ms: u64) -> bool {
        match self.last_reconcile_ms {
            None => true,
            Some(prev) => now_ms < prev || now_ms.saturating_sub(prev) >= self.interval_ms,
        }
    }

    /// Non-blocking coordinator-loop entrypoint: applies completed background cloud provider
    /// replies and dispatches due `list` calls onto the background I/O thread without stalling
    /// the coordinator event loop.
    pub fn poll_async<S: Store>(
        &mut self,
        coordinator: &mut Coordinator<S>,
        hub: Option<&Arc<QuicRunnerHub>>,
        now_ms: u64,
    ) -> Vec<ElasticReconcileEvent> {
        if !self.has_providers() {
            return Vec::new();
        }
        let mut events = Vec::new();
        let mut replies = Vec::new();
        let mut disconnected = false;
        if let Some(io) = &self.io {
            loop {
                match io.rx.try_recv() {
                    Ok(reply) => replies.push(reply),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.io = None;
            self.in_flight.clear();
        }
        for reply in replies {
            self.handle_async_reply(coordinator, hub, reply, now_ms, &mut events);
        }
        if self.is_due(now_ms) {
            self.last_reconcile_ms = Some(now_ms);
            let groups = coordinator.elastic_dry_run.groups().to_vec();
            for group in groups {
                if self.in_flight.contains(&group.name) {
                    continue;
                }
                let Some(provider) = self.provider_for(&group) else {
                    continue;
                };
                let is_startup = !self.startup_reconciled.contains(&group.name);
                let io = self.io.get_or_insert_with(BackgroundIo::spawn);
                if io
                    .tx
                    .send(IoRequest::List {
                        group: group.clone(),
                        provider,
                        is_startup,
                    })
                    .is_ok()
                {
                    self.in_flight.insert(group.name);
                } else {
                    self.io = None;
                    self.in_flight.clear();
                    break;
                }
            }
        }
        if !events.is_empty() {
            coordinator.state.elastic_targets = coordinator.evaluate_elastic_dry_run(now_ms);
        }
        events
    }

    fn handle_async_reply<S: Store>(
        &mut self,
        coordinator: &mut Coordinator<S>,
        hub: Option<&Arc<QuicRunnerHub>>,
        reply: IoReply,
        now_ms: u64,
        events: &mut Vec<ElasticReconcileEvent>,
    ) {
        match reply {
            IoReply::Listed {
                group,
                is_startup,
                result,
            } => {
                self.in_flight.remove(&group.name);
                let instances = match result {
                    Ok(list) => list,
                    Err(err) => {
                        events.push(provider_error(&group.name, "list", &err));
                        return;
                    }
                };
                let action = if is_startup {
                    self.startup_reconciled.insert(group.name.clone());
                    plan_group_startup(coordinator, hub, &group, &instances, events)
                } else {
                    plan_group_periodic(coordinator, hub, &group, &instances, now_ms, events)
                };
                if let (Some(action), Some(provider)) = (action, self.provider_for(&group)) {
                    let io = self.io.get_or_insert_with(BackgroundIo::spawn);
                    let req = match action {
                        GroupCloudAction::Delete {
                            to_delete,
                            depart_after,
                        } => IoRequest::Delete {
                            group: group.clone(),
                            provider,
                            instances: to_delete,
                            depart_after,
                        },
                        GroupCloudAction::Create { desired_size } => IoRequest::Create {
                            group: group.clone(),
                            provider,
                            desired_size,
                        },
                    };
                    if io.tx.send(req).is_ok() {
                        self.in_flight.insert(group.name);
                    } else {
                        self.io = None;
                        self.in_flight.clear();
                    }
                }
            }
            IoReply::Deleted {
                group,
                instances,
                depart_after,
                result,
            } => {
                self.in_flight.remove(&group);
                apply_delete_result(
                    coordinator,
                    hub,
                    &group,
                    instances,
                    depart_after,
                    result,
                    events,
                );
            }
            IoReply::Created {
                group,
                desired_size,
                result,
            } => {
                self.in_flight.remove(&group);
                apply_create_result(&group, desired_size, result, events);
            }
        }
    }

    /// Synchronous helper for tests: run per-group startup `list` reconciliation for any group not
    /// yet reconciled and periodic reconciliation for already-reconciled groups whenever due
    /// (including backward clock jumps).
    pub fn reconcile_if_due<S: Store>(
        &mut self,
        coordinator: &mut Coordinator<S>,
        hub: Option<&Arc<QuicRunnerHub>>,
        now_ms: u64,
    ) -> Vec<ElasticReconcileEvent> {
        if !self.has_providers() || !self.is_due(now_ms) {
            return Vec::new();
        }
        self.last_reconcile_ms = Some(now_ms);
        coordinator.tick_elastic_dry_run(now_ms);
        let groups = coordinator.elastic_dry_run.groups().to_vec();
        let mut events = Vec::new();
        for group in &groups {
            let Some(provider) = self.provider_for(group) else {
                continue;
            };
            let instances = match provider.list(group) {
                Ok(list) => list,
                Err(err) => {
                    events.push(provider_error(&group.name, "list", &err));
                    continue;
                }
            };
            let action = if self.startup_reconciled.insert(group.name.clone()) {
                plan_group_startup(coordinator, hub, group, &instances, &mut events)
            } else {
                plan_group_periodic(coordinator, hub, group, &instances, now_ms, &mut events)
            };
            if let Some(action) = action {
                execute_action_sync(
                    coordinator,
                    hub,
                    group,
                    provider.as_ref(),
                    action,
                    &mut events,
                );
            }
        }
        coordinator.state.elastic_targets = coordinator.evaluate_elastic_dry_run(now_ms);
        events
    }

    /// Synchronously reconcile live cloud instances against persisted enrolled hosts after restart.
    pub fn reconcile_startup<S: Store>(
        &mut self,
        coordinator: &mut Coordinator<S>,
        hub: Option<&Arc<QuicRunnerHub>>,
        now_ms: u64,
    ) -> Vec<ElasticReconcileEvent> {
        let groups = coordinator.elastic_dry_run.groups().to_vec();
        let mut events = Vec::new();
        for group in &groups {
            let Some(provider) = self.provider_for(group) else {
                continue;
            };
            let instances = match provider.list(group) {
                Ok(list) => list,
                Err(err) => {
                    events.push(provider_error(&group.name, "list", &err));
                    continue;
                }
            };
            self.startup_reconciled.insert(group.name.clone());
            if let Some(action) =
                plan_group_startup(coordinator, hub, group, &instances, &mut events)
            {
                execute_action_sync(
                    coordinator,
                    hub,
                    group,
                    provider.as_ref(),
                    action,
                    &mut events,
                );
            }
        }
        coordinator.state.elastic_targets = coordinator.evaluate_elastic_dry_run(now_ms);
        events
    }

    /// Synchronously execute one full reconciliation pass across all live elastic groups at `now_ms`.
    pub fn reconcile_now<S: Store>(
        &mut self,
        coordinator: &mut Coordinator<S>,
        hub: Option<&Arc<QuicRunnerHub>>,
        now_ms: u64,
    ) -> Vec<ElasticReconcileEvent> {
        coordinator.tick_elastic_dry_run(now_ms);
        let groups = coordinator.elastic_dry_run.groups().to_vec();
        let mut events = Vec::new();
        for group in &groups {
            let Some(provider) = self.provider_for(group) else {
                continue;
            };
            let instances = match provider.list(group) {
                Ok(list) => list,
                Err(err) => {
                    events.push(provider_error(&group.name, "list", &err));
                    continue;
                }
            };
            if let Some(action) =
                plan_group_periodic(coordinator, hub, group, &instances, now_ms, &mut events)
            {
                execute_action_sync(
                    coordinator,
                    hub,
                    group,
                    provider.as_ref(),
                    action,
                    &mut events,
                );
            }
        }
        coordinator.state.elastic_targets = coordinator.evaluate_elastic_dry_run(now_ms);
        events
    }
}

fn execute_action_sync<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &ElasticGroupConfig,
    provider: &dyn CloudProvider,
    action: GroupCloudAction,
    events: &mut Vec<ElasticReconcileEvent>,
) {
    match action {
        GroupCloudAction::Delete {
            to_delete,
            depart_after,
        } => {
            let result = provider.delete(group, &to_delete);
            apply_delete_result(
                coordinator,
                hub,
                &group.name,
                to_delete,
                depart_after,
                result,
                events,
            );
        }
        GroupCloudAction::Create { desired_size } => {
            let result = provider.create(group, desired_size);
            apply_create_result(&group.name, desired_size, result, events);
        }
    }
}

fn apply_delete_result<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &str,
    instances: Vec<String>,
    depart_after: Vec<String>,
    result: anyhow::Result<()>,
    events: &mut Vec<ElasticReconcileEvent>,
) {
    match result {
        Ok(()) => {
            events.push(ElasticReconcileEvent::DeletedInstances {
                group: group.to_owned(),
                instances,
            });
            for host in depart_after {
                try_depart_if_idle(coordinator, hub, group, &host, events);
            }
        }
        Err(err) => events.push(provider_error(group, "delete", &err)),
    }
}

fn apply_create_result(
    group: &str,
    desired_size: u32,
    result: anyhow::Result<()>,
    events: &mut Vec<ElasticReconcileEvent>,
) {
    match result {
        Ok(()) => events.push(ElasticReconcileEvent::ScaledOut {
            group: group.to_owned(),
            desired_size,
        }),
        Err(err) => events.push(provider_error(group, "create", &err)),
    }
}

fn provider_error(group: &str, action: &'static str, err: &anyhow::Error) -> ElasticReconcileEvent {
    let message = err.to_string();
    eprintln!("wrq: elastic {action} error group={group}: {message}");
    ElasticReconcileEvent::ProviderError {
        group: group.to_owned(),
        action,
        message,
    }
}

fn cloud_map(instances: &[CloudInstance]) -> BTreeMap<&str, CloudInstanceStatus> {
    instances
        .iter()
        .map(|inst| (inst.name.as_str(), inst.status))
        .collect()
}

fn enrolled_in_group<S: Store>(
    coordinator: &Coordinator<S>,
    group: &str,
) -> Vec<(String, ElasticHostPhase)> {
    coordinator
        .state
        .enrolled_hosts
        .hosts
        .values()
        .filter(|h| h.group == group)
        .map(|h| (h.host.clone(), h.effective_phase()))
        .collect()
}

fn mark_missing_or_terminated_lost<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &str,
    cloud: &BTreeMap<&str, CloudInstanceStatus>,
    events: &mut Vec<ElasticReconcileEvent>,
) {
    for (host, phase) in enrolled_in_group(coordinator, group) {
        if !matches!(
            phase,
            ElasticHostPhase::Serving | ElasticHostPhase::Draining
        ) {
            continue;
        }
        let status = cloud.get(host.as_str()).copied();
        if status.is_none() || status.is_some_and(CloudInstanceStatus::is_terminated) {
            if coordinator.mark_host_lost(hub, &host).is_ok() {
                events.push(ElasticReconcileEvent::MarkedLost {
                    group: group.to_owned(),
                    host,
                });
            }
        }
    }
}

fn collect_deletions_and_depart_gone<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &str,
    cloud: &BTreeMap<&str, CloudInstanceStatus>,
    events: &mut Vec<ElasticReconcileEvent>,
) -> Option<GroupCloudAction> {
    let mut to_delete = Vec::new();
    let mut depart_after = Vec::new();
    let mut depart_immediately = Vec::new();

    for (host, phase) in enrolled_in_group(coordinator, group) {
        // Any MIG entry not already DELETING (including TERMINATED) still occupies targetSize
        // and must be removed via deleteInstances so GCE does not recreate it.
        let needs_cloud_delete = cloud
            .get(host.as_str())
            .copied()
            .is_some_and(|s| !s.is_deleting());
        match phase {
            ElasticHostPhase::Removable if !coordinator.host_has_active_work(&host) => {
                if needs_cloud_delete {
                    to_delete.push(host.clone());
                    depart_after.push(host);
                } else {
                    depart_immediately.push(host);
                }
            }
            ElasticHostPhase::Lost => {
                if needs_cloud_delete {
                    to_delete.push(host.clone());
                    depart_after.push(host);
                } else {
                    depart_immediately.push(host);
                }
            }
            ElasticHostPhase::Departed => {
                if needs_cloud_delete {
                    to_delete.push(host);
                }
            }
            ElasticHostPhase::Serving
            | ElasticHostPhase::Draining
            | ElasticHostPhase::Removable => {}
        }
    }

    for host in depart_immediately {
        try_depart_if_idle(coordinator, hub, group, &host, events);
    }
    (!to_delete.is_empty()).then_some(GroupCloudAction::Delete {
        to_delete,
        depart_after,
    })
}

fn plan_group_startup<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &ElasticGroupConfig,
    instances: &[CloudInstance],
    events: &mut Vec<ElasticReconcileEvent>,
) -> Option<GroupCloudAction> {
    let cloud = cloud_map(instances);
    mark_missing_or_terminated_lost(coordinator, hub, &group.name, &cloud, events);
    collect_deletions_and_depart_gone(coordinator, hub, &group.name, &cloud, events)
}

fn plan_group_periodic<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &ElasticGroupConfig,
    instances: &[CloudInstance],
    now_ms: u64,
    events: &mut Vec<ElasticReconcileEvent>,
) -> Option<GroupCloudAction> {
    let cloud = cloud_map(instances);
    mark_missing_or_terminated_lost(coordinator, hub, &group.name, &cloud, events);
    let undrained_any =
        cancel_drains_for_returned_demand(coordinator, hub, &group.name, now_ms, events);
    advance_draining_hosts(coordinator, hub, &group.name, events);

    // Never issue resize in the same pass as deleteInstances (avoids racing GCE zone ops).
    if let Some(delete_action) =
        collect_deletions_and_depart_gone(coordinator, hub, &group.name, &cloud, events)
    {
        return Some(delete_action);
    }
    // Give the coordinator a placement tick to admit waiting jobs onto newly-undrained hosts
    // before deciding whether additional VMs are needed.
    if undrained_any {
        return None;
    }

    plan_sizing_action(coordinator, hub, group, instances, now_ms, events)
}

fn cancel_drains_for_returned_demand<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &str,
    now_ms: u64,
    events: &mut Vec<ElasticReconcileEvent>,
) -> bool {
    let Some(target) = coordinator
        .evaluate_elastic_dry_run(now_ms)
        .into_iter()
        .find(|t| t.group == group)
    else {
        return false;
    };
    if target.desired_hosts <= target.serving_hosts {
        return false;
    }
    let mut needed = target.desired_hosts.saturating_sub(target.serving_hosts);
    let draining: Vec<String> = enrolled_in_group(coordinator, group)
        .into_iter()
        .filter(|(_, phase)| *phase == ElasticHostPhase::Draining)
        .map(|(host, _)| host)
        .collect();
    let mut undrained = false;
    for host in draining {
        if needed == 0 {
            break;
        }
        if coordinator.cancel_drain_host(hub, &host).is_ok() {
            needed = needed.saturating_sub(1);
            undrained = true;
            events.push(ElasticReconcileEvent::CancelledDrain {
                group: group.to_owned(),
                host,
            });
        }
    }
    undrained
}

fn advance_draining_hosts<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &str,
    events: &mut Vec<ElasticReconcileEvent>,
) {
    let draining: Vec<String> = enrolled_in_group(coordinator, group)
        .into_iter()
        .filter(|(_, phase)| *phase == ElasticHostPhase::Draining)
        .map(|(host, _)| host)
        .collect();
    for host in draining {
        if coordinator
            .try_mark_host_removable(hub, &host)
            .unwrap_or(false)
        {
            events.push(ElasticReconcileEvent::MarkedRemovable {
                group: group.to_owned(),
                host,
            });
        }
    }
}

fn plan_sizing_action<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &ElasticGroupConfig,
    instances: &[CloudInstance],
    now_ms: u64,
    events: &mut Vec<ElasticReconcileEvent>,
) -> Option<GroupCloudAction> {
    let target = coordinator
        .evaluate_elastic_dry_run(now_ms)
        .into_iter()
        .find(|t| t.group == group.name)?;
    // Count all managed instances occupying MIG slots so resize never shrinks a MIG blindly.
    let mig_total = u32::try_from(instances.len()).unwrap_or(u32::MAX);
    let enrolled_live = u32::try_from(
        enrolled_in_group(coordinator, &group.name)
            .into_iter()
            .filter(|(_, p)| matches!(p, ElasticHostPhase::Serving | ElasticHostPhase::Draining))
            .count(),
    )
    .unwrap_or(u32::MAX);
    let booting_unenrolled = mig_total.saturating_sub(enrolled_live);

    if target.desired_hosts > target.serving_hosts {
        let additional_needed = target.desired_hosts.saturating_sub(target.serving_hosts);
        if additional_needed > booting_unenrolled {
            let desired_capped = target.desired_hosts.min(group.max_hosts);
            if desired_capped > mig_total.max(target.serving_hosts) {
                return Some(GroupCloudAction::Create {
                    desired_size: desired_capped,
                });
            }
        }
    } else if target.desired_hosts < target.serving_hosts {
        let excess = (target.serving_hosts - target.desired_hosts) as usize;
        let force_cap_shrink = target.reason == "max_hosts";
        let candidates = coordinator.elastic_dry_run.drain_candidates(
            &group.name,
            &coordinator.state.enrolled_hosts,
            group.idle_secs,
            force_cap_shrink,
            now_ms,
        );
        for host in candidates.into_iter().take(excess) {
            if coordinator.start_drain_host(hub, &host).is_ok() {
                events.push(ElasticReconcileEvent::DrainedHost {
                    group: group.name.clone(),
                    host,
                });
            }
        }
    }
    None
}

fn try_depart_if_idle<S: Store>(
    coordinator: &mut Coordinator<S>,
    hub: Option<&Arc<QuicRunnerHub>>,
    group: &str,
    host: &str,
    events: &mut Vec<ElasticReconcileEvent>,
) {
    let phase = coordinator
        .state
        .enrolled_hosts
        .hosts
        .get(host)
        .map(crate::enrollment::EnrolledHost::effective_phase);
    let blocked = match phase {
        Some(ElasticHostPhase::Lost) => coordinator.host_has_live_jobs(host),
        _ => coordinator.host_has_active_work(host),
    };
    if blocked {
        return;
    }
    if coordinator.depart_enrolled_host(hub, host).is_ok() {
        events.push(ElasticReconcileEvent::DepartedHost {
            group: group.to_owned(),
            host: host.to_owned(),
        });
    }
}

//! Live coordinator-side peer runtime (P1 read-only sync & timeout driver): binds `PeerLink`,
//! exchanges `policy` and `queue_sync` pushes asynchronously on `io_runtime()`, mirrors fresh peer
//! queues into `Manager.state.peer_queues`, and expires claim/connectivity timeouts.

use crate::{
    peer_blob::{PeerBlobLimits, PeerBlobRegistry},
    peer_link::{PeerHandler, PeerLink},
    peer_queue_sync::{
        canonical_project_display, OwnerQueueCandidate, PeerQueueCache, PeerQueuePublisher,
        PeerQueueSyncConfig, ReadOnlyPeerHandler,
    },
    pool_config::{ConfiguredPool, IrohRelayConfig, SpillDestination, StealConfig},
    Job, Manager, Store,
};
use anyhow::Result;
use iroh_base::{EndpointAddr, EndpointId, SecretKey};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use wrq_api::peer::types::{Kind as PeerKind, PolicySummary, QueueSyncAck};
use wrq_core::{JobFile, JobKind, Kind, UnixMillis};

const DEFAULT_SYNC_INTERVAL: Duration = Duration::from_secs(5);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(1_800);

/// Configured peer entry for the live coordinator peer runtime.
#[derive(Clone, Debug)]
pub struct PeerRuntimeEntry {
    /// Authenticated peer `EndpointId` (peer's mgr identity).
    pub id: EndpointId,
    /// Operator display name for this peer.
    pub name: String,
    /// Coarse read-only `policy` served to this peer.
    pub policy: PolicySummary,
    /// Optional explicit peer address (used in loopback/disabled-relay gate tests).
    pub explicit_addr: Option<EndpointAddr>,
}

/// Startup configuration for a coordinator's live `PeerLink` and work-stealing sync loop.
#[derive(Clone)]
pub struct PeerRuntimeConfig {
    /// Manager's private mgr identity key (`[mgr] key_file`).
    pub secret_key: SecretKey,
    /// Relay mode (`default`, self-hosted URL, or `disabled` in tests).
    pub relay: IrohRelayConfig,
    /// Allowlisted peer sites.
    pub peers: Vec<PeerRuntimeEntry>,
    /// Owner-pushed queue sync timing and per-peer failure limits.
    pub sync: PeerQueueSyncConfig,
    /// Stealing-site limits and per-project priorities.
    pub steal: StealConfig,
    /// Configurable destination order for waiting jobs.
    pub spill_order: Vec<SpillDestination>,
}

impl PeerRuntimeConfig {
    /// Build a [`PeerRuntimeConfig`] from a loaded [`ConfiguredPool`] and `secret_key`.
    #[must_use]
    pub fn from_configured_pool(secret_key: SecretKey, configured: &ConfiguredPool) -> Self {
        let platforms: Vec<String> = configured
            .pool
            .hosts
            .values()
            .map(|h| h.platform.clone())
            .chain(configured.elastic_groups.iter().map(|g| g.platform.clone()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let entries = configured
            .peers
            .iter()
            .map(|peer| PeerRuntimeEntry {
                id: peer.id(),
                name: peer.name.clone(),
                policy: PolicySummary {
                    kinds: peer.kinds.iter().copied().map(kind_to_peer_kind).collect(),
                    platforms: platforms.clone(),
                    max_cpus: peer.max_cpus.get(),
                    max_memory_mib: peer.max_memory.bytes() / (1024 * 1024),
                    forge_jobs: false,
                    privileged: false,
                },
                explicit_addr: None,
            })
            .collect();
        Self {
            secret_key,
            relay: configured.iroh_relay.clone(),
            peers: entries,
            sync: configured.peer_sync,
            steal: configured.steal.clone(),
            spill_order: configured.spill_order.clone(),
        }
    }
}

enum PeerAsyncEvent {
    PolicyFetched {
        peer_id: EndpointId,
        policy: PolicySummary,
    },
    PolicyFailed {
        peer_id: EndpointId,
    },
    QueueSyncAcked {
        peer_id: EndpointId,
        ack: QueueSyncAck,
    },
    QueueSyncFailed {
        peer_id: EndpointId,
    },
}

/// Live coordinator-side peer link and non-blocking tick driver.
pub struct PeerRuntime {
    link: Arc<PeerLink>,
    blob_registry: Arc<PeerBlobRegistry>,
    cache: Arc<Mutex<PeerQueueCache>>,
    publisher: PeerQueuePublisher,
    config: PeerRuntimeConfig,
    known_policies: BTreeSet<EndpointId>,
    in_flight_policy: BTreeSet<EndpointId>,
    in_flight_sync: BTreeSet<EndpointId>,
    events: Arc<Mutex<Vec<PeerAsyncEvent>>>,
    last_sync: Option<Instant>,
    shut_down: bool,
}

impl PeerRuntime {
    /// Bind the coordinator's `PeerLink` (ALPN `wrq/peer/1` + `wrq/peer-blob/1`) on `io_runtime()`.
    pub fn start(config: PeerRuntimeConfig) -> Result<Self> {
        Self::start_with_clock(config, Arc::new(crate::service::now))
    }

    /// Bind `PeerLink` with an explicit clock (used by deterministic tests).
    pub fn start_with_clock(
        config: PeerRuntimeConfig,
        clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Result<Self> {
        let blob_registry = Arc::new(PeerBlobRegistry::new());
        let cache = Arc::new(Mutex::new(PeerQueueCache::default()));
        let mut policies = BTreeMap::new();
        let mut peer_names = BTreeMap::new();
        let mut allowlist = BTreeSet::new();
        for peer in &config.peers {
            allowlist.insert(peer.id);
            policies.insert(peer.id, peer.policy.clone());
            peer_names.insert(peer.id, peer.name.clone());
        }
        let handler: Arc<dyn PeerHandler> = Arc::new(ReadOnlyPeerHandler::new(
            policies,
            peer_names,
            Arc::clone(&cache),
            clock,
        ));
        let link = wrq_runner::block_on_io(PeerLink::bind_with_blobs(
            config.secret_key.clone(),
            config.relay.clone(),
            allowlist,
            handler,
            Some(Arc::clone(&blob_registry) as Arc<dyn crate::peer_blob::PeerBlobStore>),
            PeerBlobLimits::default(),
        ))?;
        let id = link.endpoint_id();
        eprintln!(
            "wrq: iroh peer link listening as {id} ({} allowlisted peer(s))",
            config.peers.len()
        );
        Ok(Self {
            link: Arc::new(link),
            blob_registry,
            cache,
            publisher: PeerQueuePublisher::new(config.sync),
            config,
            known_policies: BTreeSet::new(),
            in_flight_policy: BTreeSet::new(),
            in_flight_sync: BTreeSet::new(),
            events: Arc::new(Mutex::new(Vec::new())),
            last_sync: None,
            shut_down: false,
        })
    }

    /// Full addressing info for this peer endpoint (used in tests and diagnostics).
    #[must_use]
    pub fn addr(&self) -> EndpointAddr {
        self.link.addr()
    }

    #[cfg(test)]
    pub(crate) fn has_in_flight_policy(&self, peer_id: EndpointId) -> bool {
        self.in_flight_policy.contains(&peer_id)
    }

    #[cfg(test)]
    pub(crate) fn has_in_flight_sync(&self, peer_id: EndpointId) -> bool {
        self.in_flight_sync.contains(&peer_id)
    }

    #[cfg(test)]
    pub(crate) fn seed_policy_for_test(&mut self, peer_id: EndpointId, policy: PolicySummary) {
        self.known_policies.insert(peer_id);
        self.publisher.set_peer_policy(peer_id, policy);
    }

    /// Drive one non-blocking peer tick: drain completed async replies, refresh
    /// `coordinator.state.peer_queues`, push owner `queue_sync` updates, and expire
    /// claim/connectivity timeouts.
    pub fn tick<S: Store>(&mut self, coordinator: &mut Manager<S>, now_ms: u64) {
        self.drain_events();
        self.refresh_peer_views(coordinator, now_ms);
        self.expire_timeouts(coordinator, now_ms);
        let at = wrq_runner::clock::instant();
        if self
            .last_sync
            .is_none_or(|last| at.saturating_duration_since(last) >= DEFAULT_SYNC_INTERVAL)
        {
            self.last_sync = Some(at);
            self.dispatch_queue_sync(coordinator, now_ms);
        }
    }

    /// Stop accepting peer connections and close the iroh peer endpoint.
    pub fn shutdown(&mut self) {
        if !self.shut_down {
            self.shut_down = true;
            wrq_runner::block_on_io(self.link.shutdown());
        }
    }

    fn drain_events(&mut self) {
        let pending = {
            let mut guard = self
                .events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for event in pending {
            match event {
                PeerAsyncEvent::PolicyFetched { peer_id, policy } => {
                    self.in_flight_policy.remove(&peer_id);
                    self.known_policies.insert(peer_id);
                    self.publisher.set_peer_policy(peer_id, policy);
                }
                PeerAsyncEvent::PolicyFailed { peer_id } => {
                    self.in_flight_policy.remove(&peer_id);
                    self.mark_peer_disconnected(peer_id);
                }
                PeerAsyncEvent::QueueSyncAcked { peer_id, ack } => {
                    self.in_flight_sync.remove(&peer_id);
                    self.publisher.apply_ack(peer_id, &ack);
                }
                PeerAsyncEvent::QueueSyncFailed { peer_id } => {
                    self.in_flight_sync.remove(&peer_id);
                    self.publisher.request_snapshot(peer_id);
                    self.mark_peer_disconnected(peer_id);
                }
            }
        }
    }

    fn mark_peer_disconnected(&self, peer_id: EndpointId) {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .mark_disconnected(peer_id);
    }

    fn refresh_peer_views<S: Store>(&self, coordinator: &mut Manager<S>, now_ms: u64) {
        let stale_secs = self.config.sync.peer_queue_stale_secs;
        let views = {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.expire_stale(now_ms, stale_secs);
            guard.views(now_ms, stale_secs)
        };
        if coordinator.state.peer_queues != views {
            coordinator.state.peer_queues = views;
        }
    }

    fn expire_timeouts<S: Store>(&mut self, coordinator: &mut Manager<S>, now_ms: u64) {
        if let Some(pool) = coordinator.state.pool.as_mut() {
            if !coordinator
                .state
                .peer_executor
                .expire_claim_timeouts(pool, self.config.steal.claim_timeout_secs, now_ms)
                .is_empty()
            {
                coordinator.unsaved = true;
            }
        }
        if !coordinator
            .state
            .peer_owner
            .expire_timed_out_steals(&mut self.publisher, &self.blob_registry, now_ms)
            .is_empty()
        {
            coordinator.unsaved = true;
        }
    }

    fn dispatch_queue_sync<S: Store>(&mut self, coordinator: &Manager<S>, now_ms: u64) {
        if !self.config.spill_order.is_empty()
            && !self.config.spill_order.contains(&SpillDestination::Peers)
        {
            return;
        }
        let queue_held = coordinator
            .state
            .pool
            .as_ref()
            .is_some_and(|pool| pool.queue_hold().is_some());
        let candidates = collect_owner_candidates(coordinator, UnixMillis::from_millis(now_ms));
        let rt = wrq_runner::io_runtime();
        let peer_ids: Vec<EndpointId> = self.config.peers.iter().map(|p| p.id).collect();
        for peer_id in peer_ids {
            if !self.known_policies.contains(&peer_id) {
                if self.in_flight_policy.insert(peer_id) {
                    let link = Arc::clone(&self.link);
                    let events = Arc::clone(&self.events);
                    let target = self.peer_addr(peer_id);
                    rt.spawn(async move {
                        let event = match link.call_policy(target).await {
                            Ok(policy) => PeerAsyncEvent::PolicyFetched { peer_id, policy },
                            Err(_) => PeerAsyncEvent::PolicyFailed { peer_id },
                        };
                        events
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(event);
                    });
                }
                continue;
            }
            if self.in_flight_sync.contains(&peer_id) {
                continue;
            }
            if let Some(push) = self.publisher.build_push(peer_id, &candidates, queue_held) {
                self.in_flight_sync.insert(peer_id);
                let link = Arc::clone(&self.link);
                let events = Arc::clone(&self.events);
                let target = self.peer_addr(peer_id);
                rt.spawn(async move {
                    let event = match link.push_queue_sync(target, push).await {
                        Ok(ack) => PeerAsyncEvent::QueueSyncAcked { peer_id, ack },
                        Err(_) => PeerAsyncEvent::QueueSyncFailed { peer_id },
                    };
                    events
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(event);
                });
            }
        }
    }

    fn peer_addr(&self, peer_id: EndpointId) -> EndpointAddr {
        self.config
            .peers
            .iter()
            .find(|p| p.id == peer_id)
            .and_then(|p| p.explicit_addr.clone())
            .unwrap_or_else(|| EndpointAddr::from(peer_id))
    }
}

impl Drop for PeerRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(crate) fn collect_owner_candidates<S: Store>(
    coordinator: &Manager<S>,
    now: UnixMillis,
) -> Vec<OwnerQueueCandidate> {
    let Some(pool) = coordinator.state.pool.as_ref() else {
        return Vec::new();
    };
    let default_platform = pool
        .hosts
        .values()
        .next()
        .map_or_else(|| "linux/amd64".to_owned(), |h| h.platform.clone());
    pool.waiting_jobs()
        .iter()
        .filter_map(|entry| {
            let job_id = entry.request.id.to_string();
            if coordinator.state.peer_owner.is_peer_working(&job_id) {
                return None;
            }
            let job = coordinator.state.jobs.get(&job_id)?;
            let parsed_file = JobFile::parse_saved(&job.job_file).ok();
            let container_decl = parsed_file.as_ref().and_then(|f| f.job(&job.name).ok());
            let memory_mib = entry
                .request
                .memory_mib
                .or_else(|| container_decl.map(|c| c.resources.memory.bytes() / (1024 * 1024)))?;
            let cpus = entry
                .request
                .cpus
                .or_else(|| container_decl.map(|c| c.resources.cpus))
                .unwrap_or(1);
            let timeout = container_decl.map_or(DEFAULT_TIMEOUT, |c| c.timeout);
            let requires_host_local = !entry.volumes.is_empty()
                || container_decl.is_some_and(|c| c.scratch || c.tools || !c.outputs.is_empty());
            let platform = entry
                .platforms
                .as_ref()
                .and_then(|p| p.first().cloned())
                .unwrap_or_else(|| default_platform.clone());
            let wait = now.saturating_duration_since(UnixMillis::from_millis(job.submitted_ms));
            let project = resolve_owner_project(job);
            Some(OwnerQueueCandidate {
                job_id,
                project,
                job_name: job.name.clone(),
                branch: job.source.branch.clone(),
                kind: job_kind_to_peer_kind(entry.request.kind),
                platform,
                cpus,
                memory_mib,
                timeout_secs: timeout.as_secs(),
                wait_secs: wait.as_secs(),
                is_forge: entry.ci,
                privileged: entry.requires_privileged,
                requires_host_local,
                pinned: entry.pinned.is_some(),
                held: pool.is_held(&entry.request.id),
            })
        })
        .collect()
}

fn resolve_owner_project(job: &Job) -> String {
    if let Some(forge) = job.forgejo.as_ref() {
        let repo = job
            .source
            .repository
            .as_deref()
            .unwrap_or(forge.project.as_str());
        return canonical_project_display(Some(&forge.forge), Some(repo), &job.source.project);
    }
    if let Some(repo) = job.source.repository.as_deref() {
        if let Ok(parsed) = url::Url::parse(repo.trim()) {
            if matches!(parsed.scheme(), "http" | "https") && parsed.has_host() {
                let origin = parsed.origin().ascii_serialization();
                let path = parsed.path().trim_matches('/');
                return canonical_project_display(Some(&origin), Some(path), &job.source.project);
            }
        }
    }
    canonical_project_display(None, None, &job.source.project)
}

const fn kind_to_peer_kind(kind: Kind) -> PeerKind {
    match kind {
        Kind::Container => PeerKind::Container,
        Kind::Tla => PeerKind::Tla,
        Kind::Quint => PeerKind::Quint,
    }
}

const fn job_kind_to_peer_kind(kind: JobKind) -> PeerKind {
    match kind {
        JobKind::Container => PeerKind::Container,
        JobKind::Tla => PeerKind::Tla,
        JobKind::Quint => PeerKind::Quint,
    }
}

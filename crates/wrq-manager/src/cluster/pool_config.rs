//! Operator pool entries refer to existing host files, relative to the pool file.
use anyhow::{ensure, Context, Result};
use iroh_base::{EndpointId, RelayUrl, SecretKey};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    num::NonZeroU32,
    path::{Path, PathBuf},
};
use toml::Spanned;
use wrq_core::{HostConfig, JobKind, Kind, Ledger, Memory, Pool, PoolAccept, PoolHost};

mod elastic;
use elastic::{parse_elastic_groups, ElasticGroupToml};
pub use elastic::{ElasticGroupConfig, ProvisioningStrategy};

/// Destination tier in the coordinator's configurable `spill_order`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpillDestination {
    /// Own static local hosts.
    Local,
    /// Work stealing by allowlisted peer sites.
    Peers,
    /// Own cloud elastic host groups.
    Elastic,
}

pub(crate) fn default_spill_order() -> Vec<SpillDestination> {
    vec![
        SpillDestination::Local,
        SpillDestination::Peers,
        SpillDestination::Elastic,
    ]
}

fn default_peer_after_secs() -> u64 {
    crate::peer_queue_sync::DEFAULT_PEER_AFTER_SECS
}

fn default_peer_queue_stale_secs() -> u64 {
    crate::peer_queue_sync::DEFAULT_PEER_QUEUE_STALE_SECS
}

fn default_max_steal_failures_per_peer() -> u32 {
    crate::peer_queue_sync::DEFAULT_MAX_STEAL_FAILURES_PER_PEER
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default = "margin")]
    volume_margin: u64,
    placement_lease: Option<wrq_core::PlacementLeasePolicy>,
    #[serde(default = "default_spill_order")]
    spill_order: Vec<SpillDestination>,
    #[serde(default = "default_peer_after_secs")]
    peer_after_secs: u64,
    #[serde(default = "default_peer_queue_stale_secs")]
    peer_queue_stale_secs: u64,
    #[serde(default = "default_max_steal_failures_per_peer")]
    max_steal_failures_per_peer: u32,
    #[serde(default = "default_steal_max_cpus")]
    steal_max_cpus: u32,
    #[serde(default = "default_steal_max_timeout_secs")]
    steal_max_timeout_secs: u64,
    #[serde(default = "default_steal_claim_timeout_secs")]
    steal_claim_timeout_secs: u64,
    #[serde(default)]
    steal_priority: BTreeMap<String, i32>,
    #[serde(default)]
    peer_allow_model_checks: bool,
    #[serde(default)]
    restricted_intake: bool,
    #[serde(default)]
    sandbox_hosts: Vec<String>,
    #[serde(default)]
    hosts: Vec<Host>,
    #[serde(default)]
    elastic: Vec<ElasticGroupToml>,
    mgr: Option<Mgr>,
    iroh: Option<IrohSection>,
    #[serde(default)]
    peers: Vec<Peer>,
    update: Option<wrq_core::UpdateConfig>,
}

fn default_steal_max_cpus() -> u32 {
    8
}
fn default_steal_max_timeout_secs() -> u64 {
    1800
}
fn default_steal_claim_timeout_secs() -> u64 {
    30
}

/// Stealing-site limits and per-project priorities loaded from `pool.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StealConfig {
    /// Maximum total CPUs held across all live steal placeholders.
    pub max_cpus: u32,
    /// Maximum timeout cap (seconds) of a remote entry this site will steal.
    pub max_timeout_secs: u64,
    /// Timeout (seconds) to wait for a matching `Offer` after claiming before releasing placeholder.
    pub claim_timeout_secs: u64,
    /// Optional per-project numeric stealing priority keyed by canonical project URL (default 0).
    pub priority: BTreeMap<String, i32>,
    /// Whether this site opts into stealing `tla` and `quint` model-check jobs (P7; default false).
    pub allow_model_checks: bool,
}

impl Default for StealConfig {
    fn default() -> Self {
        Self {
            max_cpus: default_steal_max_cpus(),
            max_timeout_secs: default_steal_max_timeout_secs(),
            claim_timeout_secs: default_steal_claim_timeout_secs(),
            priority: BTreeMap::new(),
            allow_model_checks: false,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IrohSection {
    relay: Spanned<String>,
}

/// Relay selection for iroh runner and peer endpoints.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum IrohRelayConfig {
    /// Use iroh's default public relay servers.
    #[default]
    Default,
    /// Use a self-hosted relay server URL.
    Custom(RelayUrl),
    /// Disable relays (direct/local addresses only; used in tests).
    Disabled,
}

impl IrohRelayConfig {
    /// Parse a relay setting (`"default"`, `"disabled"`, or an `http://`/`https://` relay URL).
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        match trimmed {
            "" | "default" => Ok(Self::Default),
            "disabled" => Ok(Self::Disabled),
            other => {
                let url: RelayUrl = other
                    .parse()
                    .with_context(|| format!("invalid iroh relay URL {other:?}"))?;
                Ok(Self::Custom(url))
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Mgr {
    key_file: Spanned<PathBuf>,
}

impl Mgr {
    fn id(&self, path: &Path, source: &str, create: bool) -> Result<EndpointId> {
        let line = config_line(source, self.key_file.span().start);
        ensure!(
            !self.key_file.get_ref().as_os_str().is_empty(),
            "line {line}: mgr key_file must not be empty"
        );
        let dir = path.parent().context("pool file has no directory")?;
        let key = crate::mgr_key::load(&dir.join(self.key_file.get_ref()), create)
            .with_context(|| format!("line {line}: cannot load mgr key file"))?;
        Ok(key.public())
    }
}

/// A trusted peer's local name, public identity, accept policy and capacity ceilings.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    /// Operator's name for the peer, not an identity.
    pub name: String,
    id: Spanned<EndpointId>,
    /// Exact-match policy, shared with pool hosts.
    pub accept: PoolAccept,
    /// Maximum CPUs allowed for the peer.
    pub max_cpus: NonZeroU32,
    /// Maximum memory allowed for the peer.
    pub max_memory: Memory,
    /// Job kinds allowed for the peer.
    pub kinds: Vec<Kind>,
}

impl Peer {
    /// The peer's iroh public key.
    pub fn id(&self) -> EndpointId {
        *self.id.get_ref()
    }
}

fn config_line(source: &str, offset: usize) -> usize {
    source.get(..offset).unwrap_or(source).matches('\n').count() + 1
}

fn read_config(path: &Path) -> Result<(Config, String)> {
    let source = fs::read_to_string(path)?;
    let config: Config = toml::from_str(&source).map_err(|error: toml::de::Error| {
        // Both the error message and source excerpt can contain operator-supplied text.
        let offset = error.span().map_or(0, |span| span.start);
        anyhow::anyhow!("line {}: invalid pool TOML", config_line(&source, offset))
    })?;
    let mut ids = BTreeSet::new();
    for peer in &config.peers {
        ensure!(
            ids.insert(peer.id()),
            "line {}: duplicate peer id",
            config_line(&source, peer.id.span().start)
        );
    }
    Ok((config, source))
}

/// Read the public mgr identity from the configured key file without creating a key.
pub fn mgr_id(path: &Path) -> Result<EndpointId> {
    let (config, source) = read_config(path)?;
    config
        .mgr
        .context("pool config has no [mgr] section")?
        .id(path, &source, false)
}

/// Load the coordinator's private mgr key from `[mgr] key_file` in `path`, if configured.
pub fn load_mgr_secret_key(path: &Path, create: bool) -> Result<Option<SecretKey>> {
    let (config, source) = read_config(path)?;
    let Some(mgr) = config.mgr else {
        return Ok(None);
    };
    let line = config_line(&source, mgr.key_file.span().start);
    ensure!(
        !mgr.key_file.get_ref().as_os_str().is_empty(),
        "line {line}: mgr key_file must not be empty"
    );
    let dir = path.parent().context("pool file has no directory")?;
    let key = crate::mgr_key::load(&dir.join(mgr.key_file.get_ref()), create)
        .with_context(|| format!("line {line}: cannot load mgr key file"))?;
    Ok(Some(key))
}

/// Load or atomically create a mode-0600 iroh runner endpoint identity key file.
pub fn load_runner_secret_key(path: &Path, create: bool) -> Result<SecretKey> {
    crate::mgr_key::load(path, create).context("cannot load runner iroh key file")
}

/// Operator configuration loaded at startup, separate from the durable queue and its views.
pub struct ConfiguredPool {
    /// Hosts and placement settings for the coordinator.
    pub pool: Pool,
    /// Trusted peers; absent peer entries give an empty allowlist.
    pub peers: Vec<Peer>,
    /// Relay configuration for iroh runner and peer endpoints.
    pub iroh_relay: IrohRelayConfig,
    /// Configured static runner endpoint identities mapped to their host names.
    pub host_identities: BTreeMap<EndpointId, String>,
    /// Configured `[[elastic]]` cloud host groups.
    pub elastic_groups: Vec<ElasticGroupConfig>,
    /// Stealing-site capacity limits and per-project priority table.
    pub steal: StealConfig,
    /// Configurable destination order for waiting jobs (default: local, peers, elastic).
    pub spill_order: Vec<SpillDestination>,
    /// Owner-pushed peer queue sync timing and per-peer failure limits.
    pub peer_sync: crate::peer_queue_sync::PeerQueueSyncConfig,
    /// Whether this receiver is configured for restricted guest intake (`mdbook/reference/guest-job-sandbox.md`).
    pub restricted_intake: bool,
    /// Opted-in local hosts verified to enforce the complete rootless sandbox.
    pub sandbox_hosts: BTreeSet<String>,
}

fn margin() -> u64 {
    100
}
fn container() -> String {
    "wrq-runner".into()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    name: String,
    context: String,
    platform: String,
    kinds: Vec<Kind>,
    accept: Option<PoolAccept>,
    config: PathBuf,
    #[serde(default = "container")]
    container: String,
    endpoint_id: Option<Spanned<EndpointId>>,
}

/// Resolve a named pool host's config and accept list without reading or creating mgr keys.
pub fn host_policy(path: &Path, name: &str) -> Result<(PathBuf, Option<PoolAccept>)> {
    let (config, _) = read_config(path)?;
    let mut matching = config.hosts.into_iter().filter(|host| host.name == name);
    let host = matching
        .next()
        .with_context(|| format!("unknown pool host {name:?}"))?;
    ensure!(matching.next().is_none(), "duplicate pool host {name:?}");
    let dir = path.parent().context("pool file has no directory")?;
    Ok((dir.join(host.config), host.accept))
}

/// Load the pool and each host's CPU, memory and size config, initializing the mgr key if set.
pub fn load_pool(path: &Path) -> Result<Pool> {
    Ok(load_configured_pool(path)?.pool)
}

/// Load the pool and its peer allowlist on coordinator startup. Create the configured mgr key
/// only after validating the configuration. No private key is returned.
pub fn load_configured_pool(path: &Path) -> Result<ConfiguredPool> {
    read_pool(path, true)
}

pub(crate) fn read_pool(path: &Path, initialize_mgr: bool) -> Result<ConfiguredPool> {
    let (config, source) = read_config(path)?;
    let iroh_relay = match &config.iroh {
        Some(iroh) => {
            let line = config_line(&source, iroh.relay.span().start);
            IrohRelayConfig::parse(iroh.relay.get_ref())
                .with_context(|| format!("line {line}: invalid [iroh] relay"))?
        }
        None => IrohRelayConfig::Default,
    };
    let mut endpoints = BTreeSet::new();
    let mut host_identities = BTreeMap::new();
    let mut hosts = Vec::new();
    for host in config.hosts {
        ensure!(
            !host.context.is_empty() && !host.container.is_empty(),
            "pool host requires context and container"
        );
        if let Some(id) = host.endpoint_id {
            let line = config_line(&source, id.span().start);
            ensure!(
                host_identities
                    .insert(*id.get_ref(), host.name.clone())
                    .is_none(),
                "line {line}: duplicate host endpoint_id"
            );
        }
        ensure!(
            endpoints.insert((host.context.clone(), host.container.clone())),
            "pool hosts must use distinct runner endpoints"
        );
        let path = path
            .parent()
            .context("pool file has no directory")?
            .join(host.config);
        let ledger = Ledger::new(
            HostConfig::parse(&fs::read_to_string(&path)?)
                .map_err(|error| anyhow::anyhow!("host config {}: {error}", path.display()))?,
        );
        hosts.push(PoolHost {
            name: host.name,
            context: host.context,
            container: host.container,
            platform: host.platform,
            kinds: host
                .kinds
                .into_iter()
                .map(|kind| match kind {
                    Kind::Container => JobKind::Container,
                    Kind::Tla => JobKind::Tla,
                    Kind::Quint => JobKind::Quint,
                })
                .collect(),
            accept: host.accept,
            ledger,
            volumes: BTreeSet::new(),
            available: true,
        });
    }
    let elastic_groups = parse_elastic_groups(path, &source, config.elastic)?;
    ensure!(
        (host_identities.is_empty() && elastic_groups.is_empty()) || config.mgr.is_some(),
        "pool hosts with endpoint_id or [[elastic]] groups require a [mgr] section"
    );
    let mut pool = if hosts.is_empty() && !elastic_groups.is_empty() {
        Pool::empty(config.volume_margin)
    } else {
        Pool::new(hosts, config.volume_margin)?
    };
    if let Some(lease) = config.placement_lease {
        ensure!(
            lease.max_losses > 0,
            "placement_lease.max_losses must be positive"
        );
        let settlement = crate::pool_placement_lease::TIMEOUT_STOP_WINDOW_SECS;
        ensure!(lease.lease_secs > 30 && lease.renew_secs > 0
            && lease.renew_secs <= lease.lease_secs.saturating_sub(settlement)
            && lease.grace_secs >= 90.max(lease.lease_secs.saturating_add(30)),
            "placement_lease requires lease > 30s, positive renew <= lease - {settlement}s, and grace >= max(90s, lease + 30s)");
        let duration = std::time::Duration::from_secs(lease.lease_secs);
        ensure!(
            crate::service::now_unix().saturating_add(duration)
                <= crate::pool_placement_lease::MAX_GRANT_DEADLINE,
            "placement_lease.lease would put the runner deadline beyond UTC year 9999"
        );
        for host in pool.hosts.values() {
            ensure!(
                duration < host.ledger.config().contact.lost_grace,
                "placement_lease.lease must be shorter than host {}'s lost_grace",
                host.name
            );
        }
        pool.placement_lease = lease;
    }
    wrq_core::validate_update(config.update.as_ref())?;
    pool.update = config.update;
    if let Some(mgr) = config.mgr.filter(|_| initialize_mgr) {
        mgr.id(path, &source, true)?;
    }
    ensure!(
        config.steal_claim_timeout_secs > 0,
        "steal_claim_timeout_secs must be positive"
    );
    ensure!(
        config.peer_queue_stale_secs > 0,
        "peer_queue_stale_secs must be positive"
    );
    ensure!(
        config.max_steal_failures_per_peer > 0,
        "max_steal_failures_per_peer must be positive"
    );
    ensure!(
        !config.spill_order.is_empty(),
        "spill_order must not be empty"
    );
    let mut seen_spill = BTreeSet::new();
    for &dest in &config.spill_order {
        ensure!(
            seen_spill.insert(dest as u8),
            "spill_order must not contain duplicate destinations"
        );
    }
    let mut sandbox_hosts = BTreeSet::new();
    for host_name in config.sandbox_hosts {
        let trimmed = host_name.trim().to_owned();
        ensure!(
            !trimmed.is_empty(),
            "sandbox_hosts entries must not be empty"
        );
        ensure!(
            sandbox_hosts.insert(trimmed),
            "sandbox_hosts must not contain duplicate host names"
        );
    }
    Ok(ConfiguredPool {
        pool,
        peers: config.peers,
        iroh_relay,
        host_identities,
        elastic_groups,
        steal: StealConfig {
            max_cpus: config.steal_max_cpus,
            max_timeout_secs: config.steal_max_timeout_secs,
            claim_timeout_secs: config.steal_claim_timeout_secs,
            priority: config.steal_priority,
            allow_model_checks: config.peer_allow_model_checks,
        },
        spill_order: config.spill_order,
        peer_sync: crate::peer_queue_sync::PeerQueueSyncConfig {
            peer_after_secs: config.peer_after_secs,
            peer_queue_stale_secs: config.peer_queue_stale_secs,
            max_steal_failures_per_peer: config.max_steal_failures_per_peer,
            allow_model_checks: config.peer_allow_model_checks,
        },
        restricted_intake: config.restricted_intake,
        sandbox_hosts,
    })
}

pub(crate) fn volume_id(source: &crate::Source, key: &str) -> String {
    // Length prefixes make distinct project/worktree/key tuples distinct, even with separators.
    format!(
        "{}:{}{}:{}{}:{}",
        source.project.len(),
        source.project,
        source.worktree.len(),
        source.worktree,
        key.len(),
        key
    )
}

impl<S: crate::Store> crate::Manager<S> {
    /// Open a pool, retaining each host's reservations and the global queue across restarts.
    pub fn open_pool(store: S, root: PathBuf, pool: Pool, grace_ms: u64) -> Result<Self> {
        Self::open_pool_with_forge(store, root, pool.into(), grace_ms)
    }

    pub(crate) fn open_pool_with_forge(
        store: S,
        root: PathBuf,
        startup: crate::forge_adapter::ForgeStartup<Pool>,
        grace_ms: u64,
    ) -> Result<Self> {
        let crate::forge_adapter::ForgeStartup {
            config: mut pool,
            forge,
        } = startup;
        let config = pool
            .hosts
            .values()
            .find(|host| host.kinds.contains(&JobKind::Tla))
            .or_else(|| pool.hosts.values().next())
            .map(|host| host.ledger.config().clone())
            .map_or_else(
                || {
                    HostConfig::parse(
                        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
                    )
                    .context("default dynamic pool host config")
                },
                Ok,
            )?;
        let startup = crate::forge_adapter::ForgeStartup { config, forge };
        let mut coordinator = Self::open_with_forge(store, root, startup, grace_ms)?;
        coordinator.pool_fence = crate::pool_image_fence::PoolFence::load(&coordinator.root)?;
        crate::split_state::bind_at_startup(&mut coordinator, &pool)?;
        let before = serde_json::to_vec(&coordinator.state.pool)?;
        coordinator.unsaved |= coordinator.state.reap_orphaned_pool_entries();
        if let Some(saved) = &coordinator.state.pool {
            for (name, host) in &pool.hosts {
                if let Some(previous) = saved.hosts.get(name) {
                    crate::reload::validate_host_launch_cpus(
                        &coordinator.state,
                        &previous.ledger,
                        host.ledger.config(),
                        Some(name),
                    )
                    .with_context(|| format!("cannot change saved host {name}'s CPU layout"))?;
                }
            }
        }
        let revoked = crate::github::revoked_kvm_jobs(&coordinator.state, |name| {
            let host = pool.hosts.get(name?)?;
            Some((host.ledger.config(), host.accept.as_ref()))
        });
        if let Some(saved) = &mut coordinator.state.pool {
            let enrolled = &coordinator.state.enrolled_hosts;
            if pool.hosts.is_empty() {
                saved.hosts.retain(|name, _| {
                    !enrolled.hosts.contains_key(name) || enrolled.is_active(name)
                });
            } else {
                for (name, host) in &mut pool.hosts {
                    if let Some(previous) = saved.hosts.remove(name) {
                        ensure!(
                            previous.context == host.context
                                && previous.container == host.container
                                && previous.platform == host.platform,
                            "cannot change saved host {name}'s runner endpoint or platform"
                        );
                        let config = host.ledger.config().clone();
                        host.ledger = previous.ledger;
                        // Older non-lending ledgers could mark a freeze confirmed at request time.
                        if config.lend_tla_as_pool && !host.ledger.config().lend_tla_as_pool {
                            host.ledger.reconfirm_manual_freezes();
                        }
                        host.ledger.reload(config);
                        host.volumes = previous.volumes;
                    }
                }
                // Retain active runtime-enrolled elastic hosts persisted across restarts;
                // drop departed elastic hosts so no new jobs are placed on them.
                let mut retained_elastic = Vec::new();
                for (name, host) in std::mem::take(&mut saved.hosts) {
                    if enrolled.is_active(&name) {
                        retained_elastic.push((name, host));
                    } else if enrolled.hosts.contains_key(&name) {
                        // Departed elastic host: omit from active pool hosts.
                    } else {
                        saved.hosts.insert(name, host);
                    }
                }
                ensure!(saved.hosts.is_empty(), "cannot remove configured hosts from saved pool; drain and retain them until their history is retired");
                for (name, host) in retained_elastic {
                    pool.hosts.entry(name).or_insert(host);
                }
                saved.hosts = pool.hosts;
            }
            for (name, record) in &enrolled.hosts {
                match record.effective_phase() {
                    crate::enrollment::ElasticHostPhase::Departed => {
                        let _ = saved.cancel_drain(name);
                    }
                    crate::enrollment::ElasticHostPhase::Draining
                    | crate::enrollment::ElasticHostPhase::Removable
                    | crate::enrollment::ElasticHostPhase::Lost => {
                        let _ = saved.start_drain(name);
                    }
                    crate::enrollment::ElasticHostPhase::Serving => {}
                }
            }
            saved.volume_margin = pool.volume_margin;
            saved.placement_lease = pool.placement_lease;
            saved.update = pool.update;
            if !coordinator
                .state
                .peer_executor
                .recover_after_restart(saved, None)
                .is_empty()
            {
                coordinator.unsaved = true;
            }
        } else {
            ensure!(
                coordinator.state.jobs.is_empty(),
                "use a separate state directory for a new pool"
            );
            coordinator.state.pool = Some(pool);
            coordinator.state.legacy_ci = crate::forge_adapter::LegacyCi::Unassigned;
        }
        coordinator.state.assign_legacy_ci();
        coordinator.withdraw_revoked_kvm_jobs(revoked, crate::service::now_unix())?;
        if coordinator.unsaved || serde_json::to_vec(&coordinator.state.pool)? != before {
            coordinator.store.save_as(&coordinator.state, "pool_open")?;
            coordinator.unsaved = false;
            coordinator.urgent_unsaved = false;
        }
        Ok(coordinator)
    }
}

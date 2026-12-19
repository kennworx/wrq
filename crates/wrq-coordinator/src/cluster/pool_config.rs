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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default = "margin")]
    volume_margin: u64,
    placement_lease: Option<wrq_core::PlacementLeasePolicy>,
    hosts: Vec<Host>,
    mgr: Option<Mgr>,
    iroh: Option<IrohSection>,
    #[serde(default)]
    peers: Vec<Peer>,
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
    ensure!(
        host_identities.is_empty() || config.mgr.is_some(),
        "pool hosts with endpoint_id require a [mgr] section"
    );
    let mut pool = Pool::new(hosts, config.volume_margin)?;
    if let Some(lease) = config.placement_lease {
        ensure!(
            lease.max_losses > 0,
            "placement_lease.max_losses must be positive"
        );
        let settlement = crate::pool_placement_lease::TIMEOUT_STOP_WINDOW_SECS;
        ensure!(lease.lease_secs > 30 && lease.renew_secs > 0
            && lease.renew_secs <= lease.lease_secs.saturating_sub(settlement)
            && lease.grace_secs >= 90.max(lease.lease_secs.saturating_add(30)),
            "placement_lease requires lease_secs > 30, positive renew_secs <= lease_secs - {settlement}, and grace_secs >= max(90, lease_secs + 30)");
        for host in pool.hosts.values() {
            ensure!(
                lease.lease_secs < host.ledger.config().contact.lost_grace_secs,
                "placement_lease.lease_secs must be shorter than host {}'s lost_grace",
                host.name
            );
        }
        pool.placement_lease = lease;
    }
    if let Some(mgr) = config.mgr.filter(|_| initialize_mgr) {
        mgr.id(path, &source, true)?;
    }
    Ok(ConfiguredPool {
        pool,
        peers: config.peers,
        iroh_relay,
        host_identities,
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

impl<S: crate::Store> crate::Coordinator<S> {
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
        if let Some(saved) = &mut coordinator.state.pool {
            if !pool.hosts.is_empty() {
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
                ensure!(saved.hosts.is_empty(), "cannot remove configured hosts from saved pool; drain and retain them until their history is retired");
                saved.hosts = pool.hosts;
            }
            saved.volume_margin = pool.volume_margin;
            saved.placement_lease = pool.placement_lease;
        } else {
            ensure!(
                coordinator.state.jobs.is_empty(),
                "use a separate state directory for a new pool"
            );
            coordinator.state.pool = Some(pool);
            coordinator.state.legacy_ci = crate::forge_adapter::LegacyCi::Unassigned;
        }
        coordinator.state.assign_legacy_ci();
        if coordinator.unsaved || serde_json::to_vec(&coordinator.state.pool)? != before {
            coordinator.store.save_as(&coordinator.state, "pool_open")?;
            coordinator.unsaved = false;
            coordinator.urgent_unsaved = false;
        }
        Ok(coordinator)
    }
}

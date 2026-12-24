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

/// Provisioning strategy for GCE elastic instances created from an instance template.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvisioningStrategy {
    /// Spot VMs only (try each configured zone; fail if all zones lack Spot capacity).
    SpotOnly,
    /// Standard on-demand VMs only (try each configured zone).
    StdOnly,
    /// Try Spot across all configured zones first, then fall back to Standard on stockout.
    #[default]
    TrySpotThenStd,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ElasticGroupToml {
    name: Spanned<String>,
    provider: Spanned<String>,
    project: String,
    zone: Option<String>,
    #[serde(default)]
    zones: Vec<String>,
    #[serde(default)]
    instance_group: String,
    instance_template: Option<String>,
    #[serde(default)]
    provisioning_strategy: ProvisioningStrategy,
    platform: Option<Spanned<String>>,
    host_template: Spanned<PathBuf>,
    #[serde(default = "default_elastic_kinds")]
    kinds: Vec<Kind>,
    min_hosts: Option<Spanned<u32>>,
    max_hosts: u32,
    #[serde(default = "default_scale_out_after_secs")]
    scale_out_after_secs: u64,
    #[serde(default = "default_idle_secs")]
    idle_secs: u64,
    #[serde(default = "default_max_host_hours_per_day")]
    max_host_hours_per_day: u32,
    credentials_file: Option<Spanned<PathBuf>>,
}

fn default_elastic_kinds() -> Vec<Kind> {
    vec![Kind::Container]
}
fn default_scale_out_after_secs() -> u64 {
    60
}
fn default_idle_secs() -> u64 {
    600
}
fn default_max_host_hours_per_day() -> u32 {
    24
}

/// Validated `[[elastic]]` group configuration loaded from `mgr.toml` / `pool.toml`.
///
/// Credentials file contents are never loaded into this struct or exposed in status/HTTP views.
#[derive(Clone, Debug)]
pub struct ElasticGroupConfig {
    /// Operator group name (unique across `[[elastic]]` entries).
    pub name: String,
    /// Cloud provider name (`"gce"` for live Google Compute Engine, `"fake"` for tests).
    pub provider: String,
    /// Cloud project identifier matched against enrollment credentials.
    pub project: String,
    /// Primary cloud zone (first entry of `zones`).
    pub zone: String,
    /// Ordered list of cloud zones to try when creating instances and validating enrollment.
    pub zones: Vec<String>,
    /// Managed instance group name (empty when using `instance_template`).
    pub instance_group: String,
    /// Instance template name for direct multi-zone `instances.insert` (replaces MIG).
    pub instance_template: Option<String>,
    /// Spot / Standard provisioning strategy for `instance_template` launches.
    pub provisioning_strategy: ProvisioningStrategy,
    /// Target container platform (e.g. `"linux/amd64"`).
    pub platform: String,
    /// Parsed host capacity template applied to enrolled hosts in this group.
    pub host_template: HostConfig,
    /// Allowed job kinds (defaults to `["container"]`).
    pub kinds: Vec<JobKind>,
    /// Minimum desired hosts in this group (`<= max_hosts`; defaults to `0` for burst/on-demand).
    pub min_hosts: u32,
    /// Maximum desired hosts in this group.
    pub max_hosts: u32,
    /// Wait threshold before unmet demand triggers scale-out.
    pub scale_out_after_secs: u64,
    /// Idle duration before draining an elastic host.
    pub idle_secs: u64,
    /// Daily host-hour spending cap.
    pub max_host_hours_per_day: u32,
    /// Optional path to provider credentials file (required for live `"gce"`).
    pub credentials_file: Option<PathBuf>,
}

impl ElasticGroupConfig {
    /// Ordered zones configured for this group (falls back to `[self.zone]` if `zones` is empty).
    #[must_use]
    pub fn effective_zones(&self) -> Vec<&str> {
        if self.zones.is_empty() {
            vec![self.zone.as_str()]
        } else {
            self.zones.iter().map(String::as_str).collect()
        }
    }

    /// Whether `zone` belongs to this group's configured zones.
    #[must_use]
    pub fn allows_zone(&self, zone: &str) -> bool {
        self.effective_zones().contains(&zone)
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
    /// Whether this receiver is configured for restricted guest intake (`docs/guest-job-sandbox.md`).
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

fn parse_elastic_groups(
    pool_path: &Path,
    source: &str,
    raw_groups: Vec<ElasticGroupToml>,
) -> Result<Vec<ElasticGroupConfig>> {
    let dir = pool_path.parent().context("pool file has no directory")?;
    let mut names = BTreeSet::new();
    let mut out = Vec::with_capacity(raw_groups.len());
    for group in raw_groups {
        let parsed = parse_one_elastic_group(dir, source, group)?;
        ensure!(
            names.insert(parsed.name.clone()),
            "duplicate elastic group {:?}",
            parsed.name
        );
        out.push(parsed);
    }
    Ok(out)
}

fn parse_one_elastic_group(
    dir: &Path,
    source: &str,
    group: ElasticGroupToml,
) -> Result<ElasticGroupConfig> {
    let name_line = config_line(source, group.name.span().start);
    let name = group.name.get_ref().trim().to_owned();
    ensure!(
        !name.is_empty(),
        "line {name_line}: elastic group name must not be empty"
    );
    let (min_hosts, min_line) = match group.min_hosts {
        Some(spanned) => (
            *spanned.get_ref(),
            config_line(source, spanned.span().start),
        ),
        None => (0, name_line),
    };
    ensure!(
        min_hosts <= group.max_hosts,
        "line {min_line}: elastic group {name:?} min_hosts ({min_hosts}) exceeds max_hosts ({})",
        group.max_hosts
    );
    let zones = validate_elastic_zones(name_line, &name, group.zone, group.zones)?;
    let zone = zones[0].clone();
    let instance_group = group.instance_group.trim().to_owned();
    let instance_template = group
        .instance_template
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty());
    ensure!(
        instance_group.is_empty() ^ instance_template.is_none(),
        "line {name_line}: elastic group {name:?} must set exactly one of instance_group or instance_template"
    );
    ensure!(
        instance_template.is_some() || zones.len() == 1,
        "line {name_line}: elastic group {name:?} with instance_group supports only one zone"
    );
    let platform_span = group
        .platform
        .as_ref()
        .with_context(|| format!("line {name_line}: elastic group {name:?} requires platform"))?;
    let platform = platform_span.get_ref().trim().to_owned();
    let platform_line = config_line(source, platform_span.span().start);
    ensure!(
        !platform.is_empty(),
        "line {platform_line}: elastic group {name:?} platform must not be empty"
    );
    let template_line = config_line(source, group.host_template.span().start);
    let template_path = dir.join(group.host_template.get_ref());
    let template_raw = fs::read_to_string(&template_path).with_context(|| {
        format!(
            "line {template_line}: elastic group {name:?} cannot read host_template {}",
            template_path.display()
        )
    })?;
    let host_template = HostConfig::parse(&template_raw).map_err(|error| {
        anyhow::anyhow!(
            "line {template_line}: elastic group {name:?} invalid host_template: {error}"
        )
    })?;
    let provider = group.provider.get_ref().trim().to_owned();
    let provider_line = config_line(source, group.provider.span().start);
    let credentials_file = validate_elastic_credentials(
        dir,
        source,
        &name,
        &provider,
        provider_line,
        group.credentials_file,
    )?;
    let kinds = group
        .kinds
        .into_iter()
        .map(|kind| match kind {
            Kind::Container => JobKind::Container,
            Kind::Tla => JobKind::Tla,
            Kind::Quint => JobKind::Quint,
        })
        .collect();
    Ok(ElasticGroupConfig {
        name,
        provider,
        project: group.project,
        zone,
        zones,
        instance_group,
        instance_template,
        provisioning_strategy: group.provisioning_strategy,
        platform,
        host_template,
        kinds,
        min_hosts,
        max_hosts: group.max_hosts,
        scale_out_after_secs: group.scale_out_after_secs,
        idle_secs: group.idle_secs,
        max_host_hours_per_day: group.max_host_hours_per_day,
        credentials_file,
    })
}

fn validate_elastic_zones(
    name_line: usize,
    name: &str,
    zone: Option<String>,
    zones: Vec<String>,
) -> Result<Vec<String>> {
    let resolved = match (zone, zones.is_empty()) {
        (Some(z), true) => vec![z],
        (None, false) => zones,
        _ => {
            anyhow::bail!(
                "line {name_line}: elastic group {name:?} must set exactly one of zone or zones"
            );
        }
    };
    let cleaned: Vec<String> = resolved.into_iter().map(|z| z.trim().to_owned()).collect();
    ensure!(
        !cleaned.is_empty() && cleaned.iter().all(|z| !z.is_empty()),
        "line {name_line}: elastic group {name:?} zones must be non-empty"
    );
    let mut seen = BTreeSet::new();
    for z in &cleaned {
        ensure!(
            seen.insert(z.as_str()),
            "line {name_line}: elastic group {name:?} contains duplicate zone {z:?}"
        );
    }
    Ok(cleaned)
}

fn validate_elastic_credentials(
    dir: &Path,
    source: &str,
    name: &str,
    provider: &str,
    provider_line: usize,
    credentials: Option<Spanned<PathBuf>>,
) -> Result<Option<PathBuf>> {
    match credentials {
        Some(spanned) => {
            let line = config_line(source, spanned.span().start);
            let resolved = dir.join(spanned.get_ref());
            ensure!(
                resolved.is_file(),
                "line {line}: elastic group {name:?} credentials_file does not exist"
            );
            Ok(Some(resolved))
        }
        None => {
            ensure!(
                provider != "gce",
                "line {provider_line}: elastic group {name:?} with live provider \"gce\" requires credentials_file"
            );
            Ok(None)
        }
    }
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
        if coordinator.unsaved || serde_json::to_vec(&coordinator.state.pool)? != before {
            coordinator.store.save_as(&coordinator.state, "pool_open")?;
            coordinator.unsaved = false;
            coordinator.urgent_unsaved = false;
        }
        Ok(coordinator)
    }
}

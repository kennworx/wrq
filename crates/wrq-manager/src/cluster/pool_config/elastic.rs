//! Parses elastic groups and validates their host templates and credentials.
//! Resolves templates and enforces platform, zone, kind and capacity bounds.

use super::{
    config_line, ensure, fs, BTreeSet, Context, Deserialize, HostConfig, JobKind, Kind, Path,
    PathBuf, Result, Spanned,
};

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
pub(super) struct ElasticGroupToml {
    pub(super) name: Spanned<String>,
    pub(super) provider: Spanned<String>,
    pub(super) project: String,
    pub(super) zone: Option<String>,
    #[serde(default)]
    pub(super) zones: Vec<String>,
    #[serde(default)]
    pub(super) instance_group: String,
    pub(super) instance_template: Option<String>,
    #[serde(default)]
    pub(super) provisioning_strategy: ProvisioningStrategy,
    pub(super) platform: Option<Spanned<String>>,
    pub(super) host_template: Spanned<PathBuf>,
    #[serde(default = "default_elastic_kinds")]
    pub(super) kinds: Vec<Kind>,
    pub(super) min_hosts: Option<Spanned<u32>>,
    pub(super) max_hosts: u32,
    #[serde(default = "default_scale_out_after_secs")]
    pub(super) scale_out_after_secs: u64,
    #[serde(default = "default_idle_secs")]
    pub(super) idle_secs: u64,
    #[serde(default = "default_max_host_hours_per_day")]
    pub(super) max_host_hours_per_day: u32,
    pub(super) credentials_file: Option<Spanned<PathBuf>>,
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

pub(super) fn parse_elastic_groups(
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

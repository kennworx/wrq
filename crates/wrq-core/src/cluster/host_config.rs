//! The host config the ledger reads: which CPU ids are TLA-affined and which are general (every id
//! left out of both is the reserve), the host's memory and its reserve, and the TLA sizes.
//!
//! wrq gives the lists no hardware meaning (book: `operating/scheduling.md`). This example assigns
//! 16 CPU ids to TLA and 12 to general use. It reserves ids 0 to 3 by leaving them out of both lists:
//!
//! ```toml
//! [cpus]
//! tla = [16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31]
//! general = [4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]
//!
//! [memory]
//! total = "125GiB"
//! reserve = "5GiB"
//!
//! # Optional; each size has these defaults, and a field left out keeps its default.
//! [sizes.small]
//! cpus = 4
//! memory = "20GiB"
//! time_cap = "5m"
//! may_borrow = true
//! disk_cap = "20GiB"  # optional, no default: left out, a job of this size has no disk cap
//! ```
//!
//! A host that stops answering is judged by three optional times, shown here with their defaults:
//!
//! ```toml
//! [contact]
//! silent_after = "30s"  # without an answer: the host is marked silent
//! down_after = "2m"     # silent for this long: the host is marked down
//! lost_grace = "10m"    # a running job on a silent host is kept this long, then ends `host lost`
//! ```
//!
//! The run history of TLA checks keeps the last `keep_runs` runs of each configuration and at most
//! `max_disk` of stored entries and level series, shown here with their defaults:
//!
//! ```toml
//! [history]
//! keep_runs = 50
//! max_disk = "1GiB"
//! ```
//!
//! A host stops admitting new jobs while a filesystem of its runner has less free space than the
//! larger of `min_free` and `min_free_percent` of its size, shown here with the defaults:
//!
//! ```toml
//! [disk]
//! min_free = "50GiB"
//! min_free_percent = 10
//! ```
//!
//! A container job may be capped to a host-wide memory limit, off by default (a job whose declared
//! memory, summed over its services, is above it runs with the cap as its demand and its limits):
//!
//! ```toml
//! [container]
//! memory_cap = "8GiB"
//! ```
//!
//! The [tests pool](crate::TestsPool) is always on. It shares `[cpus] general` among container
//! jobs with hard CPU quotas. Host config no longer accepts `[pools.tests]`.
//!
//! The admission switches are off by default.
//! CPU and memory counted-use admission currently apply to the single-host path. CPU profile
//! admission also applies to host-pool placement. The memory switch counts a 10% margin on the
//! largest memory peak and shares the history settings below:
//!
//! ```toml
//! lend_tla_as_pool = false
//! lend_ci_as_pool = false          # requires lend_tla_as_pool
//! freeze_on_overload = false
//!
//! [overload_freeze]
//! window = "30s"
//! live_percent = 95
//! freeze_percent = 150
//! unfreeze_percent = 120
//! [admit_by_history]
//! cpu = false
//! cpu_profile = false # requires cpu = true
//! cpu_profile_horizon = "10m"
//! memory = false
//! cpu_percentile = "p90" # also "median" or "peak"
//! cpu_history_attempts = 10
//! cpu_min_attempts = 3
//! cpu_live_window = "30s"
//! ```
//!
//! The counts and horizon are positive, and `cpu_min_attempts` cannot exceed
//! `cpu_history_attempts`. Profile admission checks each ten-second step through the horizon;
//! missing profiles or buckets count at declared CPUs.
//!
//! A config is read whole; a reload replaces the ledger's copy and applies to the jobs admitted
//! afterwards.

mod admission;
mod errors;
mod forges;
mod parsing;
mod snapshot;

use admission::{read_admission, read_operator_admit_by_load, read_saved_admit_by_load};
pub use admission::{
    AdmitByHistory, AdmitByLoad, CpuPercentile, CriticalPolicy, MemoryAging, OverloadThresholds,
};
pub use errors::ConfigError;
use forges::{
    default_ci_cap_secs, default_ci_cpu, default_ci_cpus, default_ci_freeze_cap_secs,
    default_ci_memory, default_ci_memory_gib, default_grace_secs, parse_forge,
    read_forges_snapshot,
};
pub use forges::{ForgeConfig, ForgejoConfig, ForgejoScope};
use serde::{Deserialize, Serialize};
pub use snapshot::stored_host_config;
pub(crate) use snapshot::{read_ledger_config, write_ledger_config};
use std::time::Duration;

use crate::disk_guard::DiskPolicy;
use crate::history_policy::HistoryPolicy;
use crate::host_contact::ContactPolicy;
use crate::job::{Side, Size};
use crate::tests_pool::TestsPool;
use crate::units::{parse_duration_secs, parse_memory_mib, UnitError};

/// A CPU id, as the host numbers it.
pub type CpuId = u32;

/// A host's default or per-job core kind policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CpuPolicy {
    /// Preserve the default logical CPU choice when mixing is enabled.
    #[default]
    Any,
    /// Prefer performance cores.
    PreferPerformance,
    /// Prefer efficiency cores.
    PreferEfficiency,
    /// Require performance cores.
    RequirePerformance,
    /// Require efficiency cores.
    RequireEfficiency,
}

impl CpuPolicy {
    /// Convert the host setting to the pure choice policy.
    pub fn kind_policy(self) -> crate::KindPolicy {
        match self {
            Self::Any => crate::KindPolicy::Any,
            Self::PreferPerformance => crate::KindPolicy::Prefer(crate::CpuKind::Performance),
            Self::PreferEfficiency => crate::KindPolicy::Prefer(crate::CpuKind::Efficiency),
            Self::RequirePerformance => crate::KindPolicy::Require(crate::CpuKind::Performance),
            Self::RequireEfficiency => crate::KindPolicy::Require(crate::CpuKind::Efficiency),
        }
    }
}

fn default_cpu_mix() -> bool {
    true
}

fn parse_cpu_policy(key: &str, value: &str) -> Result<CpuPolicy, ConfigError> {
    match value {
        "any" => Ok(CpuPolicy::Any),
        "prefer-performance" => Ok(CpuPolicy::PreferPerformance),
        "prefer-efficiency" => Ok(CpuPolicy::PreferEfficiency),
        "require-performance" => Ok(CpuPolicy::RequirePerformance),
        "require-efficiency" => Ok(CpuPolicy::RequireEfficiency),
        _ => Err(ConfigError::BadCpuPolicy {
            key: key.into(),
            value: value.into(),
        }),
    }
}

/// What a size gives a TLA job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeSpec {
    /// The CPUs the job is pinned to.
    pub cpus: u32,
    /// The job's hard memory limit, in MiB.
    pub memory_mib: u64,
    /// The job's time cap, in seconds of running time.
    #[serde(rename = "time_cap", with = "crate::duration_text::seconds")]
    pub time_cap_secs: u64,
    /// Whether a job of this size may borrow idle general CPUs.
    pub may_borrow: bool,
    /// The most disk, in MiB, that a model check's scratch, recovery and emitted data may take
    /// together; the supervisor stops the engine there. `None`: no cap.
    #[serde(default)]
    pub disk_cap_mib: Option<u64>,
}

/// A host's config. [`HostConfig::parse`] validates operator input (every CPU id listed once,
/// a reserve below the host's memory); serde restores trusted coordinator snapshots.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "host switches are independent"
)]
pub struct HostConfig {
    /// Whether this host permits explicitly declared privileged Compose services; off by default.
    #[serde(default)]
    pub allow_privileged: bool,
    /// Maximum running attempts checked simultaneously by startup recovery.
    #[serde(default = "default_recovery_parallelism")]
    pub recovery_parallelism: std::num::NonZeroUsize,
    tla_cpus: Vec<CpuId>,
    general_cpus: Vec<CpuId>,
    /// Explicit topology, overriding discovered facts when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topology: Option<Vec<crate::CpuTopologyEntry>>,
    /// Default CPU kind policy for container jobs.
    #[serde(default)]
    pub cpu_policy: CpuPolicy,
    /// Whether container jobs may mix core kinds.
    #[serde(default = "default_cpu_mix")]
    pub cpu_mix: bool,
    /// Per-job-name CPU kind policy overrides.
    #[serde(default)]
    pub cpu_jobs: std::collections::BTreeMap<String, CpuPolicy>,
    total_memory_mib: u64,
    reserve_memory_mib: u64,
    sizes: Sizes,
    /// TLA submission policy and the host's engine identities.
    #[serde(default)]
    pub tla: crate::TlaPolicy,
    /// How long a runner may stay silent, and how long a lost-contact job is kept.
    #[serde(default)]
    pub contact: ContactPolicy,
    /// How much TLA run history the coordinator keeps.
    #[serde(default)]
    pub history: HistoryPolicy,
    /// The free disk space under which no new job is admitted.
    #[serde(default)]
    pub disk: DiskPolicy,
    /// Retention of the coordinator's metric store.
    #[serde(default)]
    pub metrics: MetricRetention,
    /// Minimum ages of disposable attempt directories and job archives.
    #[serde(default)]
    pub retention: RetentionPolicy,
    /// Disposable volume storage on this host.
    #[serde(default)]
    pub storage: StoragePolicy,
    /// Host tmpfs used by the engine log driver.
    #[serde(default)]
    pub logs: LogPolicy,
    /// Shared tools volume policy.
    #[serde(default)]
    pub tools: ToolsPolicy,
    /// Number of runner versions whose images are retained.
    #[serde(default = "default_keep_versions")]
    pub image_keep_versions: usize,
    /// Newest versions kept per declared base image.
    #[serde(default = "default_keep_base_versions")]
    pub image_keep_base_versions: usize,
    /// Seconds between automatic image sweeps.
    #[serde(
        default = "default_image_sweep_interval",
        rename = "image_sweep_interval",
        with = "crate::duration_text::seconds"
    )]
    pub image_sweep_interval_secs: u64,
    /// Warn when the host has more images than this.
    #[serde(default = "default_image_count_warn")]
    pub image_count_warn: u64,
    /// Maximum number of IDs in an image inventory inspection.
    #[serde(default = "default_image_inspect_batch")]
    pub image_inspect_batch: std::num::NonZeroUsize,
    /// Minimum age in seconds for sweeping a tagged job image.
    #[serde(
        default = "default_image_job_min_age",
        rename = "image_job_min_age",
        with = "crate::duration_text::seconds"
    )]
    pub image_job_min_age_secs: u64,
    /// Seconds before a runner-scoped prepared image is eligible for sweeping.
    #[serde(
        default = "default_image_prepared_min_age",
        rename = "image_prepared_min_age",
        with = "crate::duration_text::seconds"
    )]
    pub image_prepared_min_age_secs: u64,
    /// Delay after job cleanup before trying to remove its prepared images.
    #[serde(
        default = "default_image_teardown_grace",
        rename = "image_teardown_grace",
        with = "crate::duration_text::seconds"
    )]
    pub image_teardown_grace_secs: u64,
    /// CPU quota and memory limit for image builds, separate from job admission.
    #[serde(default)]
    pub build: BuildQuota,
    /// CI configurations keyed by their local forge names, independently of kind.
    #[serde(default, alias = "forgejo", deserialize_with = "read_forges_snapshot")]
    pub forges: std::collections::BTreeMap<String, ForgeConfig>,
    /// Manager-only file holding the Manager credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager_credential_file: Option<std::path::PathBuf>,
    /// Repository and schedule for runner update checks.
    #[serde(default)]
    pub update: Option<UpdateConfig>,
    /// The most memory a container job holds, in MiB; `None` leaves a job at what it declares.
    #[serde(default)]
    container_memory_cap_mib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclusive_container_memory_cap_mib: Option<u64>,
    /// Whether container jobs may borrow idle TLA CPUs.
    #[serde(default)]
    pub may_borrow_tla: bool,
    /// Maximum number of TLA CPUs held by container jobs.
    #[serde(default)]
    pub borrow_tla_max_cpus: u32,
    /// The pool container jobs share: the general CPUs.
    #[serde(default)]
    tests_pool: Option<TestsPool>,
    /// Admission by measured demand; local running pool jobs supply CPU observations.
    #[serde(default)]
    pub admit_by_history: AdmitByHistory,
    /// Admission by the tests pool's load and expected CPU use.
    #[serde(default, deserialize_with = "read_saved_admit_by_load")]
    pub admit_by_load: AdmitByLoad,
    /// A host opts in to memory aging by including an `[admission]` table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<MemoryAging>,
    /// Share idle TLA CPUs in a reclaimable lent pool.
    #[serde(default)]
    pub lend_tla_as_pool: bool,
    /// Allow CI jobs to join the lent pool; requires `lend_tla_as_pool`.
    #[serde(default)]
    pub lend_ci_as_pool: bool,
    /// Enable automatic freeze and unfreeze on tests-pool overload.
    #[serde(default)]
    pub freeze_on_overload: bool,
    /// The thresholds used by overload freeze.
    #[serde(default)]
    pub overload_freeze: OverloadThresholds,
    /// Arrival allowlist for critical jobs (projects, owners, repositories).
    #[serde(default, skip_serializing)]
    pub critical: CriticalPolicy,
    /// Flexible sans-IO placement policy (owner priority boosts, CPU caps, host affinity, aging).
    #[serde(default, skip_serializing)]
    pub placement: crate::PlacementPolicy,
    /// Optional OIDC authentication configuration for the coordinator HTTP API and MCP endpoint.
    #[serde(default, skip_serializing)]
    pub auth: Option<crate::AuthConfig>,
}

/// How long the metric store keeps samples and rollups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetricRetention {
    /// Maximum age of raw samples.
    #[serde(with = "crate::policy::duration_text")]
    pub raw_retention: Duration,
    /// Maximum age of minute rollups.
    #[serde(with = "crate::policy::duration_text")]
    pub rollup_retention: Duration,
}

impl Default for MetricRetention {
    fn default() -> Self {
        Self {
            raw_retention: Duration::from_hours(14 * 24),
            rollup_retention: Duration::from_hours(365 * 24),
        }
    }
}

/// Minimum ages for pruning state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RetentionPolicy {
    /// Age of an ended job's attempt directory.
    #[serde(with = "crate::policy::duration_text")]
    pub attempts: Duration,
    /// Age of an unreferenced job archive.
    #[serde(with = "crate::policy::duration_text")]
    pub archives: Duration,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        let age = Duration::from_hours(3 * 24);
        Self {
            attempts: age,
            archives: age,
        }
    }
}

/// Host directory for disposable volume storage and shared volume policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoragePolicy {
    /// Absolute host path, or none to use the container daemon's storage.
    #[serde(default)]
    pub scratch_dir: Option<std::path::PathBuf>,
    /// Persistent volume keys explicitly shared across projects; all others are namespaced per project.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_volumes: Vec<String>,
}

/// Per-service engine log limit, in MiB, also the admission charge for one service.
pub const ENGINE_LOG_CAP_MIB: u64 = 64;

/// Host directory where the engine keeps disposable job logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogPolicy {
    /// Absolute path on host tmpfs.
    pub dir: std::path::PathBuf,
}

impl Default for LogPolicy {
    fn default() -> Self {
        Self {
            dir: "/dev/shm/wrq".into(),
        }
    }
}

/// Maximum size of the shared tools volume before a cold install, in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolsPolicy {
    /// The cap in bytes.
    pub max_size_bytes: u64,
}

impl Default for ToolsPolicy {
    fn default() -> Self {
        Self {
            max_size_bytes: crate::tools_volume::DEFAULT_MAX_BYTES,
        }
    }
}

#[path = "github_config.rs"]
mod github_config;
pub use github_config::{GithubAuth, GithubConfig, GithubScope};

#[path = "gitlab_config.rs"]
mod gitlab_config;
pub use gitlab_config::{GitlabConfig, GitlabScope};

#[path = "gitea_config.rs"]
mod gitea_config;
pub use gitea_config::GiteaConfig;

/// The three sizes' specs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Sizes {
    small: SizeSpec,
    medium: SizeSpec,
    big: SizeSpec,
}

fn default_deploy_max_load() -> f64 {
    20.0
}

fn default_recovery_parallelism() -> std::num::NonZeroUsize {
    std::num::NonZeroUsize::new(8).expect("positive default")
}

/// The resource limits of one image build, without CPU pinning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildQuota {
    /// Whole CPUs of CFS quota.
    pub cpus: u32,
    /// Memory limit in MiB.
    pub memory_mib: u64,
}

impl Default for BuildQuota {
    fn default() -> Self {
        Self {
            cpus: 4,
            memory_mib: 8192,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawBuild {
    cpus: Option<u32>,
    memory: Option<String>,
}

impl RawBuild {
    fn quota(&self) -> Result<BuildQuota, ConfigError> {
        let mut quota = BuildQuota::default();
        quota.cpus = self.cpus.unwrap_or(quota.cpus);
        if let Some(memory) = &self.memory {
            quota.memory_mib = unit("build.memory", parse_memory_mib(memory))?;
        }
        if quota.cpus == 0
            || quota.memory_mib == 0
            || quota.memory_mib > (i64::MAX.unsigned_abs() >> 20)
        {
            return Err(ConfigError::InvalidBuildQuota);
        }
        Ok(quota)
    }
}

/// Default image count above which the host reports a warning.
pub const fn default_image_count_warn() -> u64 {
    300
}

/// Default maximum number of IDs per image inventory inspection.
pub const fn default_image_inspect_batch() -> std::num::NonZeroUsize {
    std::num::NonZeroUsize::new(100).expect("nonzero batch size")
}

const fn default_image_sweep_interval() -> u64 {
    10 * 60
}

const fn default_image_job_min_age() -> u64 {
    60 * 60
}

const fn default_image_prepared_min_age() -> u64 {
    3 * 60 * 60
}

const fn default_image_teardown_grace() -> u64 {
    10
}

fn image_duration(
    raw: Option<&str>,
    field: &'static str,
    default: u64,
) -> Result<u64, ConfigError> {
    let Some(text) = raw else { return Ok(default) };
    let seconds = unit(field, parse_duration_secs(text))?;
    if seconds == 0 {
        return Err(ConfigError::ZeroImageDuration(field));
    }
    Ok(seconds)
}

const fn default_keep_versions() -> usize {
    2
}

const fn default_keep_base_versions() -> usize {
    3
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawImages {
    #[serde(default = "default_keep_versions")]
    keep_versions: usize,
    #[serde(default = "default_keep_base_versions")]
    keep_base_versions: usize,
}

impl RawImages {
    fn validated(self) -> Result<(usize, usize), ConfigError> {
        if self.keep_base_versions == 0 {
            return Err(ConfigError::ZeroBaseImageVersions);
        }
        if self.keep_versions == 0 {
            return Err(ConfigError::ZeroImageVersions);
        }
        Ok((self.keep_versions, self.keep_base_versions))
    }
}

impl Default for RawImages {
    fn default() -> Self {
        Self {
            keep_versions: default_keep_versions(),
            keep_base_versions: default_keep_base_versions(),
        }
    }
}

/// Where the coordinator checks for and fetches runner updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateSource {
    /// Forgejo repository branch head, status gate, and local container build.
    #[default]
    Forgejo,
    /// GitHub Releases (`releases/latest`) with prebuilt verified server bundles.
    GithubRelease,
}

/// Where the coordinator checks for a runner update.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateConfig {
    /// Update source (`forgejo` default, or `github-release` for prebuilt GitHub Release binaries).
    #[serde(default)]
    pub source: UpdateSource,
    /// Credential-free repository URL (Forgejo or GitHub).
    pub repository: String,
    /// Branch whose head is checked (Forgejo source only).
    #[serde(default)]
    pub branch: String,
    /// Path to the read-only repository API token (required for Forgejo; optional for public GitHub).
    #[serde(default)]
    pub token_file: std::path::PathBuf,
    /// Runner-local file containing the dedicated read-only Git `username:token`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_token_file: Option<std::path::PathBuf>,
    /// Exact status context that attests a passed gate.
    #[serde(default = "default_gate_context")]
    pub gate_context: String,
    /// Seconds between scheduled checks.
    #[serde(default = "default_update_interval")]
    pub interval_secs: std::num::NonZeroU64,
    /// Automatically build and apply gate-green runner versions.
    #[serde(default)]
    pub autoupdate: bool,
    /// Consecutive failed automatic updates allowed before stopping (default 3).
    #[serde(default = "default_autoupdate_max_failures")]
    pub autoupdate_max_failures: std::num::NonZeroU32,
    /// Deadline for the runner update health check, in seconds (default 120).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_secs: Option<std::num::NonZeroU64>,
}

#[expect(clippy::unwrap_used, reason = "the literal default is nonzero")]
const fn default_autoupdate_max_failures() -> std::num::NonZeroU32 {
    std::num::NonZeroU32::new(3).unwrap()
}

fn default_gate_context() -> String {
    "gate/main".into()
}

#[expect(clippy::unwrap_used, reason = "the literal default is nonzero")]
const fn default_update_interval() -> std::num::NonZeroU64 {
    std::num::NonZeroU64::new(600).unwrap()
}

/// Validate an optional `[update]` section from a host or pool configuration.
pub fn validate_update(update: Option<&UpdateConfig>) -> Result<(), ConfigError> {
    if let Some(config) = update {
        if config.source == UpdateSource::Forgejo {
            if config.branch.trim().is_empty() {
                return Err(ConfigError::InvalidUpdate(
                    "`branch` is required when `source = \"forgejo\"`",
                ));
            }
            if config.token_file.as_os_str().is_empty() {
                return Err(ConfigError::InvalidUpdate(
                    "`token_file` is required when `source = \"forgejo\"`",
                ));
            }
        }
    }
    Ok(())
}

impl HostConfig {
    /// Mutably borrow the settings for this name only if it identifies a Forgejo forge.
    pub fn forgejo_mut(&mut self, name: &str) -> Option<&mut ForgejoConfig> {
        match self.forges.get_mut(name)? {
            ForgeConfig::Forgejo(config) => Some(config),
            ForgeConfig::Github(_) | ForgeConfig::Gitlab(_) | ForgeConfig::Gitea(_) => None,
        }
    }

    /// Named Forgejo settings in forge name order.
    pub fn forgejo_forges(&self) -> impl Iterator<Item = (&str, &ForgejoConfig)> {
        self.forges
            .iter()
            .filter_map(|(name, forge)| Some((name.as_str(), forge.as_forgejo()?)))
    }

    /// Named GitHub settings in forge name order.
    pub fn github_forges(&self) -> impl Iterator<Item = (&str, &GithubConfig)> {
        self.forges
            .iter()
            .filter_map(|(name, forge)| Some((name.as_str(), forge.as_github()?)))
    }

    /// Named GitLab settings in forge name order.
    pub fn gitlab_forges(&self) -> impl Iterator<Item = (&str, &GitlabConfig)> {
        self.forges
            .iter()
            .filter_map(|(name, forge)| Some((name.as_str(), forge.as_gitlab()?)))
    }

    /// Named Gitea settings in forge name order.
    pub fn gitea_forges(&self) -> impl Iterator<Item = (&str, &GiteaConfig)> {
        self.forges
            .iter()
            .filter_map(|(name, forge)| Some((name.as_str(), forge.as_gitea()?)))
    }

    /// Forgejo settings when exactly one table of that kind is configured.
    pub fn only_forgejo(&self) -> Option<&ForgejoConfig> {
        let mut forges = self.forgejo_forges();
        let (_, forge) = forges.next()?;
        forges.next().is_none().then_some(forge)
    }

    /// Choose the operator override over the topology discovered on the host.
    pub fn cpu_topology(
        &self,
        discovered: Option<crate::CpuTopology>,
    ) -> Option<crate::CpuTopology> {
        self.topology.as_ref().map_or(discovered, |cpus| {
            Some(crate::CpuTopology {
                cpus: cpus.clone(),
                source: crate::CpuTopologySource::HostConfig,
            })
        })
    }

    /// The host's memory, in MiB.
    pub fn total_memory_mib(&self) -> u64 {
        self.total_memory_mib
    }

    /// The memory held back for wrq, the container daemon, the Forgejo runner and the kernel, in MiB.
    pub fn reserve_memory_mib(&self) -> u64 {
        self.reserve_memory_mib
    }

    /// The memory jobs may use: the host's, minus the reserve.
    pub fn usable_memory_mib(&self) -> u64 {
        self.total_memory_mib - self.reserve_memory_mib
    }

    /// Cumulative load-freeze seconds allowed per CI attempt on this host.
    pub fn ci_freeze_cap_secs(&self) -> u32 {
        self.ci_freeze_cap_secs_for(None)
    }

    /// The CI freeze cap for this forge name, or the single configured forge for an older job.
    pub fn ci_freeze_cap_secs_for(&self, name: Option<&str>) -> u32 {
        let cap = match name {
            Some(name) => self.forges.get(name).map(ForgeConfig::freeze_cap_secs),
            None => {
                let mut forgejo = self.forgejo_forges();
                match (forgejo.next(), forgejo.next()) {
                    (Some((_, only)), None) => Some(only.freeze_cap_secs),
                    (None, None) if self.forges.len() == 1 => self
                        .forges
                        .values()
                        .next()
                        .map(ForgeConfig::freeze_cap_secs),
                    _ => None,
                }
            }
        };
        cap.unwrap_or_else(default_ci_freeze_cap_secs).get()
    }

    /// The cap on declared memory, excluding tmpfs, for a container job sharing a CPU pool.
    pub fn container_memory_cap_mib(&self) -> Option<u64> {
        self.container_memory_cap_mib
    }

    /// The cap for a container job on exclusive CPUs, defaulting to the container cap.
    pub fn exclusive_container_memory_cap_mib(&self) -> Option<u64> {
        self.exclusive_container_memory_cap_mib
            .or(self.container_memory_cap_mib)
    }

    /// The pool container jobs share, when the host has one.
    pub fn tests_pool(&self) -> Option<&TestsPool> {
        self.tests_pool.as_ref()
    }

    /// The CPUs that are home to `side`.
    pub fn home(&self, side: Side) -> &[CpuId] {
        match side {
            Side::Tla => &self.tla_cpus,
            Side::General => &self.general_cpus,
        }
    }

    /// What `size` gives a TLA job.
    pub fn size(&self, size: Size) -> &SizeSpec {
        match size {
            Size::Small => &self.sizes.small,
            Size::Medium => &self.sizes.medium,
            Size::Big => &self.sizes.big,
        }
    }

    /// The size an undeclared TLA job starts at: the smallest whose time cap is at least the
    /// last complete run's running time times `tla.history_factor`; small without a run, big
    /// when no cap holds it.
    pub fn start_size(&self, last_running_ms: Option<u64>) -> Size {
        // The size rule historically saturated both the scaled run and the cap in milliseconds.
        const MAX_LEGACY_SPAN: Duration = Duration::from_millis(u64::MAX);
        let Some(running_ms) = last_running_ms else {
            return Size::Small;
        };
        let required = Duration::from_millis(running_ms)
            .saturating_mul(self.tla.history_factor)
            .min(MAX_LEGACY_SPAN);
        Size::ALL
            .into_iter()
            .find(|size| {
                Duration::from_secs(self.size(*size).time_cap_secs).min(MAX_LEGACY_SPAN) >= required
            })
            .unwrap_or(Size::Big)
    }
}

/// Name the key a unit error came from.
fn unit<T>(field: &str, result: Result<T, UnitError>) -> Result<T, ConfigError> {
    result.map_err(|source| ConfigError::Unit {
        field: field.to_owned(),
        source,
    })
}

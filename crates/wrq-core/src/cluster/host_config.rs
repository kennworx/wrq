//! The host config the ledger reads: which CPU ids are TLA-affined and which are general (every id
//! left out of both is the reserve), the host's memory and its reserve, and the TLA sizes.
//!
//! wrq gives the lists no hardware meaning (`DESIGN.md`, section 4). For pve, the layout tlcq's
//! measurements favour (the 16 efficiency cores TLA-affined, 12 performance threads general, ids
//! 0 to 3 reserved by the owner and left out of both lists) reads:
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
//! window_secs = 30
//! live_percent = 95
//! freeze_percent = 150
//! unfreeze_percent = 120
//! [admit_by_history]
//! cpu = false
//! cpu_profile = false # requires cpu = true
//! cpu_profile_horizon_secs = 600
//! memory = false
//! cpu_percentile = "p90" # also "median" or "peak"
//! cpu_history_attempts = 10
//! cpu_min_attempts = 3
//! cpu_live_window_secs = 30
//! ```
//!
//! The counts and horizon are positive, and `cpu_min_attempts` cannot exceed
//! `cpu_history_attempts`. Profile admission checks each ten-second step through the horizon;
//! missing profiles or buckets count at declared CPUs.
//!
//! A config is read whole; a reload replaces the ledger's copy and applies to the jobs admitted
//! afterwards.

use serde::{Deserialize, Serialize};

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
    #[serde(default = "default_image_sweep_interval")]
    pub image_sweep_interval_secs: u64,
    /// Warn when the host has more images than this.
    #[serde(default = "default_image_count_warn")]
    pub image_count_warn: u64,
    /// Maximum number of IDs in an image inventory inspection.
    #[serde(default = "default_image_inspect_batch")]
    pub image_inspect_batch: std::num::NonZeroUsize,
    /// Minimum age in seconds for sweeping a tagged job image.
    #[serde(default = "default_image_job_min_age")]
    pub image_job_min_age_secs: u64,
    /// Seconds before a runner-scoped prepared image is eligible for sweeping.
    #[serde(default = "default_image_prepared_min_age")]
    pub image_prepared_min_age_secs: u64,
    /// Delay after job cleanup before trying to remove its prepared images.
    #[serde(default = "default_image_teardown_grace")]
    pub image_teardown_grace_secs: u64,
    /// CPU quota and memory limit for image builds, separate from job admission.
    #[serde(default)]
    pub build: BuildQuota,
    /// CI configurations keyed by their local forge names, independently of kind.
    #[serde(default, alias = "forgejo", deserialize_with = "read_forges_snapshot")]
    pub forges: std::collections::BTreeMap<String, ForgeConfig>,
    /// Coordinator-only file holding the Manager credential.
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

/// Arrival policy governing which projects, owners, or repositories may submit critical jobs.
/// When all three lists are empty, critical submissions are denied by default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CriticalPolicy {
    /// Allowed project names; when non-empty, the job's project must match.
    #[serde(default)]
    pub projects: std::collections::BTreeSet<String>,
    /// Allowed owner labels; when non-empty, the job's owner must match.
    #[serde(default)]
    pub owners: std::collections::BTreeSet<String>,
    /// Allowed repository/site identities; when non-empty, the job's repository must match.
    #[serde(default)]
    pub repositories: std::collections::BTreeSet<String>,
}

impl CriticalPolicy {
    /// Whether a submission from `(project, owner, repository)` may be marked critical.
    #[must_use]
    pub fn allows(&self, project: &str, owner: Option<&str>, repository: Option<&str>) -> bool {
        if self.projects.is_empty() && self.owners.is_empty() && self.repositories.is_empty() {
            return false;
        }
        let project_ok = self.projects.is_empty() || self.projects.contains(project);
        let owner_ok =
            self.owners.is_empty() || owner.is_some_and(|label| self.owners.contains(label));
        let repo_ok = self.repositories.is_empty()
            || repository.is_some_and(|repo| self.repositories.contains(repo));
        project_ok && owner_ok && repo_ok
    }
}

/// Settings for load-aware tests pool admission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdmitByLoad {
    /// Apply the brake on a single host; off by default.
    pub enabled: bool,
    /// Engage at or above this percentage of tests pool load over 10 seconds.
    pub hold_pressure_pct: u32,
    /// Release at or below this percentage, once the 60-second average is below hold.
    pub resume_pressure_pct: u32,
    /// Both pool load windows must be below this percentage to overbook.
    pub admit_below_load_pct: u32,
    /// Pool CPU target used to compute actual room for a newcomer's declared CPUs.
    pub target_load_pct: u32,
    /// Use history only from attempts contended for less than this fraction of their time.
    pub contention_max_share: f64,
    /// Seconds to wait between overbooked admissions.
    pub settle_secs: u32,
    /// Maximum time a tests-pool job counts as ramping after start.
    pub ramp_max_secs: u32,
    /// Seconds from a shared CPU grant to runner confirmation; zero disables the deadline.
    #[serde(skip_serializing)]
    pub start_confirm_secs: u32,
    /// Seconds a ready queue head must wait before reserving shared CPU room; zero disables it.
    // Operator input; the ledger writes it separately. The config response stays unchanged.
    #[serde(skip_serializing)]
    pub reserve_after_secs: u32,
    /// Seconds after a pool job starts during which it counts at declared CPUs instead of actual CPU use; zero disables it.
    // Operator input; the ledger writes it separately. The config response stays unchanged.
    #[serde(skip_serializing)]
    pub warmup_secs: u32,
}

// Old ledgers include the retired key even if it was never configured.
fn read_saved_admit_by_load<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<AdmitByLoad, D::Error> {
    let mut fields = toml::Table::deserialize(deserializer)?;
    fields.remove("overbook_cap");
    fields.try_into().map_err(serde::de::Error::custom)
}

// Only operator input warrants a deprecation notice, not restored snapshots.
fn read_operator_admit_by_load<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<AdmitByLoad, D::Error> {
    let mut fields = toml::Table::deserialize(deserializer)?;
    let deprecated = fields.remove("overbook_cap").is_some();
    let policy = fields.try_into().map_err(serde::de::Error::custom)?;
    if deprecated {
        eprintln!("wrq: host config admit_by_load.overbook_cap: deprecated, ignored");
    }
    Ok(policy)
}

// Schema 4's HostConfig ignores unknown top-level fields, but its nested
// AdmitByLoad is strict. Move only the new keys and preserve every other
// JSON value, including integers outside TOML's signed 64-bit range.
pub(crate) fn write_ledger_config<S: serde::Serializer>(
    config: &HostConfig,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut fields = serde_json::to_value(config).map_err(serde::ser::Error::custom)?;
    // Older ledger readers require a marker in the saved config as well.
    if let Some(pool) = fields["tests_pool"].as_object_mut() {
        pool.insert("mode".into(), "limit".into());
    }
    // The previous named-forge reader ignores extra config fields but expects every
    // value in `forges` to be Forgejo settings.
    let object = fields.as_object_mut().expect("HostConfig is an object");
    if let Some(serde_json::Value::Object(forges)) = object.get_mut("forges") {
        let github = config
            .forges
            .iter()
            .filter(|(_, forge)| matches!(forge, ForgeConfig::Github(_)))
            .filter_map(|(name, _)| forges.remove_entry(name))
            .collect::<serde_json::Map<_, _>>();
        let gitlab = config
            .forges
            .iter()
            .filter(|(_, forge)| matches!(forge, ForgeConfig::Gitlab(_)))
            .filter_map(|(name, _)| forges.remove_entry(name))
            .collect::<serde_json::Map<_, _>>();
        let gitea = config
            .forges
            .iter()
            .filter(|(_, forge)| matches!(forge, ForgeConfig::Gitea(_)))
            .filter_map(|(name, _)| forges.remove_entry(name))
            .collect::<serde_json::Map<_, _>>();
        if !github.is_empty() {
            object.insert(
                "saved_github_forges".into(),
                serde_json::Value::Object(github),
            );
        }
        if !gitlab.is_empty() {
            object.insert(
                "saved_gitlab_forges".into(),
                serde_json::Value::Object(gitlab),
            );
        }
        if !gitea.is_empty() {
            object.insert(
                "saved_gitea_forges".into(),
                serde_json::Value::Object(gitea),
            );
        }
    }
    if config.admit_by_load.start_confirm_secs != 0 {
        object.insert(
            "saved_start_confirm_secs".into(),
            config.admit_by_load.start_confirm_secs.into(),
        );
    }
    if let Some(serde_json::Value::Object(load)) = fields.get_mut("admit_by_load") {
        let ramp = load.remove("ramp_max_secs");
        let extra = [
            "admit_below_load_pct",
            "target_load_pct",
            "contention_max_share",
        ]
        .into_iter()
        .filter_map(|key| load.remove(key).map(|value| (key.to_owned(), value)))
        .collect();
        fields["saved_load_policy"] = serde_json::Value::Object(extra);
        // The immediate predecessor merges saved_load_policy into its strict type.
        if let Some(ramp) = ramp {
            fields["saved_ramp_max_secs"] = ramp;
        }
    }
    // The fallback's nested policy is strict; it ignores new top-level keys.
    fields["saved_reserve_after_secs"] = config.admit_by_load.reserve_after_secs.into();
    fields["saved_warmup_secs"] = config.admit_by_load.warmup_secs.into();
    fields.serialize(serializer)
}

pub(crate) fn read_ledger_config<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<HostConfig, D::Error> {
    let mut fields = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
    if let (Some(serde_json::Value::Object(github)), Some(serde_json::Value::Object(forges))) = (
        fields.remove("saved_github_forges"),
        fields.get_mut("forges"),
    ) {
        forges.extend(github);
    }
    if let (Some(serde_json::Value::Object(gitlab)), Some(serde_json::Value::Object(forges))) = (
        fields.remove("saved_gitlab_forges"),
        fields.get_mut("forges"),
    ) {
        forges.extend(gitlab);
    }
    if let (Some(serde_json::Value::Object(gitea)), Some(serde_json::Value::Object(forges))) = (
        fields.remove("saved_gitea_forges"),
        fields.get_mut("forges"),
    ) {
        forges.extend(gitea);
    }
    if let (Some(serde_json::Value::Object(extra)), Some(serde_json::Value::Object(load))) = (
        fields.remove("saved_load_policy"),
        fields.get_mut("admit_by_load"),
    ) {
        load.extend(extra);
    }
    if let (Some(ramp), Some(serde_json::Value::Object(load))) = (
        fields.remove("saved_ramp_max_secs"),
        fields.get_mut("admit_by_load"),
    ) {
        load.insert("ramp_max_secs".into(), ramp);
    }
    if let (Some(reserve), Some(serde_json::Value::Object(load))) = (
        fields.remove("saved_reserve_after_secs"),
        fields.get_mut("admit_by_load"),
    ) {
        load.insert("reserve_after_secs".into(), reserve);
    }
    if let (Some(warmup), Some(serde_json::Value::Object(load))) = (
        fields.remove("saved_warmup_secs"),
        fields.get_mut("admit_by_load"),
    ) {
        load.insert("warmup_secs".into(), warmup);
    }
    // An omitted saved value encoded zero before the operator default changed.
    let confirm = fields
        .remove("saved_start_confirm_secs")
        .unwrap_or(0.into());
    if let serde_json::Value::Object(load) = fields
        .entry("admit_by_load")
        .or_insert_with(|| serde_json::json!({}))
    {
        load.insert("start_confirm_secs".into(), confirm);
    }
    fields.insert(
        "tests_pool".into(),
        serde_json::json!({"cpus": fields.get("general_cpus").cloned().unwrap_or_default()}),
    );
    serde_json::from_value(serde_json::Value::Object(fields)).map_err(serde::de::Error::custom)
}

const POOL_BRAKE_DEFAULTS: (u32, u32) = (90, 75);

impl Default for AdmitByLoad {
    fn default() -> Self {
        Self {
            enabled: false,
            hold_pressure_pct: POOL_BRAKE_DEFAULTS.0,
            resume_pressure_pct: POOL_BRAKE_DEFAULTS.1,
            admit_below_load_pct: 70,
            target_load_pct: 85,
            contention_max_share: 0.1,
            settle_secs: 30,
            ramp_max_secs: 300,
            start_confirm_secs: 120,
            reserve_after_secs: 600,
            warmup_secs: 60,
        }
    }
}

/// Timing of an aging memory reservation, in milliseconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryAging {
    /// Minimum queue age (exclusive) before a memory-only blocker can reserve.
    pub after_ms: u64,
    /// Lifetime of the reservation, measured from activation.
    pub max_ms: u64,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawAdmission {
    reserve_after: Option<String>,
    reserve_max: Option<String>,
}

impl RawAdmission {
    fn policy(self) -> Result<MemoryAging, ConfigError> {
        Ok(MemoryAging {
            after_ms: self.reserve_after.as_deref().map_or(Ok(1_800_000), |v| {
                admission_ms("admission.reserve_after", v)
            })?,
            max_ms: self
                .reserve_max
                .as_deref()
                .map_or(Ok(7_200_000), |v| admission_ms("admission.reserve_max", v))?,
        })
    }
}

fn read_admission<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<MemoryAging>, D::Error> {
    Option::<RawAdmission>::deserialize(de)?
        .map(RawAdmission::policy)
        .transpose()
        .map_err(serde::de::Error::custom)
}

fn admission_ms(field: &str, text: &str) -> Result<u64, ConfigError> {
    let seconds = unit(field, parse_duration_secs(text))?;
    seconds
        .checked_mul(1000)
        .filter(|&ms| ms > 0)
        .ok_or_else(|| ConfigError::AdmissionDuration(field.into()))
}

/// Window and thresholds for the tests pool's overload freeze policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OverloadThresholds {
    /// Width in seconds of the window used to compute mean live CPU use.
    pub window_secs: u32,
    /// Minimum mean live CPU use for a freeze, as a percentage of pool size.
    pub live_percent: u32,
    /// Measured demand must exceed this percentage of pool size to freeze.
    pub freeze_percent: u32,
    /// Demand, including the returning job, may not exceed this percentage to unfreeze.
    pub unfreeze_percent: u32,
}

impl Default for OverloadThresholds {
    fn default() -> Self {
        Self {
            window_secs: 30,
            live_percent: 95,
            freeze_percent: 150,
            unfreeze_percent: 120,
        }
    }
}

impl OverloadThresholds {
    fn validate(&self) -> Result<(), ConfigError> {
        if self.window_secs == 0
            || !(1..=100).contains(&self.live_percent)
            || self.unfreeze_percent == 0
            || self.unfreeze_percent >= self.freeze_percent
        {
            return Err(ConfigError::BadOverloadThresholds);
        }
        Ok(())
    }
}

/// Admission switches, both off by default; memory admission is not yet implemented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AdmitByHistory {
    /// Count CPU by measured demand.
    pub cpu: bool,
    /// Use CPU usage profiles for pool admission; requires CPU admission by history.
    pub cpu_profile: bool,
    /// Profile admission horizon in seconds.
    pub cpu_profile_horizon_secs: u32,
    /// Count memory by measured demand.
    pub memory: bool,
    /// CPU figure used for measured demand.
    pub cpu_percentile: CpuPercentile,
    /// Maximum number of eligible CPU history attempts.
    pub cpu_history_attempts: u32,
    /// Minimum number of eligible attempts before using history.
    pub cpu_min_attempts: u32,
    /// Live CPU peak window in seconds.
    pub cpu_live_window_secs: u32,
    /// Accepted for compatibility with older host configs; ignored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contention_host_pct: Option<u32>,
    /// Pool busy percentage that marks a sample contended.
    pub contention_pool_load_pct: u32,
    /// Container CPU stall percentage that marks a sample contended.
    pub contention_container_pct: u32,
}

impl Default for AdmitByHistory {
    fn default() -> Self {
        Self {
            cpu: false,
            cpu_profile: false,
            cpu_profile_horizon_secs: 600,
            memory: false,
            cpu_percentile: CpuPercentile::default(),
            cpu_history_attempts: 10,
            cpu_min_attempts: 3,
            cpu_live_window_secs: 30,
            contention_host_pct: None,
            contention_pool_load_pct: 90,
            contention_container_pct: 10,
        }
    }
}

impl AdmitByHistory {
    fn validate(&self) -> Result<(), ConfigError> {
        if self.cpu_profile && !self.cpu {
            return Err(ConfigError::BadAdmissionHistory(
                "cpu_profile",
                "requires cpu = true",
            ));
        }
        for (field, value) in [
            ("cpu_profile_horizon_secs", self.cpu_profile_horizon_secs),
            ("cpu_history_attempts", self.cpu_history_attempts),
            ("cpu_min_attempts", self.cpu_min_attempts),
            ("cpu_live_window_secs", self.cpu_live_window_secs),
        ] {
            if value == 0 {
                return Err(ConfigError::BadAdmissionHistory(
                    field,
                    "must be above zero",
                ));
            }
        }
        for (field, pct) in [
            ("contention_pool_load_pct", self.contention_pool_load_pct),
            ("contention_container_pct", self.contention_container_pct),
        ] {
            if pct > 100 {
                return Err(ConfigError::BadAdmissionHistory(
                    field,
                    "must be in 0..=100",
                ));
            }
        }
        if self.cpu_min_attempts > self.cpu_history_attempts {
            return Err(ConfigError::BadAdmissionHistory(
                "cpu_min_attempts",
                "must not exceed cpu_history_attempts",
            ));
        }
        Ok(())
    }
}

/// Stored CPU figure used for admission by history.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuPercentile {
    /// Median CPU use.
    Median,
    /// 90th percentile CPU use.
    #[default]
    P90,
    /// Peak CPU use.
    Peak,
}

/// Metric store retention, in days.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetricRetention {
    /// Days of raw samples to keep.
    pub raw_days: u32,
    /// Days of minute rollups to keep.
    pub rollup_days: u32,
}

impl Default for MetricRetention {
    fn default() -> Self {
        Self {
            raw_days: 14,
            rollup_days: 365,
        }
    }
}

/// Minimum ages for pruning state, in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// Age of an ended job's attempt directory.
    pub attempts: u64,
    /// Age of an unreferenced job archive.
    pub archives: u64,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        let seconds = 3 * 24 * 60 * 60;
        Self {
            attempts: seconds,
            archives: seconds,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRetention {
    attempts: Option<String>,
    archives: Option<String>,
}

impl RawRetention {
    fn parse(self) -> Result<RetentionPolicy, ConfigError> {
        let defaults = RetentionPolicy::default();
        let age = |field, value: Option<String>, default| {
            value.map_or(Ok(default), |text| unit(field, parse_duration_secs(&text)))
        };
        Ok(RetentionPolicy {
            attempts: age("retention.attempts", self.attempts, defaults.attempts)?,
            archives: age("retention.archives", self.archives, defaults.archives)?,
        })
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

/// The settings selected by a named forge's `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgeConfig {
    /// GitHub settings.
    Github(GithubConfig),
    /// GitLab settings.
    Gitlab(GitlabConfig),
    /// Gitea settings.
    Gitea(GiteaConfig),
    /// Forgejo settings. Keep the untagged snapshot shape from before GitHub support.
    #[serde(untagged)]
    Forgejo(ForgejoConfig),
}

impl ForgeConfig {
    /// Return these settings only if they belong to Forgejo.
    pub fn as_forgejo(&self) -> Option<&ForgejoConfig> {
        match self {
            Self::Forgejo(config) => Some(config),
            Self::Github(_) | Self::Gitlab(_) | Self::Gitea(_) => None,
        }
    }

    /// Return these settings only if they belong to GitHub.
    pub fn as_github(&self) -> Option<&GithubConfig> {
        match self {
            Self::Github(config) => Some(config),
            Self::Forgejo(_) | Self::Gitlab(_) | Self::Gitea(_) => None,
        }
    }

    /// Return these settings only if they belong to GitLab.
    pub fn as_gitlab(&self) -> Option<&GitlabConfig> {
        match self {
            Self::Gitlab(config) => Some(config),
            Self::Forgejo(_) | Self::Github(_) | Self::Gitea(_) => None,
        }
    }

    /// Return these settings only if they belong to Gitea.
    pub fn as_gitea(&self) -> Option<&GiteaConfig> {
        match self {
            Self::Gitea(config) => Some(config),
            Self::Forgejo(_) | Self::Github(_) | Self::Gitlab(_) => None,
        }
    }

    /// Cumulative load-freeze cap in seconds for this forge.
    pub fn freeze_cap_secs(&self) -> std::num::NonZeroU32 {
        match self {
            Self::Forgejo(config) => config.freeze_cap_secs,
            Self::Github(config) => config.freeze_cap_secs,
            Self::Gitlab(config) => config.freeze_cap_secs,
            Self::Gitea(config) => config.freeze_cap_secs,
        }
    }

    /// Images named by this configuration, protected from image maintenance.
    pub fn image_names(&self) -> impl Iterator<Item = &str> {
        match self {
            Self::Github(config) => [Some(config.image.as_str()), None],
            Self::Gitlab(config) => [
                Some(config.image.as_str()),
                Some(config.default_job_image.as_str()),
            ],
            Self::Gitea(config) => [Some(config.image.as_str()), Some(config.job_image.as_str())],
            Self::Forgejo(config) => [Some(config.image.as_str()), Some(config.job_image.as_str())],
        }
        .into_iter()
        .flatten()
    }
}

/// Which waiting CI jobs the Forgejo poll asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForgejoScope {
    /// The listed repositories, one request each. The runner is registered for them, and the poll
    /// token is their owner's.
    #[default]
    Repositories,
    /// Every repository of the instance, in one request to the admin route. The runner is an
    /// instance runner, and the poll token a site administrator's with the `read:admin` scope.
    Instance,
}

/// Settings for polling Forgejo for waiting CI jobs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgejoConfig {
    /// CPU counts offered to Forgejo jobs.
    #[serde(default = "default_ci_cpus")]
    pub cpu_values: Vec<u32>,
    /// Memory counts offered to Forgejo jobs, in GiB.
    #[serde(default = "default_ci_memory")]
    pub memory_values_gib: Vec<u32>,
    /// Default CPU count when the job omits a CPU label.
    #[serde(default = "default_ci_cpu")]
    pub default_cpus: u32,
    /// Default memory in GiB when the job omits a memory label.
    #[serde(default = "default_ci_memory_gib")]
    pub default_memory_gib: u32,
    /// The Forgejo API address the poll asks, such as `https://git.pve.local/api/v1`.
    #[serde(default)]
    pub api_url: String,
    /// Which jobs the poll asks for; `scope = "repositories"` when the key is omitted.
    #[serde(default)]
    pub scope: ForgejoScope,
    /// Forgejo repositories to poll, in `owner/name` form: required for the `repositories` scope,
    /// refused for the `instance` scope, where it is empty.
    #[serde(default)]
    pub repositories: Vec<String>,
    /// Legacy workflow job names, parsed for fallback compatibility but not used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub freeze_ready: Vec<String>,
    /// Cumulative load-freeze seconds per CI attempt; defaults to 120.
    #[serde(default = "default_ci_freeze_cap_secs")]
    pub freeze_cap_secs: std::num::NonZeroU32,
    /// Poll interval in seconds; defaults to two seconds when omitted from TOML.
    pub poll_interval_secs: u64,
    /// Path to the read-only API token file. Its permissions must be `0600`.
    pub token_file: String,
    /// The priority of every CI job; the default is above container and TLA jobs.
    #[serde(default = "default_ci_priority")]
    pub priority: i32,
    /// The longest a CI task may run, in seconds; it becomes the runner's `runner.timeout`.
    #[serde(default = "default_ci_cap_secs")]
    pub ci_cap_secs: u64,
    /// Seconds a one-job container job may run past the CI cap before wrq stops it.
    #[serde(default = "default_grace_secs")]
    pub grace_secs: u64,
    /// The `forgejo-runner` image that runs a one-job.
    #[serde(default = "default_image")]
    pub image: String,
    /// Host-local registration path when no `registration_secret` is configured. Mode `0600`.
    #[serde(default = "default_registration_file")]
    pub registration_file: String,
    /// Optional registration name in the runner's own secret store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_secret: Option<String>,
    /// The directory, in the filesystem of the process that runs wrq, where each one-job's
    /// generated config is written (mode `0600`) before it is copied into the container.
    #[serde(default = "default_config_dir")]
    pub config_dir: String,
    /// The Docker daemon's socket as the daemon's host names it. It is mounted into each one-job
    /// so the runner can create the workflow's containers; it is the path wrq itself was given
    /// the socket from.
    #[serde(default = "default_docker_socket")]
    pub docker_socket: String,
    /// A label a job's `runs-on` must carry for wrq to take the job; with none set, wrq takes every
    /// waiting job of the polled repositories. It lets wrq run beside another runner, taking only
    /// the jobs that ask for it.
    #[serde(default)]
    pub job_label: Option<String>,
    /// The image a task's job container runs in, for a registration in the connections format
    /// (`server.connections`), which carries no labels: wrq announces `job_label` and the sizing
    /// labels from this table as `<label>:docker://<job_image>`.
    #[serde(default = "default_job_image")]
    pub job_image: String,
    /// A Docker network each one-job joins besides its own, such as `forgejo`, where the proxy of
    /// an instance with a private name answers to it.
    #[serde(default)]
    pub network: Option<String>,
    /// `host:ip` entries (`git.pve.local:host-gateway`) written as `extra_hosts` of the one-job and
    /// as `--add-host` options of the containers its runner creates.
    #[serde(default)]
    pub extra_hosts: Vec<String>,
    /// The CA that signed the instance's certificate, a path on the Docker host: mounted read-only
    /// into the one-job and into every container its runner creates, with the environment that
    /// makes the runner, Node and git trust it.
    #[serde(default)]
    pub ca_file: Option<String>,
    /// Host paths and named volumes workflows may mount; shared across all repositories.
    #[serde(default)]
    pub valid_volumes: Vec<String>,
}

impl ForgejoConfig {
    /// Conventional Docker socket path shared by hosts that use the default setup.
    pub const DEFAULT_DOCKER_SOCKET: &str = "/var/run/docker.sock";

    /// Whether a registration reference can name a single file in the runner's secret store.
    pub fn valid_registration_secret(name: &str) -> bool {
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    }
}

/// The three sizes' specs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Sizes {
    small: SizeSpec,
    medium: SizeSpec,
    big: SizeSpec,
}

/// Why a host config was refused.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A zero sweep duration would bypass the schedule or the age floor.
    #[error("host config `{0}` must be positive")]
    ZeroImageDuration(&'static str),
    /// An image build limit is zero or exceeds the engine's range.
    #[error("build requires positive CPUs and a representable positive memory limit")]
    InvalidBuildQuota,
    /// Unknown core kind policy in a host config key.
    #[error("host config `{key}`: unknown CPU policy `{value}`")]
    BadCpuPolicy {
        /// The configuration key.
        key: String,
        /// The invalid value.
        value: String,
    },
    /// Explicit topology does not cover exactly the configured CPUs.
    #[error("host config `cpus.topology` must describe exactly the configured CPUs")]
    TopologyCpuMismatch,
    /// Invalid explicit CPU topology.
    #[error("{0}")]
    BadCpuTopology(#[from] crate::CpuTopologyError),
    /// The text is not TOML of the expected shape.
    #[error("the host config is not valid: {0}")]
    Toml(#[from] toml::de::Error),
    /// A memory or duration value is malformed.
    #[error("host config `{field}`: {source}")]
    Unit {
        /// The key that holds the value.
        field: String,
        /// What is wrong with it.
        source: UnitError,
    },
    /// A CPU id appears twice, in one list or in both.
    #[error("CPU {0} is listed more than once in the host config")]
    CpuListedTwice(CpuId),
    /// The reserve leaves no usable memory.
    #[error(
        "the memory reserve ({reserve_mib} MiB) must be below the host's memory ({total_mib} MiB)"
    )]
    ReserveTooLarge {
        /// The host's memory, in MiB.
        total_mib: u64,
        /// The reserve, in MiB.
        reserve_mib: u64,
    },
    /// A size asks for no CPUs or no memory.
    #[error("host config `sizes.{size}.{field}` must be above zero")]
    ZeroSize {
        /// The size's name.
        size: &'static str,
        /// The key that is zero.
        field: &'static str,
    },
    /// The obsolete single-forge TOML section was present.
    #[error(
        "host config `[forgejo]` is no longer accepted; use `[forges.<name>]` with `kind = \"forgejo\"`"
    )]
    LegacyForgejoSection,
    /// A named forge has a missing or unsupported kind, or fields invalid for its kind.
    #[error("host config `forges.{name}`: {reason}")]
    InvalidForge {
        /// The table name.
        name: String,
        /// The configuration error.
        reason: String,
    },
    /// The `[update]` table is missing fields required by its selected source.
    #[error("host config `[update]`: {0}")]
    InvalidUpdate(&'static str),
    /// The shared tools cap is not a positive size.
    #[error("host config `tools.max_size`: {0}")]
    BadToolsSize(crate::JobUnitError),
    /// Image retention must keep at least one version.
    #[error("host config `images.keep_versions` must be above zero")]
    ZeroImageVersions,
    /// Declared base image retention must keep at least one version.
    #[error("host config `images.keep_base_versions` must be above zero")]
    ZeroBaseImageVersions,
    /// A reservation duration is zero or too large for the ledger clock.
    #[error("host config `{0}` must be a positive duration expressible in milliseconds")]
    AdmissionDuration(String),
    /// The container memory cap is zero, which would run no container job.
    #[error("host config `container.memory_cap` must be above zero")]
    ZeroContainerCap,
    /// A configured exclusive container cap must be positive.
    #[error("host config `exclusive_container_memory_cap_mib` must be above zero")]
    ZeroExclusiveContainerCap,
    /// The container borrowing cap exceeds the TLA CPU set.
    #[error("host config `container.borrow_tla_max_cpus` exceeds the TLA CPU count")]
    InvalidBorrowTlaCap,
    /// A contact time is zero, so the host would be judged lost at once.
    #[error("host config `contact.{0}` must be above zero")]
    ZeroContact(&'static str),
    /// A history limit is zero, so the history would keep nothing.
    #[error("host config `history.{0}` must be above zero")]
    ZeroHistory(&'static str),
    /// The load brake thresholds are not ordered percentages.
    #[error(
        "host config `[admit_by_load]` requires 0 <= resume_pressure_pct < hold_pressure_pct <= 100"
    )]
    BadLoadThresholds,
    /// The cap must lie in the supported range.
    #[error(
        "host config `[admit_by_load]` requires 0 < admit_below_load_pct <= target_load_pct <= 100"
    )]
    BadPoolLoadThresholds,
    /// The eligible contention share is not a fraction.
    #[error("host config `admit_by_load.contention_max_share` must be between 0 and 1")]
    BadContentionMaxShare,
    /// An admission history setting is invalid.
    #[error("host config `admit_by_history.{0}` {1}")]
    BadAdmissionHistory(&'static str, &'static str),
    /// Invalid window or thresholds for overload freeze.
    #[error(
        "overload_freeze needs window_secs > 0, live_percent in 1..=100 and 0 < unfreeze_percent < freeze_percent"
    )]
    BadOverloadThresholds,
    /// The removed tests pool table was supplied.
    #[error(
        "remove `[pools.tests]` from the host config: the tests pool is always on, using `[cpus] general` with hard CPU quotas"
    )]
    RemovedTestsPoolTable,
    /// A lent pool needs general CPUs to receive borrowers when TLA CPUs are reclaimed.
    #[error("host config `lend_tla_as_pool` requires nonempty `[cpus] general` for reclaim")]
    LentPoolNeedsGeneralCpus,
    /// CI lending needs the lent pool to be enabled first.
    #[error("lend_ci_as_pool requires lend_tla_as_pool")]
    CiLendingNeedsLentPool,
    /// The scratch directory must be absolute.
    #[error("host config `storage.scratch_dir` must be an absolute path")]
    InvalidScratchDir,
    /// A declared shared volume name is empty or contains invalid characters.
    #[error("host config `storage.shared_volumes` entry `{0}` must be a non-empty volume name")]
    InvalidSharedVolume(String),
    /// The engine log directory must be absolute.
    #[error("host config `logs.dir` must be an absolute path")]
    InvalidLogDir,
    /// The deploy load threshold must be finite and non-negative.
    #[error("deploy_max_load must be a non-negative finite number")]
    InvalidDeployMaxLoad,
    /// A disk floor is zero, or a percentage is above a hundred.
    #[error("host config `disk.{0}` must be {1}")]
    BadDisk(&'static str, &'static str),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    #[serde(default = "default_recovery_parallelism")]
    recovery_parallelism: std::num::NonZeroUsize,
    #[serde(default = "default_deploy_max_load")]
    // Validated here so the deploy-only setting in host.toml can survive reload and startup.
    deploy_max_load: f64,
    #[serde(default)]
    allow_privileged: bool,
    cpus: RawCpus,
    memory: RawMemory,
    #[serde(default)]
    sizes: RawSizes,
    #[serde(default)]
    tla: crate::TlaPolicy,
    #[serde(default)]
    contact: RawContact,
    #[serde(default)]
    history: RawHistory,
    #[serde(default)]
    metrics: MetricRetention,
    #[serde(default)]
    retention: RawRetention,
    #[serde(default)]
    disk: RawDisk,
    #[serde(default)]
    storage: StoragePolicy,
    #[serde(default)]
    logs: LogPolicy,
    #[serde(default)]
    forgejo: Option<toml::Value>,
    #[serde(default)]
    forges: std::collections::BTreeMap<String, toml::Table>,
    manager_credential_file: Option<std::path::PathBuf>,
    update: Option<UpdateConfig>,
    #[serde(default)]
    tools: RawTools,
    #[serde(default)]
    images: RawImages,
    image_sweep_interval: Option<String>,
    image_count_warn: Option<u64>,
    image_inspect_batch: Option<std::num::NonZeroUsize>,
    image_job_min_age: Option<String>,
    image_prepared_min_age: Option<String>,
    image_teardown_grace: Option<String>,
    #[serde(default)]
    container: RawContainer,
    exclusive_container_memory_cap_mib: Option<u64>,
    #[serde(default)]
    build: RawBuild,
    #[serde(default)]
    pools: RawPools,
    #[serde(default)]
    admit_by_history: AdmitByHistory,
    #[serde(default, deserialize_with = "read_operator_admit_by_load")]
    admit_by_load: AdmitByLoad,
    #[serde(default, deserialize_with = "read_admission")]
    admission: Option<MemoryAging>,
    #[serde(default)]
    lend_tla_as_pool: bool,
    #[serde(default)]
    lend_ci_as_pool: bool,
    #[serde(default)]
    freeze_on_overload: bool,
    #[serde(default)]
    overload_freeze: OverloadThresholds,
    #[serde(default)]
    critical: CriticalPolicy,
    #[serde(default)]
    placement: crate::PlacementPolicy,
    #[serde(default)]
    auth: Option<crate::AuthConfig>,
}

fn default_deploy_max_load() -> f64 {
    20.0
}

fn default_recovery_parallelism() -> std::num::NonZeroUsize {
    std::num::NonZeroUsize::new(8).expect("positive default")
}

fn memory_caps(
    pool: Option<&str>,
    exclusive: Option<u64>,
) -> Result<(Option<u64>, Option<u64>), ConfigError> {
    let pool = pool
        .map(|text| unit("container.memory_cap", parse_memory_mib(text)))
        .transpose()?;
    if pool == Some(0) {
        return Err(ConfigError::ZeroContainerCap);
    }
    if exclusive == Some(0) {
        return Err(ConfigError::ZeroExclusiveContainerCap);
    }
    Ok((pool, exclusive))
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

fn image_sweep_durations(raw: &RawConfig) -> Result<(u64, u64, u64, u64), ConfigError> {
    Ok((
        image_duration(
            raw.image_sweep_interval.as_deref(),
            "image_sweep_interval",
            default_image_sweep_interval(),
        )?,
        image_duration(
            raw.image_job_min_age.as_deref(),
            "image_job_min_age",
            default_image_job_min_age(),
        )?,
        image_duration(
            raw.image_prepared_min_age.as_deref(),
            "image_prepared_min_age",
            default_image_prepared_min_age(),
        )?,
        image_duration(
            raw.image_teardown_grace.as_deref(),
            "image_teardown_grace",
            default_image_teardown_grace(),
        )?,
    ))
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

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawTools {
    max_size: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawPools {
    // Detect even an empty table or one whose old keys have invalid values.
    tests: Option<serde::de::IgnoredAny>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawContainer {
    memory_cap: Option<String>,
    #[serde(default)]
    may_borrow_tla: bool,
    #[serde(default)]
    borrow_tla_max_cpus: u32,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawHistory {
    keep_runs: Option<u32>,
    max_disk: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawDisk {
    min_free: Option<String>,
    min_free_percent: Option<u64>,
    device: Option<String>,
    daily_write_warn: Option<u64>,
    #[serde(default)]
    storage_mounts: Vec<crate::disk_guard::StorageMount>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawContact {
    silent_after: Option<String>,
    down_after: Option<String>,
    lost_grace: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawForgejoConfig {
    #[serde(default = "default_ci_cpus")]
    cpu_values: Vec<u32>,
    #[serde(default = "default_ci_memory")]
    memory_values_gib: Vec<u32>,
    #[serde(default = "default_ci_cpu")]
    default_cpus: u32,
    #[serde(default = "default_ci_memory_gib")]
    default_memory_gib: u32,
    api_url: String,
    #[serde(default)]
    scope: ForgejoScope,
    repositories: Option<Vec<String>>,
    #[serde(default)]
    freeze_ready: Vec<String>,
    #[serde(default = "default_ci_freeze_cap_secs")]
    freeze_cap_secs: std::num::NonZeroU32,
    #[serde(default = "default_forgejo_interval")]
    poll_interval_secs: u64,
    token_file: String,
    priority: Option<i32>,
    ci_cap: Option<String>,
    grace: Option<String>,
    image: Option<String>,
    registration_file: Option<String>,
    registration_secret: Option<String>,
    config_dir: Option<String>,
    docker_socket: Option<String>,
    job_label: Option<String>,
    job_image: Option<String>,
    network: Option<String>,
    #[serde(default)]
    extra_hosts: Vec<String>,
    ca_file: Option<String>,
    #[serde(default)]
    valid_volumes: Vec<String>,
}

fn default_ci_cpus() -> Vec<u32> {
    vec![1, 2, 4, 8, 16]
}
fn default_ci_memory() -> Vec<u32> {
    vec![2, 4, 8, 16, 32]
}
const fn default_ci_cpu() -> u32 {
    4
}
const fn default_ci_memory_gib() -> u32 {
    8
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

const fn default_forgejo_interval() -> u64 {
    2
}

/// Above a container job's default (100) and a TLA job's (50).
const fn default_ci_priority() -> i32 {
    200
}

const fn default_ci_freeze_cap_secs() -> std::num::NonZeroU32 {
    std::num::NonZeroU32::new(120).expect("nonzero CI freeze cap")
}

/// The Forgejo runner's own default `runner.timeout`, 3 hours.
const fn default_ci_cap_secs() -> u64 {
    3 * 3600
}

const fn default_grace_secs() -> u64 {
    120
}

fn default_image() -> String {
    "code.forgejo.org/forgejo/runner:13.2.0".to_owned()
}

fn default_job_image() -> String {
    "docker.io/library/node:lts-trixie".to_owned()
}

fn default_registration_file() -> String {
    "/etc/wrq/forgejo/registration".to_owned()
}

fn default_config_dir() -> String {
    "/var/lib/wrq/forgejo".to_owned()
}

fn default_docker_socket() -> String {
    ForgejoConfig::DEFAULT_DOCKER_SOCKET.to_owned()
}

/// Read the previous ledger shape without accepting it as host TOML.
fn read_forges_snapshot<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<std::collections::BTreeMap<String, ForgeConfig>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Snapshot {
        Named(std::collections::BTreeMap<String, ForgeConfig>),
        Single(Box<ForgejoConfig>),
    }
    Ok(match Option::<Snapshot>::deserialize(deserializer)? {
        Some(Snapshot::Named(forges)) => forges,
        Some(Snapshot::Single(forgejo)) => {
            [("forgejo".into(), ForgeConfig::Forgejo(*forgejo))].into()
        }
        None => std::collections::BTreeMap::new(),
    })
}

fn parse_forge(name: &str, mut table: toml::Table) -> Result<ForgeConfig, ConfigError> {
    let invalid = |reason: String| ConfigError::InvalidForge {
        name: name.to_owned(),
        reason,
    };
    match table.remove("kind").as_ref().and_then(toml::Value::as_str) {
        Some("forgejo") => {
            let raw = toml::Value::Table(table)
                .try_into()
                .map_err(|error: toml::de::Error| {
                    invalid(format!("kind `forgejo`: {}", error.message()))
                })?;
            forgejo_config(name, raw).map(ForgeConfig::Forgejo)
        }
        Some("github") => github_config::parse(name, table).map(ForgeConfig::Github),
        Some("gitlab") => gitlab_config::parse(name, table).map(ForgeConfig::Gitlab),
        Some("gitea") => gitea_config::parse(name, table).map(ForgeConfig::Gitea),
        Some(kind) => Err(invalid(format!("unknown kind `{kind}`"))),
        None => Err(invalid("`kind` must name a forge kind".to_owned())),
    }
}

/// A Forgejo table, its optional fields defaulted and checked.
fn forgejo_config(name: &str, raw: RawForgejoConfig) -> Result<ForgejoConfig, ConfigError> {
    let invalid = |key: &str, problem: &str| ConfigError::InvalidForge {
        name: name.to_owned(),
        reason: format!("`{key}` {problem}"),
    };
    for (key, has_zero) in [
        ("cpu_values", raw.cpu_values.contains(&0)),
        ("memory_values_gib", raw.memory_values_gib.contains(&0)),
        ("default_cpus", raw.default_cpus == 0),
        ("default_memory_gib", raw.default_memory_gib == 0),
        ("poll_interval_secs", raw.poll_interval_secs == 0),
    ] {
        if has_zero {
            return Err(invalid(key, "must be above zero"));
        }
    }
    for (key, words) in [
        ("network", raw.network.as_slice()),
        ("extra_hosts", raw.extra_hosts.as_slice()),
        ("ca_file", raw.ca_file.as_slice()),
    ] {
        if words
            .iter()
            .any(|word| word.is_empty() || word.contains(char::is_whitespace))
        {
            return Err(invalid(key, "values must be one word each"));
        }
    }
    if raw
        .registration_secret
        .as_deref()
        .is_some_and(|name| !ForgejoConfig::valid_registration_secret(name))
    {
        return Err(invalid(
            "registration_secret",
            "must be a name of ASCII letters, digits, hyphens or underscores",
        ));
    }
    let repositories = match (raw.scope, raw.repositories) {
        (ForgejoScope::Repositories, Some(list)) => list,
        (ForgejoScope::Repositories, None) => {
            return Err(invalid(
                "repositories",
                "is required when `scope` is \"repositories\" (the default)",
            ));
        }
        (ForgejoScope::Instance, None) => Vec::new(),
        (ForgejoScope::Instance, Some(_)) => {
            return Err(invalid(
                "repositories",
                "is not allowed when `scope` is \"instance\"",
            ));
        }
    };
    let seconds = |key: &str, text: Option<String>, default: u64| {
        text.map_or(Ok(default), |text| {
            unit(&format!("forges.{name}.{key}"), parse_duration_secs(&text))
        })
    };
    let ci_cap_secs = seconds("ci_cap", raw.ci_cap, default_ci_cap_secs())?;
    if ci_cap_secs == 0 {
        return Err(invalid("ci_cap", "must be above zero"));
    }
    Ok(ForgejoConfig {
        cpu_values: raw.cpu_values,
        memory_values_gib: raw.memory_values_gib,
        default_cpus: raw.default_cpus,
        default_memory_gib: raw.default_memory_gib,
        api_url: raw.api_url.trim_end_matches('/').to_owned(),
        scope: raw.scope,
        repositories,
        freeze_ready: raw.freeze_ready,
        freeze_cap_secs: raw.freeze_cap_secs,
        poll_interval_secs: raw.poll_interval_secs,
        token_file: raw.token_file,
        priority: raw.priority.unwrap_or_else(default_ci_priority),
        ci_cap_secs,
        grace_secs: seconds("grace", raw.grace, default_grace_secs())?,
        image: raw.image.unwrap_or_else(default_image),
        registration_file: raw
            .registration_file
            .unwrap_or_else(default_registration_file),
        registration_secret: raw.registration_secret,
        config_dir: raw.config_dir.unwrap_or_else(default_config_dir),
        docker_socket: raw.docker_socket.unwrap_or_else(default_docker_socket),
        job_label: raw.job_label,
        job_image: raw.job_image.unwrap_or_else(default_job_image),
        network: raw.network,
        extra_hosts: raw.extra_hosts,
        ca_file: raw.ca_file,
        valid_volumes: raw.valid_volumes,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCpus {
    tla: Vec<CpuId>,
    general: Vec<CpuId>,
    topology: Option<Vec<crate::CpuTopologyEntry>>,
    policy: Option<String>,
    #[serde(default = "default_cpu_mix")]
    mix: bool,
    #[serde(default)]
    jobs: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMemory {
    total: String,
    reserve: String,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawSizes {
    small: Option<RawSize>,
    medium: Option<RawSize>,
    big: Option<RawSize>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawSize {
    cpus: Option<u32>,
    memory: Option<String>,
    time_cap: Option<String>,
    may_borrow: Option<bool>,
    disk_cap: Option<String>,
}

fn validate_deploy_max_load(limit: f64) -> Result<(), ConfigError> {
    if !limit.is_finite() || limit < 0.0 {
        return Err(ConfigError::InvalidDeployMaxLoad);
    }
    Ok(())
}

fn parse_raw_config(text: &str) -> Result<(RawConfig, BuildQuota), ConfigError> {
    let raw: RawConfig = toml::from_str(text)?;
    if raw.forgejo.is_some() {
        return Err(ConfigError::LegacyForgejoSection);
    }
    if raw.pools.tests.is_some() {
        return Err(ConfigError::RemovedTestsPoolTable);
    }
    validate_deploy_max_load(raw.deploy_max_load)?;
    raw.admit_by_history.validate()?;
    if raw.admit_by_history.contention_host_pct.is_some() {
        eprintln!("wrq: host config admit_by_history.contention_host_pct: deprecated, ignored");
    }
    if raw.admit_by_load.hold_pressure_pct > 100
        || raw.admit_by_load.resume_pressure_pct >= raw.admit_by_load.hold_pressure_pct
    {
        return Err(ConfigError::BadLoadThresholds);
    }
    let load = &raw.admit_by_load;
    if load.admit_below_load_pct == 0
        || load.admit_below_load_pct > load.target_load_pct
        || load.target_load_pct > 100
    {
        return Err(ConfigError::BadPoolLoadThresholds);
    }
    if !(0.0..=1.0).contains(&load.contention_max_share) {
        return Err(ConfigError::BadContentionMaxShare);
    }
    raw.overload_freeze.validate()?;
    if raw.lend_tla_as_pool && raw.cpus.general.is_empty() {
        return Err(ConfigError::LentPoolNeedsGeneralCpus);
    }
    if raw.lend_ci_as_pool && !raw.lend_tla_as_pool {
        return Err(ConfigError::CiLendingNeedsLentPool);
    }
    validate_update(raw.update.as_ref())?;
    let build = raw.build.quota()?;
    Ok((raw, build))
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

fn memory_sizes(raw: &RawMemory) -> Result<(u64, u64), ConfigError> {
    let total_mib = unit("memory.total", parse_memory_mib(&raw.total))?;
    let reserve_mib = unit("memory.reserve", parse_memory_mib(&raw.reserve))?;
    if reserve_mib >= total_mib {
        return Err(ConfigError::ReserveTooLarge {
            total_mib,
            reserve_mib,
        });
    }
    Ok((total_mib, reserve_mib))
}

fn validate_storage_paths(raw: &RawConfig) -> Result<(), ConfigError> {
    if raw
        .storage
        .scratch_dir
        .as_ref()
        .is_some_and(|path| !path.is_absolute())
    {
        return Err(ConfigError::InvalidScratchDir);
    }
    if !raw.logs.dir.is_absolute() {
        return Err(ConfigError::InvalidLogDir);
    }
    for name in &raw.storage.shared_volumes {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(ConfigError::InvalidSharedVolume(name.clone()));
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

    /// Read a host config from its TOML text.
    #[expect(
        clippy::too_many_lines,
        reason = "host policy validation is kept together"
    )]
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let (raw, build) = parse_raw_config(text)?;
        validate_storage_paths(&raw)?;
        let cpu_policy = raw
            .cpus
            .policy
            .as_deref()
            .map_or(Ok(CpuPolicy::Any), |value| {
                parse_cpu_policy("cpus.policy", value)
            })?;
        let cpu_jobs = raw
            .cpus
            .jobs
            .iter()
            .map(|(name, value)| {
                Ok((
                    name.clone(),
                    parse_cpu_policy(&format!("cpus.jobs.{name}"), value)?,
                ))
            })
            .collect::<Result<_, ConfigError>>()?;
        let (
            image_sweep_interval_secs,
            image_job_min_age_secs,
            image_prepared_min_age_secs,
            image_teardown_grace_secs,
        ) = image_sweep_durations(&raw)?;
        let (image_keep_versions, image_keep_base_versions) = raw.images.validated()?;
        let forges = raw
            .forges
            .into_iter()
            .map(|(name, table)| Ok((name.clone(), parse_forge(&name, table)?)))
            .collect::<Result<_, ConfigError>>()?;
        let tools = ToolsPolicy {
            max_size_bytes: match raw.tools.max_size {
                Some(size) => size
                    .parse::<crate::Memory>()
                    .map_err(ConfigError::BadToolsSize)?
                    .bytes(),
                None => crate::tools_volume::DEFAULT_MAX_BYTES,
            },
        };
        let mut tla_cpus = raw.cpus.tla;
        let mut general_cpus = raw.cpus.general;
        tla_cpus.sort_unstable();
        general_cpus.sort_unstable();
        check_distinct(&tla_cpus, &general_cpus)?;
        if let Some(cpus) = &raw.cpus.topology {
            let topology = crate::CpuTopology {
                cpus: cpus.clone(),
                source: crate::CpuTopologySource::HostConfig,
            };
            topology.validate("cpus.topology")?;
            let configured: std::collections::BTreeSet<_> =
                tla_cpus.iter().chain(&general_cpus).copied().collect();
            let described: std::collections::BTreeSet<_> = cpus.iter().map(|cpu| cpu.id).collect();
            if configured != described {
                return Err(ConfigError::TopologyCpuMismatch);
            }
        }
        if raw.container.borrow_tla_max_cpus as usize > tla_cpus.len() {
            return Err(ConfigError::InvalidBorrowTlaCap);
        }
        let tests_pool = Some(TestsPool {
            cpus: general_cpus.clone(),
        });

        let (total_memory_mib, reserve_memory_mib) = memory_sizes(&raw.memory)?;

        let RawSizes { small, medium, big } = raw.sizes;
        let sizes = Sizes {
            small: size_spec(Size::Small, small)?,
            medium: size_spec(Size::Medium, medium)?,
            big: size_spec(Size::Big, big)?,
        };
        let contact = contact_policy(raw.contact)?;
        let history = history_policy(raw.history)?;
        let disk = disk_policy(raw.disk)?;
        let (container_memory_cap_mib, exclusive_container_memory_cap_mib) = memory_caps(
            raw.container.memory_cap.as_deref(),
            raw.exclusive_container_memory_cap_mib,
        )?;
        Ok(Self {
            allow_privileged: raw.allow_privileged,
            recovery_parallelism: raw.recovery_parallelism,
            tla_cpus,
            general_cpus,
            topology: raw.cpus.topology,
            cpu_policy,
            cpu_mix: raw.cpus.mix,
            cpu_jobs,
            total_memory_mib,
            reserve_memory_mib,
            sizes,
            tla: raw.tla,
            contact,
            history,
            disk,
            metrics: raw.metrics,
            retention: raw.retention.parse()?,
            storage: raw.storage,
            logs: raw.logs,
            tools,
            image_keep_versions,
            image_keep_base_versions,
            image_sweep_interval_secs,
            image_count_warn: raw
                .image_count_warn
                .unwrap_or_else(default_image_count_warn),
            image_inspect_batch: raw
                .image_inspect_batch
                .unwrap_or_else(default_image_inspect_batch),
            image_job_min_age_secs,
            image_prepared_min_age_secs,
            image_teardown_grace_secs,
            forges,
            manager_credential_file: raw.manager_credential_file,
            update: raw.update,
            container_memory_cap_mib,
            exclusive_container_memory_cap_mib,
            build,
            may_borrow_tla: raw.container.may_borrow_tla,
            borrow_tla_max_cpus: raw.container.borrow_tla_max_cpus,
            tests_pool,
            admit_by_history: raw.admit_by_history,
            admit_by_load: raw.admit_by_load,
            admission: raw.admission,
            lend_tla_as_pool: raw.lend_tla_as_pool,
            lend_ci_as_pool: raw.lend_ci_as_pool,
            freeze_on_overload: raw.freeze_on_overload,
            overload_freeze: raw.overload_freeze,
            critical: raw.critical,
            placement: raw.placement,
            auth: raw.auth,
        })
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
        let Some(running_ms) = last_running_ms else {
            return Size::Small;
        };
        let required = running_ms.saturating_mul(u64::from(self.tla.history_factor));
        Size::ALL
            .into_iter()
            .find(|size| self.size(*size).time_cap_secs.saturating_mul(1000) >= required)
            .unwrap_or(Size::Big)
    }
}

/// Refuse a CPU id that is listed twice; both lists are sorted.
fn check_distinct(tla: &[CpuId], general: &[CpuId]) -> Result<(), ConfigError> {
    let mut all: Vec<CpuId> = tla.iter().chain(general).copied().collect();
    all.sort_unstable();
    match all.windows(2).find(|pair| pair.first() == pair.get(1)) {
        Some(pair) => Err(ConfigError::CpuListedTwice(
            pair.first().copied().unwrap_or_default(),
        )),
        None => Ok(()),
    }
}

/// Name the key a unit error came from.
fn unit<T>(field: &str, result: Result<T, UnitError>) -> Result<T, ConfigError> {
    result.map_err(|source| ConfigError::Unit {
        field: field.to_owned(),
        source,
    })
}

/// The contact times: the defaults with the config's fields laid over them, each above zero.
fn contact_policy(raw: RawContact) -> Result<ContactPolicy, ConfigError> {
    let mut policy = ContactPolicy::default();
    for (key, text, secs) in [
        (
            "silent_after",
            raw.silent_after,
            &mut policy.silent_after_secs,
        ),
        ("down_after", raw.down_after, &mut policy.down_after_secs),
        ("lost_grace", raw.lost_grace, &mut policy.lost_grace_secs),
    ] {
        if let Some(text) = text {
            *secs = unit(&format!("contact.{key}"), parse_duration_secs(&text))?;
        }
        if *secs == 0 {
            return Err(ConfigError::ZeroContact(key));
        }
    }
    Ok(policy)
}

/// The history limits: the defaults with the config's fields laid over them, each above zero.
fn history_policy(raw: RawHistory) -> Result<HistoryPolicy, ConfigError> {
    let mut policy = HistoryPolicy::default();
    if let Some(keep) = raw.keep_runs {
        policy.keep_runs = keep;
    }
    if let Some(text) = raw.max_disk {
        policy.max_disk_mib = unit("history.max_disk", parse_memory_mib(&text))?;
    }
    for (key, zero) in [
        ("keep_runs", policy.keep_runs == 0),
        ("max_disk", policy.max_disk_mib == 0),
    ] {
        if zero {
            return Err(ConfigError::ZeroHistory(key));
        }
    }
    Ok(policy)
}

/// The disk floor: the defaults with the config's fields laid over them.
fn disk_policy(raw: RawDisk) -> Result<DiskPolicy, ConfigError> {
    let mut policy = DiskPolicy::default();
    if let Some(text) = raw.min_free {
        policy.min_free_mib = unit("disk.min_free", parse_memory_mib(&text))?;
    }
    if let Some(percent) = raw.min_free_percent {
        policy.min_free_percent = percent;
    }
    if let Some(device) = raw.device {
        if device.is_empty()
            || !device
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err(ConfigError::BadDisk("device", "a block device name"));
        }
        policy.device = Some(device);
    }
    if let Some(warn) = raw.daily_write_warn {
        policy.daily_write_warn = warn;
    }
    for (index, mount) in raw.storage_mounts.iter().enumerate() {
        if !mount.host.is_absolute()
            || !mount.container.is_absolute()
            || [&mount.host, &mount.container].iter().any(|path| {
                path.components()
                    .any(|part| matches!(part, std::path::Component::ParentDir))
            })
            || raw
                .storage_mounts
                .iter()
                .take(index)
                .any(|other| other.host == mount.host || other.container == mount.container)
        {
            return Err(ConfigError::BadDisk(
                "storage_mounts",
                "absolute and distinct paths",
            ));
        }
    }
    policy.storage_mounts = raw.storage_mounts;
    if policy.min_free_mib == 0 {
        return Err(ConfigError::BadDisk("min_free", "above zero"));
    }
    if policy.min_free_percent > 100 {
        return Err(ConfigError::BadDisk("min_free_percent", "at most 100"));
    }
    Ok(policy)
}

/// A size's defaults, which a `[sizes.<name>]` table overrides field by field.
fn default_spec(size: Size) -> SizeSpec {
    let (cpus, memory_gib, time_cap_secs, may_borrow) = match size {
        Size::Small => (4, 20, 5 * 60, true),
        Size::Medium => (8, 45, 30 * 60, true),
        Size::Big => (16, 90, 3 * 3600, false),
    };
    SizeSpec {
        cpus,
        memory_mib: memory_gib * 1024,
        time_cap_secs,
        may_borrow,
        disk_cap_mib: None,
    }
}

/// A size's spec: its defaults with the config's fields laid over them.
fn size_spec(size: Size, raw: Option<RawSize>) -> Result<SizeSpec, ConfigError> {
    let raw = raw.unwrap_or_default();
    let mut spec = default_spec(size);
    let field = |key: &str| format!("sizes.{}.{key}", size.name());
    if let Some(cpus) = raw.cpus {
        spec.cpus = cpus;
    }
    if let Some(memory) = raw.memory {
        spec.memory_mib = unit(&field("memory"), parse_memory_mib(&memory))?;
    }
    if let Some(time_cap) = raw.time_cap {
        spec.time_cap_secs = unit(&field("time_cap"), parse_duration_secs(&time_cap))?;
    }
    if let Some(may_borrow) = raw.may_borrow {
        spec.may_borrow = may_borrow;
    }
    if let Some(disk_cap) = raw.disk_cap {
        spec.disk_cap_mib = Some(unit(&field("disk_cap"), parse_memory_mib(&disk_cap))?);
    }
    for (key, zero) in [
        ("cpus", spec.cpus == 0),
        ("memory", spec.memory_mib == 0),
        ("disk_cap", spec.disk_cap_mib == Some(0)),
    ] {
        if zero {
            return Err(ConfigError::ZeroSize {
                size: size.name(),
                field: key,
            });
        }
    }
    Ok(spec)
}

//! Host admission, history, and overload-freeze policies.
//! Parses aging reservations and supplies validated policy defaults.

use super::{unit, ConfigError};
use crate::units::parse_duration_secs;
use serde::{Deserialize, Serialize};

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
pub(super) fn read_saved_admit_by_load<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<AdmitByLoad, D::Error> {
    let mut fields = toml::Table::deserialize(deserializer)?;
    fields.remove("overbook_cap");
    fields.try_into().map_err(serde::de::Error::custom)
}

// Only operator input warrants a deprecation notice, not restored snapshots.
pub(super) fn read_operator_admit_by_load<'de, D: serde::Deserializer<'de>>(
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

pub(super) fn read_admission<'de, D: serde::Deserializer<'de>>(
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
    pub(super) fn validate(&self) -> Result<(), ConfigError> {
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
    pub(super) fn validate(&self) -> Result<(), ConfigError> {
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

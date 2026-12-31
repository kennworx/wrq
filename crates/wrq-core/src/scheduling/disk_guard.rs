//! The free-space guard of a host: the floor under which the ledger admits no new job, and the
//! free space a runner measured on one filesystem (book: `operating/scheduling.md`).

use serde::{Deserialize, Serialize};

/// The host-config floor of free disk space: the larger of `min_free_mib` and `min_free_percent`
/// of the filesystem's size.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskPolicy {
    /// The least free space, in MiB.
    pub min_free_mib: u64,
    /// The least free space, in percent of the filesystem's size.
    pub min_free_percent: u64,
    /// Block device name beneath `/sys/block`, or none to disable write sampling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// Daily write warning threshold, in decimal TB.
    #[serde(default = "default_daily_write_warn")]
    pub daily_write_warn: u64,
    /// Host paths and their read-only equivalents visible inside the runner.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub storage_mounts: Vec<StorageMount>,
}

/// A host storage path and its equivalent in the runner's filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageMount {
    /// Absolute path on the Docker host.
    pub host: std::path::PathBuf,
    /// Absolute path visible to the runner.
    pub container: std::path::PathBuf,
}

const fn default_daily_write_warn() -> u64 {
    6
}

impl Default for DiskPolicy {
    fn default() -> Self {
        Self {
            min_free_mib: 50 * 1024,
            min_free_percent: 10,
            device: None,
            daily_write_warn: default_daily_write_warn(),
            storage_mounts: Vec::new(),
        }
    }
}

impl DiskPolicy {
    /// The free bytes a filesystem of `total_bytes` must keep.
    #[must_use]
    pub const fn floor_bytes(&self, total_bytes: u64) -> u64 {
        let fixed = self.min_free_mib.saturating_mul(1024 * 1024);
        let share = total_bytes.saturating_mul(self.min_free_percent) / 100;
        if fixed > share {
            fixed
        } else {
            share
        }
    }

    /// Whether `space` has less free than the floor.
    #[must_use]
    pub const fn short(&self, space: &DiskSpace) -> bool {
        space.free_bytes < self.floor_bytes(space.total_bytes)
    }
}

/// A runner's latest configured device-write readings, before applying the host warning threshold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiskWriteReading {
    /// Block device name.
    pub device: String,
    /// UTC timestamp of the latest successful device sample.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::policy::unix_millis::optional_utc_text"
    )]
    pub sampled_at: Option<crate::UnixMillis>,
    /// Known bytes attributed to the current UTC day.
    pub written_today_bytes: Option<u64>,
    /// Known bytes in the approximate sample-aligned 24-hour window.
    pub written_24h_bytes: Option<u64>,
    /// Actual duration of the sample-aligned window.
    #[serde(default, with = "crate::duration_text::optional")]
    pub window: Option<std::time::Duration>,
    /// Whether that window is approximate.
    pub approximate: Option<bool>,
}

/// Logical file bytes in the state volume, grouped by kind.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateVolumeSize {
    /// The ledger database and its SQLite sidecars.
    pub database_bytes: u64,
    /// Backup directories and legacy database copies.
    pub backups_bytes: u64,
    /// The attempt tree, including checkpoints and logs.
    pub attempts_bytes: u64,
    /// Stored inputs, both uploads and their extracted trees.
    pub archives_bytes: u64,
    /// The samples database and its SQLite sidecars.
    pub samples_bytes: u64,
    /// The scan did not finish; these figures cover only the files it visited.
    pub partial: bool,
    /// Names of truncated kinds with a subtotal ("partial") or without one ("unknown").
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub incomplete: std::collections::BTreeMap<String, String>,
}

/// What a runner measured on one filesystem, in bytes. `filesystem` is the device it reports, so
/// the state directory and the Docker root on one device are one entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSpace {
    /// The device or volume name `df` gives.
    pub filesystem: String,
    /// The bytes available to a new write.
    pub free_bytes: u64,
    /// The size of the filesystem.
    pub total_bytes: u64,
}

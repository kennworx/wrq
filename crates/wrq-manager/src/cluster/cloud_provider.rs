//! Cloud provider interface for elastic host groups (`list`, `create`, `delete`).
//!
//! Concrete backends (such as [`crate::gce_provider::GceProvider`]) implement [`CloudProvider`]
//! so the coordinator's elastic reconciler stays decoupled from cloud-specific APIs.

use crate::pool_config::ElasticGroupConfig;
use anyhow::{ensure, Result};

/// Observed lifecycle state of a cloud VM instance reported by a [`CloudProvider`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudInstanceStatus {
    /// Instance is being provisioned, staged, or created by the cloud provider.
    Booting,
    /// Instance is running in the cloud.
    Running,
    /// Instance is stopping or suspending.
    Stopping,
    /// Instance is already being deleted or abandoned by the cloud provider.
    Deleting,
    /// Instance is stopped or terminated.
    Terminated,
    /// Provider returned an unrecognized status string.
    Unknown,
}

impl CloudInstanceStatus {
    /// Whether this instance counts toward current live capacity (not deleting or terminated).
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(self, Self::Booting | Self::Running)
    }

    /// Whether this instance is already being deleted by the cloud provider.
    #[must_use]
    pub const fn is_deleting(self) -> bool {
        matches!(self, Self::Deleting)
    }

    /// Whether this instance is no longer running in the cloud (`Terminated`).
    #[must_use]
    pub const fn is_terminated(self) -> bool {
        matches!(self, Self::Terminated)
    }
}

/// One cloud instance belonging to an `[[elastic]]` group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudInstance {
    /// Cloud instance name (matches the enrolled host name in wrq).
    pub name: String,
    /// Current provider-reported lifecycle status.
    pub status: CloudInstanceStatus,
}

/// Narrow cloud provider interface for elastic host scaling.
pub trait CloudProvider: Send + Sync {
    /// List current cloud instances belonging to `group`.
    fn list(&self, group: &ElasticGroupConfig) -> Result<Vec<CloudInstance>>;

    /// Grow `group` toward `desired_size` (must not exceed `group.max_hosts`).
    fn create(&self, group: &ElasticGroupConfig, desired_size: u32) -> Result<()>;

    /// Delete the exact named `instances` from `group` without blindly shrinking other hosts.
    fn delete(&self, group: &ElasticGroupConfig, instances: &[String]) -> Result<()>;
}

/// Validate that a cloud resource segment (project, zone, MIG, or instance name) is safe for URL
/// and API paths without traversal or empty values.
pub(crate) fn validate_resource_segment(label: &str, value: &str) -> Result<()> {
    ensure!(!value.is_empty(), "cloud {label} must not be empty");
    ensure!(
        value.len() <= 253
            && value != "."
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
            && !value.contains(".."),
        "cloud {label} contains invalid characters"
    );
    Ok(())
}

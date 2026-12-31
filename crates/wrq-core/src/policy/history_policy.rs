//! How much run history a host keeps: the last runs of each key, and the disk all of it may use.
//! See the book's `using/jobs.md` and the coordinator's `history` module for how it is applied.

use serde::{Deserialize, Serialize};

/// The host-config limits of the run history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPolicy {
    /// How many of the newest runs of each key are kept; the latest complete run and the longest
    /// run are kept besides.
    pub keep_runs: u32,
    /// The most disk the stored entries and series may use together, in MiB.
    pub max_disk_mib: u64,
}

impl Default for HistoryPolicy {
    fn default() -> Self {
        Self {
            keep_runs: 50,
            max_disk_mib: 1024,
        }
    }
}

impl HistoryPolicy {
    /// The disk cap, in bytes.
    #[must_use]
    pub const fn max_bytes(&self) -> u64 {
        self.max_disk_mib.saturating_mul(1024 * 1024)
    }
}

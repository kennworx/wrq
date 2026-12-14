use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A host's image inventory at sweep time, less the removals the engine confirmed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageReport {
    /// Distinct image IDs, including untagged images.
    pub count: u64,
    /// Count carrying `wrq.managed=true`.
    pub wrq_count: u64,
    /// Sum of inspected sizes, potentially counting shared layers more than once.
    pub total_bytes: u64,
    /// The configured count above which to warn.
    pub count_warn: u64,
    /// Whether the count exceeds the configured threshold.
    pub warn: bool,
    /// Start of the reported sweep (Unix milliseconds).
    pub sweep_ms: u64,
    /// Removals confirmed by the engine in this sweep.
    pub removed: u64,
    /// Counts of images kept, by reason.
    pub kept: BTreeMap<String, u64>,
    /// Remaining images without a repository tag, when reported by the runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dangling: Option<u64>,
    /// Consecutive over-limit sweeps that completed without a confirmed removal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_progress_passes: Option<u64>,
    /// Why the sweep stopped early, if it did not complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sweep_error: Option<String>,
}

//! Retention facts for a selected historical attempt. Pool callers must first confirm that the
//! owning runner is reachable and the snapshot is fresh; a cached file alone proves neither.
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The owning runner's effective log retention settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// Maximum age of an ended, cleaned attempt before eviction, in seconds.
    pub retention_age_secs: u64,
    /// Below this many free bytes, oldest eligible attempts can be evicted earlier.
    pub disk_floor_bytes: u64,
    /// Maximum retained bytes per attempt log.
    pub log_cap_bytes: usize,
}

impl From<&wrq_runner::RunnerConfig> for RetentionPolicy {
    fn from(config: &wrq_runner::RunnerConfig) -> Self {
        Self {
            retention_age_secs: config.retention_age.as_secs(),
            disk_floor_bytes: config.disk_floor,
            log_cap_bytes: config.log_cap,
        }
    }
}

/// Retention state, independent of the job's outcome.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HistoricalLog {
    /// A snapshot is available; its output may have been bounded.
    Kept {
        /// Whether retained records include an omission marker.
        omitted: bool,
    },
    /// An expiration marker proves the runner evicted the attempt.
    Expired,
    /// No attempt or expiration marker exists (including older records).
    Missing,
    /// The owning runner cannot be reached; cached data is not authoritative.
    Unreachable,
    /// The retained snapshot exceeds the HTTP cache's per-entry limit.
    TooLarge,
    /// The bounded HTTP cache is currently serving another request.
    CacheBusy,
    /// The HTTP cache cannot be accessed safely.
    CacheUnavailable,
}

/// Classify a verified, freshly obtained snapshot. `reachable` must be false if the host cannot
/// be reached; remote callers must not pass true for an unrefreshed cache.
pub fn classify(
    root: &Path,
    job: &crate::Job,
    number: u64,
    reachable: bool,
) -> anyhow::Result<HistoricalLog> {
    anyhow::ensure!(number <= job.attempt_number, "unknown attempt");
    if !reachable {
        return Ok(HistoricalLog::Unreachable);
    }
    match crate::http_logs::open(root, &job.attempt_id_at(number)) {
        Ok(Some(file)) => {
            let mut omitted = false;
            crate::http_logs::scan_reusing(&file, |_, line| {
                omitted |= line.stream == wrq_runner::Stream::Marker;
                Ok(())
            })?;
            Ok(HistoricalLog::Kept { omitted })
        }
        Ok(None) => Ok(HistoricalLog::Missing),
        Err(error) if error.is::<crate::http_logs::Expired>() => Ok(HistoricalLog::Expired),
        Err(error) => Err(error),
    }
}

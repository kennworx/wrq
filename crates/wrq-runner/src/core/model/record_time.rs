//! Numeric encodings for the manager's stored summaries.
//! These fields stay independent of the wire's UTC and duration strings.

use super::{AttemptEnd, EndReason, FreezeTime, Signal, Step};
use serde::{Deserialize, Serialize};
use wrq_core::UnixMillis;

/// Numeric storage encoding of an attempt's end, independent of the wire format.
#[derive(Serialize, Deserialize)]
#[serde(remote = "AttemptEnd")]
pub struct StoredAttemptEnd {
    attempt: u32,
    exit_code: Option<i64>,
    signal: Signal,
    oom_killed: bool,
    error: Option<String>,
    reason: EndReason,
    ran_s: u64,
    #[serde(default)]
    started_at: Option<UnixMillis>,
    #[serde(default)]
    ended_at: Option<UnixMillis>,
    #[serde(default)]
    waited_s: Option<u64>,
}

/// Numeric storage encoding of an attempt's overload freeze clock.
#[derive(Serialize, Deserialize)]
#[serde(remote = "FreezeTime")]
pub struct StoredFreezeTime {
    since_ms: Option<u64>,
    total_ms: u64,
    #[serde(default)]
    last_unfreeze_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    control_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed_elapsed_ms: Option<u64>,
}

/// Numeric storage encoding of a step's timestamp and marker.
#[derive(Serialize, Deserialize)]
#[serde(remote = "Step")]
pub struct StoredStep {
    timestamp_ms: u64,
    depth: u32,
    name: String,
    status: String,
}

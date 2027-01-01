//! A runner numbers accepted starts before their attempt facts exist. The manager echoes
//! the highest number it has observed so the orphan sweep can distinguish a missing
//! attempt from a newer start that the manager has not seen yet.

use crate::runner::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// The runner instance and highest accept number observed in a retention reply.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    /// The instance id of the runner that numbered the starts.
    pub instance: String,
    /// Every start numbered up to and including this was accepted before the reply.
    pub number: u64,
}

/// One consistent view of the runner's protections, independent of attempt log expiry.
#[derive(Debug, PartialEq, Eq)]
pub struct RetentionState {
    /// The counter never decreases, even when all starts have retired.
    pub highest: u64,
    /// Accepted attempt IDs and their start numbers.
    pub accepted: BTreeMap<String, u64>,
    /// None until the manager sends its first snapshot, which can explicitly be empty.
    pub checkpoint_refs: Option<BTreeSet<String>>,
    /// Attempts the manager still considers live.
    pub live: BTreeSet<String>,
    /// Attempts explicitly released by the manager.
    pub retired: BTreeSet<String>,
    /// The accept sequence covered by the same snapshot.
    pub coverage: Option<Coverage>,
}

/// Durable start evidence and the manager's retention snapshot.
pub trait RetentionStore: Send + Sync {
    /// Protect a start and assign its number atomically. Replays keep their number.
    fn number_start(&self, id: &str) -> Result<u64>;
    /// Check for evidence of a start even when its attempt record is absent.
    fn accepted_start(&self, id: &str) -> Result<bool>;
    /// Read all protections from one snapshot.
    fn retention_state(&self) -> Result<RetentionState>;
    /// Publish all references, retire accepted starts and return the highest number issued.
    fn save_retention(
        &self,
        checkpoint_refs: &BTreeSet<String>,
        live: &BTreeSet<String>,
        retired: &BTreeSet<String>,
        coverage: Option<&Coverage>,
    ) -> Result<u64>;
    /// Release starts confirmed finished without a checkpoint under the archive lock.
    fn release_starts(&self, ids: &[String]) -> Result<()>;
}

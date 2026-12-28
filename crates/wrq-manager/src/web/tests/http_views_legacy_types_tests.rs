// Wire types from runner a03d4760 (before the additive memory split).
// QueueHold, Drain and WaitingNumbers keep the same wire types in the new contract.
use serde::{Deserialize, Serialize};
use wrq_api::types::{Drain, QueueHold, WaitingNumbers};

fn required_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ClientQueueStatus {
    pub version: u32,
    pub jobs: Vec<String>,
    pub logs: Vec<String>,
    pub cursor: u64,
    pub progress: String,
    #[serde(deserialize_with = "required_option")]
    pub error: Option<String>,
    pub code: u8,
    pub tla_policy: (),
    pub runs: (),
    pub series: (),
    #[serde(deserialize_with = "required_option")]
    pub recovering: Option<u64>,
    #[serde(deserialize_with = "required_option")]
    pub queue_hold: Option<QueueHold>,
    #[serde(deserialize_with = "required_option")]
    pub drain: Option<Drain>,
    /// The queue head's full waiting reason on each reported host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_waiting: Option<String>,
    pub switching_to: (),
    pub runner_version: (),
    pub runner_usage: (),
    pub runner_sha256: (),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct LegacyWaiting {
    pub id: String,
    #[serde(deserialize_with = "required_option")]
    pub waiting_for: Option<String>,
    #[serde(deserialize_with = "required_option")]
    pub numbers: Option<WaitingNumbers>,
    #[serde(deserialize_with = "required_option")]
    pub why: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short: Option<String>,
}

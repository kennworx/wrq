//! Steal placeholder lifecycle, priority-tiered random-order entry selection, and executor intake
//! state machine (P4) enforcing `mdbook/reference/peer-contract.md` and `models/peer-steal`.

use crate::{
    archive::{store_archive_bytes, ArchiveLimits},
    peer_blob::{parse_sha256_digest, sha256_bytes, sha256_file, PeerBlobRegistry, VerifiedBlob},
    peer_restricted::{
        validate_restricted_offer, CheckedRestrictedJob, PeerIntakeMode, RestrictedIntakePolicy,
        RestrictedRefusal,
    },
    pool_config::StealConfig,
};
use anyhow::{ensure, Context, Result};
use iroh_base::EndpointId;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
use wrq_api::{
    peer::types::{
        Accepted, Attempt, CompleteReply, CompleteRequest, CompleteStatus, Grant, Kind as PeerKind,
        Offer, Outcome as PeerOutcome, Reason as PeerReason, RefusalDetail, Renew,
        Size as PeerSize, SourceFacts, State as PeerState, Status as PeerStatus,
    },
    types::{PeerQueueEntry, PeerQueueView, StealPlaceholderView},
};
use wrq_core::{JobKind, Pool, UnixMillis};

mod selection;
use selection::checkpoint_key;
pub use selection::{select_steal_candidate, select_steal_candidate_for_sandbox};
mod completion;
mod intake;

/// Maximum grant horizon ahead of current time permitted by `mdbook/reference/peer-contract.md` (60 s).
pub const MAX_PEER_GRANT_AHEAD_MS: u64 = 60_000;
/// Clock error and expiry-stop fencing bound from `mdbook/reference/peer-contract.md` (5 s).
pub const PEER_CLOCK_STOP_BOUND_MS: u64 = 5_000;

/// Lifecycle stage of a durable local steal placeholder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StealPlaceholderStage {
    /// Local host CPUs and MiB are reserved before sending `claim`.
    Reserved,
    /// `claim` sent and granted; waiting for matching `Offer` within `steal_claim_timeout_secs`.
    Claimed,
    /// Matching `Offer` accepted and lease grant installed.
    Accepted,
    /// Fetching and verifying the self-sufficient job archive over `wrq/peer-blob/1`.
    Fetching,
    /// Verified archive admitted and running on the reserved local host.
    Running,
    /// Execution ended and cleanup confirmed; host reservation released.
    Finished,
    /// Released after refusal, claim timeout, cancel, archive failure, lease expiry, or restart.
    Released,
}

impl StealPlaceholderStage {
    /// Wire/UI display string for this stage.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Claimed => "claimed",
            Self::Accepted => "accepted",
            Self::Fetching => "fetching",
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Released => "released",
        }
    }

    /// Whether this placeholder still holds local host ledger CPUs and MiB.
    #[must_use]
    pub const fn holds_capacity(self) -> bool {
        matches!(
            self,
            Self::Reserved | Self::Claimed | Self::Accepted | Self::Fetching | Self::Running
        )
    }
}

/// Durable local steal placeholder reserving capacity on one local host for a remote peer entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StealPlaceholder {
    /// Unique local placeholder identity.
    pub placeholder_id: String,
    /// Authenticated owner peer `EndpointId` string.
    pub peer_id: String,
    /// Operator display name for the owner peer.
    pub peer_name: String,
    /// Opaque entry identity from the owner's `queue_sync`.
    pub entry_id: String,
    /// Canonical project display string (forge URL + path, or bare project name).
    pub project: String,
    /// Job display name.
    pub job_name: String,
    /// Optional branch display name.
    pub branch: Option<String>,
    /// Job kind (`Container` in v1).
    pub kind: PeerKind,
    /// Target platform.
    pub platform: String,
    /// Local host holding the ledger reservation.
    pub host: String,
    /// Reserved CPUs on `host`.
    pub cpus: u32,
    /// Reserved memory in MiB on `host`.
    pub memory_mib: u64,
    /// Job timeout cap in seconds.
    pub timeout_secs: u64,
    /// Current lifecycle stage.
    pub stage: StealPlaceholderStage,
    /// Claim identity returned by the owner when `Claimed`.
    pub claim_id: Option<String>,
    /// Bound attempt identity once `Offer` is accepted.
    pub attempt: Option<Attempt>,
    /// Unix milliseconds when `Claimed` began (for `steal_claim_timeout_secs`).
    pub claimed_at_ms: Option<u64>,
    /// Physical CPU IDs reserved in the local host ledger.
    pub cpu_ids: Vec<u32>,
}

/// Candidate selected from fresh peer queues by `[steal_priority]` and random tie-breaking.
#[derive(Clone, Debug, PartialEq)]
pub struct StealCandidate {
    /// Owner peer `EndpointId` string.
    pub peer_id: String,
    /// Owner peer display name.
    pub peer_name: String,
    /// Matching peer queue entry.
    pub entry: PeerQueueEntry,
    /// Eligible local host with free capacity and no waiting local jobs.
    pub host: String,
    /// Resolved `[steal_priority]` score for `entry.project`.
    pub priority: i32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ImmutableOfferFacts {
    claim_id: Option<String>,
    kind: PeerKind,
    size: Option<PeerSize>,
    platform: String,
    cpus: u32,
    memory_mib: u64,
    archive_hash: String,
    source: SourceFacts,
}

impl ImmutableOfferFacts {
    fn from_offer(offer: &Offer) -> Self {
        Self {
            claim_id: offer.claim_id.clone(),
            kind: offer.kind.clone(),
            size: offer.size.clone(),
            platform: offer.platform.clone(),
            cpus: offer.cpus,
            memory_mib: offer.memory_mib,
            archive_hash: offer.archive_hash.clone(),
            source: offer.source.clone(),
        }
    }
}

stored_record! {
    {
        /// Durable executor-side record of an accepted peer attempt and its lease state.
        #[derive(Clone, Debug, PartialEq)]
    }
    pub struct ExecutorAttemptRecord as StoredExecutorAttemptRecord : "ExecutorAttemptRecord" {
        /// Authenticated owner `EndpointId` string.
        pub owner_id: String,
        /// Bound attempt and lease identity.
        pub attempt: Attempt,
        /// Local steal placeholder identity backing this attempt.
        pub placeholder_id: String,
        /// Opaque host identity disclosed to the owner (never the raw local hostname).
        pub host_id: String,
        /// Local executing host name.
        pub local_host: String,
        /// Current contract state (`Leased`, `Running`, `Cancelling`, `Finished`, `Lost`).
        pub state: PeerState,
        /// Currently held lease grant.
        ~[serde(with = "crate::db_records")]
        pub held_grant: Grant,
        /// Job timeout cap in seconds from the placeholder.
        pub timeout_secs: u64,
        /// Cumulative job-timeout deadline (`accepted_at_ms + timeout_secs * 1000`).
        #[serde(default)]
        pub max_expires_at_ms: UnixMillis,
        facts: ImmutableOfferFacts,
        /// Terminal execution outcome when `state == PeerState::Finished`.
        pub outcome: Option<PeerOutcome>,
        /// Checked restricted-intake values bound at admission (post-cutover P6 only).
        #[serde(default)]
        pub restricted_job: Option<CheckedRestrictedJob>,
    }
}

stored_record! {
    {
        /// Durable record of a definitive `Offer` refusal carrying its `decision_grant`.
        #[derive(Clone, Debug, PartialEq)]
    }
    pub struct DefinitiveRefusal as DefinitiveRefusalRecord : "DefinitiveRefusal" {
        /// Authenticated owner `EndpointId` string.
        pub owner_id: String,
        /// Refused attempt identity.
        pub attempt: Attempt,
        /// Bounded refusal reason.
        pub reason: PeerReason,
        /// Grant recorded with the definitive refusal decision.
        ~[serde(with = "crate::db_records")]
        pub decision_grant: Grant,
        facts: ImmutableOfferFacts,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "CompleteRequest")]
struct CompleteRequestRecord {
    attempt: Attempt,
    #[serde(with = "crate::db_records")]
    grant: Grant,
    outcome: PeerOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    log_blob_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    log_blob_bytes: Option<u64>,
}

stored_record! {
    {
        /// Durably retained pre-expiry completion waiting for `complete` acknowledgement from the owner.
        #[derive(Clone, Debug, PartialEq)]
    }
    pub struct RetainedCompletion as RetainedCompletionRecord : "RetainedCompletion" {
        /// Authenticated owner `EndpointId` string.
        pub owner_id: String,
        /// `complete` RPC payload pushed on completion and reconnect reconciliation.
        ~[serde(with = "CompleteRequestRecord")]
        pub request: CompleteRequest,
        /// Local path of the bounded final job log blob (for `PeerBlobRegistry` authorization).
        pub log_blob_path: Option<PathBuf>,
        /// Unix milliseconds when execution finished.
        pub finished_at_ms: u64,
    }
}

stored_record! {
    {
        /// Durable executor-side state for steal placeholders, accepted peer attempts, definitive refusals,
        /// and retained completions.
        #[derive(Clone, Debug, Default, PartialEq)]
    }
    pub struct PeerExecutorState as PeerExecutorStateRecord : "PeerExecutorState" {
        /// Local mgr identity string (used to derive opaque `host_id` values).
        #[serde(default)]
        pub local_mgr_id: String,
        /// One-way per-receiver intake mode (`Ordinary` or `Restricted`).
        #[serde(default)]
        intake_mode: PeerIntakeMode,
        /// Steal placeholders keyed by `placeholder_id`.
        #[serde(default)]
        pub placeholders: BTreeMap<String, StealPlaceholder>,
        /// Accepted attempts keyed by `"{owner_id}:{attempt_id}:{lease_id}"`.
        #[serde(default)]
        ~[serde(with = "crate::db_records::map")]
        pub attempts: BTreeMap<String, ExecutorAttemptRecord>,
        /// Definitive `Offer` refusals keyed by `"{owner_id}:{attempt_id}:{lease_id}"`.
        #[serde(default)]
        ~[serde(with = "crate::db_records::map")]
        pub refusals: BTreeMap<String, DefinitiveRefusal>,
        /// Durably retained pre-expiry completions keyed by `"{owner_id}:{attempt_id}"`.
        #[serde(default)]
        ~[serde(with = "crate::db_records::map")]
        pub retained_completions: BTreeMap<String, RetainedCompletion>,
        /// Local host pins for paused `tla`/`quint` checkpoints keyed by `"{owner_id}:{entry_id}"`.
        #[serde(default)]
        pub checkpoint_hosts: BTreeMap<String, String>,
    }
}

fn attempt_key(owner: EndpointId, attempt: &Attempt) -> String {
    format!("{owner}:{}:{}", attempt.attempt_id, attempt.lease_id)
}

fn completion_key(owner: EndpointId, attempt_id: &str) -> String {
    format!("{owner}:{attempt_id}")
}

fn opaque_host_id(local_mgr_id: &str, host: &str) -> String {
    let digest = wrq_core::sha256(format!("{local_mgr_id}:{host}").as_bytes());
    digest.chars().take(16).collect()
}

impl PeerExecutorState {
    /// Create empty executor state bound to `local_mgr_id`.
    #[must_use]
    pub fn new(local_mgr_id: impl Into<String>) -> Self {
        Self {
            local_mgr_id: local_mgr_id.into(),
            ..Self::default()
        }
    }

    /// Total CPUs currently held across all live steal placeholders.
    #[must_use]
    pub fn active_steal_cpus(&self) -> u32 {
        self.placeholders
            .values()
            .filter(|ph| ph.stage.holds_capacity())
            .fold(0u32, |acc, ph| acc.saturating_add(ph.cpus))
    }

    /// Whether a live steal placeholder already reserves capacity for `(peer_id, entry_id)`.
    #[must_use]
    pub fn has_live_placeholder_for(&self, peer_id: &str, entry_id: &str) -> bool {
        self.placeholders
            .values()
            .any(|ph| ph.stage.holds_capacity() && ph.peer_id == peer_id && ph.entry_id == entry_id)
    }

    /// Return the local executing host pinned to a paused `tla`/`quint` checkpoint for
    /// `(owner_id, entry_id)`, if any.
    #[must_use]
    pub fn checkpoint_host_for(&self, owner_id: &str, entry_id: &str) -> Option<&str> {
        self.checkpoint_hosts
            .get(&checkpoint_key(owner_id, entry_id))
            .map(String::as_str)
    }

    /// Current one-way per-receiver peer intake mode (`Ordinary` or `Restricted`).
    #[must_use]
    pub const fn intake_mode(&self) -> PeerIntakeMode {
        self.intake_mode
    }

    /// Perform a one-way per-receiver cutover from ordinary peer intake to restricted guest intake
    /// (`mdbook/reference/guest-job-sandbox.md`). Fails if any ordinary peer attempt or steal placeholder is
    /// still active; idempotent once cut over.
    pub fn cut_over_to_restricted(&mut self) -> Result<()> {
        if self.intake_mode == PeerIntakeMode::Restricted {
            return Ok(());
        }
        ensure!(
            self.placeholders
                .values()
                .all(|ph| !ph.stage.holds_capacity()),
            "cannot cut over to restricted intake while steal placeholders are still active"
        );
        ensure!(
            self.attempts
                .values()
                .all(|a| matches!(a.state, PeerState::Finished | PeerState::Lost)),
            "cannot cut over to restricted intake while ordinary peer attempts are still active"
        );
        self.intake_mode = PeerIntakeMode::Restricted;
        Ok(())
    }
}

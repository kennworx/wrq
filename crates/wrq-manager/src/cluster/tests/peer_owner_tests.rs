//! Gate tests for P5 owner hand-over, stolen-job sync, double-claim races, 15 s renewals,
//! `deadline - 5 s` fencing, 90 s connectivity-loss timeout, per-peer failure cap, reconnect
//! `complete` accept-vs-reject reconciliation, owner-site outcome/log storage, and `spill_order`.

use crate::{
    peer_blob::{sha256_bytes, PeerBlobRegistry},
    peer_owner::{
        accept_peer_complete, settle_stolen_job_on_owner, ClaimableJobMeta, OwnerJobSyncPhase,
        OwnerRenewalAction, PeerOwnerState,
    },
    peer_queue_sync::{
        opaque_entry_id, OwnerQueueCandidate, PeerQueuePublisher, PeerQueueSyncConfig,
    },
    pool_config::{load_configured_pool, ElasticGroupConfig, SpillDestination},
    Job, Manager, Source, SqliteStore,
};
use iroh_base::SecretKey;
use std::{collections::BTreeSet, fs, path::PathBuf};
use tempfile::TempDir;
use wrq_api::peer::types::{
    Accepted, ClaimRefusalReason, ClaimRequest, CompleteRequest, CompleteStatus, Kind as PeerKind,
    Outcome as PeerOutcome, Reason as PeerReason, RefusalDetail,
};
use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger, Pool, PoolHost, PoolJob};
use wrq_runner::{Outcome, Phase};

fn claimable(job_id: &str, archive_path: PathBuf, archive_hash: String) -> ClaimableJobMeta {
    ClaimableJobMeta {
        candidate: OwnerQueueCandidate {
            job_id: job_id.into(),
            project: "https://github.com/martynovs/wrq".into(),
            job_name: "gate".into(),
            branch: Some("main".into()),
            kind: PeerKind::Container,
            platform: "linux/amd64".into(),
            cpus: 2,
            memory_mib: 2048,
            timeout_secs: 600,
            wait_secs: 40,
            is_forge: false,
            privileged: false,
            requires_host_local: false,
            pinned: false,
            held: false,
        },
        archive_hash,
        archive_path,
        project_selector: "sel-p".into(),
        job_selector: "sel-j".into(),
    }
}

include!("peer_owner_tests/claims.rs");
include!("peer_owner_tests/completion.rs");
include!("peer_owner_tests/spill_order.rs");
include!("peer_owner_tests/policy_and_outcomes.rs");

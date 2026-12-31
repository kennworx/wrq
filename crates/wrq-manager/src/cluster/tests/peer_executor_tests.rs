//! Gate tests for P4 steal placeholders, priority-tiered random-order entry selection,
//! local ledger reservation respect, executor intake contract rules (`mdbook/reference/peer-contract.md`),
//! self-sufficient archive unpack & execution, durable completion retention + restart recovery,
//! `/api/v1/status` display, and end-to-end `PeerLink` RPC + blob transfer round trips.

use crate::{
    archive::ArchiveLimits,
    peer_blob::{sha256_bytes, PeerBlobLimits, PeerBlobRegistry, PeerBlobStore},
    peer_executor::{select_steal_candidate, PeerExecutorState, StealPlaceholderStage},
    peer_link::{PeerHandler, PeerLink, PEER_CALL_FAILED},
    pool_config::{load_configured_pool, IrohRelayConfig, StealConfig},
    Manager, SqliteStore,
};
use anyhow::{bail, Result};
use flate2::{write::GzEncoder, Compression};
use iroh_base::{EndpointId, SecretKey};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use wrq_api::{
    peer::types::{
        Accepted, Attempt, ClaimRefusalReason, ClaimReply, ClaimRequest, CompleteReply,
        CompleteRequest, CompleteStatus, Grant, Kind as PeerKind, Offer, Outcome as PeerOutcome,
        PolicySummary, QueueSyncAck, QueueSyncPush, Reason as PeerReason, RefusalDetail, Renew,
        SourceFacts, State as PeerState, Status as PeerStatus,
    },
    types::{PeerQueueEntry, PeerQueueView},
};
use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger, Pool, PoolHost, PoolJob};

fn local_pool_4cpu() -> Pool {
    let cfg = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let host = PoolHost {
        name: "local-1".into(),
        context: "local".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(cfg),
        volumes: BTreeSet::new(),
        available: true,
    };
    Pool::new(vec![host], 100).unwrap()
}

fn entry(id: &str, project: &str, cpus: u32, memory_mib: u64, timeout_secs: u64) -> PeerQueueEntry {
    PeerQueueEntry {
        entry_id: id.into(),
        project: project.into(),
        job_name: format!("job-{id}"),
        branch: Some("main".into()),
        kind: "container".into(),
        platform: "linux/amd64".into(),
        cpus,
        memory_mib,
        timeout_secs,
        wait_secs: 20,
    }
}

fn sample_offer(
    claim_id: Option<&str>,
    attempt_id: &str,
    lease_id: &str,
    seq: u64,
    expires_at_ms: u64,
    archive_hash: &str,
) -> Offer {
    Offer {
        attempt: Attempt {
            attempt_id: attempt_id.into(),
            lease_id: lease_id.into(),
        },
        grant: Grant {
            sequence: seq,
            expires_at: wrq_core::UnixMillis::from_millis(expires_at_ms)
                .to_utc_text()
                .unwrap(),
        },
        claim_id: claim_id.map(str::to_owned),
        kind: PeerKind::Container,
        size: None,
        platform: "linux/amd64".into(),
        cpus: 2,
        memory_mib: 2048,
        source: SourceFacts {
            project_selector: "sel-p".into(),
            job_selector: "sel-j".into(),
            privileged: false,
            forge: None,
        },
        archive_hash: archive_hash.into(),
    }
}

fn build_self_sufficient_tar_gz() -> Vec<u8> {
    let enc = GzEncoder::new(Vec::new(), Compression::default());
    let mut tar = tar::Builder::new(enc);
    for (name, body) in [
        (
            "docker-compose.yml",
            b"services:\n  app:\n    build: .\n    command: [\"echo\", \"ok\"]\n".as_slice(),
        ),
        (
            "Dockerfile",
            b"FROM mirror.gcr.io/library/debian:bookworm-slim\n".as_slice(),
        ),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, body).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

include!("peer_executor_tests/selection.rs");
include!("peer_executor_tests/intake.rs");
include!("peer_executor_tests/peer_link.rs");

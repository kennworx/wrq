//! Gate tests for P6 restricted peer intake, one-way per-receiver cutover, sandbox host
//! eligibility, strict data-only Compose YAML validation, and refusal sanitization.

use crate::{
    peer_blob::{sha256_bytes, PeerBlobRegistry},
    peer_executor::{
        select_steal_candidate, select_steal_candidate_for_sandbox, PeerExecutorState,
    },
    peer_restricted::{
        validate_restricted_offer, PeerIntakeMode, RestrictedIntakePolicy, MAX_RESTRICTED_ARGS,
        MAX_RESTRICTED_COMPOSE_BYTES, MAX_RESTRICTED_ENV_VARS, MAX_RESTRICTED_STRING_LEN,
        MAX_RESTRICTED_VOLUMES,
    },
    pool_config::{load_configured_pool, StealConfig},
};
use iroh_base::SecretKey;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
use tempfile::TempDir;
use wrq_api::{
    peer::types::{
        Attempt, Grant, Kind as PeerKind, Offer, Outcome as PeerOutcome, Reason as PeerReason,
        SourceFacts,
    },
    types::{PeerQueueEntry, PeerQueueView},
};
use wrq_core::{HostConfig, JobKind, Ledger, Pool, PoolHost};

const APPROVED_IMAGE: &str = "mirror.gcr.io/library/alpine@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn test_policy() -> RestrictedIntakePolicy {
    let mut approved_images = BTreeMap::new();
    approved_images.insert(
        "linux/amd64".to_owned(),
        BTreeSet::from([APPROVED_IMAGE.to_owned()]),
    );
    RestrictedIntakePolicy {
        approved_images,
        sandbox_hosts: BTreeSet::from(["sandbox-1".to_owned()]),
        max_cpus: 4,
        max_memory_mib: 4096,
        max_timeout_secs: 600,
    }
}

fn valid_compose() -> String {
    format!(
        concat!(
            "services:\n",
            "  job:\n",
            "    image: \"{img}\"\n",
            "    command:\n",
            "      - /usr/bin/env\n",
            "      - --\n",
            "      - test\n",
            "    environment:\n",
            "      RUST_BACKTRACE: \"1\"\n",
            "      MODE: \"ci\"\n",
            "    volumes:\n",
            "      - type: volume\n",
            "        source: work_dir\n",
            "        target: /scratch/work_dir\n",
            "volumes:\n",
            "  work_dir: {{}}\n",
        ),
        img = APPROVED_IMAGE
    )
}

fn make_offer(claim_id: &str, attempt_id: &str) -> Offer {
    Offer {
        attempt: Attempt {
            attempt_id: attempt_id.into(),
            lease_id: "lease-1".into(),
        },
        grant: Grant {
            sequence: 1,
            expires_at: wrq_core::UnixMillis::from_millis(60_000)
                .to_utc_text()
                .unwrap(),
        },
        claim_id: Some(claim_id.into()),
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
        archive_hash: sha256_bytes(b"restricted-archive"),
    }
}

fn two_host_pool() -> Pool {
    let cfg = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let ordinary = PoolHost {
        name: "ordinary-1".into(),
        context: "c1".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(cfg.clone()),
        volumes: BTreeSet::new(),
        available: true,
    };
    let sandbox = PoolHost {
        name: "sandbox-1".into(),
        context: "c2".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(cfg),
        volumes: BTreeSet::new(),
        available: true,
    };
    Pool::new(vec![ordinary, sandbox], 100).unwrap()
}

fn peer_view(peer_id: &str, entry_id: &str) -> PeerQueueView {
    PeerQueueView {
        peer_id: peer_id.into(),
        peer_name: "friend".into(),
        stale: false,
        last_fresh_ms: 1_000,
        entries: vec![PeerQueueEntry {
            entry_id: entry_id.into(),
            project: "https://github.com/martynovs/wrq".into(),
            job_name: "gate".into(),
            branch: Some("main".into()),
            kind: "container".into(),
            platform: "linux/amd64".into(),
            cpus: 2,
            memory_mib: 2048,
            timeout_secs: 300,
            wait_secs: 45,
        }],
    }
}

include!("peer_restricted_tests/cutover.rs");
include!("peer_restricted_tests/compose_validation.rs");
include!("peer_restricted_tests/pool_config.rs");

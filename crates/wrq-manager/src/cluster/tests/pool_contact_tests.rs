//! The host-contact state machine applied by the coordinator, against fake runners (no Docker).
use crate::{
    runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners},
    Manager, SqliteStore,
};
use anyhow::{bail, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use wrq_core::{HostState, JobContact, JobId};
use wrq_runner::{Outcome, Phase};

#[path = "elastic_spot_preemption_tests.rs"]
mod elastic_spot_preemption;
#[path = "pool_placement_lease_tests.rs"]
mod placement_lease;

include!("pool_contact_tests/inventory_and_images.rs");
include!("pool_contact_tests/image_fence.rs");
include!("pool_contact_tests/adoption.rs");
include!("pool_contact_tests/host_selection.rs");
include!("pool_contact_tests/fixture.rs");
include!("pool_contact_tests/placement.rs");
include!("pool_contact_tests/intake.rs");
include!("pool_contact_tests/reservation_recovery.rs");
include!("pool_contact_tests/reclaim.rs");
include!("pool_contact_tests/host_loss.rs");
include!("pool_contact_tests/model_fence.rs");
include!("pool_contact_tests/model_replacement.rs");
include!("pool_contact_tests/restart_grace.rs");
include!("pool_contact_tests/reply_identity.rs");
include!("pool_contact_tests/reply_precedence.rs");
include!("pool_contact_tests/log_and_checkpoint_contact.rs");
include!("pool_contact_tests/engine_stall.rs");

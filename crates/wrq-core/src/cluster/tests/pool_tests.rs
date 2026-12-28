use crate::{
    HostChange, HostConfig, HostEvent, HostState, JobId, JobKind, JobRequest, Ledger, Outlook,
    Pool, PoolHost, PoolJob, QueueHold, RetiredPlacement,
};
use std::collections::BTreeSet;

fn host(name: &str, platform: &str) -> PoolHost {
    PoolHost {
        name: name.into(),
        context: "default".into(),
        container: "wrq-runner".into(),
        platform: platform.into(),
        kinds: vec![JobKind::Container, JobKind::Tla],
        accept: None,
        ledger: Ledger::new(HostConfig::parse("[cpus]\ntla=[0,1]\ngeneral=[2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='1GiB'").unwrap()),
        volumes: BTreeSet::new(),
        available: true,
    }
}

include!("pool_tests/start_recovery_and_reservations.rs");
include!("pool_tests/storage_and_accept.rs");
include!("pool_tests/reservation_and_reclaim.rs");
include!("pool_tests/waiting_views.rs");
include!("pool_tests/placement_and_recovery.rs");
include!("pool_tests/contact.rs");
include!("pool_tests/controls.rs");
include!("pool_tests/host_registration.rs");

use crate::host_config::{CpuId, HostConfig};
use crate::job::{JobId, JobKind, JobRequest, Side, Size};
use crate::ledger::{Admission, Ledger, QueueHold, SubmitError};

/// A host with the given CPU ids and `usable` GiB of memory (a 1 GiB reserve on top), and sizes of
/// 2, 4 and 8 CPUs that take 1 GiB each, so memory only matters where a test makes it.
fn host(general: &str, tla: &str, usable_gib: u64) -> HostConfig {
    host_with(general, tla, usable_gib, "")
}

/// [`host`] with `extra` lines of TOML appended.
fn host_with(general: &str, tla: &str, usable_gib: u64, extra: &str) -> HostConfig {
    host_with_prefix(general, tla, usable_gib, "", extra)
}

fn host_with_prefix(
    general: &str,
    tla: &str,
    usable_gib: u64,
    prefix: &str,
    extra: &str,
) -> HostConfig {
    HostConfig::parse(&format!(
        "{prefix}[cpus]\ngeneral = {general}\ntla = {tla}\n\
         [memory]\ntotal = \"{}GiB\"\nreserve = \"1GiB\"\n\
         [sizes.small]\ncpus = 2\nmemory = \"1GiB\"\n\
         [sizes.medium]\ncpus = 4\nmemory = \"1GiB\"\n\
         [sizes.big]\ncpus = 8\nmemory = \"1GiB\"\n{extra}",
        usable_gib + 1
    ))
    .unwrap()
}

/// 8 general CPUs (0-7), 8 TLA-affined ones (8-15), 100 GiB usable.
fn ledger() -> Ledger {
    Ledger::new(host("[0,1,2,3,4,5,6,7]", "[8,9,10,11,12,13,14,15]", 100))
}

include!("ledger_tests/ci_claims_and_lending.rs");
include!("ledger_tests/waiting_snapshots.rs");
include!("ledger_tests/exclusive_lending_and_recovery.rs");
include!("ledger_tests/submission_and_priority.rs");
include!("ledger_tests/memory_aging_and_order.rs");
include!("ledger_tests/cpu_and_memory_grants.rs");
include!("ledger_tests/lifecycle_and_freeze.rs");
include!("ledger_tests/queue_holds_and_disk.rs");
include!("ledger_tests/container_memory_caps.rs");
include!("ledger_tests/tests_pool_and_staged_load.rs");
include!("ledger_tests/load_admission.rs");
include!("ledger_tests/load_brake.rs");
include!("ledger_tests/cpu_reservation.rs");
include!("ledger_tests/lent_load.rs");
include!("ledger_tests/counted_cpu.rs");
include!("ledger_tests/counted_memory.rs");
include!("ledger_tests/reclaim_and_critical.rs");
include!("ledger_tests/actual_room_and_warmup.rs");

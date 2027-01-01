use crate::state_archive::{filter, Selection};
use std::{
    fs,
    io::{self, Cursor},
    path::PathBuf,
    time::{Duration, Instant},
};

const RECORD_COPY_CAP: u64 = 1024 * 1024;

fn publish_facts(path: &std::path::Path, checkpoint: Option<&str>) {
    crate::ExecFacts {
        output_truncated: false,
        exit_status: Some(0),
        signal: None,
        elapsed_ms: 1,
        cap_exhausted: false,
        cap_reason: None,
        pause_kind: None,
        simulate_capped: false,
        tla: crate::TlaFacts {
            checkpoint: checkpoint.map(PathBuf::from),
            ..crate::TlaFacts::default()
        },
    }
    .publish(path)
    .unwrap();
}

fn publish_pointer(path: &std::path::Path, generation: Option<u64>) {
    use crate::supervisor_snapshot::Snapshot;
    Snapshot::publish(path, generation.map(|n| Snapshot::new(n, Duration::ZERO))).unwrap();
}

include!("state_archive_tests/archive_deadlines.rs");
include!("state_archive_tests/legacy_links.rs");
include!("state_archive_tests/selected_discovery.rs");
include!("state_archive_tests/selected_transfer.rs");
include!("state_archive_tests/tlc_selection.rs");
include!("state_archive_tests/copy_processes.rs");

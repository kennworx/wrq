use crate::{ArchiveLimits, Request};
use std::{
    fs,
    io::Cursor,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

fn finished_recovery(
    results: Vec<(String, anyhow::Result<wrq_runner::Attempt>)>,
) -> crate::service::Recovery {
    let (send, receive) = std::sync::mpsc::channel();
    for result in results {
        send.send(result).unwrap();
    }
    drop(send);
    let task = std::thread::spawn(|| Ok(()));
    let until = Instant::now() + Duration::from_secs(2);
    while !task.is_finished() && Instant::now() < until {
        std::thread::yield_now();
    }
    assert!(task.is_finished());
    crate::service::Recovery {
        checked: Arc::default(),
        docker_calls: Arc::default(),
        reported_calls: 0,
        results: Some(receive),
        task: Some(task),
        docker_error: None,
        stop: Arc::default(),
    }
}

include!("service_tests/startup.rs");
include!("service_tests/recovery.rs");
include!("service_tests/admission_and_wakes.rs");
include!("service_tests/maintenance_and_socket_wakes.rs");
include!("service_tests/socket_reads.rs");
include!("service_tests/socket_limits.rs");
include!("service_tests/replay_and_snapshots.rs");
include!("service_tests/timing.rs");
include!("service_tests/artifact_maintenance.rs");
include!("service_tests/ledger_publication.rs");
include!("service_tests/log_retention.rs");
include!("service_tests/service_lifecycle.rs");

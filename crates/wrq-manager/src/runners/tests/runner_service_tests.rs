use crate::{runner_service::AttemptLocks, runner_transport::RunnerRequest, ArchiveLimits};
use std::{
    fs,
    io::Cursor,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

pub(crate) fn placement_wire_call(
    root: &std::path::Path,
    runner: &wrq_runner::Runner,
    verb: &str,
    extra: serde_json::Value,
) -> serde_json::Value {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let (mut client, server) = UnixStream::pair().unwrap();
    let mut request = serde_json::to_value(RunnerRequest::new(verb, "leased")).unwrap();
    request
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            crate::runner_service::respond(
                root,
                runner,
                &AttemptLocks::default(),
                &RwLock::new(()),
                server,
                ArchiveLimits::default(),
            )
        });
        client
            .write_all(format!("{verb}\n{request}\n").as_bytes())
            .unwrap();
        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    })
}

include!("runner_service_tests/placement_fence.rs");
fn wire_time(ms: u64) -> String {
    wrq_core::UnixMillis::from_millis(ms).to_utc_text().unwrap()
}

include!("runner_service_tests/placement_start.rs");
include!("runner_service_tests/placement_review.rs");
include!("runner_service_tests/startup_and_recovery.rs");
include!("runner_service_tests/image_fence.rs");
include!("runner_service_tests/image_operations.rs");
include!("runner_service_tests/transport.rs");
include!("runner_service_tests/checkpoint_retention.rs");
include!("runner_service_tests/standalone_retention.rs");
include!("runner_service_tests/claims.rs");
include!("runner_service_tests/control_and_retention.rs");
include!("runner_service_tests/start_confirmation.rs");
include!("runner_service_tests/model_fence.rs");
include!("runner_service_tests/sampling.rs");
include!("runner_service_tests/reclaim.rs");
include!("runner_service_tests/service_lifecycle.rs");

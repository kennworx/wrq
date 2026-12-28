use crate::{Manager, Request, SqliteStore};
use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::Duration,
};

type Configure = Box<dyn FnOnce(&mut Manager<SqliteStore>) + Send>;

enum Command {
    Call(
        Box<Request>,
        mpsc::SyncSender<anyhow::Result<crate::Response>>,
    ),
    Configure(Configure, mpsc::SyncSender<()>),
}

#[path = "../../ended/tests/ended_client_list_tests.rs"]
mod ended_client_list_tests;
#[path = "http_model_submit_tests.rs"]
mod model_submit_tests;
#[path = "old_job_detail_tests.rs"]
mod old_job_detail_tests;
#[path = "old_replay_wire_tests.rs"]
mod old_replay_wire_tests;
#[path = "previous_host_types_tests.rs"]
mod previous_host_types;
#[path = "replay_wait_tests.rs"]
mod replay_wait_tests;

// Keep the shared fixtures and test names in this module.
include!("http_tests/listener.rs");
include!("http_tests/submit.rs");
include!("http_tests/job_controls.rs");
include!("http_tests/client_status.rs");
include!("http_tests/page_limits.rs");
include!("http_tests/list_and_read_contracts.rs");
include!("http_tests/host_and_config_contracts.rs");
include!("http_tests/snapshot_reads.rs");
include!("http_tests/page_and_log_routes.rs");
include!("http_tests/startup_and_queue.rs");
include!("http_tests/fixture.rs");
include!("http_tests/replay.rs");
include!("http_tests/model_selection.rs");
include!("http_tests/wait_and_lease.rs");
include!("http_tests/job_detail.rs");
include!("http_tests/attempt_logs.rs");
include!("http_tests/historical_logs.rs");
include!("http_tests/listener_limits.rs");
include!("http_tests/outcomes_and_control.rs");
include!("http_tests/history_and_pool.rs");

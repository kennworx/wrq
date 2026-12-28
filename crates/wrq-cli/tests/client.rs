//! Public command contract before implementation.
#![expect(
    clippy::unwrap_used,
    reason = "acceptance test failures carry their call site"
)]
use std::path::Path;
use std::process::Command;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Child, Stdio},
    time::{Duration, Instant},
};
use wrq_manager::Request;

// The `e2e` set: real Docker tests, plus the literal long reconnection window.
#[path = "support/dogfood_e2e.rs"]
mod e2e_dogfood;
#[path = "../../wrq-runner/tests/support/e2e_guard.rs"]
mod e2e_guard;
#[path = "support/reconnect_e2e.rs"]
mod e2e_reconnect;
#[path = "support/ruex_shaped_e2e.rs"]
mod e2e_ruex_shaped;
#[path = "support/owned.rs"]
mod owned;

include!("client/engine_guard.rs");
include!("client/image_approval.rs");
include!("client/fixture.rs");
include!("client/model_cache.rs");
include!("client/job_contracts.rs");
include!("client/http_submission.rs");
include!("client/reconnect.rs");
include!("client/cleanup.rs");
include!("client/retained_logs.rs");
include!("client/queue_reload.rs");
include!("client/version_fixture.rs");
include!("client/version_switch.rs");
include!("client/runner_restart.rs");
include!("client/recovery.rs");
include!("client/startup_failures.rs");
include!("client/startup_inventory.rs");
include!("client/handover.rs");

#[path = "support/local_image_build.rs"]
mod local_image_build;

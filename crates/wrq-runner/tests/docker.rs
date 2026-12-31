//! Acceptance checks of a runner's jobs, on the fake Docker. The few that need a real one are in
//! [`e2e`].
#![expect(clippy::unwrap_used, reason = "test failures carry their call site")]

use std::{fs, path::Path, time::Duration};
use wrq_core::JobFile;
use wrq_runner::{Outcome, Phase, RunRequest, Runner, RunnerConfig};

#[path = "support/cap_stop_clock.rs"]
mod cap_stop_clock;
#[path = "support/docker_e2e.rs"]
mod e2e;
#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/wait.rs"]
mod wait;

include!("docker/fixture.rs");
include!("docker/prepared_images.rs");
include!("docker/job_helpers.rs");
#[path = "docker/mod.rs"]
mod docker;
#[cfg(target_os = "linux")]
use docker::limits_and_restart::kernel_oom_source;
include!("docker/state_copy.rs");
include!("docker/image_receipts.rs");
include!("docker/image_uses.rs");
include!("docker/built_images.rs");
include!("docker/controls_and_identity.rs");
include!("docker/wait_and_pool.rs");

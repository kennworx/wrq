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
include!("docker/model_backstop.rs");
include!("docker/model_facts.rs");
include!("docker/state_copy.rs");
include!("docker/resources_and_outputs.rs");
include!("docker/image_receipts.rs");
include!("docker/image_uses.rs");
include!("docker/built_images.rs");
include!("docker/limits_and_restart.rs");
include!("docker/orphan_retention.rs");
include!("docker/logging.rs");
include!("docker/environment.rs");
include!("docker/controls_and_identity.rs");
include!("docker/wait_and_pool.rs");

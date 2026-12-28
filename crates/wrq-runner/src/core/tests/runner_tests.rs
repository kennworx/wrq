use crate::runner::boot_id;

#[path = "runner_e2e_tests.rs"]
mod e2e;

include!("runner_tests/scratch_startup.rs");
include!("runner_tests/unreadable_recovery.rs");
include!("runner_tests/attempt_storage.rs");
include!("runner_tests/cap_identities.rs");
include!("runner_tests/cap_deadlines.rs");
include!("runner_tests/model_backstop.rs");
include!("runner_tests/scratch_preparation.rs");
include!("runner_tests/placement.rs");
include!("runner_tests/scratch_cleanup.rs");
include!("runner_tests/samples_and_outcomes.rs");
include!("runner_tests/freeze_and_traces.rs");
include!("runner_tests/ci_sampling.rs");
include!("runner_tests/ci_logs.rs");
include!("runner_tests/ci_cleanup.rs");
include!("runner_tests/compose_environment.rs");
include!("runner_tests/boot_identity.rs");
include!("runner_tests/compose_resources.rs");
include!("runner_tests/outputs_and_recordless_cleanup.rs");

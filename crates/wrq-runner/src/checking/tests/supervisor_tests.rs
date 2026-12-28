use crate::supervisor::{engine_command, ExecRequest};
use std::path::Path;
use wrq_core::Engine;

include!("supervisor_tests/quint_preparation.rs");
include!("supervisor_tests/checkpoint_recovery.rs");
include!("supervisor_tests/progress_series.rs");
include!("supervisor_tests/tlc_publication.rs");
include!("supervisor_tests/commands_and_intervals.rs");
include!("supervisor_tests/pause_and_deadlock.rs");

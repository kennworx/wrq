use crate::{RunEntry, RunKey, SqliteStore, State, Store};

include!("store_tests/startup_and_maintenance.rs");
include!("store_tests/conformance_and_ended_rows.rs");
include!("store_tests/attempt_history.rs");
include!("store_tests/save_atomicity_and_history.rs");

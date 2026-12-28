//! TLA client fixture: a transport peer records requests; no checker or Docker runs.
#![expect(
    clippy::unwrap_used,
    reason = "fixture setup failures retain the failing call site"
)]
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};
use wrq_manager::{Request, Response};

struct Fixture {
    dir: tempfile::TempDir,
}

include!("tla/resume_outcomes.rs");
include!("tla/quint_submission.rs");
include!("tla/configuration_selection.rs");
include!("tla/tla_submission.rs");
include!("tla/controls_history.rs");
include!("tla/standalone_check.rs");

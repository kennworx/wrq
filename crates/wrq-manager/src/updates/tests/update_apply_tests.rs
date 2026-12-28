use super::*;
use std::os::unix::fs::PermissionsExt;

include!("update_apply_tests/apply_guards_and_backup.rs");
include!("update_apply_tests/handoff_and_startup.rs");
include!("update_apply_tests/health_and_recovery.rs");

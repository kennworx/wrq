use super::*;
use std::{fs, os::unix::fs::PermissionsExt};
use wrq_manager::STARTUP_FALLBACK_FILE;

pub(in crate::launch::launcher) fn pin_aware_build(root: &Path, version: &str) {
    let dir = root.join("versions").join(version);
    fs::create_dir_all(&dir).unwrap();
    let binary = dir.join("wrq");
    fs::write(&binary, format!("#!/bin/sh\nprintf '%s\\n' '{{\"protocol\":{},\"ledger_schema\":1,\"retention_pins\":true}}'\n", wrq_core::PROTOCOL_VERSION)).unwrap();
    fs::set_permissions(binary, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn a_zero_exit_before_readiness_still_requests_retry() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert_eq!(
        retry_exit(dir.path(), "2.0.0", WINDOW, "fixture", 0).unwrap(),
        Some(70)
    );
}

#[test]
fn rapid_failure_window_and_ready_reset() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    assert!(!failed(root, "2.0.0", WINDOW, "fixture").unwrap());
    assert_eq!(History::read(root).unwrap().count, 1);
    ready(root, "2.0.0", false).unwrap();
    assert_eq!(History::read(root).unwrap().count, 0);
    assert!(!failed(root, "2.0.0", WINDOW, "fixture").unwrap());
    assert!(!failed(root, "2.0.0", WINDOW + Duration::from_millis(1), "fixture").unwrap());
    assert!(!failed(root, "3.0.0", WINDOW, "fixture").unwrap());
    let history = History::read(root).unwrap();
    assert_eq!(history.count, 1);
    assert_eq!(history.failing, "3.0.0");
    assert!(prefer(root, &mut vec![("3.0.0".into(), (), 1)])
        .unwrap()
        .is_none());
}

#[test]
fn fallback_history_distinguishes_missing_corrupt_and_unreadable_files() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let path = root.join(STARTUP_FALLBACK_FILE);
    assert_eq!(History::read(root).unwrap().count, 0);
    fs::write(&path, "invalid").unwrap();
    assert!(History::read(root).is_err());
    fs::remove_file(&path).unwrap();
    fs::create_dir(path).unwrap();
    assert!(History::read(root).is_err());
}

#[test]
fn a_legacy_build_cannot_be_enrolled_as_known_good() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    ready(dir.path(), "1.0.0", true).unwrap();
    assert!(History::read(dir.path())
        .unwrap()
        .good
        .versions()
        .is_empty());
}

#[test]
fn only_two_most_recent_good_versions_are_kept() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    for version in ["1.0.0", "2.0.0", "3.0.0", "2.0.0"] {
        pin_aware_build(dir.path(), version);
        ready(dir.path(), version, true).unwrap();
    }
    assert_eq!(
        History::read(dir.path()).unwrap().good.versions(),
        ["2.0.0", "3.0.0"]
    );
}

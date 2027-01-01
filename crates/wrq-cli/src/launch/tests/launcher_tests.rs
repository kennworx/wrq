//! Failure cases for the launcher's stderr reader.
use super::{
    bad_at, nonblocking, prepare_stderr, record_failure, startup_outcome, stderr_tail, watch,
    StartupOutcome,
};
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::process::{Command, Stdio};
use std::{io, sync::atomic::AtomicBool};

#[test]
fn startup_outcome_distinguishes_terminal_exits_from_volume_refusals() {
    let status = ExitStatus::from_raw(64 << 8);
    for (ready, volume) in [(true, true), (false, false)] {
        assert_eq!(
            startup_outcome(watch::End::Exit(status, ready), volume, "fixture", "").unwrap(),
            StartupOutcome::Exit(64)
        );
    }
    for (tail, expected) in [
        ("", "exited with status 64"),
        ("\nfirst\nsecond\n", "first second"),
    ] {
        assert_eq!(
            startup_outcome(watch::End::Exit(status, false), true, "fixture", tail).unwrap(),
            StartupOutcome::Refused(expected.into())
        );
    }
}

#[test]
fn startup_outcome_treats_only_the_image_timeout_as_terminal_error() {
    let timeout = || watch::End::Timeout("stalled".into());
    assert_eq!(
        startup_outcome(timeout(), true, "fixture", "").unwrap(),
        StartupOutcome::TimedOut("stalled".into())
    );
    assert_eq!(
        startup_outcome(timeout(), false, "fixture", "")
            .unwrap_err()
            .to_string(),
        "image service: stalled"
    );
}

#[test]
fn unversioned_ledger_is_fresh_only_without_user_tables() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let db = rusqlite::Connection::open(root.path().join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE jobs(id INTEGER PRIMARY KEY AUTOINCREMENT)")
        .unwrap();
    assert_eq!(super::ledger_schema(root.path()).unwrap(), Some(0));

    // Dropping the last user table leaves SQLite's internal sqlite_sequence table.
    db.execute_batch("DROP TABLE jobs").unwrap();
    assert_eq!(super::ledger_schema(root.path()).unwrap(), None);
}

#[test]
fn ledger_metadata_error_is_not_a_missing_database() {
    let root = tempfile::NamedTempFile::new_in("../../tmp").unwrap();
    let error = super::ledger_schema(root.path()).unwrap_err();
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::NotADirectory
    );
}

#[test]
fn launcher_refuses_to_start_if_stop_handler_setup_fails() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let code = super::launch_with_stop(root.path(), [], || {
        Err(io::Error::other("fixture stop handler failure").into())
    });
    assert_eq!(code, Some(70));
    assert!(!root.path().join("startup.sqlite").exists());
}

#[test]
fn a_closed_descriptor_is_refused() {
    assert!(nonblocking(-1).is_err());
}

#[test]
fn stderr_read_failure_stops_the_reader() {
    struct Broken;
    impl io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("broken"))
        }
    }
    assert_eq!(stderr_tail(Broken, &AtomicBool::new(false)), "");
}

#[test]
fn failed_stderr_setup_reaps_the_child() {
    let mut child = Command::new("sleep")
        .arg("5")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let error = prepare_stderr(&mut child, |_| Err(io::Error::other("fixture"))).unwrap_err();
    assert_eq!(error.to_string(), "fixture");
    assert!(child.try_wait().unwrap().is_some());
}

#[test]
fn launcher_skips_a_candidate_left_by_an_interrupted_deploy() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let version = "999.0.0";
    let path = root.path().join("versions").join(version);
    fs::create_dir_all(&path).unwrap();
    let binary = path.join("wrq");
    fs::write(&binary, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        path.join("manifest.toml"),
        format!(
            "version = '{version}'\nprotocol = {}\nledger_schema = {}\n",
            wrq_core::PROTOCOL_VERSION,
            wrq_manager::LEDGER_SCHEMA,
        ),
    )
    .unwrap();
    let marker = path.join("failed");
    fs::write(&marker, "deploy pending: deploying test\n").unwrap();
    assert_eq!(super::candidates(root.path()).unwrap(), []);
    fs::remove_file(marker).unwrap();
    assert_eq!(super::candidates(root.path()).unwrap()[0].0, version);
}

#[test]
fn launcher_keeps_an_existing_failure_reason_and_reports_marker_io_errors() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let version = root.path().join("versions/2.0.0");
    fs::create_dir_all(&version).unwrap();
    let marker = version.join("failed");
    fs::write(&marker, "original reason\n").unwrap();
    record_failure(root.path(), "2.0.0", "later reason").unwrap();
    assert_eq!(fs::read_to_string(&marker).unwrap(), "original reason\n");
    fs::remove_dir_all(&version).unwrap();
    fs::write(&version, "not a directory").unwrap();
    let error = record_failure(root.path(), "2.0.0", "reason").unwrap_err();
    assert!(error
        .to_string()
        .contains("cannot record failed version 2.0.0"));
}

#[test]
fn an_unreadable_bad_marker_is_not_retried() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(bad_at(dir.path(), "2.0.0"));
}

#[test]
fn has_volume_candidates_reports_presence_of_runnable_versions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(!super::has_volume_candidates(dir.path()));
    let vdir = dir.path().join("versions/2.0.0");
    fs::create_dir_all(&vdir).unwrap();
    fs::write(vdir.join("wrq"), "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(vdir.join("wrq"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(
        vdir.join("manifest.toml"),
        format!(
            "version = \"2.0.0\"\nprotocol = {}\nledger_schema = {}\n",
            wrq_core::PROTOCOL_VERSION,
            wrq_manager::LEDGER_SCHEMA
        ),
    )
    .unwrap();
    assert!(super::has_volume_candidates(dir.path()));
}

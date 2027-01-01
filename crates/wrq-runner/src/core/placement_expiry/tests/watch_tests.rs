use super::super::{collect, lease_lock, Lease, SCAN_INTERVAL};
use super::*;
use std::fs;
use wrq_core::UnixMillis;

#[test]
fn watchdog_detects_publication_and_watch_loss_without_directory_timestamps() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let dir = root.path().join("leases");
    fs::create_dir(&dir).unwrap();
    let pending = root.path().join("pending");
    fs::write(&pending, []).unwrap();
    let watch = Idle::arm(&dir, clock::instant()).unwrap();
    assert!(watch.quiet());
    fs::rename(&pending, dir.join("attempt.sqlite")).unwrap();
    assert!(!watch.quiet());
    fs::remove_dir_all(&dir).unwrap();
    assert!(!watch.quiet());
}

// r[verify cluster.placement-expiry]
#[tokio::test(start_paused = true)]
async fn watchdog_scans_recovered_and_new_leases_until_due_without_further_writes() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let dir = root.path();
    let path = dir.join("attempt.sqlite");
    let lock = lease_lock(&path).unwrap();
    let deadline = clock::now_unix().saturating_add(SCAN_INTERVAL);
    Lease::new("host", "runner", "/engine".into(), deadline)
        .write(&path)
        .unwrap();
    let mut scanner = Scanner::default();
    let mut checks = Checks::new();
    scanner.pass(dir, &mut checks).unwrap();
    assert!(checks.is_empty());
    tokio::time::advance(SCAN_INTERVAL).await;
    scanner.pass(dir, &mut checks).unwrap();
    assert!(checks.contains_key(&path));
    // Blocking the lock keeps enforcement off the real container engine.
    assert!(collect(&mut checks, true).is_err());
    fs::remove_file(&path).unwrap();
    scanner.pass(dir, &mut checks).unwrap();
    scanner.pass(dir, &mut checks).unwrap();
    assert!(scanner.idle.is_some());

    Lease::new(
        "host",
        "runner",
        "/engine".into(),
        UnixMillis::from_millis(0),
    )
    .write(&path)
    .unwrap();
    scanner.pass(dir, &mut checks).unwrap();
    assert!(checks.contains_key(&path));
    assert!(collect(&mut checks, true).is_err());
    drop(lock);
}

#[test]
fn watchdog_rechecks_directory_after_ancestor_replacement_and_scan_errors() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let parent = root.path().join("state");
    let dir = parent.join("leases");
    let mut scanner = Scanner::default();
    let mut checks = Checks::new();
    assert!(scanner.pass(&dir, &mut checks).is_err());
    fs::create_dir_all(&dir).unwrap();
    scanner.pass(&dir, &mut checks).unwrap();
    fs::rename(&parent, root.path().join("old")).unwrap();
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("damaged.sqlite"), b"broken").unwrap();
    assert!(scanner.pass(&dir, &mut checks).is_err());
    assert!(scanner.pass(&dir, &mut checks).is_err());
}

#[tokio::test(start_paused = true)]
async fn watchdog_reconciles_even_if_a_publication_event_was_lost() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let dir = root.path();
    let mut scanner = Scanner::default();
    let mut checks = Checks::new();
    scanner.pass(dir, &mut checks).unwrap();
    fs::write(dir.join("damaged.sqlite"), b"broken").unwrap();
    // Consume the event and simulate a coarse filesystem change timestamp.
    let watch = scanner.idle.as_mut().unwrap();
    assert!(!watch.quiet());
    watch.stamp = Idle::stamp(dir).unwrap();
    tokio::time::advance(RECONCILE.checked_sub(SCAN_INTERVAL).unwrap()).await;
    scanner.pass(dir, &mut checks).unwrap();
    tokio::time::advance(SCAN_INTERVAL).await;
    assert!(scanner.pass(dir, &mut checks).is_err());
}

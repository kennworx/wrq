#![expect(
    clippy::unwrap_used,
    reason = "fixture failures retain their locations"
)]
use super::{volume_version, Duration, Instant, Probe, UnixStream, Watch};
use std::{fs, io::Write, os::unix::fs::symlink};

#[test]
fn a_good_start_needs_five_minutes_after_readiness() {
    let start = Instant::now();
    let mut watch = Watch::new(start);
    watch.track_good = true;
    assert_eq!(watch.record_ready(start + Duration::from_secs(300)), None);
    watch.ready = true;
    let ready = start + Duration::from_secs(301);
    assert_eq!(watch.record_ready(ready), Some(false));
    assert_eq!(watch.record_ready(ready + Duration::from_secs(299)), None);
    assert_eq!(
        watch.record_ready(ready + Duration::from_secs(300)),
        Some(true)
    );
    assert_eq!(watch.record_ready(ready + Duration::from_secs(301)), None);
}

#[test]
fn only_a_live_nonstopping_ready_start_is_recorded_as_good() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let path = root.join(wrq_manager::STARTUP_FALLBACK_FILE);
    super::super::fallback::tests::pin_aware_build(root, "2.0.0");
    let start = Instant::now();
    for (exited, stopping) in [(true, false), (false, true), (false, false)] {
        let mut watch = Watch::new(start);
        watch.ready = true;
        watch.track_good = true;
        watch.persist_readiness(root, "2.0.0", start, false, false);
        watch.persist_readiness(
            root,
            "2.0.0",
            start + Duration::from_secs(300),
            exited,
            stopping,
        );
        assert_eq!(path.exists(), !exited && !stopping);
    }
    fs::write(&path, "invalid history").unwrap();
    let mut watch = Watch::new(start);
    watch.ready = true;
    watch.persist_readiness(root, "3.0.0", start, false, false);
    assert_eq!(fs::read_to_string(path).unwrap(), "invalid history");
}

#[test]
fn page_progress_renews_the_stall_deadline_but_cannot_revive_it() {
    let mut watch = Watch::new(Instant::now());
    watch.stall = Duration::from_secs(10);
    watch.max = Duration::from_secs(100);
    watch.copied("pre-schema backup", 0).unwrap();
    watch.progressed -= Duration::from_secs(9);
    let before = watch.progressed;
    watch.copied("pre-schema backup", 64).unwrap();
    assert!(watch.progressed > before);
    let renewed = watch.progressed;
    watch.copied("pre-schema backup", 64).unwrap();
    assert_eq!(watch.progressed, renewed);
    watch.progressed -= Duration::from_secs(10);
    let error = watch.copied("pre-schema backup", 128).unwrap_err();
    assert!(error.to_string().contains("64 completed"));
}

#[tokio::test(start_paused = true)]
async fn startup_watch_uses_tokio_time_and_preserves_deadline_text() {
    std::env::set_var("WRQ_READY_STALL_SECS", "0");
    std::env::set_var("WRQ_READY_MAX_SECS", "2");
    let watch = Watch::new(super::now());
    tokio::time::advance(Duration::from_millis(1999)).await;
    assert!(watch.expired().is_none());
    tokio::time::advance(Duration::from_millis(1)).await;
    assert_eq!(
        watch.expired().as_deref(),
        Some("overall startup cap of 2s reached; last step: no startup step")
    );
}

#[test]
fn stop_at_publication_checkpoint_is_a_terminal_exit() {
    use super::{super::schema_backup::isolated, supervise, End, Signals};
    use rusqlite::{
        hooks::{AuthAction, AuthContext, Authorization},
        Connection,
    };
    use std::{os::unix::process::CommandExt, process::Command};
    let temp = tempfile::tempdir_in("../../tmp").unwrap();
    let root = temp.path();
    let ledger = root.join("state.sqlite");
    let db = Connection::open(&ledger).unwrap();
    db.execute_batch("CREATE TABLE jobs(id); PRAGMA user_version=3")
        .unwrap();
    drop(db);
    let mut work = isolated::prepare(
        root,
        "2.0.0",
        (3, 4),
        &std::sync::atomic::AtomicBool::new(false),
        isolated::available,
        |_, _| Ok(()),
    )
    .unwrap();
    let db = Connection::open(work.path()).unwrap();
    db.execute_batch("PRAGMA user_version=4").unwrap();
    drop(db);
    let mut signals = Signals::new([libc::SIGTERM]).unwrap();
    work.observer()
        .authorizer(Some(|context: AuthContext<'_>| {
            if matches!(
                context.action,
                AuthAction::Pragma {
                    pragma_name: "journal_mode",
                    pragma_value: Some("TRUNCATE")
                }
            ) {
                signal_hook::low_level::raise(libc::SIGTERM).unwrap();
            }
            Authorization::Allow
        }))
        .unwrap();
    let mut child = Command::new("sleep")
        .arg("5")
        .process_group(0)
        .spawn()
        .unwrap();
    wrq_runner::snapshot_db::publish(&root.join("startup.sqlite"), |db| {
        db.execute(
            "CREATE TABLE startup AS SELECT 1 AS id, ? AS pid, 'fixture' AS token,
            NULL AS handover_id, '2.0.0' AS version, 'ledger ready for publication' AS step,
            NULL AS completed, 0 AS since_ms, NULL AS image_recording",
            [child.id()],
        )?;
        Ok(())
    })
    .unwrap();
    let (end, switched) = supervise(
        root,
        &mut child,
        &mut signals,
        &mut "2.0.0".into(),
        "fixture",
        Watch::new(Instant::now()),
        Some(&mut work),
    )
    .unwrap();
    assert!(matches!(end, End::Stopped) && !switched && !work.published());
    assert_eq!(
        super::super::startup_outcome(end, true, "2.0.0", "").unwrap(),
        super::super::StartupOutcome::Exit(0)
    );
    let path = work.path();
    drop(work);
    assert!(!path.exists());
    assert_eq!(super::super::ledger_schema(root).unwrap(), Some(3));
}

#[test]
fn executable_paths_without_a_volume_version_are_rejected() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let versions = root.path().join("versions");
    let version = versions.join("2.0.0");
    fs::create_dir_all(&version).unwrap();
    let outside = root.path().join("wrq");
    fs::write(&outside, "fixture").unwrap();
    let link = version.join("wrq");
    symlink(&outside, &link).unwrap();

    assert_eq!(volume_version(&outside, &versions), None);
    // The watchdog receives the resolved executable from /proc, not the symlink.
    assert_eq!(
        volume_version(&link.canonicalize().unwrap(), &versions),
        None
    );
    // No version directory in this executable path.
    assert_eq!(volume_version(&versions.join("wrq"), &versions), None);
}

#[test]
fn a_probe_has_its_own_deadline_and_reply_limit() {
    let (socket, _peer) = UnixStream::pair().unwrap();
    socket.set_nonblocking(true).unwrap();
    let mut probe = Probe {
        socket,
        started: Instant::now(),
        reply: Vec::new(),
    };
    assert_eq!(probe.poll("1.0.0"), None);
    probe.started -= Duration::from_secs(6);
    assert_eq!(probe.poll("1.0.0"), Some(false));
    probe.started = Instant::now();
    probe.reply.resize(8192, b'x');
    assert_eq!(probe.poll("1.0.0"), Some(false));
}

#[test]
fn a_partial_legacy_reply_does_not_report_readiness() {
    let (socket, mut peer) = UnixStream::pair().unwrap();
    socket.set_nonblocking(true).unwrap();
    let mut probe = Probe {
        socket,
        started: Instant::now(),
        reply: Vec::new(),
    };
    peer.write_all(br#"{"runner_version":"1.0.0","code":0"#)
        .unwrap();
    assert_eq!(probe.poll("1.0.0"), None);
    peer.write_all(b"}\n").unwrap();
    assert_eq!(probe.poll("1.0.0"), Some(true));
}

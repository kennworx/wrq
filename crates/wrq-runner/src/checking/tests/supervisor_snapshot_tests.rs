use super::*;
use std::os::unix::fs::symlink;

#[test]
fn checkpoint_age_keeps_millisecond_floor_and_saturation() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    Snapshot::publish(
        &root.path().join(POINTER),
        Some(Snapshot::new(1, Duration::from_micros(2_999))),
    )
    .unwrap();
    let snapshot = Snapshot::read(root.path()).unwrap().unwrap();
    assert!(snapshot
        .reason(Duration::from_micros(1_999))
        .ends_with("(0ms old)"));
    assert!(snapshot
        .reason(Duration::from_micros(3_999))
        .ends_with("(1ms old)"));
    assert!(snapshot
        .reason(Duration::MAX)
        .ends_with(&format!("({}ms old)", u64::MAX - 2)));
}

#[test]
fn checkpoint_pointer_distinguishes_empty_from_corrupt_after_reopening() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join(POINTER);
    Snapshot::publish(&path, None).unwrap();
    assert!(Snapshot::load(&path).unwrap().is_none());
    Snapshot::publish(&path, Some(Snapshot::new(u64::MAX, Duration::MAX))).unwrap();
    let pointer = Snapshot::read(root.path()).unwrap().unwrap();
    assert_eq!(
        pointer.directory(),
        PathBuf::from(format!("snapshot-{}", u64::MAX))
    );
    assert_eq!(pointer.elapsed_ms, u64::MAX);
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA ignore_check_constraints=ON; UPDATE checkpoint_pointer SET elapsed_ms=NULL;",
    )
    .unwrap();
    assert_eq!(
        Snapshot::read(root.path()).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    db.execute("DELETE FROM checkpoint_pointer", []).unwrap();
    assert!(Snapshot::read(root.path()).is_err());
}

fn checkpoint(state: &Path, content: &str) {
    let directory = state.join("scratch/checkpoint");
    if directory.exists() {
        fs::remove_dir_all(&directory).unwrap();
    }
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("MANIFEST"), content).unwrap();
    fs::write(directory.join("queue"), content).unwrap();
}

#[test]
fn asynchronous_copy_errors_are_reported_after_the_engine_stops() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut snapshots = AsyncSnapshots::start(root.path(), false).unwrap();
    snapshots.copying = Some(std::thread::spawn(|| {
        (Snapshots::default(), Err(io::Error::other("copy failed")))
    }));
    assert_eq!(
        snapshots
            .finish(root.path(), Duration::ZERO)
            .unwrap_err()
            .to_string(),
        "copy failed"
    );
    snapshots.finish(root.path(), Duration::ZERO).unwrap();
    snapshots.copying = Some(std::thread::spawn(|| panic!("copy thread failed")));
    assert_eq!(
        snapshots
            .finish(root.path(), Duration::ZERO)
            .unwrap_err()
            .to_string(),
        "checkpoint copy thread panicked"
    );
}

fn blocked_publication(
    state: &Path,
) -> (
    AsyncSnapshots,
    std::sync::mpsc::Sender<()>,
    std::sync::mpsc::Receiver<()>,
) {
    let mut snapshots = AsyncSnapshots::start(state, false).unwrap();
    checkpoint(state, "first");
    snapshots
        .snapshots
        .as_mut()
        .unwrap()
        .observe(state, Duration::ZERO)
        .unwrap();
    snapshots.published_generation.store(1, Ordering::Release);
    checkpoint(state, "second");
    let (events, received) = std::sync::mpsc::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    snapshots.snapshots.as_mut().unwrap().publish_hook = Some(PublishHook {
        events,
        release: blocked,
    });
    snapshots.observe(state, Duration::from_secs(1)).unwrap();
    received.recv_timeout(Duration::from_secs(2)).unwrap();
    (snapshots, release, received)
}

#[test]
fn the_supervisor_settles_at_the_deadline_while_publication_is_blocked_and_reports_the_previous_snapshot(
) {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut snapshots, release, events) = blocked_publication(root.path());
    let settled = snapshots
        .finish_until(root.path(), Duration::ZERO, &mut || true)
        .unwrap()
        .unwrap();
    release.send(()).unwrap();
    events.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(settled.directory(), PathBuf::from("snapshot-1"));
}

#[test]
fn a_late_publication_leaves_a_complete_pointer_never_a_partial_one() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut snapshots, release, events) = blocked_publication(root.path());
    snapshots
        .finish_until(root.path(), Duration::ZERO, &mut || true)
        .unwrap();
    assert_eq!(
        Snapshot::read(root.path()).unwrap().unwrap().directory(),
        PathBuf::from("snapshot-1")
    );
    release.send(()).unwrap();
    events.recv_timeout(Duration::from_secs(2)).unwrap();
    let pointer = Snapshot::read(root.path()).unwrap().unwrap();
    assert_eq!(
        fs::read_to_string(
            root.path()
                .join(pointer.directory())
                .join("checkpoint/queue")
        )
        .unwrap(),
        "second"
    );
}

#[test]
fn a_confirmed_publication_before_the_deadline_is_the_settled_snapshot() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut snapshots, release, _events) = blocked_publication(root.path());
    release.send(()).unwrap();
    snapshots
        .finish_until(root.path(), Duration::ZERO, &mut || false)
        .unwrap();
    assert_eq!(
        snapshots.confirmed().unwrap().directory(),
        PathBuf::from("snapshot-2")
    );
}

#[test]
fn a_retained_checkpoint_is_a_durable_copy_not_a_link() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path();
    let mut snapshots = Snapshots::start(state, false).unwrap();
    checkpoint(state, "first");
    snapshots.observe(state, Duration::ZERO).unwrap();
    let snapshot = Snapshot::read(state).unwrap().unwrap();
    let retained = state.join(snapshot.directory()).join("checkpoint/queue");
    fs::write(state.join("scratch/checkpoint/queue"), "changed").unwrap();
    assert_eq!(fs::read_to_string(retained).unwrap(), "first");
}

#[test]
fn a_run_whose_scratch_is_emptied_between_two_attempts_resumes_from_the_retained_snapshot() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let first = root.path().join("first/state");
    let second_root = root.path().join("second");
    let second = second_root.join("state");
    fs::create_dir_all(&first).unwrap();
    fs::create_dir_all(&second).unwrap();
    checkpoint(&first, "retained");
    let mut snapshots = Snapshots::start(&first, false).unwrap();
    snapshots.observe(&first, Duration::ZERO).unwrap();
    let snapshot = Snapshot::read(&first).unwrap().unwrap();
    crate::checkpoint::copy_checkpoint(&first.join(snapshot.directory()), &second.join("recover"))
        .unwrap();
    fs::remove_dir_all(first.join("scratch")).unwrap();
    let request = crate::supervisor::ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 0,
        recovery: Some(crate::supervisor::Recovery {
            cpus: 1,
            fingerprint: None,
        }),
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 128,
        cap_secs: 60,
        disk_cap_bytes: None,
        identity: "tlx".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    let mut command = std::process::Command::new("sh");
    command.args([
        "-c",
        "test \"$(cat state/recover/checkpoint/queue)\" = retained",
    ]);
    crate::supervisor::supervise(&request, &second_root, &mut command).unwrap();
    let facts = crate::ExecFacts::load(&second.join("facts.sqlite")).unwrap();
    assert_eq!(facts.exit_status, Some(0));
}

// r[verify jobs.checkpoint-retention]
#[test]
fn snapshot_survives_deletion_and_only_verified_replacement_wins() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path();
    let mut snapshots = Snapshots::start(state, false).unwrap();
    assert!(Snapshot::read(state).unwrap().is_none());
    assert!(!snapshots.observe(state, Duration::ZERO).unwrap());
    checkpoint(state, "first");
    assert!(snapshots.observe(state, Duration::from_millis(20)).unwrap());
    assert!(!snapshots.observe(state, Duration::from_millis(30)).unwrap());
    let first = Snapshot::read(state).unwrap().unwrap();
    let linked = state.join(first.directory()).join("checkpoint/queue");
    assert_ne!(
        FileStamp::read(&linked).unwrap(),
        FileStamp::read(&state.join("scratch/checkpoint/queue")).unwrap()
    );
    fs::remove_dir_all(state.join("scratch/checkpoint")).unwrap();
    assert!(!snapshots.observe(state, Duration::from_millis(40)).unwrap());
    assert_eq!(fs::read_to_string(&linked).unwrap(), "first");
    assert!(first.reason(Duration::from_millis(50)).contains("30ms old"));
    checkpoint(state, "incomplete");
    symlink("queue", state.join("scratch/checkpoint/link")).unwrap();
    assert!(!snapshots.observe(state, Duration::from_millis(60)).unwrap());
    assert_eq!(
        Snapshot::read(state).unwrap().unwrap().directory(),
        first.directory()
    );
    checkpoint(state, "second");
    // An interrupted staging attempt is discarded before retrying.
    fs::create_dir_all(state.join("snapshot.new")).unwrap();
    fs::write(state.join("snapshot.new/partial"), "partial").unwrap();
    assert!(snapshots.observe(state, Duration::from_millis(70)).unwrap());
    let second = Snapshot::read(state).unwrap().unwrap();
    assert_ne!(first.directory(), second.directory());
    assert!(state.join(first.directory()).exists());
    assert_eq!(
        fs::read_to_string(state.join(second.directory()).join("checkpoint/queue")).unwrap(),
        "second"
    );
}

#[test]
fn a_new_publication_keeps_its_predecessor_and_removes_the_older_snapshot() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut snapshots = Snapshots::start(root.path(), false).unwrap();
    for value in ["first", "second", "third"] {
        checkpoint(root.path(), value);
        snapshots.observe(root.path(), Duration::ZERO).unwrap();
    }
    assert!(!root.path().join("snapshot-1").exists());
    assert!(root.path().join("snapshot-2").exists());
    assert!(root.path().join("snapshot-3").exists());
}

#[test]
fn recovery_input_is_not_republished_and_its_inode_cannot_be_reused() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path();
    checkpoint(state, "same");
    fs::rename(state.join("scratch"), state.join("recover")).unwrap();
    let mut snapshots = Snapshots::start(state, true).unwrap();
    assert!(!snapshots.observe(state, Duration::ZERO).unwrap());
    fs::remove_dir_all(state.join("recover/checkpoint")).unwrap();
    assert_eq!(
        snapshots
            .recovery_manifest
            .as_ref()
            .unwrap()
            .metadata()
            .unwrap()
            .nlink(),
        0
    );
    checkpoint(state, "same");
    fs::rename(
        state.join("scratch/checkpoint"),
        state.join("recover/checkpoint"),
    )
    .unwrap();
    assert!(snapshots.observe(state, Duration::from_secs(1)).unwrap());
    assert!(snapshots.recovery_manifest.is_none());
    assert!(Snapshot::read(state).unwrap().is_some());
}

#[test]
fn a_cancelled_copier_stops_between_chunks() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    checkpoint(root.path(), "first");
    let target = root.path().join("copy");
    fs::create_dir(&target).unwrap();
    let cancelled = AtomicBool::new(true);
    let error =
        copy_verified_with_cancel(&root.path().join("scratch/checkpoint"), &target, &cancelled)
            .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Interrupted);
}

#[test]
fn changed_copy_set_and_source_generation_are_rejected() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path();
    checkpoint(state, "first");
    let source = state.join("scratch/checkpoint");
    let target = state.join("links");
    fs::create_dir(&target).unwrap();
    let files = inventory(&source).unwrap();
    let directory = FileStamp::read(&source).unwrap();
    copy_verified(&source, &target).unwrap();
    verify_copy(&source, &target, &files, &directory).unwrap();
    fs::write(target.join("queue"), "changed length").unwrap();
    assert!(verify_copy(&source, &target, &files, &directory).is_err());
    fs::write(target.join("queue"), "first").unwrap();
    fs::rename(&source, state.join("old")).unwrap();
    checkpoint(state, "first");
    assert!(verify_copy(&source, &target, &files, &directory).is_err());
    // Even a directory with the same linked files is a different publication.
    fs::remove_dir_all(&source).unwrap();
    fs::create_dir(&source).unwrap();
    for name in files.keys() {
        fs::hard_link(target.join(name), source.join(name)).unwrap();
    }
    assert!(verify_copy(&source, &target, &files, &directory).is_err());
    fs::remove_file(source.join("MANIFEST")).unwrap();
    assert!(copy_verified(&source, &state.join("absent"))
        .unwrap_err()
        .to_string()
        .contains("manifest"));
}

#[test]
fn a_checkpoint_copy_failure_keeps_the_previous_snapshot() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path();
    let mut snapshots = Snapshots::default();
    checkpoint(state, "first");
    snapshots.observe(state, Duration::ZERO).unwrap();
    let previous = fs::read(state.join(POINTER)).unwrap();
    checkpoint(state, "second");
    symlink("queue", state.join("scratch/checkpoint/invalid")).unwrap();
    assert!(!snapshots.observe(state, Duration::from_secs(1)).unwrap());
    assert_eq!(fs::read(state.join(POINTER)).unwrap(), previous);
    fs::remove_file(state.join("scratch/checkpoint/invalid")).unwrap();
    fs::create_dir(state.join("snapshot-2")).unwrap();
    fs::write(state.join("snapshot-2/obstruction"), "busy").unwrap();
    snapshots
        .observe(state, Duration::from_secs(1))
        .unwrap_err();
    assert_eq!(fs::read(state.join(POINTER)).unwrap(), previous);
    fs::remove_file(state.join(POINTER)).unwrap();
    fs::create_dir(state.join(POINTER)).unwrap();
    Snapshot::read(state).unwrap_err();
    fs::remove_dir(state.join(POINTER)).unwrap();
    fs::write(state.join(POINTER), "invalid database").unwrap();
    Snapshot::read(state).unwrap_err();
    fs::remove_dir_all(state.join("scratch/checkpoint")).unwrap();
    fs::write(state.join("scratch/checkpoint"), "not a directory").unwrap();
    snapshots.observe(state, Duration::ZERO).unwrap_err();
}

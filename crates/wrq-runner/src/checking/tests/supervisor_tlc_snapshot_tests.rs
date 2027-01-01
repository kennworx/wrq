use super::*;
use std::{
    io::Write,
    sync::{mpsc, Arc},
};

#[test]
fn scheduled_copy_retries_and_stop_publishes() {
    let (_root, state, offset) = fixture();
    let mut snapshots = TlcSnapshots::start(&state).unwrap();
    snapshots.completed(&state, offset).unwrap();
    snapshots.poll(&state, Duration::from_secs(59), false);
    assert!(snapshots.copying.is_none());
    fs::remove_file(state.join("scratch/run/queue.chkpt")).unwrap();
    snapshots.poll(&state, Duration::from_secs(60), false);
    snapshots.copying.as_ref().unwrap().1.thread().unpark();
    while !snapshots.copying.as_ref().unwrap().1.is_finished() {
        std::thread::yield_now();
    }
    snapshots.poll(&state, Duration::from_secs(61), false);
    assert!(!state.join(POINTER).exists());
    fs::write(state.join("scratch/run/queue.chkpt"), "retry").unwrap();
    snapshots.poll(&state, Duration::from_secs(120), false);
    while !snapshots.copying.as_ref().unwrap().1.is_finished() {
        std::thread::yield_now();
    }
    snapshots.poll(&state, Duration::from_secs(121), false);
    let published = read_snapshot(&state).unwrap().unwrap();
    fs::remove_dir_all(state.join("scratch/run")).unwrap();
    assert_eq!(
        fs::read_to_string(state.join(published.directory()).join("queue.chkpt")).unwrap(),
        "retry"
    );
    fs::create_dir_all(state.join("scratch/run")).unwrap();
    fs::write(state.join("scratch/run/queue.chkpt"), "stop").unwrap();
    let snapshot = snapshots
        .finish(&state, Duration::from_secs(122))
        .unwrap()
        .unwrap();
    assert_eq!(
        fs::read_to_string(state.join(snapshot.directory()).join("queue.chkpt")).unwrap(),
        "stop"
    );
}

#[test]
fn revoked_copy_cannot_publish_over_retry() {
    let (_root, state, offset) = fixture();
    let fence = Arc::new(Fence::default());
    let first = fence.issue();
    let (entered, receive) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let path = state.clone();
    let gate = Arc::clone(&fence);
    let thread = std::thread::spawn(move || {
        publish_fenced(&path, &token(offset), Duration::ZERO, &gate, first, &|| {
            entered.send(()).unwrap();
            wait.recv().unwrap();
            Ok(())
        })
    });
    receive.recv().unwrap();
    assert!(state.join(format!("tlc-snapshot.new.{first}")).is_dir());
    assert!(fence.revoke());
    let second = fence.issue();
    assert!(publish_fenced(
        &state,
        &token(offset),
        Duration::ZERO,
        &fence,
        second,
        &|| Ok(())
    )
    .unwrap());
    assert!(state.join(format!("tlc-snapshot.new.{first}")).is_dir());
    release.send(()).unwrap();
    assert!(!thread.join().unwrap().unwrap());
    let snapshot = read_snapshot(&state).unwrap().unwrap();
    assert_eq!(
        snapshot.directory(),
        PathBuf::from(format!("snapshot-{second}"))
    );
    assert!(!state.join(format!("tlc-snapshot.new.{first}")).exists());
}

#[test]
fn timed_out_copy_does_not_block_poll_or_retry() {
    let (_root, state, offset) = fixture();
    let mut snapshots = TlcSnapshots::start(&state).unwrap();
    snapshots.completed(&state, offset).unwrap();
    let generation = snapshots.fence.issue();
    let fence = Arc::clone(&snapshots.fence);
    let path = state.clone();
    let (entered, ready) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let task = std::thread::spawn(move || {
        publish_fenced(
            &path,
            &token(offset),
            Duration::ZERO,
            &fence,
            generation,
            &|| {
                entered.send(()).unwrap();
                blocked.recv().unwrap();
                Ok(())
            },
        )
    });
    ready.recv_timeout(Duration::from_secs(1)).unwrap();
    snapshots.copying = Some((
        Instant::now()
            .checked_sub(crate::supervisor_snapshot::CHECKPOINT_COPY_DEADLINE)
            .unwrap(),
        task,
    ));
    snapshots.poll(&state, Duration::from_secs(600), false);
    assert!(snapshots.copying.is_some());
    release.send(()).unwrap();
    snapshots.finish(&state, Duration::from_secs(601)).unwrap();
    assert_ne!(
        read_snapshot(&state).unwrap().unwrap().directory(),
        PathBuf::from(format!("snapshot-{generation}"))
    );
}

#[test]
fn held_commit_does_not_block_poll_or_allow_retry() {
    let (_root, state, offset) = fixture();
    let fence = Arc::new(Fence::default());
    let (entered, receive) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let gate = Arc::clone(&fence);
    let thread = std::thread::spawn(move || {
        let _guard = gate.commit.lock().unwrap();
        entered.send(()).unwrap();
        wait.recv().unwrap();
        Ok(true)
    });
    receive.recv().unwrap();
    let mut snapshots = TlcSnapshots::start(&state).unwrap();
    snapshots.fence = Arc::clone(&fence);
    snapshots.completed(&state, offset).unwrap();
    snapshots.copying = Some((
        Instant::now()
            .checked_sub(crate::supervisor_snapshot::CHECKPOINT_COPY_DEADLINE)
            .unwrap(),
        thread,
    ));
    snapshots.poll(&state, Duration::from_secs(600), false);
    assert!(snapshots.copying.is_some());
    assert!(!fence.available());
    release.send(()).unwrap();
    while !snapshots.copying.as_ref().unwrap().1.is_finished() {
        std::thread::yield_now();
    }
    snapshots.poll(&state, Duration::from_secs(601), false);
    assert!(snapshots.copying.is_some());
    while !snapshots.copying.as_ref().unwrap().1.is_finished() {
        std::thread::yield_now();
    }
    snapshots.poll(&state, Duration::from_secs(602), false);
}

#[test]
fn abandoned_staging_is_removed_without_touching_current_generation() {
    let (_root, state, _) = fixture();
    for generation in [1, 2] {
        fs::create_dir(state.join(format!("tlc-snapshot.new.{generation}"))).unwrap();
        fs::write(state.join(format!("{POINTER}.new.{generation}")), "pending").unwrap();
    }
    fs::write(state.join("unrelated"), "keep").unwrap();
    cleanup_staging(&state, 2).unwrap();
    assert!(!state.join("tlc-snapshot.new.1").exists());
    assert!(!state.join("tlc-snapshot.sqlite.new.1").exists());
    assert!(state.join("tlc-snapshot.new.2").is_dir());
    assert!(state.join("tlc-snapshot.sqlite.new.2").is_file());
    assert!(state.join("unrelated").is_file());
}

#[test]
fn pointer_read_reports_io_and_parse_errors() {
    let (_root, state, _) = fixture();
    assert!(read_snapshot(&state).unwrap().is_none());
    fs::create_dir(state.join(POINTER)).unwrap();
    read_snapshot(&state).unwrap_err();
    fs::remove_dir(state.join(POINTER)).unwrap();
    fs::write(state.join(POINTER), "invalid database").unwrap();
    read_snapshot(&state).unwrap_err();
    Snapshot::publish(&state.join(POINTER), None).unwrap();
    assert_eq!(
        read_snapshot(&state).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

fn fixture() -> (tempfile::TempDir, PathBuf, u64) {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().to_owned();
    fs::create_dir_all(state.join("scratch/run")).unwrap();
    fs::write(state.join("scratch/run/queue.chkpt"), "first").unwrap();
    fs::create_dir(state.join("scratch/run/nested")).unwrap();
    fs::write(state.join("scratch/run/nested/data"), "data").unwrap();
    let log = b"Checkpointing of run\nCheckpointing completed.\n";
    fs::write(state.join("engine.log"), log).unwrap();
    (root, state, log.len() as u64)
}

fn token(offset: u64) -> Completion {
    Completion {
        directory: "run".into(),
        log_offset: offset,
    }
}

#[test]
fn incomplete_or_stale_checkpoint_is_not_published() {
    let (_root, state, offset) = fixture();
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(state.join("engine.log"))
        .unwrap();
    writeln!(log, "Checkpointing of run").unwrap();
    fs::create_dir(state.join("scratch/newer")).unwrap();
    fs::write(state.join("scratch/newer/queue.chkpt"), "partial").unwrap();
    assert!(!publish(&state, &token(offset), Duration::ZERO).unwrap());
    assert!(!state.join(POINTER).exists());
}

#[test]
fn invalid_completion_tokens_are_rejected() {
    let (_root, state, offset) = fixture();
    for invalid in [0, 1, offset - 1, offset + 1] {
        assert!(!publish(&state, &token(invalid), Duration::ZERO).unwrap());
    }
    let invalid = Completion {
        directory: "../outside".into(),
        log_offset: offset,
    };
    assert!(!publish(&state, &invalid, Duration::ZERO).unwrap());
}

#[test]
fn queue_file_is_required() {
    let (_root, state, offset) = fixture();
    fs::remove_file(state.join("scratch/run/queue.chkpt")).unwrap();
    assert!(!publish(&state, &token(offset), Duration::ZERO).unwrap());
}

#[test]
fn non_regular_checkpoint_entries_are_refused() {
    let (_root, state, offset) = fixture();
    std::os::unix::fs::symlink("queue.chkpt", state.join("scratch/run/link")).unwrap();
    assert_eq!(
        publish(&state, &token(offset), Duration::ZERO)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn successful_publications_keep_current_and_previous_generation() {
    let (_root, state, offset) = fixture();
    for contents in ["first", "second", "third", "fourth"] {
        fs::write(state.join("scratch/run/queue.chkpt"), contents).unwrap();
        assert!(publish(&state, &token(offset), Duration::ZERO).unwrap());
    }
    assert!(!state.join("snapshot-1").exists());
    assert!(!state.join("snapshot-2").exists());
    assert!(state.join("snapshot-3/queue.chkpt").is_file());
    let current = read_snapshot(&state).unwrap().unwrap();
    assert_eq!(current.directory(), PathBuf::from("snapshot-4"));
    assert!(state
        .join(current.directory())
        .join("queue.chkpt")
        .is_file());
}

#[test]
fn pruning_keeps_the_previous_pointer_even_when_generations_skip() {
    let (_root, state, offset) = fixture();
    assert!(publish(&state, &token(offset), Duration::ZERO).unwrap());
    fs::create_dir(state.join("snapshot-9")).unwrap(); // abandoned before pointer publication
    fs::create_dir(state.join("snapshot-unrelated")).unwrap();
    assert!(publish(&state, &token(offset), Duration::ZERO).unwrap());
    assert!(state.join("snapshot-1/queue.chkpt").is_file());
    assert!(!state.join("snapshot-9").exists());
    assert!(state.join("snapshot-unrelated").exists());
    assert_eq!(
        read_snapshot(&state).unwrap().unwrap().directory(),
        PathBuf::from("snapshot-10")
    );
}

#[test]
fn failed_or_fenced_publication_never_prunes() {
    let (_root, state, offset) = fixture();
    assert!(publish(&state, &token(offset), Duration::ZERO).unwrap());
    assert!(publish(&state, &token(offset), Duration::ZERO).unwrap());
    fs::create_dir(state.join("snapshot-9")).unwrap();
    publish_with(&state, &token(offset), Duration::ZERO, &|| {
        Err(io::Error::other("failed"))
    })
    .unwrap_err();
    let fence = Fence::default();
    let generation = fence.issue();
    assert!(!publish_fenced(
        &state,
        &token(offset),
        Duration::ZERO,
        &fence,
        generation,
        &|| {
            fence.issue();
            Ok(())
        }
    )
    .unwrap());
    for generation in [1, 2, 9] {
        assert!(state.join(format!("snapshot-{generation}")).is_dir());
    }
    assert_eq!(
        read_snapshot(&state).unwrap().unwrap().directory(),
        PathBuf::from("snapshot-2")
    );
}

#[test]
fn complete_checkpoint_replaces_previous_generation() {
    let (_root, state, offset) = fixture();
    assert!(publish(&state, &token(offset), Duration::ZERO).unwrap());
    fs::write(state.join("scratch/run/queue.chkpt"), "second").unwrap();
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(state.join("engine.log"))
        .unwrap();
    write!(log, "Checkpointing of run\nCheckpointing completed.\n").unwrap();
    let offset = log.metadata().unwrap().len();
    assert!(publish(&state, &token(offset), Duration::from_secs(1)).unwrap());
    let snapshot = read_snapshot(&state).unwrap().unwrap();
    assert_eq!(
        fs::read_to_string(state.join(snapshot.directory()).join("queue.chkpt")).unwrap(),
        "second"
    );
}

// r[verify jobs.checkpoint-retention]
#[test]
fn interrupted_copy_and_changed_source_leave_old_generation() {
    let (_root, state, offset) = fixture();
    assert!(publish(&state, &token(offset), Duration::ZERO).unwrap());
    let before = fs::read(state.join(POINTER)).unwrap();
    let error = publish_with(&state, &token(offset), Duration::ZERO, &|| {
        Err(io::Error::other("crash"))
    });
    error.unwrap_err();
    assert_eq!(fs::read(state.join(POINTER)).unwrap(), before);
    let changed = publish_with(&state, &token(offset), Duration::ZERO, &|| {
        fs::write(state.join("scratch/run/queue.chkpt"), "changed during copy")
    })
    .unwrap();
    assert!(!changed);
    assert_eq!(fs::read(state.join(POINTER)).unwrap(), before);
    let snapshot = read_snapshot(&state).unwrap().unwrap();
    assert_eq!(
        fs::read_to_string(state.join(snapshot.directory()).join("queue.chkpt")).unwrap(),
        "first"
    );
}

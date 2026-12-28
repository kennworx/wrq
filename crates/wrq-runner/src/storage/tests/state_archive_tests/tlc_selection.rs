#[test]
fn selected_transfer_uses_tlc_pointer_not_abandoned_staging() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("snapshot-1")).unwrap();
    fs::create_dir_all(state.join("tlc-snapshot.new.2")).unwrap();
    fs::write(state.join("snapshot-1/queue.chkpt"), "complete").unwrap();
    fs::write(state.join("tlc-snapshot.new.2/queue.chkpt"), "partial").unwrap();
    fs::write(
        state.join("tlc-snapshot.json"),
        r#"{"format":2,"generation":1,"elapsed_ms":1}"#,
    )
    .unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let out = root.path().join("out");
    crate::state_select::copy("c:/job/state", &out, 1000, Duration::from_secs(2)).unwrap();
    assert_eq!(
        crate::supervisor::checkpoint(&out.join("state")).unwrap(),
        Some("snapshot-1".into())
    );
    assert_eq!(
        fs::read_to_string(out.join("state/snapshot-1/queue.chkpt")).unwrap(),
        "complete"
    );
    assert!(!out.join("state/tlc-snapshot.new.2").exists());
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn tlc_pointer_takes_precedence_over_final_scratch_facts() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("snapshot-7")).unwrap();
    fs::write(state.join("snapshot-7/queue.chkpt"), "complete").unwrap();
    fs::write(
        state.join("facts.json"),
        r#"{"tla":{"checkpoint":"scratch/run"}}"#,
    )
    .unwrap();
    fs::write(
        state.join("tlc-snapshot.json"),
        r#"{"format":2,"generation":7,"elapsed_ms":1}"#,
    )
    .unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let out = root.path().join("out");
    crate::state_select::copy("c:/job/state", &out, 1000, Duration::from_secs(2)).unwrap();
    assert_eq!(
        crate::supervisor::checkpoint(&out.join("state")).unwrap(),
        Some("snapshot-7".into())
    );
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn legacy_tlc_without_facts_discovers_only_its_checkpoint() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("scratch/run-a")).unwrap();
    fs::write(state.join("scratch/run-a/queue.chkpt"), "checkpoint").unwrap();
    fs::write(state.join("scratch/large"), "discard").unwrap();
    fs::write(state.join("engine.log"), "Checkpointing completed").unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op == "cp c:/job/state" || op == "cp c:/job/state/scratch" {
            return Some(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "copied discarded directory",
            )));
        }
        None
    });
    let output = root.path().join("out");
    fs::create_dir(&output).unwrap();
    crate::state_select::copy("c:/job/state", &output, 1000, Duration::from_secs(2)).unwrap();
    assert_eq!(
        fs::read_to_string(output.join("state/scratch/run-a/queue.chkpt")).unwrap(),
        "checkpoint"
    );
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn the_archive_filter_drops_scratch_and_obsolete_generations() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/live", "ignored"),
        ("snapshot-1/checkpoint/MANIFEST", "old"),
        ("snapshot-2/checkpoint/MANIFEST", "current"),
        ("snapshot-3/checkpoint/MANIFEST", "latest"),
        ("engine.log", "log"),
    ]);
    filter(
        Cursor::new(input),
        root.path(),
        &selected("snapshot-2", "snapshot-3"),
        100,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert!(!root.path().join("state/scratch").exists());
    assert!(!root.path().join("state/snapshot-1").exists());
    assert!(root
        .path()
        .join("state/snapshot-2/checkpoint/MANIFEST")
        .exists());
    assert!(root
        .path()
        .join("state/snapshot-3/checkpoint/MANIFEST")
        .exists());
    assert_eq!(
        fs::read_to_string(root.path().join("state/engine.log")).unwrap(),
        "log"
    );
}

#[test]
fn the_cap_counts_written_bytes_not_read_bytes() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/large", "1234567890"),
        ("snapshot-1/checkpoint/MANIFEST", "abcd"),
    ]);
    let count = filter(
        Cursor::new(input),
        root.path(),
        &selected("snapshot-1", "snapshot-1"),
        4,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert_eq!(count, 4);
}

#[test]
fn two_retained_generations_plus_scratch_no_longer_exceed_the_cap() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/live", "123456"),
        ("snapshot-1/checkpoint/MANIFEST", "123456"),
        ("snapshot-2/checkpoint/MANIFEST", "123456"),
    ]);
    assert_eq!(
        filter(
            Cursor::new(input),
            root.path(),
            &selected("snapshot-1", "snapshot-2"),
            12,
            Instant::now() + Duration::from_secs(3)
        )
        .unwrap(),
        12
    );
}

#[test]
fn tlc_keeps_only_the_selected_checkpoint_subtree_of_scratch() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/run-a/queue.chkpt", "selected"),
        ("scratch/run-a/data", "data"),
        ("scratch/run-b/queue.chkpt", "unselected"),
        ("scratch/live", "ignore"),
    ]);
    filter(
        Cursor::new(input),
        root.path(),
        &selected("scratch/run-a", "scratch/run-a"),
        50,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    assert!(root.path().join("state/scratch/run-a/data").exists());
    assert!(!root.path().join("state/scratch/run-b").exists());
    assert!(!root.path().join("state/scratch/live").exists());
    assert_eq!(
        crate::supervisor::checkpoint(&root.path().join("state"))
            .unwrap()
            .unwrap(),
        PathBuf::from("scratch/run-a")
    );
}

#[test]
fn the_filtered_state_still_resumes_a_tlc_checkpoint() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = archive(&[
        ("scratch/run-a/queue.chkpt", "checkpoint"),
        ("scratch/run-a/data", "retained"),
        ("scratch/run-b/queue.chkpt", "discard"),
    ]);
    filter(
        Cursor::new(input),
        root.path(),
        &selected("scratch/run-a", "scratch/run-a"),
        100,
        Instant::now() + Duration::from_secs(3),
    )
    .unwrap();
    let source = root.path().join("state/scratch/run-a");
    let recovery = root.path().join("next/state/recover");
    crate::checkpoint::copy_checkpoint(&source, &recovery).unwrap();
    assert_eq!(
        fs::read_to_string(recovery.join("queue.chkpt")).unwrap(),
        "checkpoint"
    );
    assert_eq!(
        fs::read_to_string(recovery.join("data")).unwrap(),
        "retained"
    );
    assert!(!root.path().join("state/scratch/run-b").exists());
}

#[test]
fn a_deadline_during_the_filtered_copy_publishes_nothing_and_keeps_the_previous_pointer() {
    struct Slow(Cursor<Vec<u8>>);
    impl io::Read for Slow {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            crate::clock::sleep_blocking(Duration::from_millis(2));
            let n = buffer.len().min(16);
            self.0.read(&mut buffer[..n])
        }
    }
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let retained = root.path().join("retained-pointer");
    fs::write(&retained, "previous").unwrap();
    let staging = root.path().join("staging");
    fs::create_dir(&staging).unwrap();
    let input = archive(&[("snapshot-1/checkpoint/MANIFEST", "first")]);
    let error = filter(
        Slow(Cursor::new(input)),
        &staging,
        &selected("snapshot-1", "snapshot-1"),
        100,
        Instant::now() + Duration::from_millis(20),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(fs::read_to_string(retained).unwrap(), "previous");
    assert!(!staging.join("state/snapshot.json").exists());
}

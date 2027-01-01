#[test]
fn selected_transfer_rejects_invalid_paths_and_large_discovery() {
    let _fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut left = 100;
    assert_eq!(
        crate::state_select::fetch(
            "c:/job/state",
            root.path(),
            "../escape",
            deadline,
            &mut left
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        crate::state_select::discover("invalid", deadline)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    assert!(crate::state_select::missing(&io::Error::other(
        "docker cp: no such file or directory"
    )));
    let fake = crate::MockEngine::install();
    fake.on_call(|_engine, op| {
        if op == "diff c" {
            return Some(Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "container diff too large",
            )));
        }
        None
    });
    assert_eq!(
        crate::state_select::discover("c:/job/state", deadline)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn selected_transfer_rejects_invalid_and_missing_checkpoints() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let facts = root.path().join("facts.sqlite");
    for (number, path, kind) in [
        (1, "../outside", io::ErrorKind::InvalidData),
        (2, "unrelated", io::ErrorKind::InvalidData),
        (3, "scratch/missing", io::ErrorKind::NotFound),
    ] {
        publish_facts(&facts, Some(path));
        assert_eq!(
            fake.docker(&["cp", facts.to_str().unwrap(), "c:/job/state/facts.sqlite"])
                .code,
            0
        );
        let output = root.path().join(format!("out-{number}"));
        let error = crate::state_select::copy(
            "c:/job/state",
            &output,
            RECORD_COPY_CAP,
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert_eq!(error.kind(), kind);
        if kind == io::ErrorKind::NotFound {
            let saved = crate::ExecFacts::load(&output.join("state/facts.sqlite")).unwrap();
            assert_eq!(saved.tla.checkpoint, Some(path.into()));
            assert!(!output.join("state/scratch").exists());
        } else {
            assert!(!output.join("state").exists());
        }
    }
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_archive_rejects_unrelated_paths_and_unsafe_links() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let invalid = linked_archive(&[("other/data", "x")], &[]);
    assert_eq!(
        crate::state_select::extract(Cursor::new(invalid), root.path(), "checkpoint", 100)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    let invalid = linked_archive(&[], &[("checkpoint/link", Some("other/data"))]);
    assert_eq!(
        crate::state_select::extract(Cursor::new(invalid), root.path(), "checkpoint", 100)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    fs::create_dir(root.path().join("checkpoint")).unwrap();
    let outside = tempfile::NamedTempFile::new_in("../../tmp").unwrap();
    std::os::unix::fs::symlink(
        outside.path().canonicalize().unwrap(),
        root.path().join("checkpoint/source"),
    )
    .unwrap();
    let invalid = linked_archive(&[], &[("checkpoint/link", Some("checkpoint/source"))]);
    assert_eq!(
        crate::state_select::extract(Cursor::new(invalid), root.path(), "checkpoint", 100)
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn selected_archive_preserves_internal_hard_links_and_counts_each_copy() {
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = linked_archive(
        &[("checkpoint/data", "1234")],
        &[("checkpoint/link", Some("checkpoint/data"))],
    );
    assert_eq!(
        crate::state_select::extract(Cursor::new(input), root.path(), "checkpoint", 8).unwrap(),
        8
    );
    assert_eq!(
        fs::metadata(root.path().join("checkpoint/data"))
            .unwrap()
            .ino(),
        fs::metadata(root.path().join("checkpoint/link"))
            .unwrap()
            .ino()
    );
}

#[test]
fn corrupt_pointer_never_falls_back_to_unpublished_scratch() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("scratch/checkpoint")).unwrap();
    fs::write(state.join("scratch/checkpoint/MANIFEST"), "partial").unwrap();
    let pointer = state.join("snapshot.sqlite");
    publish_pointer(&pointer, Some(1));
    rusqlite::Connection::open(pointer)
        .unwrap()
        .execute("DELETE FROM checkpoint_pointer", [])
        .unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let out = root.path().join("out");
    crate::state_select::copy(
        "c:/job/state",
        &out,
        RECORD_COPY_CAP,
        Duration::from_secs(2),
    )
    .unwrap_err();
    assert!(!out.join("state").exists());
    assert!(!fake.calls().iter().any(|op| op == "diff c"));
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_transfer_keeps_the_pointer_read_before_publication() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("snapshot-1/checkpoint")).unwrap();
    fs::write(state.join("snapshot-1/checkpoint/MANIFEST"), "first").unwrap();
    publish_pointer(&state.join("snapshot.sqlite"), Some(1));
    let newer = root.path().join("new-pointer.sqlite");
    publish_pointer(&newer, Some(2));
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let newer_hook = newer.clone();
    let swapped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    fake.on_call(move |engine, op| {
        if op == "cp c:/job/state/snapshot-1"
            && !swapped.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let _ = engine.docker(&[
                "cp",
                newer_hook.to_str().unwrap(),
                "c:/job/state/snapshot.sqlite",
            ]);
        }
        None
    });
    crate::state_select::copy(
        "c:/job/state",
        &root.path().join("out"),
        RECORD_COPY_CAP,
        Duration::from_secs(2),
    )
    .unwrap();
    let pointer = crate::supervisor_snapshot::Snapshot::read(&root.path().join("out/state"))
        .unwrap()
        .unwrap();
    assert_eq!(pointer.directory(), PathBuf::from("snapshot-1"));
    assert!(root
        .path()
        .join("out/state/snapshot-1/checkpoint/MANIFEST")
        .exists());
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_scratch_root_does_not_copy_discarded_siblings() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("scratch/checkpoint")).unwrap();
    publish_facts(&state.join("facts.sqlite"), Some("scratch"));
    fs::write(state.join("scratch/checkpoint/MANIFEST"), "ok").unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op == "cp c:/job/state/scratch" {
            return Some(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "copied discarded sibling",
            )));
        }
        None
    });
    crate::state_select::copy(
        "c:/job/state",
        &root.path().join("out"),
        RECORD_COPY_CAP,
        Duration::from_secs(2),
    )
    .unwrap();
    assert!(root
        .path()
        .join("out/state/scratch/checkpoint/MANIFEST")
        .exists());
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_transfer_counts_all_files_against_one_cap() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("snapshot-1/checkpoint")).unwrap();
    publish_pointer(&state.join("snapshot.sqlite"), Some(1));
    fs::write(state.join("snapshot-1/checkpoint/MANIFEST"), "12345").unwrap();
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let error = crate::state_select::copy(
        "c:/job/state",
        &root.path().join("out"),
        fs::metadata(state.join("snapshot.sqlite")).unwrap().len() + 4,
        Duration::from_secs(2),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    assert!(!root.path().join("out/state/snapshot.sqlite").exists());
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_transfer_uses_one_deadline_for_all_requests() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("snapshot.sqlite");
    publish_pointer(&input, None);
    assert_eq!(
        fake.docker(&[
            "cp",
            input.to_str().unwrap(),
            "c:/job/state/snapshot.sqlite"
        ])
        .code,
        0
    );
    fake.on_call(|_engine, _op| {
        crate::clock::sleep_blocking(Duration::from_millis(80));
        None
    });
    let error = crate::state_select::copy(
        "c:/job/state",
        &root.path().join("out"),
        RECORD_COPY_CAP,
        Duration::from_millis(130),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn no_records_or_checkpoint_reports_no_recoverable_state() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("input");
    fs::write(&input, "discard").unwrap();
    assert_eq!(
        fake.docker(&["cp", input.to_str().unwrap(), "c:/job/state/scratch/data"])
            .code,
        0
    );
    let err = crate::state_select::copy("c:/job/state", root.path(), 1024, Duration::from_secs(2))
        .unwrap_err();
    assert!(err.to_string().contains("no recoverable state"), "{err}");
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn no_checkpoint_small_files_remain_subject_to_the_copy_cap() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("input");
    fs::write(&input, "12345").unwrap();
    assert_eq!(
        fake.docker(&["cp", input.to_str().unwrap(), "c:/job/state/engine.log"])
            .code,
        0
    );
    let out = root.path().join("out");
    let error =
        crate::state_select::copy("c:/job/state", &out, 4, Duration::from_secs(2)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    assert!(!out.join("state").exists());
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn settlement_does_not_stream_discarded_scratch() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("snapshot-1/checkpoint")).unwrap();
    fs::create_dir_all(state.join("scratch")).unwrap();
    fs::write(state.join("scratch/large"), "discard").unwrap();
    fs::write(state.join("snapshot-1/checkpoint/MANIFEST"), "complete").unwrap();
    publish_pointer(&state.join("snapshot.sqlite"), Some(1));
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
    crate::state_select::copy(
        "c:/job/state",
        &output,
        RECORD_COPY_CAP,
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(output.join("state/snapshot-1/checkpoint/MANIFEST")).unwrap(),
        "complete"
    );
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_transfer_refuses_running_container_before_copy() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let result =
        crate::state_select::copy("c:/job/state", root.path(), 1000, Duration::from_secs(2));
    let calls = fake.calls();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
    assert!(result.is_err());
    assert!(
        !calls.iter().any(|call| call.starts_with("cp ")),
        "{calls:?}"
    );
}

#[test]
fn selected_transfer_discards_copy_after_container_restart() {
    check_changed_container(false);
}

#[test]
fn selected_transfer_discards_copy_if_container_is_running_afterwards() {
    check_changed_container(true);
}

fn check_changed_container(running_after: bool) {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("snapshot-1")).unwrap();
    fs::write(state.join("snapshot-1/queue.chkpt"), "checkpoint").unwrap();
    publish_pointer(&state.join("tlc-snapshot.sqlite"), Some(1));
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    let inspected = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let first_json = serde_json::to_vec(&serde_json::json!({
        "State": { "Running": false, "StartedAt": "first", "FinishedAt": "end" }
    }))
    .unwrap();
    let second_json = serde_json::to_vec(&serde_json::json!({
        "State": { "Running": running_after, "StartedAt": "second", "FinishedAt": "end" }
    }))
    .unwrap();
    fake.set_inspect_override(Some(crate::engine::mock_engine::InspectOverride::Raw(
        first_json,
    )));
    fake.on_call(move |engine, op| {
        if op == "inspect c" && inspected.swap(true, std::sync::atomic::Ordering::SeqCst) {
            engine.set_inspect_override(Some(crate::engine::mock_engine::InspectOverride::Raw(
                second_json.clone(),
            )));
        }
        None
    });
    let out = root.path().join("out");
    let error = crate::state_select::copy(
        "c:/job/state",
        &out,
        RECORD_COPY_CAP,
        Duration::from_secs(3),
    )
    .unwrap_err();
    fake.clear_hook();
    fake.set_inspect_override(None);
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
    let text = error.to_string();
    assert!(
        text.contains("c:/job/state") && text.contains("first") && text.contains("second"),
        "{text}"
    );
    assert!(!out.join("state").exists());
}

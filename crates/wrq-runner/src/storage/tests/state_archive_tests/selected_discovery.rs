#[test]
fn discovery_keeps_recovery_checkpoints_without_records() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    for (n, checkpoint) in ["recover/checkpoint/MANIFEST", "recover/queue.chkpt"]
        .into_iter()
        .enumerate()
    {
        let name = format!("c{n}");
        assert_eq!(
            fake.docker(&["create", "--name", &name, "alpine:3.20"])
                .code,
            0
        );
        fake.mark_exited(&name);
        let input = root.path().join("checkpoint");
        fs::write(&input, "kept").unwrap();
        assert_eq!(
            fake.docker(&[
                "cp",
                input.to_str().unwrap(),
                &format!("{name}:/job/state/{checkpoint}")
            ])
            .code,
            0
        );
        let out = root.path().join(format!("out{n}"));
        crate::state_select::copy(
            &format!("{name}:/job/state"),
            &out,
            1000,
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(out.join("state").join(checkpoint)).unwrap(),
            "kept"
        );
        assert_eq!(fake.docker(&["rm", "--force", &name]).code, 0);
    }
}

#[test]
fn discovery_prefers_tlx_over_tlc_and_ignores_nested_paths() {
    let _shim = docker_shim("#!/bin/sh\nprintf 'A /job/state/scratch/nested/old/queue.chkpt\\nA /job/state/scratch/run/queue.chkpt\\nA /job/state/scratch/checkpoint/MANIFEST\\n'\n");
    assert_eq!(
        crate::state_select::discover("c:/job/state", Instant::now() + Duration::from_secs(2))
            .unwrap(),
        PathBuf::from("scratch/checkpoint")
    );
}

#[test]
fn selected_transfer_preserves_staging_when_copy_is_unreaped() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let input = root.path().join("snapshot.sqlite");
    publish_pointer(&input, Some(1));
    assert_eq!(
        fake.docker(&[
            "cp",
            input.to_str().unwrap(),
            "c:/job/state/snapshot.sqlite"
        ])
        .code,
        0
    );
    let out = root.path().join("out");
    crate::bounded::FORCE_UNREAPED.with(|forced| forced.set(true));
    let error =
        crate::state_select::copy("c:/job/state", &out, 2, Duration::from_secs(3)).unwrap_err();
    crate::bounded::FORCE_UNREAPED.with(|forced| forced.set(false));
    assert!(error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<crate::bounded::OverLimit>())
        .is_some_and(|limit| limit.unreaped));
    assert_eq!(fs::read_dir(out).unwrap().count(), 1);
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_transfer_accepts_empty_records_and_retains_confirmed_recovery() {
    let fake = crate::MockEngine::install();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("source");
    fs::create_dir_all(state.join("recover/checkpoint")).unwrap();
    fs::write(state.join("recover/checkpoint/MANIFEST"), "data").unwrap();
    publish_pointer(&state.join("snapshot.sqlite"), None);
    publish_facts(&state.join("facts.sqlite"), None);
    assert_eq!(
        fake.docker(&["cp", state.to_str().unwrap(), "c:/job/state"])
            .code,
        0
    );
    crate::state_select::copy(
        "c:/job/state",
        &root.path().join("empty"),
        RECORD_COPY_CAP,
        Duration::from_secs(3),
    )
    .unwrap();
    assert!(!root.path().join("empty/state/recover").exists());
    publish_facts(&state.join("facts.sqlite"), Some("recover"));
    assert_eq!(
        fake.docker(&[
            "cp",
            state.join("facts.sqlite").to_str().unwrap(),
            "c:/job/state/facts.sqlite"
        ])
        .code,
        0
    );
    crate::state_select::copy(
        "c:/job/state",
        &root.path().join("recover"),
        RECORD_COPY_CAP,
        Duration::from_secs(3),
    )
    .unwrap();
    assert!(root
        .path()
        .join("recover/state/recover/checkpoint/MANIFEST")
        .exists());
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn facts_copy_retries_silent_failures_and_reports_exhaustion() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let facts = root.path().join("facts.sqlite");
    publish_facts(&facts, None);
    assert_eq!(
        fake.docker(&["cp", facts.to_str().unwrap(), "c:/job/state/facts.sqlite"])
            .code,
        0
    );
    for failures in [1usize, 3] {
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        fake.on_call(move |_engine, op| {
            if op.starts_with("cp ") {
                let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if n <= failures {
                    return Some(Err(io::Error::other("no output")));
                }
            }
            None
        });
        let mut left = RECORD_COPY_CAP;
        let result = crate::state_select::fetch(
            "c:/job/state",
            root.path(),
            "facts.sqlite",
            Instant::now() + Duration::from_secs(4),
            &mut left,
        );
        if failures == 1 {
            assert!(result.unwrap());
        } else {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("after 3 attempts: no output"));
        }
    }
    fake.clear_hook();
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

#[test]
fn selected_log_copy_drains_padding_before_closing_the_pipe() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let counterexample =
        "Error: invariant inv_safety was violated.\nState 1: <Initial predicate>\n";
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        let mut header = tar::Header::new_gnu();
        header.set_size(counterexample.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, "engine.log", counterexample.as_bytes())
            .unwrap();
        builder.finish().unwrap();
    }
    let tar_path = root.path().join("log.tar");
    fs::write(&tar_path, tar_bytes).unwrap();
    let calls = root.path().join("calls");
    // More padding than a pipe can buffer, written after the tar end marker.
    let _shim = docker_shim(&format!(
        "#!/bin/sh\nprintf x >> '{}'\ncat '{}' || exit $?\nexec dd if=/dev/zero bs=65536 count=32 status=none\n",
        calls.display(),
        tar_path.display()
    ));
    let out = root.path().join("out");
    let mut left = 100;
    let copied = crate::state_select::fetch(
        "c:/job/state",
        &out,
        "engine.log",
        Instant::now() + Duration::from_secs(3),
        &mut left,
    );
    assert!(copied.unwrap());
    assert_eq!(fs::read_to_string(calls).unwrap().len(), 1);
    assert_eq!(
        fs::read_to_string(out.join("engine.log")).unwrap(),
        counterexample
    );
    assert_eq!(left, 100 - counterexample.len() as u64);
}

#[test]
fn clearly_missing_facts_are_not_retried() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    assert_eq!(
        fake.docker(&["create", "--name", "c", "alpine:3.20"]).code,
        0
    );
    fake.mark_exited("c");
    let mut left = 100;
    let before = fake.calls().len();
    assert!(!crate::state_select::fetch(
        "c:/job/state",
        root.path(),
        "facts.sqlite",
        Instant::now() + Duration::from_secs(3),
        &mut left
    )
    .unwrap());
    assert_eq!(
        fake.calls()[before..]
            .iter()
            .filter(|call| call.contains(":/job/state/facts.sqlite"))
            .count(),
        1
    );
    assert!(fs::read_to_string(root.path().join(".facts-copy-error"))
        .unwrap()
        .contains("after 1 attempt:"));
    assert_eq!(fake.docker(&["rm", "--force", "c"]).code, 0);
}

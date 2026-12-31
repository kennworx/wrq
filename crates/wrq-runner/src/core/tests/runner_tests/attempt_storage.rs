#[test]
fn saving_attempt_state_coalesces_small_json_writes() {
    #[derive(Default)]
    struct CountWrites {
        calls: usize,
        bytes: Vec<u8>,
    }
    impl std::io::Write for CountWrites {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let attempt = crate::retention_tests::attempt();
    let mut writer = CountWrites::default();
    crate::runner::write_attempt_state(&mut writer, &attempt, std::path::Path::new("state.new"))
        .unwrap();
    assert_eq!(writer.bytes, serde_json::to_vec(&attempt).unwrap());
    assert_eq!(
        writer.calls,
        1,
        "a {}-byte attempt save",
        writer.bytes.len()
    );
}

#[test]
fn poll_snapshot_uses_only_the_matching_start_identity() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(root.path().to_owned(), crate::RunnerConfig::default()).unwrap();
    let mut attempt = crate::retention_tests::attempt();
    attempt.started_ms = 0;
    runner.save_attempt(&attempt).unwrap();
    runner.sampled.poll_inventory.lock().unwrap().insert(
        attempt.id.clone(),
        crate::runner::PollInventory {
            started: attempt.started_at(),
            observed: std::time::Instant::now(),
            ids: vec!["same-start".into()],
        },
    );
    assert_eq!(
        runner
            .poll_snapshot(&attempt.id)
            .unwrap()
            .usage
            .running_container_ids,
        Some(vec!["same-start".into()])
    );

    attempt.started_ms = 1;
    runner.save_attempt(&attempt).unwrap();
    assert_eq!(
        runner
            .poll_snapshot(&attempt.id)
            .unwrap()
            .usage
            .running_container_ids,
        None
    );
}

#[test]
fn saving_attempt_state_reports_buffered_write_failure() {
    use std::io::{self, Write};

    struct FullDisk;
    impl Write for FullDisk {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::StorageFull.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // This small fixture fits in the buffer, so the write fails at the explicit flush.
    let attempt = crate::retention_tests::attempt();
    let staging = std::path::Path::new("attempts/job/state.new");
    let error = crate::runner::write_attempt_state(FullDisk, &attempt, staging).unwrap_err();
    assert!(matches!(
        &error,
        crate::Error::Io(error) if error.kind() == io::ErrorKind::StorageFull
    ));
    assert!(error
        .to_string()
        .contains("flush attempt state attempts/job/state.new:"));
}

#[test]
fn cleanup_io_failure_never_quarantines_readable_ended_attempt() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let mut attempt = crate::retention_tests::attempt();
    attempt.id = "ended".into();
    attempt.host = runner.config().host.clone();
    attempt.phase = crate::Phase::Ended;
    attempt.outcome = Some(crate::Outcome::Passed);
    attempt.cleaned = false;
    std::fs::create_dir(runner.directory("ended")).unwrap();
    runner.save(&attempt).unwrap();
    std::fs::create_dir(runner.directory("ended").join("state.new")).unwrap();
    let instance = format!("wrq.runner={}", runner.instance());
    let host = format!("wrq.host={}", runner.config().host);
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "ended-container",
            "--label",
            &instance,
            "--label",
            &host,
            "--label",
            "wrq.job=ended",
            "alpine:3.20"
        ])
        .code,
        0
    );
    runner.maintain_with(|| {}).unwrap();
    assert_ne!(fake.docker(&["inspect", "ended-container"]).code, 0);
    assert!(!runner.directory("ended.unreadable").exists());
    assert_eq!(
        runner.attempt("ended").unwrap().outcome,
        Some(crate::Outcome::Passed)
    );
}

#[test]
fn unreadable_attempt_with_container_is_not_quarantined() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    std::fs::create_dir(runner.directory("broken")).unwrap();
    let instance = format!("wrq.runner={}", runner.instance());
    let host = format!("wrq.host={}", runner.config().host);
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "live",
            "--label",
            &instance,
            "--label",
            &host,
            "--label",
            "wrq.job=broken",
            "alpine:3.20"
        ])
        .code,
        0
    );
    runner.maintain_with(|| {}).unwrap();
    assert!(runner.directory("broken").exists());
    assert!(!runner.directory("broken.unreadable").exists());
    assert_eq!(fake.docker(&["rm", "-f", "live"]).code, 0);
}

#[test]
fn legacy_ci_socket_quarantine_is_ignored_until_its_container_is_gone() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let legacy = runner.directory("ci-sockets.unreadable");
    let socket_dir = legacy.join("ci-job/socket");
    std::fs::create_dir_all(&socket_dir).unwrap();
    std::fs::write(legacy.join("unreadable-error.json"), "{}").unwrap();
    let empty = runner.directory("ci-sockets.unreadable.1");
    std::fs::create_dir(&empty).unwrap();
    let placement = runner.directory("ci-sockets");
    std::fs::create_dir(&placement).unwrap();
    let other = runner.directory("broken.unreadable");
    std::fs::create_dir(&other).unwrap();
    let listed = runner.list_attempts(None, |_| {}).unwrap();
    assert!(
        matches!(&listed[..], [crate::retention::ListedAttempt::Quarantined(path)] if path == &other)
    );

    let instance = format!("wrq.runner={}", runner.instance());
    let host = format!("wrq.host={}", runner.config().host);
    let mount = format!("{}:/run/wrq-ci", socket_dir.display());
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "one-job",
            "--label",
            &instance,
            "--label",
            &host,
            "--label",
            "wrq.job=ci-job",
            "-v",
            &mount,
            "alpine:3.20",
        ])
        .code,
        0
    );
    runner.maintain_with(|| {}).unwrap();
    assert!(socket_dir.is_dir());
    assert!(!empty.exists());
    assert_eq!(fake.docker(&["rm", "-f", "one-job"]).code, 0);
    runner.maintain_with(|| {}).unwrap();
    assert!(!legacy.exists());
    assert!(placement.is_dir());
    assert!(other.is_dir());
}

#[test]
fn docker_failure_keeps_unreadable_attempt_unquarantined() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    std::fs::create_dir(runner.directory("broken")).unwrap();
    fake.on_call(|_, _| Some(Err(std::io::Error::other("docker failed"))));
    runner.maintain_with(|| {}).unwrap();
    assert!(runner.directory("broken").is_dir());
    assert!(!runner.directory("broken.unreadable").exists());
}

#[test]
fn symlink_faults_are_rate_limited_per_path() {
    let mut faults = std::collections::BTreeMap::new();
    let now = std::time::Instant::now();
    let a = std::path::Path::new("/a");
    let b = std::path::Path::new("/b");
    assert!(crate::retention::symlink_report_due(&mut faults, a, now));
    assert!(!crate::retention::symlink_report_due(
        &mut faults,
        a,
        now + std::time::Duration::from_secs(59)
    ));
    assert!(crate::retention::symlink_report_due(
        &mut faults,
        b,
        now + std::time::Duration::from_secs(59)
    ));
    assert!(crate::retention::symlink_report_due(
        &mut faults,
        a,
        now + std::time::Duration::from_secs(60)
    ));
}

#[test]
fn symlinked_unreadable_attempt_is_not_quarantined() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    let saved = b"outside-sentinel".to_vec();
    std::fs::write(outside.join("sentinel"), &saved).unwrap();
    let path = runner.directory("broken");
    std::os::unix::fs::symlink(&outside, &path).unwrap();
    let mut messages = Vec::new();
    let listed = runner
        .list_attempts_from(
            vec!["broken".into()],
            None,
            |_| {},
            |_, path, error| messages.push((path.to_owned(), error.to_owned())),
        )
        .unwrap();
    assert!(matches!(
        &listed[0],
        crate::retention::ListedAttempt::Unreadable { .. }
    ));
    assert_eq!(messages[0].0, path);
    assert!(messages[0].1.contains("is a symlink"));
    assert!(messages[0].1.contains(&outside.display().to_string()));
    let instance = format!("wrq.runner={}", runner.instance());
    let host = format!("wrq.host={}", runner.config().host);
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "old",
            "--label",
            &instance,
            "--label",
            &host,
            "--label",
            "wrq.job=orphan",
            "--label",
            "wrq.created=1",
            "alpine:3.20"
        ])
        .code,
        0
    );
    runner.maintain_with(|| {}).unwrap();
    assert_eq!(fake.docker(&["inspect", "old"]).code, 0);
    assert_eq!(fake.docker(&["rm", "-f", "old"]).code, 0);
    assert_eq!(std::fs::read(outside.join("sentinel")).unwrap(), saved);
    assert!(runner.directory("broken").is_symlink());
    assert!(!outside.join("unreadable-error.json").exists());
    assert!(!runner.directory("broken.unreadable").exists());
}

#[test]
fn recovery_missing_state_names_step_and_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let attempt_dir = runner.directory("missing");
    std::fs::create_dir(&attempt_dir).unwrap();
    let error = runner.recover_attempt("missing").unwrap_err().to_string();
    assert!(error.contains("read attempt state"), "{error}");
    assert!(error.contains("attempts.sqlite"), "{error}");
}

#[test]
fn recovery_unreadable_attempts_names_step_and_path() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let root = runner
        .directory("placeholder")
        .parent()
        .unwrap()
        .to_path_buf();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&root).is_ok() {
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }
    let error = runner.maintain_with(|| {}).unwrap_err().to_string();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(error.contains("list attempt directory"), "{error}");
    assert!(error.contains(&root.display().to_string()), "{error}");
}

#[test]
fn startup_invalid_parent_names_step_and_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().join("not-a-directory");
    std::fs::write(&root, "file").unwrap();
    let path = root.join("attempts");
    let error = match crate::Runner::open(path.clone(), crate::RunnerConfig::default()) {
        Ok(_) => panic!("expected startup failure"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("create runner directory"), "{error}");
    assert!(error.contains(&path.display().to_string()), "{error}");
}

#[test]
fn startup_unreadable_directory_names_step_and_path() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let blocked = dir.path().join("blocked");
    std::fs::create_dir(&blocked).unwrap();
    std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Root can traverse mode-000 directories; there is no permission failure to test then.
    if std::fs::read_dir(&blocked).is_ok() {
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }
    let path = blocked.join("attempts");
    let error = match crate::Runner::open(path.clone(), crate::RunnerConfig::default()) {
        Ok(_) => panic!("expected startup failure"),
        Err(error) => error.to_string(),
    };
    std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(error.contains("create runner directory"), "{error}");
    assert!(error.contains(&path.display().to_string()), "{error}");
}

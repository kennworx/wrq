#[test]
fn model_state_copy_cap_counts_tar_hard_links() {
    use wrq_runner::ExecRequest;
    let fake = wrq_runner::MockEngine::install();
    let (dir, original, mut job) = fixture("mkdir -p state; echo done");
    let pointer = dir.path().join("snapshot.sqlite");
    wrq_runner::publish_test_snapshot(&pointer, 1).unwrap();
    let mut pointer_archive = tar::Builder::new(Vec::new());
    pointer_archive
        .append_path_with_name(&pointer, "snapshot.sqlite")
        .unwrap();
    let pointer_bytes = pointer_archive.into_inner().unwrap();
    let mut config = original.config().clone();
    // The regular file fits, but the additional eight bytes of its hard link do not.
    config.state_copy_max_bytes = fs::metadata(pointer).unwrap().len() + 15;
    let runner = Runner::open(dir.path().join("attempts"), config).unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
    )
    .unwrap();
    job.outputs = vec!["state".into()];
    let request = ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 0,
        recovery: None,
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 32,
        cap_secs: 30,
        disk_cap_bytes: None,
        identity: "tlx fake".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    runner
        .start_tla(
            RunRequest {
                id: "acceptance",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
            &request,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    let archive = dir.path().join("state.tar");
    {
        let mut tar = tar::Builder::new(fs::File::create(&archive).unwrap());
        let mut file = tar::Header::new_gnu();
        file.set_mode(0o644);
        file.set_size(8);
        file.set_cksum();
        tar.append_data(&mut file, "snapshot-1/data", b"12345678".as_slice())
            .unwrap();
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Link);
        link.set_mode(0o644);
        link.set_size(0);
        tar.append_link(&mut link, "snapshot-1/link", "snapshot-1/data")
            .unwrap();
        tar.finish().unwrap();
    }
    let archive_bytes = fs::read(&archive).unwrap();
    fake.on_copy(move |_engine, _c, path| {
        if path == "/job/state/snapshot.sqlite" {
            return Some(Ok(pointer_bytes.clone()));
        }
        if path == "/job/state/snapshot-1" {
            return Some(Ok(archive_bytes.clone()));
        }
        None
    });
    let attempt = finish(&runner);
    fake.clear_copy_hook();
    assert!(
        attempt
            .diagnostics
            .iter()
            .any(|note| note.contains("state not kept: over")),
        "{:?}",
        attempt.diagnostics
    );
    assert!(!runner
        .directory("acceptance")
        .join("outputs/state")
        .exists());
    assert_clean(&runner);
}

#[test]
fn docker_state_copy_deadline_kills_and_removes_partial_copy() {
    for partial in ["directory", "file", "missing"] {
        let fake = wrq_runner::MockEngine::install();
        let (dir, old_runner, mut job) = fixture("mkdir -p state; echo done");
        let mut config = old_runner.config().clone();
        config.state_copy_timeout = Duration::from_millis(100);
        let runner = Runner::open(dir.path().join("attempts"), config).unwrap();
        fs::write(
            dir.path().join("tree/compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
        )
        .unwrap();
        job.outputs = vec!["state".into()];
        start(&dir, &runner, &job);
        fake.on_call(|_engine, op| {
            if op.starts_with("cp ") && op.ends_with(":/job/state") {
                return Some(Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "state copy timed out",
                )));
            }
            None
        });
        let started = std::time::Instant::now();
        let attempt = finish(&runner);
        fake.clear_hook();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(attempt.phase, Phase::Ended);
        assert!(
            attempt
                .diagnostics
                .iter()
                .any(|d| d.contains("state not kept: over the ")),
            "{:?}",
            attempt.diagnostics
        );
        assert!(!runner
            .directory("acceptance")
            .join("outputs/state")
            .exists());
        let _ = partial;
        assert_clean(&runner);
    }
}

#[test]
fn docker_state_copy_size_cap_stops_copy_and_drops_partial_state() {
    for finishes in [false, true] {
        let fake = wrq_runner::MockEngine::install();
        let (dir, old_runner, mut job) = fixture("mkdir -p state; echo done");
        let mut config = old_runner.config().clone();
        config.state_copy_timeout = Duration::from_millis(250);
        config.state_copy_max_bytes = 1 << 30;
        config.state_copy_poll = Duration::from_millis(20);
        let runner = Runner::open(dir.path().join("attempts"), config).unwrap();
        fs::write(
            dir.path().join("tree/compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
        )
        .unwrap();
        job.outputs = vec!["state".into()];
        start(&dir, &runner, &job);
        fake.on_call(|_engine, op| {
            if op.starts_with("cp ") && op.ends_with(":/job/state") {
                return Some(Err(std::io::Error::new(
                    std::io::ErrorKind::FileTooLarge,
                    "over cap",
                )));
            }
            None
        });
        let started = std::time::Instant::now();
        let attempt = finish(&runner);
        fake.clear_hook();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            attempt
                .diagnostics
                .iter()
                .any(|d| d.contains("state not kept: over 1 GiB")),
            "{:?}",
            attempt.diagnostics
        );
        assert!(!runner
            .directory("acceptance")
            .join("outputs/state")
            .exists());
        let _ = finishes;
        assert_clean(&runner);
    }
}

#[test]
fn docker_state_copy_under_size_cap_is_kept() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, old_runner, mut job) = fixture("mkdir -p state; echo ok > state/report");
    let mut config = old_runner.config().clone();
    config.state_copy_max_bytes = 1 << 30;
    config.state_copy_poll = Duration::from_millis(20);
    let runner = Runner::open(dir.path().join("attempts"), config).unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
    )
    .unwrap();
    job.outputs = vec!["state".into()];
    start(&dir, &runner, &job);
    let attempt = finish(&runner);
    assert_eq!(attempt.outcome, Some(Outcome::Passed));
    assert_eq!(
        fs::read_to_string(runner.directory("acceptance").join("outputs/state/report")).unwrap(),
        "ok\n"
    );
    assert_clean(&runner);
}

#[test]
fn docker_missing_state_copy_reports_docker_error() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("echo done");
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
    )
    .unwrap();
    job.outputs = vec!["state".into()];
    start(&dir, &runner, &job);
    let attempt = finish(&runner);
    assert!(attempt
        .diagnostics
        .iter()
        .any(|line| line.contains("docker cp")));
    assert_clean(&runner);
}

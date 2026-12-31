#[test]
fn docker_maintenance_expiry_preserves_unobserved_outcome() {
    use std::collections::BTreeMap;
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.admit_all();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.lease = None;
    let runner = Arc::new(
        wrq_runner::Runner::open(
            dir.path().join("attempts"),
            wrq_runner::RunnerConfig {
                retention_age: Duration::ZERO,
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services: {job: {image: 'alpine:3.20', command: ['true']}}\n",
    )
    .unwrap();
    runner
        .start(wrq_runner::RunRequest {
            id: "job-1",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();

    // Complete maintenance before the coordinator observes the exit, as between poll rounds.
    runner.maintain().unwrap();
    assert!(runner.directory("job-1").exists());
    assert_eq!(
        coordinator.state.jobs["job-1"].phase,
        wrq_runner::Phase::Running
    );
    let result = runner.poll("job-1").map_err(Into::into);
    let task = std::thread::spawn(move || result);
    let until = Instant::now() + Duration::from_secs(2);
    while !task.is_finished() && Instant::now() < until {
        std::thread::yield_now();
    }
    assert!(task.is_finished());
    let mut tasks = BTreeMap::from([("job-1".into(), task)]);
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut None,
        false,
        Duration::from_secs(1),
    )
    .unwrap();
    let job = &coordinator.state.jobs["job-1"];
    assert_eq!(job.phase, wrq_runner::Phase::Ended);
    assert_eq!(job.outcome, Some(wrq_runner::Outcome::Passed));
}

#[test]
fn docker_shared_image_removal_refusal_keeps_serving() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(root.join("attempts"), Default::default()).unwrap();
    let key = "a".repeat(64);
    let tag = format!("localhost/wrq-build/{}:{key}", runner.instance());
    let file = root.join("Dockerfile");
    fs::write(&file, "FROM alpine:3.20\n").unwrap();
    assert_eq!(
        fake.docker(&[
            "build",
            "--tag",
            &tag,
            "--label",
            &format!("wrq.image.runner={}", runner.instance()),
            "--label",
            "wrq.component=job",
            "--file",
            file.to_str().unwrap(),
            "--",
            root.to_str().unwrap()
        ])
        .code,
        0
    );
    let refused_path = root.join("refused");
    fake.on_call(move |_engine, op| {
        if op.starts_with("delete_image ") {
            let _ = fs::write(&refused_path, "");
            return Some(Err(std::io::Error::other("removal-refused")));
        }
        None
    });
    let stop = Arc::new(AtomicBool::new(false));
    let thread_root = root.clone();
    let thread_stop = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        crate::service::serve_inner(
            &thread_root,
            crate::store_tests::state().ledger.config().clone(),
            wrq_runner::RunnerConfig {
                build_retention_age: Duration::ZERO,
                ..Default::default()
            },
            120_000,
            ArchiveLimits::default(),
            Duration::from_millis(200),
            &thread_stop,
            None,
            None,
        )
    });
    wait_recovered(&root);
    let log_dir = root.join("attempts/image-builds");
    fs::create_dir_all(&log_dir).unwrap();
    let index = log_dir.join(&key);
    fs::write(&index, "cached image\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    while !root.join("refused").exists() {
        assert!(Instant::now() < deadline, "no removal attempted");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    let mut submit = Request::new("submit");
    let mut submission = crate::fixtures::container_submission("after-refusal").unwrap();
    submission.lease = None;
    submission.archive = crate::archive_tests::archive_files(&[(
        "compose.yml",
        "services: {job: {image: 'alpine:3.20', command: ['true']}}\n",
    )]);
    submit.submission = Some(submission);
    let call = |request: &Request| {
        let mut output = Vec::new();
        crate::proxy(
            &root,
            &request.verb,
            Cursor::new(format!("{}\n", serde_json::to_string(request).unwrap())),
            &mut output,
        )
        .unwrap();
        serde_json::from_slice::<crate::Response>(&output).unwrap()
    };
    let reply = call(&submit);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    let mut status = Request::new("status");
    status.id = Some(reply.jobs[0].id.clone());
    loop {
        let job = &call(&status).jobs[0];
        if job.phase == wrq_runner::Phase::Ended {
            assert_eq!(job.outcome, Some(wrq_runner::Outcome::Passed));
            break;
        }
        assert!(Instant::now() < deadline);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    assert!(index.exists());
    stop.store(true, Ordering::Relaxed);
    thread.join().unwrap().unwrap();
    fake.clear_hook();
    assert_eq!(fake.docker(&["image", "rm", &tag]).code, 0);
}

#[test]
fn docker_periodic_maintenance_collects_unreferenced_archives() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let thread_root = root.clone();
    let host = format!(
        "maintenance-{}",
        root.file_name().unwrap().to_string_lossy()
    );
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        crate::service::serve_inner(
            &thread_root,
            crate::store_tests::state().ledger.config().clone(),
            wrq_runner::RunnerConfig {
                host,
                ..Default::default()
            },
            120_000,
            ArchiveLimits::default(),
            Duration::from_millis(200),
            &thread_stop,
            None,
            None,
        )
    });
    let started = Instant::now();
    while !root.join("coordinator.sock").exists() {
        assert!(started.elapsed() < Duration::from_secs(120));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    let input = format!("{}\n", serde_json::to_string(&Request::new("ls")).unwrap());
    crate::proxy(&root, "ls", Cursor::new(input), Vec::new()).unwrap();
    // The start's own sweep removes an orphan left before it ended; only the periodic one, which
    // this test is for, removes one left after (: a coverage floor that raced on this).
    wait_recovered(&root);
    fs::create_dir_all(root.join("archives")).unwrap();
    let orphan = root.join("archives/unreferenced.tar.gz");
    fs::write(&orphan, "left after a failed submission").unwrap();
    crate::input_retention_tests::age_archive(&root.join("archives/unreferenced"));
    while orphan.exists() {
        assert!(started.elapsed() < Duration::from_secs(120));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    stop.store(true, Ordering::Relaxed);
    thread.join().unwrap().unwrap();
}

/// Wait until the service at `root` answers and has finished reconciling its start: what a test
/// that reads the outcome of a job the start settles needs before it asks.
pub(crate) fn wait_recovered(root: &std::path::Path) {
    let start = Instant::now();
    loop {
        let mut output = Vec::new();
        let input = format!("{}\n", serde_json::to_string(&Request::new("ls")).unwrap());
        if crate::proxy(root, "ls", Cursor::new(input), &mut output).is_ok() {
            if let Ok(response) = serde_json::from_slice::<crate::Response>(&output) {
                if response.recovering.is_none() {
                    return;
                }
            }
        }
        assert!(start.elapsed() < Duration::from_secs(120));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}

/// A job that ran to its end on the local Docker, with the guard that removes whatever its runner
/// made there when the test ends (keep it alive to the end of the test).
pub(crate) fn ended_job(
    root: &std::path::Path,
    observed: bool,
) -> (
    wrq_runner::RunnerConfig,
    crate::docker_fixture_tests::Created,
) {
    use crate::{Manager, SqliteStore, Store};
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::manager_tests::submission();
    submission.lease = None;
    submission.job_file = submission
        .job_file
        .replace("timeout='5s'", "timeout='300s'");
    submission
        .job_file
        .push_str("\ncommand=['sh','-c','echo retained; exit 23']\n");
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
    coordinator.state.ledger.admit_all();
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Running;
    coordinator.store.save(&coordinator.state).unwrap();
    let job = coordinator.state.jobs["job-1"].clone();
    fs::write(
        job.tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n",
    )
    .unwrap();
    let config = wrq_runner::RunnerConfig {
        host: format!("retention-{}", root.file_name().unwrap().to_string_lossy()),
        disk_floor: 0,
        ..Default::default()
    };
    let created = crate::docker_fixture_tests::Created {
        root: root.to_path_buf(),
        host: config.host.clone(),
    };
    let runner = wrq_runner::Runner::new(root.join("attempts"), config.clone()).unwrap();
    let file = wrq_core::JobFile::parse(&job.job_file).unwrap();
    let mut attempt = runner
        .start(wrq_runner::RunRequest {
            id: &job.id,
            tree: &job.tree,
            job: file.job(&job.name).unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: &job.source.project,
            worktree: &job.source.worktree,
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(300);
    while attempt.phase != wrq_runner::Phase::Ended {
        assert!(Instant::now() < deadline);
        attempt = runner.poll(&job.id).unwrap();
    }
    assert_eq!(attempt.outcome, Some(wrq_runner::Outcome::Failed(23)));
    if observed {
        coordinator.observed(&job.id, Ok(attempt), false).unwrap();
    }
    (config, created)
}

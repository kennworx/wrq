#[test]
fn deploy_hold_service_passes_expire_during_recovery_and_resume_admission() {
    use crate::service::{advance_startup, tick, TEST_NOW};
    use wrq_runner::Phase;

    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let mut coordinator = crate::fixtures::basic(root).unwrap();
    let runner =
        Arc::new(wrq_runner::Runner::new(root.join("attempts"), Default::default()).unwrap());
    let _created = crate::docker_fixture_tests::Created {
        root: root.into(),
        host: runner.config().host.clone(),
    };
    let admitted = coordinator.state.ledger.admit_all().pop().unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Running;
    job.lease = None;
    job.job_file = job.job_file.replace("timeout='5s'", "timeout='300s'");
    fs::write(
        job.tree.join("compose.yml"),
        "services: {job: {image: 'alpine:3.20', command: [sleep, '300']}}",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse(&job.job_file).unwrap();
    let attempt = runner
        .start(wrq_runner::RunRequest {
            id: &job.id,
            tree: &job.tree,
            job: file.job(&job.name).unwrap(),
            cpu_ids: &admitted.cpus,
            args: &[],
            project: &job.source.project,
            worktree: &job.source.worktree,
            owner: job.source.owner.as_deref(),
            tests_pool: admitted.tests_pool.as_ref(),
        })
        .unwrap();
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    let start = crate::service::now();
    let mut second = crate::fixtures::container_submission("job-2").unwrap();
    second.lease = None;
    crate::fixtures::submit(&mut coordinator, second, start).unwrap();
    let queued = &coordinator.state.jobs["job-2"];
    fs::write(
        queued.tree.join("compose.yml"),
        "services: {job: {image: 'alpine:3.20', command: ['true']}}",
    )
    .unwrap();
    let mut hold = Request::new("deploy-hold");
    hold.reason = Some("deploying test".into());
    hold.hold_limit_minutes = Some(1);
    coordinator.handle(&hold, start).unwrap();
    let mut tasks = std::collections::BTreeMap::new();
    let mut polled = Some(wrq_runner::clock::std_instant());
    TEST_NOW.set(Some(start + 59_999));
    tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        Duration::from_secs(1),
    )
    .unwrap();
    assert_eq!(coordinator.state.jobs["job-2"].phase, Phase::Queued);

    // Hold the recovery result channel open: a pass cannot finish reconciliation.
    let (send, receive) = std::sync::mpsc::channel();
    let (resume, blocked) = std::sync::mpsc::channel::<()>();
    let task = std::thread::spawn(move || {
        let _ = blocked.recv();
        drop(send);
        Ok(())
    });
    let mut recovery = crate::service::Recovery {
        task: Some(task),
        results: Some(receive),
        checked: Arc::default(),
        docker_calls: Arc::default(),
        reported_calls: 0,
        docker_error: None,
        stop: Arc::default(),
    };
    coordinator.recovering = Some(1);
    TEST_NOW.set(Some(start + 60_000));
    advance_startup(
        &mut recovery,
        &mut Default::default(),
        &mut coordinator,
        &runner,
        &mut crate::service::PassTiming::new(),
    )
    .unwrap();
    drop(resume);
    drop(recovery);
    assert_eq!(coordinator.recovering, Some(1));
    let status = coordinator
        .handle(&Request::new("queue-status"), start + 60_000)
        .unwrap();
    assert!(
        status.queue_hold.is_none(),
        "hold must expire during recovery"
    );
    assert_eq!(
        status.progress,
        "queue hold expired after 1m; queue released"
    );
    coordinator.recovering = None;
    // Repeat on the regular admission pass; neither path requires a deploy client to release it.
    coordinator.handle(&hold, start + 60_000).unwrap();
    TEST_NOW.set(Some(start + 120_000));
    tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        Duration::from_secs(1),
    )
    .unwrap();
    assert!(coordinator.state.queue_hold().is_none());
    assert_eq!(coordinator.state.jobs["job-2"].phase, Phase::Running);
    for task in tasks.into_values() {
        task.join().unwrap().unwrap();
    }
    assert_eq!(runner.poll("job-1").unwrap().phase, Phase::Running);
    assert!(coordinator.switching_to.is_none());
}

#[test]
fn job_image_cleanup_defers_service_actions_until_apply_ends() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let active = Arc::new(());
    coordinator.job_image_apply = Arc::downgrade(&active);
    crate::service::outside_job_image_apply(&mut coordinator, |_| panic!("apply is active"));
    drop(active);
    let mut resumed = false;
    crate::service::outside_job_image_apply(&mut coordinator, |_| resumed = true);
    assert!(resumed);
}

#[test]
fn startup_reporting_does_not_wait_for_stderr() {
    use std::io::Write;
    use std::os::{fd::OwnedFd, unix::net::UnixStream};
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut sink, _never_read) = UnixStream::pair().unwrap();
    sink.set_nonblocking(true).unwrap();
    let error = sink.write_all(&vec![0; 1_048_576]).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
    sink.set_nonblocking(false).unwrap();
    let output = Command::new("timeout")
        .args(["-k", "1", "3"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "core::service_tests::startup_report_in_child"])
        .env("WRQ_TEST_STARTUP_REPORT", dir.path())
        .stderr(Stdio::from(OwnedFd::from(sink)))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let step = crate::Startup::read(dir.path()).unwrap();
    assert_eq!(
        step.to_string(),
        format!("service up, since {}", step.since.to_utc_text().unwrap())
    );
}

#[test]
fn startup_report_in_child() {
    if let Some(root) = std::env::var_os("WRQ_TEST_STARTUP_REPORT") {
        let root = std::path::Path::new(&root);
        crate::switch_guard::startup_step(root, "HTTP bind");
        crate::switch_guard::ready_once(&mut false, true, root).unwrap();
    }
}

#[test]
fn service_loop_detects_a_disconnected_socket_acceptor() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    drop(send);
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let error =
        crate::service::poll_socket(&receive, &mut coordinator, &runner, &snapshots).unwrap_err();
    assert_eq!(error.to_string(), "socket acceptor stopped");
}

// r[verify storage.startup-preflight]
#[test]
fn combined_startup_rejects_legacy_storage_before_writing_other_databases() {
    let databases = [
        ("state.sqlite", "use a fresh database"),
        ("samples.sqlite", "use a fresh samples.sqlite database"),
        ("attempts/attempts.sqlite", "use a fresh attempt database"),
        (
            "attempts/volume-reservations.sqlite",
            "use a fresh volume reservation database",
        ),
    ];
    for (legacy, message) in databases {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path();
        let path = root.join(legacy);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE old_records (payload TEXT)")
            .unwrap();
        drop(db);
        let before = fs::read(&path).unwrap();

        let error = crate::service::serve(
            root,
            crate::store_tests::state().ledger.config().clone(),
            wrq_runner::RunnerConfig::default(),
            120_000,
            ArchiveLimits::default(),
            &Arc::default(),
            None,
        )
        .err()
        .unwrap();

        assert!(format!("{error:#}").contains(message), "{error:#}");
        assert_eq!(fs::read(path).unwrap(), before);
        for (database, _) in databases {
            assert_eq!(root.join(database).exists(), database == legacy);
            assert!(!root.join(format!("{database}-wal")).exists());
        }
    }
}

#[test]
fn service_loop_returns_failed_readiness_publication() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let config = crate::fixtures::basic(&root)
        .unwrap()
        .state
        .ledger
        .config()
        .clone();
    let (entered, at_loop) = std::sync::mpsc::channel();
    let (resume, release) = std::sync::mpsc::channel();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner_with_poll(
                &root,
                config,
                wrq_runner::RunnerConfig::default(),
                120_000,
                ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                None,
                None,
                20,
                None,
                None,
                Some(crate::service::LoopPause {
                    fixture: None,
                    after_end: None,
                    entered,
                    release,
                }),
            )
        });
        at_loop.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(crate::Startup::read(&root).unwrap().step, "reconcile");
        fs::remove_file(root.join("startup.sqlite")).unwrap();
        fs::create_dir(root.join("startup.sqlite")).unwrap();
        resume.send(()).unwrap();
        let error = service.join().unwrap().err().unwrap();
        assert_eq!(error.to_string(), "cannot publish startup readiness");
    });
    assert!(crate::Startup::read(&root).is_none());
}

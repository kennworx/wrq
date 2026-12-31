fn job_and_prepared_images(fake: &MockEngine, root: &Path, runner: &Runner, age_ms: u64) -> String {
    let prepared = format!(
        "localhost/wrq-build/{}:{}",
        runner.instance(),
        "a".repeat(64)
    );
    let labels: std::collections::BTreeMap<_, _> = [
        ("wrq.managed".into(), "true".into()),
        ("wrq.component".into(), "job".into()),
        (
            "wrq.created".into(),
            (crate::service::now() - age_ms).to_string(),
        ),
        ("wrq.image.runner".into(), runner.instance().into()),
    ]
    .into();
    fake.images(
        [
            ("job:fixture".into(), labels.clone()),
            (prepared.clone(), labels),
        ],
        root,
    );
    prepared
}

#[test]
fn job_image_cleanup_uses_raised_floors_after_plain_reload() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let runner = Arc::new(Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap());
    let prepared = job_and_prepared_images(&fake, root, &runner, 90_000_000);
    let mut coordinator = fixtures::basic(root).unwrap();
    coordinator.local_runner = Some(runner);
    let call = |c: &mut _, r: &Request| crate::base_prune_tests::ask(c, r).join().unwrap();
    let mut req = Request::new("images-clean-job");
    assert_eq!(
        call(&mut coordinator, &req)
            .image_plan
            .unwrap()
            .would_remove,
        2
    );

    let path = root.join("host.toml");
    fs::write(
        &path,
        format!("image_job_min_age='48h'\nimage_prepared_min_age='48h'\n{HOST}"),
    )
    .unwrap();
    coordinator.config_path = Some(path);
    assert!(coordinator
        .handle(&Request::new("reload"), 1)
        .unwrap()
        .switching_to
        .is_none());
    assert_eq!(
        call(&mut coordinator, &req)
            .image_plan
            .unwrap()
            .would_remove,
        0
    );
    req.min_age_s = Some(3600);
    assert_eq!(
        call(&mut coordinator, &req)
            .image_plan
            .unwrap()
            .would_remove,
        1
    );

    coordinator.handle(&Request::new("queue-hold"), 2).unwrap();
    req.verb = "images-apply-job-clean".into();
    req.engine_quiescent = true;
    let (client, server) = UnixStream::pair().unwrap();
    super::dispatch(&mut coordinator, &req, server);
    let line = BufReader::new(client).lines().last().unwrap().unwrap();
    let reply: Response = serde_json::from_str(&line).unwrap();
    assert_eq!(reply.code, 0, "{reply:?}");
    assert_eq!(reply.image_plan.unwrap().would_remove, 1);
    assert_ne!(fake.docker(&["image", "inspect", "job:fixture"]).code, 0);
    assert_eq!(fake.docker(&["image", "rm", &prepared]).code, 0);
}

#[test]
fn image_sweep_uses_the_reloaded_interval_and_distinct_ages_in_the_service() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let runner_config = RunnerConfig {
        image_job_min_age_secs: 86_400,
        ..Default::default()
    };
    let runner = Runner::open(root.join("attempts"), runner_config.clone()).unwrap();
    let prepared = job_and_prepared_images(&fake, root, &runner, 45 * 60_000);
    drop(runner);
    let config = wrq_core::HostConfig::parse(&format!("image_job_min_age='24h'\n{HOST}")).unwrap();
    let reload = crate::Reload {
        path: root.join("host.toml"),
        requested: &AtomicBool::new(false),
    };
    let stop = Arc::new(AtomicBool::new(false));
    std::env::set_var("WRQ_READY_SECS", "0");
    thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner(
                root,
                config,
                runner_config,
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                Some(&reload),
                None,
            )
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            wait_for(|| root.join("coordinator.sock").exists());
            let report = || {
                request(root, &Request::new("version"))
                    .image_reports
                    .into_values()
                    .next()
            };
            wait_for(|| report().is_some());
            let first = report().unwrap();
            assert_eq!(first.removed, 0);
            fs::write(&reload.path, format!("image_sweep_interval='1s'\nimage_job_min_age='30m'\nimage_prepared_min_age='24h'\n{HOST}")).unwrap();
            let reply = request(root, &Request::new("reload"));
            assert!(
                reply.error.is_none() && reply.switching_to.is_none(),
                "{reply:?}"
            );
            wait_for(|| report().is_some_and(|report| report.sweep_ms > first.sweep_ms));
            assert_eq!(fake.docker(&["image", "inspect", "job:fixture"]).code, 0);
            assert_eq!(fake.docker(&["image", "inspect", &prepared]).code, 0);
        }));
        stop.store(true, Ordering::Relaxed);
        assert!(service.join().unwrap().unwrap().is_none());
        result.unwrap();
    });
    assert_eq!(fake.docker(&["image", "rm", &prepared]).code, 0);
}

#[test]
fn version_images_require_the_launcher_owner_and_readable_rollback_protection() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let policy = || super::version_images(root);
    std::env::remove_var("WRQ_LAUNCHER_VERSION");
    assert!(policy().unwrap().is_none());
    std::env::set_var("WRQ_LAUNCHER_VERSION", "1.0.0");
    std::env::set_var("WRQ_VERSION", "invalid");
    assert!(policy().is_err());
    std::env::set_var("WRQ_VERSION", "4.0.0");
    std::env::remove_var("WRQ_RUNNER_CONTAINER");
    assert!(policy().is_err());
    std::env::set_var("WRQ_RUNNER_CONTAINER", "wrq-runner");
    assert!(policy().unwrap().is_some());
    fs::create_dir_all(root.join("versions/1.0.0")).unwrap();
    fs::write(root.join("versions/notes"), "ignored").unwrap();
    assert!(policy().unwrap().is_some());
    fs::write(
        root.join("update-switch.json"),
        r#"{"previous":"3.0.0","target":"4.0.0","schema":1,"admitted":[]}"#,
    )
    .unwrap();
    assert!(policy().unwrap().is_none());
    fs::write(root.join("update-switch.json"), "invalid").unwrap();
    assert!(policy().is_err());
    let _fake = MockEngine::install();
    let runner = Arc::new(Runner::open(root.join("attempts"), RunnerConfig::default()).unwrap());
    let mut sweep = ImageSweep::default();
    sweep.tick_with_root(&runner, root, UnixMillis::from_millis(100), None, None);
    sweep.task.take().unwrap().join().unwrap();
    fs::remove_file(root.join("update-switch.json")).unwrap();
    fs::remove_dir_all(root.join("versions")).unwrap();
    fs::write(root.join("versions"), "not a directory").unwrap();
    assert!(policy().is_err());
}

fn request(root: &Path, request: &Request) -> Response {
    let mut socket = UnixStream::connect(root.join("coordinator.sock")).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(
        socket,
        "{}\n{}",
        request.verb,
        serde_json::to_string(request).unwrap()
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn image_sweep_delayed_inventory_allows_socket_lease_renewal_and_prompt_stop() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    delay_call(&fake, &root, "image ls");
    std::env::set_var("WRQ_READY_SECS", "0");
    let mut coordinator = fixtures::basic(&root).unwrap();
    let mut submission = fixtures::container_submission("leased-job").unwrap();
    submission.lease = Some("secret".into());
    coordinator.submit(&submission, 1).unwrap();
    coordinator.handle(&Request::new("queue-hold"), 2).unwrap();
    coordinator.store.save(&coordinator.state).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner(
                &root,
                config,
                RunnerConfig::default(),
                120_000,
                crate::ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                None,
                None,
            )
        });
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            wait_for(|| root.join("inventory").exists());
            let mut status = Request::new("status");
            status.id = Some("leased-job".into());
            let before = request(&root, &status).jobs[0].lease_until;
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            let mut wait = status.clone();
            wait.verb = "wait".into();
            wait.lease = submission.lease;
            assert!(request(&root, &wait).error.is_none());
            assert!(request(&root, &status).jobs[0].lease_until > before);
            assert!(!root.join("call-finished").exists());
        }));
        let at = Instant::now();
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
        result.unwrap();
        assert!(
            at.elapsed() < Duration::from_secs(2),
            "stop waited for delayed Docker"
        );
        assert!(!root.join("call-finished").exists());
    });
}

#[test]
fn image_sweep_keeps_serving_after_a_failed_pass() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let attempts = root.join("attempts");
    let runner = Arc::new(Runner::open(attempts.clone(), RunnerConfig::default()).unwrap());
    fs::write(attempts.join("image-claims.json"), "broken").unwrap();
    let mut sweep = ImageSweep::default();
    sweep.tick_with_root(&runner, root, UnixMillis::from_millis(10), None, None);
    wait_for(|| {
        sweep
            .task
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
    });
    fs::remove_file(attempts.join("image-claims.json")).unwrap();
    sweep.tick_with_root(&runner, root, UnixMillis::from_millis(600_010), None, None);
    wait_for(|| {
        sweep
            .task
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
    });
    assert!(!fake.calls().is_empty());
    super::join(thread::spawn(|| panic!("sweep test")));
}

// r[verify jobs.sweep-retry]
#[test]
fn docker_service_survives_a_disappearing_container_and_retries_periodic_maintenance() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let hook_root = root.clone();
    let gone_id = Arc::new(std::sync::Mutex::new(None::<String>));
    fake.on_call(move |engine, op| {
        if op.starts_with("list_containers") && hook_root.join("inject").exists() {
            let mut slot = gone_id.lock().unwrap();
            if slot.is_none() {
                let instance = fs::read_to_string(hook_root.join("attempts/runner-id"))
                    .or_else(|_| fs::read_to_string(hook_root.join("runner-id")))
                    .unwrap_or_default();
                let label = format!("wrq.runner={}", instance.trim());
                let id = engine
                    .docker(&["create", "--name", "gone-container", "--label", &label, "alpine"])
                    .text()
                    .trim()
                    .to_owned();
                *slot = Some(id);
            }
        } else if let Some(target) = op.strip_prefix("inspect ") {
            let matches_gone = gone_id
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|id| id == target);
            if matches_gone {
                let _ = fs::write(hook_root.join("inspected"), "");
                engine.docker(&["rm", "--force", target]);
                return Some(Err(std::io::Error::other(format!(
                    "Error response from daemon: no container with ID {target} found in database: no such container"
                ))));
            }
        } else if op == "list_images"
            && hook_root.join("inject").exists()
            && !hook_root.join("failed").exists()
        {
            let _ = fs::write(hook_root.join("failed"), "");
            return Some(Err(std::io::Error::other("database busy")));
        }
        None
    });
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner(
                &root,
                crate::store_tests::state().ledger.config().clone(),
                wrq_runner::RunnerConfig::default(),
                120_000,
                ArchiveLimits::default(),
                Duration::from_millis(200),
                &stop,
                None,
                None,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut before = 0;
        let image_lists = || {
            fake.calls()
                .iter()
                .filter(|call| *call == "list_images")
                .count()
        };
        let recovered = loop {
            if service.is_finished() || Instant::now() >= deadline {
                break false;
            }
            if root.join("coordinator.sock").exists() {
                let request = serde_json::to_vec(&Request::new("status")).unwrap();
                let mut output = Vec::new();
                crate::proxy(&root, "status", Cursor::new(request), &mut output).unwrap();
                let reply = serde_json::from_slice::<crate::Response>(&output).unwrap();
                assert_eq!(reply.error, None);
                if reply.recovering.is_none() {
                    if !root.join("inject").exists() {
                        before = image_lists();
                        fs::write(root.join("inject"), "").unwrap();
                    }
                    if root.join("inspected").exists()
                        && root.join("failed").exists()
                        && image_lists() > before
                    {
                        break true;
                    }
                }
            }
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        };
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
        assert!(recovered, "the image listing was not retried");
    });
}

/// Fake Docker: it answers nothing and at once until the flag file exists; its next call then
/// hangs for 3 s (the periodic maintenance polls and samples through Docker). Runs in its own
/// process under nextest, so changing `PATH` here reaches no other test.
#[test]
fn ls_and_status_answer_while_a_stats_call_hangs() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let flag = root.join("hang");
    let script = bin.join("docker");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n[ -e '{0}' ] && rm '{0}' && sleep 3\nexit 0\n",
            flag.display()
        ),
    )
    .unwrap();
    std::os::unix::fs::PermissionsExt::set_mode(
        &mut fs::metadata(&script).unwrap().permissions(),
        0o755,
    );
    fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::env::set_var(
        "PATH",
        format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
    );
    let (thread_root, stop) = (root.clone(), Arc::new(AtomicBool::new(false)));
    let thread_stop = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        crate::service::serve_inner(
            &thread_root,
            crate::store_tests::state().ledger.config().clone(),
            wrq_runner::RunnerConfig::default(),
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
        assert!(started.elapsed() < Duration::from_secs(60));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    // The socket exists before the service has started, so it is up once it has answered.
    let ask = |verb: &str| {
        let input = format!("{}\n", serde_json::to_string(&Request::new(verb)).unwrap());
        let mut output = Vec::new();
        crate::proxy(&root, verb, Cursor::new(input), &mut output).unwrap();
        serde_json::from_slice::<crate::Response>(&output).unwrap()
    };
    ask("ls");
    fs::write(&flag, "").unwrap();
    // Past the maintenance interval, so the hanging call is in flight.
    wrq_runner::clock::sleep_blocking(Duration::from_millis(600));
    for verb in ["ls", "status"] {
        let asked = Instant::now();
        assert_eq!(ask(verb).error, None);
        assert!(asked.elapsed() < Duration::from_secs(2), "{verb} waited");
    }
    stop.store(true, Ordering::Relaxed);
    thread.join().unwrap().unwrap();
}

/// On the fake Docker: a service with a reload waiting and its web page bound reloads, starts a
/// submitted job, and when it stops while the job runs it marks the job as having seen the stop;
/// the job's containers stay until the test cancels it.
#[test]
fn a_service_that_reloads_and_serves_the_page_marks_its_running_job_at_its_stop() {
    use crate::{Manager, SqliteStore};
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        config.clone(),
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
        .push_str("\ncommand=['sh','-c','echo started; sleep 300']\n");
    request.submission = Some(submission);
    coordinator.handle(&request, 0).unwrap();
    let job = coordinator.state.jobs["job-1"].clone();
    fs::write(
        job.tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n",
    )
    .unwrap();
    drop(coordinator);
    let host_config = root.join("host.toml");
    fs::write(
        &host_config,
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let runner_config = wrq_runner::RunnerConfig {
        host: format!("reload-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    let requested = AtomicBool::new(true);
    let reload = crate::Reload {
        path: host_config,
        requested: &requested,
    };
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let http = crate::http::HttpServer::bind("127.0.0.1:0", &root, &runner_config.host).unwrap();
    std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner(
                &root,
                config,
                runner_config.clone(),
                120_000,
                ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                Some(&reload),
                Some(http),
            )
        });
        wait_recovered(&root);
        let started = Instant::now();
        loop {
            let input = format!("{}\n", serde_json::to_string(&Request::new("ls")).unwrap());
            let mut output = Vec::new();
            crate::proxy(&root, "ls", Cursor::new(input), &mut output).unwrap();
            let response: crate::Response = serde_json::from_slice(&output).unwrap();
            if response
                .jobs
                .first()
                .is_some_and(|job| job.phase == wrq_runner::Phase::Running)
            {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(60), "{response:?}");
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
    });
    assert!(!requested.load(Ordering::Relaxed), "the reload was taken");
    let runner = wrq_runner::Runner::open(root.join("attempts"), runner_config.clone()).unwrap();
    assert!(runner.attempt(&job.attempt_id()).unwrap().runner_stopped);
    let runner = wrq_runner::Runner::new(root.join("attempts"), runner_config).unwrap();
    let cancelled = runner.cancel(&job.attempt_id()).unwrap();
    assert_eq!(cancelled.outcome, Some(wrq_runner::Outcome::Cancelled));
}

fn named_submission(id: &str, dockerfile: Option<&str>) -> Submission {
    let mut submission = crate::fixtures::container_submission(id).unwrap();
    submission.lease = None;
    submission.source.repository = Some("forge.example/team-a/checker".into());
    submission.job_file.push_str(
        "\nimage = 'checker'\ntools = false\n[images.checker]\ndockerfile = 'Checker.Dockerfile'\n",
    );
    let mut files = vec![(
        "compose.yml",
        "services: {job: {image: 'unused.invalid/checker', command: ['sh', '-c', 'echo attempt-first; echo attempt-second']}}\n",
    )];
    files.extend(dockerfile.map(|recipe| ("Checker.Dockerfile", recipe)));
    files.extend([
        (".dockerignore", "src/a\n"),
        (".containerignore/nested/rules", "src/b\n"),
        ("Checker.Dockerfile.dockerignore", "src/b\n"),
        ("src/a", "a"),
        ("src/b", "b"),
    ]);
    submission.archive = crate::archive_tests::archive_files(&files);
    submission
}

fn request(root: &Path, request: &Request) -> Response {
    wire_request(root, &request.verb, &serde_json::to_value(request).unwrap())
}

fn wire_request(root: &Path, verb: &str, request: &serde_json::Value) -> Response {
    let mut output = Vec::new();
    crate::proxy(root, verb, Cursor::new(format!("{request}\n")), &mut output).unwrap();
    serde_json::from_slice(&output).unwrap()
}

fn submit_named(root: &Path, id: &str, recipe: Option<&str>) -> Response {
    let mut submit = Request::new("submit");
    submit.submission = Some(named_submission(id, recipe));
    request(root, &submit)
}

fn await_job(root: &Path, id: &str, condition: impl Fn(&crate::Job) -> bool) -> crate::Job {
    let mut status = Request::new("status");
    status.id = Some(id.into());
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let job = request(root, &status).jobs.remove(0);
        if condition(&job) {
            return job;
        }
        assert!(
            Instant::now() < deadline,
            "{id}: {:?} {:?}",
            job.phase,
            job.outcome
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(15));
    }
}

fn feed_wait(root: &Path, id: &str, after: u64) -> Response {
    let mut wait = Request::new("wait");
    wait.id = Some(id.into());
    wait.after = after;
    let mut wire = serde_json::to_value(wait).unwrap();
    wire["build_feed"] = true.into();
    let reply = wire_request(root, "wait", &wire);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    reply
}

fn replay_named(address: &str, seq: &mut u64) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let reply = crate::http_tests::get_build_feed(address, "checker-retry", *seq, 0);
        *seq = reply["next"]["seq"].as_u64().unwrap();
        if reply["stream"].is_string() || reply["ended"] == true {
            assert_eq!(reply["gap"], false);
            return reply;
        }
        assert!(Instant::now() < deadline, "waiting for replay: {reply}");
    }
}

#[test]
fn base_image_prune_refuses_after_cancelling_the_last_build_requester() {
    base_image_prune_cancelled_build(false);
}

#[test]
fn base_image_prune_keeps_obligation_without_build_settlement_proof() {
    base_image_prune_cancelled_build(true);
}

fn base_image_prune_cancelled_build(fail: bool) {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    coordinator.cancel("job-1", 1001).unwrap();
    fs::write(root.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let old = "localhost/checker:v0";
    for i in 0..4 {
        let tag = format!("localhost/checker:v{i}");
        assert_eq!(
            fake.docker(&[
                "build",
                "--tag",
                &tag,
                "--label",
                "wrq.managed=true",
                "--label",
                "wrq.component=job-base-image",
                "--label",
                &format!("wrq.pin=v{i}"),
                "--label",
                &format!("wrq.created={i}"),
                "--",
                root.to_str().unwrap()
            ])
            .code,
            0
        );
    }
    let root_clone = root.clone();
    let old_clone = old.to_owned();
    fake.on_call(move |engine, op| {
        if op.starts_with("build ") {
            let _ = fs::write(root_clone.join("building"), "");
            while !root_clone.join("finish").exists() {
                wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            }
            if engine.docker(&["image", "inspect", &old_clone]).code != 0 {
                return Some(Err(std::io::Error::other("base image missing")));
            }
            if root_clone.join("fail-build").exists() {
                return Some(Err(std::io::Error::other("simulated build failure")));
            }
        }
        None
    });
    if fail {
        fs::write(root.join("fail-build"), "").unwrap();
    }
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", &root);
    let mut submission = named_submission("build-pin", Some(&format!("FROM {old}\n")));
    submission.source.repository = None;
    coordinator.submit(&submission, 1002).unwrap();
    let runner =
        Arc::new(wrq_runner::Runner::new(root.join("attempts"), Default::default()).unwrap());
    let job = coordinator.state.jobs["build-pin"].clone();
    let locked = crate::image_fence::Fence::lock().unwrap();
    assert!(!coordinator.image_checks.allow(&job, &runner, &root, true));
    assert!(!coordinator.image_checks.probes.contains_key(&job.id));
    drop(locked);
    assert!(!coordinator.image_checks.allow(&job, &runner, &root, true));
    let deadline = Instant::now() + Duration::from_secs(3);
    while !root.join("building").exists() {
        assert!(Instant::now() < deadline);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    coordinator.cancel("build-pin", 1003).unwrap();
    crate::image_fence::intake(&coordinator, false).unwrap();
    let mut apply = Request::new("images-base-prune");
    apply.id = Some("prune".into());
    let refusal = crate::base_prune_tests::ask(&mut coordinator, &apply)
        .join()
        .unwrap();
    assert!(refusal
        .error
        .unwrap()
        .contains("settlement of local image builds"));
    assert!(!fake.calls().iter().any(|cmd| cmd.starts_with("image rm ")));
    if fail {
        let mut builds = Vec::new();
        super::check(&runner, &job, &job.id, &Default::default(), &mut builds).unwrap();
        assert_eq!(builds.len(), 1);
        fs::write(root.join("finish"), "").unwrap();
        super::settle_local_builds(&root.join("not-a-marker"), &builds);
        assert!(!builds[0].settlement_confirmed());
        let reply = crate::base_prune_tests::ask(&mut coordinator, &apply)
            .join()
            .unwrap();
        assert!(reply
            .error
            .unwrap()
            .contains("settlement of local image builds"));
    } else {
        fs::write(root.join("finish"), "").unwrap();
    }
    while !fail
        && fs::read_dir(&root).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("build-work-")
        })
    {
        assert!(Instant::now() < deadline);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    if !fail {
        super::settle_local_builds(&root.join("not-a-marker"), &[]);
    }
    let images = fake.docker(&["image", "ls", "--quiet", "--no-trunc"]);
    assert_eq!(images.code, 0);
    for image in std::str::from_utf8(&images.stdout).unwrap().lines() {
        assert_eq!(fake.docker(&["image", "rm", "--force", image]).code, 0);
    }
}

// r[verify jobs.image-build]
// r[verify jobs.image-log]
// r[verify jobs.image-failure]
// r[verify jobs.image-quota]
#[test]
fn named_image_shares_build_failure_then_retries_and_runs_without_tools() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let root_clone = root.clone();
    fake.on_build_stream(move |_, args, emit| {
        use std::io::Write as _;
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root_clone.join("calls"))
            .unwrap();
        writeln!(file, "build").unwrap();
        emit("build started");
        emit("still building");
        if !root_clone.join("release").exists() {
            while !root_clone.join("release").exists() {
                wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
            }
            #[cfg(unix)]
            let status = {
                use std::os::unix::process::ExitStatusExt as _;
                std::process::ExitStatus::from_raw(1 << 8)
            };
            #[cfg(not(unix))]
            let status = std::process::ExitStatus::default();
            return Some(Ok(std::process::Output {
                status,
                stdout: Vec::new(),
                stderr: b"fetch of elan release failed\n".to_vec(),
            }));
        }
        while !root_clone.join("finish").exists() {
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        }
        if let Some(context) = args.last() {
            let ctx = Path::new(context);
            for ignore in [
                ".dockerignore",
                ".containerignore",
                "Checker.Dockerfile.dockerignore",
            ] {
                if ctx.join(ignore).exists() {
                    return Some(Err(std::io::Error::other(format!(
                        "unfiltered upload control: {ignore}"
                    ))));
                }
            }
            if !(ctx.join("src/a").is_file() && ctx.join("src/b").is_file()) {
                return Some(Err(std::io::Error::other("missing context files")));
            }
        }
        None
    });
    let stop = Arc::new(AtomicBool::new(false));
    let service_stop = Arc::clone(&stop);
    let service_root = root.clone();
    let http = crate::http::HttpServer::bind("127.0.0.1:0", &root, "fixture").unwrap();
    let address = http.address();
    let service = thread::spawn(move || {
        crate::service::serve_inner_with_poll(
            &service_root,
            crate::store_tests::state().ledger.config().clone(),
            Default::default(),
            120_000,
            ArchiveLimits::default(),
            Duration::from_secs(60),
            &service_stop,
            None,
            Some(http),
            40,
            None,
            None,
            None,
        )
    });
    crate::service_tests::wait_recovered(&root);
    let missing = submit_named(&root, "missing-image-file", None);
    assert!(missing.error.unwrap().contains("Checker.Dockerfile"));
    let recipe = "FROM alpine:3.20\n";
    for id in ["checker-one", "checker-two"] {
        assert!(submit_named(&root, id, Some(recipe)).error.is_none());
        let job = await_job(&root, id, |job| {
            job.progress
                .as_ref()
                .and_then(|progress| progress.waiting_for.as_deref())
                .is_some_and(|reason| reason.starts_with("building image"))
        });
        assert_eq!(job.phase, Phase::Queued);
        assert!(job.admitted.is_none());
    }
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "build\n");
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut cursor = 0;
    let mut build = Vec::new();
    while build.len() < 2 {
        let page = feed_wait(&root, "checker-one", cursor);
        assert_eq!(page.jobs[0].phase, Phase::Queued);
        cursor = page.cursor;
        build.extend(page.logs);
        assert!(Instant::now() < deadline, "live build output: {build:?}");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(15));
    }
    assert_eq!(build.len(), 2);
    assert!(build.iter().all(|line| line.service == "build:"));
    assert_eq!(build[0].text, "build started");
    assert_eq!(build[1].text, "still building");
    assert!(feed_wait(&root, "checker-one", cursor).logs.is_empty());
    fs::write(root.join("release"), "").unwrap();
    // Resubmit as soon as the first waiter sees the failure; the second may still be probing it.
    let first = await_job(&root, "checker-one", |job| job.phase == Phase::Ended);
    assert!(
        matches!(first.outcome, Some(Outcome::Error(ref message)) if message.starts_with("image build failed:"))
    );
    fake.image("localhost/checker:current", &root);
    assert!(submit_named(&root, "checker-retry", Some(recipe))
        .error
        .is_none());
    let second = await_job(&root, "checker-two", |job| job.phase == Phase::Ended);
    assert_eq!(first.outcome, second.outcome);
    let failed = feed_wait(&root, "checker-one", cursor);
    assert_eq!(failed.logs.len(), 1);
    assert_eq!(failed.logs[0].text, "fetch of elan release failed");
    assert_eq!(failed.jobs[0].phase, Phase::Ended);
    for id in ["checker-one", "checker-two"] {
        // Older clients still receive the failure tail rather than the build-to-attempt feed.
        let mut wait = Request::new("wait");
        wait.id = Some(id.into());
        let reply = request(&root, &wait);
        assert!(reply.error.is_none(), "{:?}", reply.error);
        assert!(reply.logs.iter().all(|line| line.service != "build:"));
        assert!(reply
            .logs
            .iter()
            .any(|line| line.text == "fetch of elan release failed"));
    }
    let mut seq = 0;
    for text in ["build started\n", "still building\n"] {
        let reply = replay_named(&address, &mut seq);
        assert_eq!(reply["phase"], "queued");
        assert_eq!(reply["service"], "build:");
        assert_eq!(reply["text"], text);
    }
    fs::write(root.join("finish"), "").unwrap();
    let retry = await_job(&root, "checker-retry", |job| job.phase == Phase::Ended);
    assert_eq!(
        retry.outcome,
        Some(Outcome::Passed),
        "{:?}",
        super::failure_page(&root, &retry, 0).unwrap()
    );
    let all = feed_wait(&root, "checker-retry", 0);
    let (build, attempt) = all.logs.split_at(all.logs.len() - 2);
    assert!(build.iter().all(|line| line.service == "build:"));
    assert_eq!(build[0].text, "build started");
    assert_eq!(build[1].text, "still building");
    assert!(
        build
            .iter()
            .any(|line| line.text.contains("could not publish base image alias")),
        "sequenced build log: {build:?}"
    );
    assert_eq!(attempt[0].text, "attempt-first");
    assert_eq!(attempt[1].text, "attempt-second");
    assert!(attempt.iter().all(|line| line.service == "job"));
    for line in &build[2..] {
        let reply = replay_named(&address, &mut seq);
        assert_eq!(reply["service"], line.service);
        assert_eq!(reply["text"], format!("{}\n", line.text));
        assert_eq!(seq, line.sequence + 1);
    }
    let attempt_reply = replay_named(&address, &mut seq);
    assert_eq!(attempt_reply["service"], "job");
    assert_eq!(attempt_reply["text"], "attempt-first\nattempt-second\n");
    assert_eq!(seq, attempt[1].sequence + 1);
    assert_eq!(attempt_reply["ended"], true);
    for (i, line) in all.logs.iter().enumerate() {
        let resumed = feed_wait(&root, "checker-retry", line.sequence);
        assert_eq!(resumed.logs, all.logs[i + 1..]);
        assert_eq!(resumed.cursor, all.cursor);
    }
    assert!(submit_named(&root, "checker-cached", Some(recipe))
        .error
        .is_none());
    assert_eq!(
        await_job(&root, "checker-cached", |job| job.phase == Phase::Ended).outcome,
        Some(Outcome::Passed)
    );
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "build\nbuild\n"
    );
    let source = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(source.path().join("Checker.Dockerfile"), recipe).unwrap();
    let declaration = JobFile::parse(&named_submission("tag", Some(recipe)).job_file).unwrap();
    let image = wrq_runner::BuildInputs::declared(source.path(), declaration.job("gate").unwrap())
        .unwrap()
        .unwrap()
        .image("test");
    let inspection = fake.docker(&["image", "inspect", &image]);
    assert_eq!(inspection.code, 0);
    let labels = String::from_utf8(inspection.stdout).unwrap();
    for label in [
        "wrq.managed",
        "job-base-image",
        "wrq.pin",
        image.split_once(':').unwrap().1,
    ] {
        assert!(labels.contains(label), "{label}: {labels}");
    }
    assert!(retry
        .image_build_warning
        .unwrap()
        .contains("no recorded project"));
    let alias = "localhost/checker:current";
    stop.store(true, Ordering::Relaxed);
    service.join().unwrap().unwrap();
    assert_eq!(fake.docker(&["image", "rm", &alias]).code, 0);
    assert_eq!(fake.docker(&["image", "rm", &image]).code, 0);
    assert_eq!(
        fake.docker(&["volume", "rm", "wrq-base-image-alias-publisher"])
            .code,
        0
    );
}

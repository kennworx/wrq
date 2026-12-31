// r[verify ci.live-placement]
// r[verify ci.create-fence]
#[test]
fn ordered_ci_reclaim_waits_for_the_create_then_moves_its_task() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (runner, socket, listener) = fixture(dir.path());
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: ['sleep', '300']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let attempt = runner
        .start_forgejo_with_files(
            crate::RunRequest {
                id: "ci",
                tree: dir.path(),
                job: file.job("ci").unwrap(),
                cpu_ids: &[8],
                tests_pool: None,
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
            },
            &[],
        )
        .unwrap();
    assert_eq!(attempt.phase, Phase::Running);
    let client = create_call(&socket, "{}");
    let mut create = accept(&listener);
    let h = headers(&mut create);
    let body = read_create_body(&mut create, &h);
    assert_eq!(body["HostConfig"]["CpusetCpus"], "8");
    let error = runner.move_placement("ci", 2, &[0], false).unwrap_err();
    assert!(error.to_string().contains("create in progress"), "{error}");
    assert!(runner.sample_pool("ci").is_none());
    let error = runner.move_placement("ci", 1, &[8], true).unwrap_err();
    assert!(error.to_string().contains("stale"), "{error}");
    task(&fake, "racing-task", &body);
    fake.set_restart_policy("racing-task", serde_json::json!({"Name": "no"}));
    respond(&mut create, 201);
    assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 201"));
    thread::scope(|scope| {
        // Stop accepting even if the move fails before sending both updates.
        listener.set_nonblocking(true).unwrap();
        let (finished, wait) = std::sync::mpsc::channel();
        let (engine_listener, engine_fake) = (&listener, &fake);
        let daemon = scope.spawn(move || {
            let mut count = 0;
            loop {
                match engine_listener.accept() {
                    Ok((stream, _)) => {
                        stream
                            .set_read_timeout(Some(Duration::from_secs(2)))
                            .unwrap();
                        let mut engine = BufReader::new(stream);
                        assert_eq!(engine_update(engine_fake, &mut engine), 0);
                        respond(&mut engine, 200);
                        count += 1;
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        if !matches!(
                            wait.recv_timeout(Duration::from_millis(10)),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                        ) {
                            return count;
                        }
                    }
                    Err(error) => panic!("accept engine update: {error}"),
                }
            }
        });
        let result = runner.move_placement("ci", 2, &[0], false);
        finished.send(()).unwrap();
        assert_eq!(daemon.join().unwrap(), 2, "{result:?}");
        result.unwrap();
        listener.set_nonblocking(false).unwrap();
    });
    let value: Value =
        serde_json::from_str(&fake.docker(&["inspect", "racing-task"]).text()).unwrap();
    assert_eq!(value[0]["HostConfig"]["CpusetCpus"], "0");
    assert_create(&socket, &listener, "0");
    let reopened = crate::Runner::open(
        runner.directory("ci").parent().unwrap().to_owned(),
        runner.config().clone(),
    )
    .unwrap();
    assert!(!reopened.directory("ci").join("sample-pool").exists());
    let placement = Some(crate::sample_pool::SamplePool::Remote(false, 2));
    assert!(reopened.sample_pool("ci") == placement);
    assert_eq!(reopened.sample_pool("ci").unwrap().name(), "tests");
    reopened.move_placement("ci", 2, &[0], false).unwrap();
    assert!(reopened.move_placement("ci", 2, &[0], true).is_err());
    assert!(reopened.sample_pool("ci") == placement);
    assert_eq!(fake.docker(&["rm", "--force", "racing-task"]).code, 0);
    runner.cancel("ci").unwrap();
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

// r[verify ci.live-placement]
#[test]
fn ci_socket_growth_moves_tasks_and_sets_placement_for_later_creates() {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (runner, socket, listener) = fixture(dir.path());
    for (name, request) in [("step", "{}"), ("exited", r#"{"labels":{"keep":"yes"}}"#)] {
        let client = create_call(&socket, request);
        let mut engine = accept(&listener);
        let h = headers(&mut engine);
        let body = read_create_body(&mut engine, &h);
        if name == "exited" {
            assert_eq!(body["Labels"]["keep"], "yes");
        }
        task(&fake, name, &body);
        respond(&mut engine, 201);
        assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 201"));
    }
    fake.set_restart_policy(
        "step",
        serde_json::json!({"Name": "on-failure", "MaximumRetryCount": 4}),
    );
    fake.set_restart_policy(
        "exited",
        serde_json::json!({"Name": "no", "MaximumRetryCount": 0}),
    );
    fake.mark_exited("exited");
    thread::scope(|scope| {
        let updates = scope.spawn(|| {
            let mut codes = [0; 2];
            for code in &mut codes {
                let mut engine = accept(&listener);
                *code = engine_update(&fake, &mut engine);
                respond(&mut engine, if *code == 0 { 200 } else { 409 });
            }
            codes.sort_unstable();
            assert_eq!(codes, [0, 1]);
        });
        runner.set_ci_cpuset("ci", "8,9,10,11").unwrap();
        updates.join().unwrap();
    });
    let current: Value = serde_json::from_str(&fake.docker(&["inspect", "step"]).text()).unwrap();
    assert_eq!(current[0]["HostConfig"]["CpusetCpus"], "8,9,10,11");
    assert_create(&socket, &listener, "8,9,10,11");
    assert_eq!(fake.docker(&["rm", "exited"]).code, 0);
    thread::scope(|scope| {
        let (late, wait) = std::sync::mpsc::channel();
        let (listener, fake) = (&listener, &fake);
        let update = scope.spawn(move || {
            let mut engine = accept(listener);
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(engine_update(fake, &mut engine), 0);
        });
        move_refused(&runner, "8,9,10,11,12", "outcome is unknown");
        move_refused(&runner, "0", "outcome is unknown");
        late.send(()).unwrap();
        update.join().unwrap();
    });
    let current: Value = serde_json::from_str(&fake.docker(&["inspect", "step"]).text()).unwrap();
    assert_eq!(current[0]["HostConfig"]["CpusetCpus"], "8,9,10,11,12");
    let root = dir.path().join("attempts");
    drop(runner);
    let runner = Runner::open(root.clone(), Default::default()).unwrap();
    let placement = root.join(PLACEMENTS).join("ci");
    runner
        .container_api_proxies
        .open(
            "ci",
            &placement,
            &dir.path().join("engine"),
            dir.path().join("attempt"),
            || Ok(()),
        )
        .unwrap();
    discard_startup_probe(&listener);
    assert_create(&socket, &listener, "8,9,10,11,12");
    move_refused(&runner, "0", "outcome is unknown");
    assert_eq!(fake.docker(&["rm", "step"]).code, 0);
}

fn assert_create(socket: &Path, listener: &UnixListener, cpuset: &str) {
    let client = create_call(socket, r#"{"Labels":null}"#);
    let mut engine = accept(listener);
    let h = headers(&mut engine);
    assert_eq!(
        read_create_body(&mut engine, &h)["HostConfig"]["CpusetCpus"],
        cpuset
    );
    respond(&mut engine, 201);
    assert!(headers(&mut BufReader::new(client)).starts_with("HTTP/1.1 201"));
}

fn move_refused(runner: &Runner, cpuset: &str, reason: &str) {
    let error = runner.set_ci_cpuset("ci", cpuset).unwrap_err();
    assert!(error.to_string().contains(reason), "{error}");
}

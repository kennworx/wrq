#[test]
fn repeated_initial_named_image_request_keeps_original_failure_after_log_eviction() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    let source = tempfile::tempdir().unwrap();
    let inputs = BuildInputs {
        key: "a".repeat(64),
        base: Some(("checker".into(), "version".into())),
        alias_project: None,
        tree: source.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    let recipe = source.path().join("Dockerfile");
    fs::write(&recipe, "FROM alpine:3.20\nRUN false\n").unwrap();
    let quota = BuildQuota::default();
    let _lost_reply = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    let first = lock(&builds.registry).entries[inputs.key()].clone();
    wait_for(|| first.result().is_some());
    let original = first.result().unwrap().unwrap_err();
    assert_eq!(
        original.tail,
        ["Error response from daemon: RUN false failed"]
    );
    drop(first);
    builds
        .expire(Duration::MAX, 1, || Ok(0), |_| Ok(true))
        .unwrap();
    assert!(!builds.directory.join(inputs.key()).exists());
    let replay = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    assert_eq!(
        builds
            .prepared_readiness(inputs.key(), Some(&replay))
            .unwrap(),
        BuildReadiness::Failed(original.clone())
    );
    fs::write(&recipe, "FROM alpine:3.20\n").unwrap();
    let next = builds.prepare_base("new", "job", &inputs, &quota).unwrap();
    let second = lock(&builds.registry).entries[inputs.key()].clone();
    wait_for_build(&second);
    let repeated = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    assert_eq!(
        builds
            .prepared_readiness(inputs.key(), Some(&repeated))
            .unwrap(),
        BuildReadiness::Failed(original)
    );
    assert_eq!(
        builds
            .prepared_readiness(inputs.key(), Some(&next))
            .unwrap(),
        BuildReadiness::Present
    );
    builds
        .expire(Duration::ZERO, 0, || Ok(0), |_| Ok(true))
        .unwrap();
    let aged = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    assert_eq!(
        builds
            .prepared_readiness(inputs.key(), Some(&aged))
            .unwrap(),
        BuildReadiness::Present
    );
    assert_eq!(fake.docker(&["image", "rm", &inputs.image("test")]).code, 0);
}

#[test]
fn named_prepared_reply_does_not_join_another_build_after_restart() {
    let _fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let inputs = BuildInputs {
        key: "a".repeat(64),
        base: Some(("checker".into(), "version".into())),
        alias_project: None,
        tree: source.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    fs::write(
        source.path().join("Dockerfile"),
        "FROM alpine:3.20\nRUN false\n",
    )
    .unwrap();
    let builds = Builds::new(root.path(), "same-runner", 4096);
    let quota = BuildQuota::default();
    let old = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    let first = lock(&builds.registry).entries[inputs.key()].clone();
    wait_for(|| first.result().is_some());
    drop(builds);
    let restarted = Builds::new(root.path(), "same-runner", 4096);
    let new = restarted
        .prepare_base("new", "job", &inputs, &quota)
        .unwrap();
    let second = lock(&restarted.registry).entries[inputs.key()].clone();
    wait_for(|| second.result().is_some());
    assert_ne!(old.generation, new.generation);
    assert_eq!(
        restarted
            .prepared_readiness(inputs.key(), Some(&old))
            .unwrap(),
        BuildReadiness::Absent
    );
    assert!(restarted
        .records(inputs.key(), Some(&old), &BTreeMap::new())
        .unwrap()
        .is_none());
}

#[test]
fn named_retry_does_not_replace_the_joined_build_records() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 4096);
    let source = tempfile::tempdir().unwrap();
    let inputs = BuildInputs {
        key: "a".repeat(64),
        base: Some(("checker".into(), "version".into())),
        alias_project: None,
        tree: source.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    let recipe = source.path().join("Dockerfile");
    let quota = BuildQuota::default();
    fs::write(&recipe, "FROM alpine:3.20\nRUN false\n").unwrap();
    let old = builds.prepare_base("old", "job", &inputs, &quota).unwrap();
    let first = lock(&builds.registry).entries[inputs.key()].clone();
    wait_for(|| first.result().is_some());
    assert!(builds
        .records(inputs.key(), Some(&old), &BTreeMap::new())
        .unwrap()
        .is_some());
    fs::write(&recipe, "FROM alpine:3.20\n").unwrap();
    builds.prepare_base("new", "job", &inputs, &quota).unwrap();
    let next = lock(&builds.registry).entries[inputs.key()].clone();
    wait_for_build(&next);
    let (_, records) = builds
        .records(inputs.key(), Some(&old), &BTreeMap::new())
        .unwrap()
        .unwrap();
    let failure = first.result().unwrap().unwrap_err();
    assert_eq!(
        records
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>(),
        failure.tail
    );
    assert_eq!(
        builds.prepared_readiness(inputs.key(), Some(&old)).unwrap(),
        BuildReadiness::Failed(failure)
    );
    assert_eq!(fake.docker(&["image", "rm", &inputs.image("test")]).code, 0);
}

#[test]
fn blocked_shared_image_eviction_does_not_stall_another_key() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    let source = tempfile::tempdir().unwrap();
    let dockerfile = source.path().join("Dockerfile");
    fs::write(&dockerfile, "FROM alpine:3.20\n").unwrap();
    let old = "a".repeat(64);
    let inputs = |key| BuildInputs {
        base: None,
        alias_project: None,
        key,
        tree: source.path().into(),
        context: source.path().into(),
        dockerfile: dockerfile.clone(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    let previous = builds
        .request(&inputs(old.clone()), &BuildQuota::default())
        .unwrap();
    let inputs = inputs("b".repeat(64));
    wait_for_build(&previous);

    let blocked = root.path().join("blocked");
    let release = root.path().join("release");
    let blocked_hook = blocked.clone();
    let release_hook = release.clone();
    fake.on_call(move |_engine, op| {
        if op.starts_with("delete_image ") {
            let _ = fs::write(&blocked_hook, "");
            while !release_hook.exists() {
                crate::clock::sleep_blocking(Duration::from_millis(10));
            }
        }
        None
    });

    thread::scope(|scope| {
        let expiry = scope.spawn(|| {
            builds
                .expire(
                    Duration::ZERO,
                    0,
                    || Ok(0),
                    |key| builds.evict_image(key, &Default::default(), &[]),
                )
                .unwrap();
        });
        let (send, receive) = mpsc::channel();
        let blocked = &blocked;
        let builds = &builds;
        let inputs = &inputs;
        scope.spawn(move || {
            wait_for(|| blocked.exists());
            assert_eq!(builds.readiness(inputs).unwrap(), BuildReadiness::Absent);
            let build = builds.request(inputs, &BuildQuota::default()).unwrap();
            wait_for_build(&build);
            send.send(builds.readiness(inputs).unwrap()).unwrap();
        });
        let ready = receive.recv_timeout(Duration::from_secs(2));
        fs::write(&release, "").unwrap();
        expiry.join().unwrap();
        assert_eq!(
            ready.expect("another key must finish while image rm is blocked"),
            BuildReadiness::Present
        );
    });
    assert_eq!(builds.key_readiness(&old).unwrap(), BuildReadiness::Absent);
    assert!(!builds.directory.join(old).exists());
    assert!(builds
        .evict_image(inputs.key(), &Default::default(), &[])
        .unwrap());
}

#[test]
fn same_key_request_rechecks_cached_success_after_eviction() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    let source = tempfile::tempdir().unwrap();
    let inputs = BuildInputs {
        base: None,
        alias_project: None,
        key: "a".repeat(64),
        tree: source.path().into(),
        context: source.path().into(),
        dockerfile: source.path().join("Dockerfile"),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    fs::write(&inputs.dockerfile, "FROM alpine:3.20\n").unwrap();
    let quota = BuildQuota::default();
    let previous = builds.request(&inputs, &quota).unwrap();
    wait_for_build(&previous);

    let inspected = root.path().join("inspected");
    let release = root.path().join("release");
    let inspected_hook = inspected.clone();
    let release_hook = release.clone();
    fake.on_call(move |_engine, op| {
        if op.starts_with("inspect_image ") && !inspected_hook.exists() {
            let _ = fs::write(&inspected_hook, "");
            while !release_hook.exists() {
                crate::clock::sleep_blocking(Duration::from_millis(10));
            }
        }
        None
    });

    let rebuilt = thread::scope(|scope| {
        let request = scope.spawn(|| builds.request(&inputs, &quota).unwrap());
        wait_for(|| inspected.exists());
        let eviction = builds.expire(
            Duration::ZERO,
            0,
            || Ok(0),
            |key| builds.evict_image(key, &Default::default(), &[]),
        );
        let retired = !builds.directory.join(inputs.key()).exists();
        fs::write(&release, "").unwrap();
        eviction.unwrap();
        assert!(
            retired,
            "eviction must retire the old build before inspect returns"
        );
        request.join().unwrap()
    });
    assert!(
        !Arc::ptr_eq(&rebuilt.0, &previous.0),
        "request returned stale build success"
    );
    wait_for_build(&rebuilt);
    assert_eq!(builds.readiness(&inputs).unwrap(), BuildReadiness::Present);
    assert!(builds
        .evict_image(inputs.key(), &Default::default(), &[])
        .unwrap());
}

#[test]
fn image_build_records_resume_across_compaction() {
    use std::io::Cursor;
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    fs::create_dir(&builds.directory).unwrap();
    let key = "a".repeat(64);
    let path = builds.directory.join(&key);
    fs::write(&path, "wrq-build test-generation\n").unwrap();
    let now = Instant::now();
    let build = Build(Arc::new(Mutex::new(State {
        generation: 0,
        control: Arc::default(),
        started: now,
        output: now,
        ended: None,
        log_ready: true,
        process_running: false,
        settled: true,
        warning: None,
        result: Ok(()),
    })));
    let input = (1..=200).map(|n| format!("line-{n}\n")).collect::<String>();
    retain(
        Cursor::new(input),
        &build,
        &path,
        512,
        &mut VecDeque::new(),
        0,
    )
    .unwrap();
    let (identity, all) = builds
        .records(&key, None, &BTreeMap::new())
        .unwrap()
        .unwrap();
    assert_eq!(all[0].sequence, 1);
    assert!(builds
        .records(&key, None, &BTreeMap::from([(String::new(), 0)]))
        .unwrap()
        .is_none());
    let (_, replay) = builds
        .records(&key, None, &BTreeMap::from([(identity, 20)]))
        .unwrap()
        .unwrap();
    assert_eq!(replay[0].stream, crate::Stream::Marker);
    assert_eq!(replay.last().unwrap().sequence, 200);
    assert!(replay
        .windows(2)
        .all(|pair| pair[0].sequence + 1 == pair[1].sequence));
    assert!(fs::metadata(path).unwrap().len() <= 512);
}

fn wait_for_build(build: &Build) {
    wait_for(|| build.result().is_some());
    assert_eq!(build.result(), Some(Ok(())));
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "fixture did not advance"
        );
        crate::clock::sleep_blocking(Duration::from_millis(10));
    }
}

#[test]
fn another_runner_cannot_prepare_an_image_only_its_builder_can_protect() {
    let fake = crate::MockEngine::install();
    let source = tempfile::tempdir().unwrap();
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    fs::write(source.path().join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let input = BuildInputs {
        key: "a".repeat(64),
        base: None,
        alias_project: None,
        tree: source.path().into(),
        context: PathBuf::new(),
        dockerfile: "Dockerfile".into(),
        options: Vec::new(),
        uses: BuildUses::default(),
    };
    let a = Builds::new(root_a.path(), "runner-a", 512);
    let b = Builds::new(root_b.path(), "runner-b", 512);
    let legacy = format!("localhost/wrq-build:{}", input.key());
    assert_eq!(
        fake.docker(&[
            "build",
            "--label",
            "wrq.image.runner=runner-a",
            "--label",
            "wrq.component=job",
            "--tag",
            &legacy,
            "--file",
            source.path().join("Dockerfile").to_str().unwrap(),
            "--",
            source.path().to_str().unwrap()
        ])
        .code,
        0
    );
    assert_eq!(a.readiness(&input).unwrap(), BuildReadiness::Absent);
    wait_for_build(&a.request(&input, &BuildQuota::default()).unwrap());
    assert_eq!(b.readiness(&input).unwrap(), BuildReadiness::Absent);
    wait_for_build(&b.request(&input, &BuildQuota::default()).unwrap());
    let configured = [crate::image_build::shared_image("runner-a", input.key())];
    assert!(!a
        .evict_image(input.key(), &Default::default(), &configured)
        .unwrap());
    assert!(a
        .evict_image(input.key(), &Default::default(), &[])
        .unwrap());
    assert!(!input.image_exists("runner-a").unwrap());
    assert_eq!(b.readiness(&input).unwrap(), BuildReadiness::Present);
    assert!(BuildInputs::inspect_image(&legacy, None).unwrap());
    assert_eq!(fake.docker(&["image", "rm", &legacy]).code, 0);
    assert_eq!(
        fake.docker(&["image", "rm", &input.image("runner-b")]).code,
        0
    );
}

#[test]
fn shared_image_expiry_skips_protected_and_foreign_images() {
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    let dockerfile = root.path().join("Dockerfile");
    fs::write(&dockerfile, "FROM alpine:3.20\n").unwrap();
    fs::create_dir(&builds.directory).unwrap();
    let key = "a".repeat(64);
    let foreign = "b".repeat(64);
    let tag = |key: &str| shared_image("test", key);
    for (key, owner) in [(&key, "test"), (&foreign, "someone-else")] {
        assert_eq!(
            fake.docker(&[
                "build",
                "--file",
                dockerfile.to_str().unwrap(),
                "--tag",
                &tag(key),
                "--label",
                &format!("wrq.image.runner={owner}"),
                "--label",
                "wrq.component=job",
                "--",
                root.path().to_str().unwrap()
            ])
            .code,
            0
        );
        fs::write(builds.directory.join(key), "build log").unwrap();
    }
    for protected in [
        std::collections::BTreeSet::from([key.clone()]),
        Default::default(),
    ] {
        builds
            .expire(
                Duration::MAX,
                1,
                || Ok(0),
                |key| builds.evict_image(key, &protected, &[]),
            )
            .unwrap();
        assert_eq!(
            builds.directory.join(&key).exists(),
            protected.contains(&key)
        );
        assert_eq!(
            BuildInputs::inspect_image(&tag(&key), None).unwrap(),
            protected.contains(&key)
        );
        assert!(BuildInputs::inspect_image(&tag(&foreign), None).unwrap());
    }
    assert!(builds.evict_image(&key, &Default::default(), &[]).unwrap());
    assert_eq!(fake.docker(&["image", "rm", &tag(&foreign)]).code, 0);
}

#[test]
fn image_build_eviction_error_keeps_the_log_for_retry() {
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    fs::create_dir(&builds.directory).unwrap();
    let key = "a".repeat(64);
    let log = builds.directory.join(&key);
    fs::write(&log, "build log").unwrap();
    builds
        .expire(
            Duration::ZERO,
            0,
            || Ok(u64::MAX),
            |key| {
                assert_eq!(key, "a".repeat(64));
                Err(Error::Invalid("claim store unreadable".into()))
            },
        )
        .unwrap();
    assert!(log.exists());
}

#[test]
fn image_build_disk_floor_evicts_only_the_oldest_finished_logs_and_results() {
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    fs::create_dir(&builds.directory).unwrap();
    let now = Instant::now();
    for (order, key) in ["live", "z-oldest", "m-middle", "a-newest"]
        .into_iter()
        .enumerate()
    {
        let log = fs::File::create(builds.directory.join(key)).unwrap();
        log.set_modified(
            SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(order).unwrap()),
        )
        .unwrap();
        let started = now - Duration::from_secs(4 - u64::try_from(order).unwrap());
        lock(&builds.registry).entries.insert(
            key.into(),
            Build(Arc::new(Mutex::new(State {
                generation: 0,
                control: Arc::default(),
                started,
                output: started,
                ended: (key != "live").then_some(started),
                log_ready: true,
                process_running: key == "live",
                settled: true,
                warning: None,
                result: Ok(()),
            }))),
        );
    }
    fs::write(builds.directory.join("live.new"), "partial compaction").unwrap();
    let mut samples = 0;
    builds
        .expire(
            Duration::MAX,
            1,
            || {
                drop(
                    builds
                        .registry
                        .try_lock()
                        .expect("disk probe must not hold registry lock"),
                );
                let exists = |key| builds.directory.join(key).exists();
                assert!(exists("live"));
                assert!(exists("live.new"));
                assert!(exists("a-newest"));
                assert_eq!(exists("z-oldest"), samples == 0);
                assert_eq!(exists("m-middle"), samples < 2);
                samples += 1;
                Ok(u64::from(samples == 3))
            },
            |_| Ok(true),
        )
        .unwrap();
    assert_eq!(samples, 3);
    assert!(builds.directory.join("live").exists());
    assert!(!builds.directory.join("z-oldest").exists());
    assert!(!builds.directory.join("m-middle").exists());
    assert!(builds.directory.join("a-newest").exists());
    let registry = lock(&builds.registry);
    assert_eq!(
        registry
            .entries
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["a-newest", "live"]
    );
    assert!(registry.entries["live"].result().is_none());
}

#[test]
fn image_build_expiry_skips_replacements_during_disk_probe() {
    let root = tempfile::tempdir().unwrap();
    let builds = Builds::new(root.path(), "test", 512);
    fs::create_dir(&builds.directory).unwrap();
    let build = |finished| {
        let started = Instant::now();
        Build(Arc::new(Mutex::new(State {
            generation: 0,
            control: Arc::default(),
            started,
            output: started,
            ended: if finished { Some(started) } else { None },
            log_ready: true,
            process_running: !finished,
            settled: true,
            warning: None,
            result: Ok(()),
        })))
    };
    for key in ["active", "completed", "unchanged"] {
        fs::write(builds.directory.join(key), "original").unwrap();
        lock(&builds.registry)
            .entries
            .insert(key.into(), build(true));
    }
    let vanished = builds.directory.join("vanished");
    fs::write(&vanished, "orphan").unwrap();
    let mut samples = 0;
    builds
        .expire(
            Duration::MAX,
            1,
            || {
                if samples == 0 {
                    fs::remove_file(&vanished).unwrap();
                    let mut registry = builds
                        .registry
                        .try_lock()
                        .expect("disk probe must not hold registry lock");
                    for (key, finished) in [("active", false), ("completed", true)] {
                        fs::write(builds.directory.join(key), "replacement").unwrap();
                        registry.entries.insert(key.into(), build(finished));
                    }
                }
                samples += 1;
                Ok(0)
            },
            |_| Ok(true),
        )
        .unwrap();
    assert_eq!(samples, 2);
    for key in ["active", "completed"] {
        assert_eq!(
            fs::read_to_string(builds.directory.join(key)).unwrap(),
            "replacement"
        );
    }
    assert!(!builds.directory.join("unchanged").exists());
    let registry = lock(&builds.registry);
    assert!(registry.entries["active"].result().is_none());
    registry.entries["completed"].result().unwrap().unwrap();
    assert!(!registry.entries.contains_key("unchanged"));
}

#[test]
fn docker_runner_image_plan_is_read_only_over_the_socket() {
    use std::{
        io::{Read, Write},
        os::unix::net::UnixStream,
        sync::RwLock,
    };
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fake.image("wrq-job:current", root.path());
    let runner = wrq_runner::Runner::new(
        root.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let locks = AttemptLocks::default();
    let maintenance = RwLock::new(());
    let (mut client, server) = UnixStream::pair().unwrap();
    let request = RunnerRequest::new("runner-images-plan", "images");
    writeln!(client, "runner-images-plan").unwrap();
    writeln!(client, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    crate::runner_service::respond(
        root.path(),
        &runner,
        &locks,
        &maintenance,
        server,
        ArchiveLimits::default(),
    );
    let mut bytes = Vec::new();
    client.read_to_end(&mut bytes).unwrap();
    let reply: crate::runner_transport::RunnerReply = serde_json::from_slice(&bytes).unwrap();
    assert!(reply
        .error
        .unwrap()
        .contains("image retention metadata is not recorded yet"));
    assert!(reply.image_plan.is_none());
    let (mut client, server) = UnixStream::pair().unwrap();
    let mut request = RunnerRequest::new("runner-images-base-plan", "images");
    request.expected_host = Some("local".into());
    writeln!(
        client,
        "{}\n{}",
        request.verb,
        serde_json::to_string(&request).unwrap()
    )
    .unwrap();
    crate::runner_service::respond(
        root.path(),
        &runner,
        &locks,
        &maintenance,
        server,
        ArchiveLimits::default(),
    );
    let reply: crate::runner_transport::RunnerReply = serde_json::from_reader(client).unwrap();
    assert_eq!(reply.image_plan.unwrap().would_remove, 0);
    assert_eq!(fake.docker(&["image", "rm", "wrq-job:current"]).code, 0);
}

#[test]
fn pool_fence_release_before_reserve_closes_the_epoch() {
    use std::{io::Write, os::unix::net::UnixStream, sync::RwLock};
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root.path());
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let locks = AttemptLocks::default();
    let maintenance = RwLock::new(());
    let call = |request: &RunnerRequest| {
        let verb = &request.verb;
        let (mut client, server) = UnixStream::pair().unwrap();
        writeln!(
            client,
            "{verb}\n{}",
            serde_json::to_string(&request).unwrap()
        )
        .unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                crate::runner_service::respond(
                    root.path(),
                    &runner,
                    &locks,
                    &maintenance,
                    server,
                    ArchiveLimits::default(),
                )
            });
            serde_json::from_reader::<_, crate::runner_transport::RunnerReply>(client).unwrap()
        })
    };
    let request = |verb: &str, id: &str| {
        let mut request = RunnerRequest::new(verb, id);
        request.image_reservation = Some("epoch".into());
        request.expected_host = Some("local".into());
        request
    };
    let send = |verb| call(&request(verb, "late"));
    let known = crate::runner_image_fence::RELEASE_KNOWN;
    let reserve = crate::runner_image_fence::RESERVE_BOUND;
    let bind = crate::runner_image_fence::BIND;
    let mut bound = request(known, "bound");
    bound.image_reservation = Some("bound-epoch".into());
    assert!(call(&bound)
        .error
        .unwrap()
        .contains("not found on this engine"));
    bound.verb = reserve.into();
    assert!(call(&bound)
        .error
        .unwrap()
        .contains("not found on this engine"));
    bound.verb = bind.into();
    assert!(call(&bound).error.is_none());
    bound.verb = reserve.into();
    assert!(call(&bound).error.is_none());
    bound.verb = known.into();
    let lock = crate::runner_service::attempt_lock(&locks, "bound").unwrap();
    std::thread::scope(|scope| {
        let guard = lock.lock().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let bound = &bound;
        scope.spawn(move || {
            let _sent = send.send((0..33).map(|_| call(bound)).collect::<Vec<_>>());
        });
        let results = receive.recv_timeout(std::time::Duration::from_secs(2));
        assert!(call(&RunnerRequest::new("runner-info", "")).error.is_none());
        drop(guard);
        for reply in results.expect("release retries queued behind attempt work") {
            assert!(!reply.safe_to_release);
            assert!(reply.error.unwrap().contains("busy"));
        }
    });
    let mut still_live = request(reserve, "bound");
    still_live
        .image_reservation
        .clone_from(&bound.image_reservation);
    assert!(
        call(&still_live).error.is_none(),
        "contention did not close the epoch"
    );
    assert!(
        call(&bound).not_accepted,
        "closed epoch proves no start was accepted"
    );
    assert!(call(&bound).not_accepted, "release proof can be replayed");
    bound.verb = reserve.into();
    assert!(call(&bound).error.unwrap().contains("closed"));
    let coordinator = root.path().join("coordinator");
    fs::create_dir(&coordinator).unwrap();
    let (job, _) = submitted(&coordinator);
    let mut create = request("runner-start", "job-2");
    create.bind_image_reservation(Some("create".into()));
    let mut create_job = job.clone();
    create_job.id = "job-2".into();
    create.job = Some(create_job);
    create.archive = Some(compose_archive(
        b"services:\n  job:\n    image: no-pull.invalid/job:missing\n    build: .\n",
    ));
    create.admission = Some(wrq_core::Admission {
        id: wrq_core::JobId::new("job-2"),
        cpus: vec![0],
        borrowed: vec![],
        memory_mib: 128,
        tests_pool: None,
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
    });
    let mut reserve = request("runner-images-reserve", "job-2");
    reserve.image_reservation = Some("create".into());
    assert!(call(&reserve).error.is_none());
    let mut blocked = RunnerRequest::new("runner-fenced-start", "blocked");
    blocked.expected_host = create.expected_host.clone();
    blocked.image_reservation = Some("blocked-epoch".into());
    let mut blocked_job = job.clone();
    blocked_job.id = "blocked".into();
    blocked.job = Some(blocked_job);
    blocked.archive.clone_from(&create.archive);
    blocked.admission.clone_from(&create.admission);
    blocked.admission.as_mut().unwrap().id = wrq_core::JobId::new("blocked");
    let mut control = request("runner-images-reserve", "blocked");
    control
        .image_reservation
        .clone_from(&blocked.image_reservation);
    assert!(call(&control).error.is_none());
    let override_path = runner.directory("blocked").join("override.yml");
    fs::create_dir_all(&override_path).unwrap();
    let before = fake.calls();
    let error = call(&blocked).error.unwrap();
    assert!(
        error.contains("File exists") || error.contains("directory"),
        "{error}"
    );
    assert!(!fake
        .calls()
        .iter()
        .skip(before.len())
        .any(|call| call.contains(" create --no-build")));
    fs::remove_dir(&override_path).unwrap();
    control.verb = "runner-images-release".into();
    let release = call(&control);
    assert!(release.error.is_none(), "{:?}", release.error);
    assert!(call(&blocked).error.unwrap().contains("reservation"));
    assert_eq!(fake.docker(&["volume", "rm", "wrq-blocked"]).code, 0);

    let reply = call(&create);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    assert_eq!(reply.attempt.unwrap().phase, wrq_runner::Phase::Ended);
    let calls = fake.calls();
    assert!(
        calls.iter().any(|call| call.contains("create --no-build")),
        "{calls:?}"
    );
    assert!(!calls.iter().any(|call| call.contains("create --build")));
    assert!(call(&request("runner-images-reserve", "job-1"))
        .error
        .is_none());
    let mut invalid = request("runner-start", "job-1");
    invalid.bind_image_reservation(Some("epoch".into()));
    invalid.job = Some(job);
    assert!(call(&invalid).error.unwrap().contains("requires archive"));
    assert!(call(&request("runner-images-release", "job-1"))
        .error
        .is_none());
    let before = fake.calls();
    for verb in ["runner-start", "runner-image-check"] {
        let mut legacy = RunnerRequest::new(verb, "late");
        legacy.expected_host = Some("local".into());
        legacy.job.clone_from(&invalid.job);
        assert_eq!(
            call(&legacy).error.as_deref(),
            Some("missing image reservation")
        );
    }
    let mut released = request("runner-images-release", "late");
    released.image_reservation = Some("late-epoch".into());
    assert!(call(&released).error.is_none());
    crate::image_fence::Fence::seed_batch("images", "localhost/tool:old", "ambiguous");
    assert!(send("runner-images-reserve").error.is_some());
    for verb in ["runner-start", "runner-image-check"] {
        let mut delayed = request(verb, "late");
        delayed.bind_image_reservation(Some("late-epoch".into()));
        assert!(call(&delayed).error.unwrap().contains("reservation"));
        let legacy = crate::runner_service::operation_other(
            root.path(),
            &runner,
            &delayed,
            ArchiveLimits::default(),
            &locks,
        );
        assert!(legacy
            .unwrap_err()
            .to_string()
            .contains("unknown runner verb"));
    }
    assert_eq!(fake.calls(), before);
    let engine = root.path().join("clearance-engine");
    fs::create_dir(&engine).unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", &engine);
    let clearance = |verb| {
        let mut req = request(verb, "abandoned");
        req.image_reservation = Some("abandoned-epoch".into());
        call(&req)
    };
    assert!(clearance("runner-images-reserve").error.is_none());
    // No retained build handles after restart.
    let db = rusqlite::Connection::open(engine.join("image-fence.sqlite")).unwrap();
    db.execute(
        "UPDATE pool_reservation SET build_pending=1 WHERE token='abandoned-epoch'",
        [],
    )
    .unwrap();
    assert!(clearance(known)
        .error
        .unwrap()
        .contains("unconfirmed builds"));
    let op = |verb, id| {
        let mut request = RunnerRequest::new(verb, id);
        request.expected_host = Some("local".into());
        request
    };
    let select = op(crate::base_prune::SELECT, "prune");
    assert!(call(&select)
        .error
        .unwrap()
        .contains("pool-abandoned-epoch"));
    let clear = op(crate::base_prune::CLEAR_INTAKE, "pool-abandoned-epoch");
    {
        let _busy = maintenance.read().unwrap();
        assert!(call(&clear).error.unwrap().contains("in flight"));
    }
    let compose = crate::base_prune_tests::running_service(
        &fake,
        &engine,
        "one-job",
        "image: alpine:3.20\n    labels: {wrq.job: ci-1}",
    );
    assert!(call(&clear).error.unwrap().contains("running job ci-1"));
    compose("down");
    assert!(call(&clear).error.is_none());
    let cleared: i64 = db
        .query_row(
            "SELECT cleared_at_ms FROM pool_reservation WHERE token='abandoned-epoch'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(cleared > 0);
    assert!(call(&clear).error.unwrap().contains("already"));
    assert!(clearance(known).error.is_none());
    assert!(clearance(crate::runner_image_fence::RESERVE_BOUND)
        .error
        .unwrap()
        .contains("closed"));
    assert!(call(&select).error.is_none());
}

#[test]
fn pool_fence_holds_accepted_work_until_runner_cleanup() {
    use crate::runner_image_fence::with_reservation;
    let fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root.path());
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let locks = AttemptLocks::default();
    let call = |verb: &str| {
        let mut request = RunnerRequest::new(verb, "job-1");
        request.image_reservation = Some("epoch".into());
        with_reservation(&runner, &locks, &request, |_, mark| {
            if verb == "runner-fenced-start" {
                mark()?;
            }
            Ok(Default::default())
        })
    };
    call("runner-images-reserve").unwrap();
    call("runner-fenced-start").unwrap();
    assert!(call("runner-images-release").is_err());
    assert!(call("runner-fenced-start").is_err());
    let path = runner.directory("job-1");
    fs::create_dir_all(&path).unwrap();
    let mut attempt = crate::pool_service_tests::ended_attempt();
    for (phase, cleaned, releases) in [
        (wrq_runner::Phase::Running, false, false),
        (wrq_runner::Phase::Ended, false, false),
        (wrq_runner::Phase::Ended, true, true),
    ] {
        attempt.phase = phase;
        attempt.cleaned = cleaned;
        wrq_runner::save_attempt_to_db(path.parent().unwrap(), &attempt).unwrap();
        assert_eq!(call("runner-images-release").is_ok(), releases);
    }
    assert!(call("runner-images-reserve").is_err());
    assert!(fake.calls().iter().all(|call| !call.contains("compose")));
}

#[test]
fn pool_fence_keeps_build_reservation_after_runner_restart() {
    use crate::runner_image_fence::with_reservation;
    let _fake = wrq_runner::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root.path());
    let runner = wrq_runner::Runner::new(root.path().join("attempts"), Default::default()).unwrap();
    let before = AttemptLocks::default();
    let after = AttemptLocks::default();
    let call = |locks: &AttemptLocks, verb: &str, token: &str| {
        let mut request = RunnerRequest::new(verb, "job-1");
        request.image_reservation = Some(token.into());
        with_reservation(&runner, locks, &request, |_, _| Ok(Default::default()))
    };
    call(&before, "runner-images-reserve", "unconfirmed").unwrap();
    call(&before, "runner-fenced-image-check", "unconfirmed").unwrap();
    assert!(call(&after, "runner-images-release", "unconfirmed")
        .unwrap_err()
        .to_string()
        .contains("unconfirmed builds"));
    assert!(call(&after, "runner-fenced-image-check", "unconfirmed").is_err());
    call(&before, "runner-images-reserve", "partial").unwrap();
    let mut partial = RunnerRequest::new("runner-fenced-image-check", "job-1");
    partial.image_reservation = Some("partial".into());
    let error = with_reservation(&runner, &before, &partial, |_, _| {
        anyhow::bail!("invalid archive before preparing images");
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "invalid archive before preparing images");
    call(&before, "runner-images-release", "partial").unwrap();

    call(&before, "runner-images-reserve", "never-built").unwrap();
    call(&before, "runner-fenced-image-check", "never-built").unwrap();
    call(&before, "runner-fenced-image-check", "never-built").unwrap();
    call(&before, "runner-images-release", "never-built").unwrap();
    call(&after, "runner-images-release", "never-built").unwrap();
}

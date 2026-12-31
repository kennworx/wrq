// r[verify storage.schema-rollback]
#[test]
fn published_startup_failure_records_incompatible_rollback_and_reselects() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let version = "2.3.4";
    install(root, version, crate::LEDGER_SCHEMA, true);
    let journal = root.join("update-switch.json");
    fs::write(&journal, serde_json::json!({"previous":"1.2.3", "target":version, "schema": crate::LEDGER_SCHEMA - 1, "admitted": []}).to_string()).unwrap();
    assert!(super::settle_apply_startup_failure(
        root,
        version,
        "watchdog timeout",
        "; published ledger retained",
        true
    )
    .unwrap());
    assert!(!journal.exists());
    let reason = db
        .runner_version(version)
        .unwrap()
        .unwrap()
        .apply_failure
        .unwrap();
    assert!(
        reason.contains("rollback refused") && reason.contains("watchdog timeout"),
        "{reason}"
    );
    let failed =
        fs::read_to_string(switch::binary_of(root, version).with_file_name(switch::FAILED))
            .unwrap();
    assert!(failed.contains("watchdog timeout") && failed.contains("published ledger retained"));
}

#[test]
fn unrelated_startup_failure_does_not_settle_open_apply() {
    const PREVIOUS: &str = "1.2.3";
    const TARGET: &str = "2.3.4";
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let journal = root.join("update-switch.json");
    serde_json::to_writer(
        File::create(&journal).unwrap(),
        &OpenApply {
            previous: PREVIOUS.into(),
            target: TARGET.into(),
            schema: crate::LEDGER_SCHEMA,
            interrupted: false,
            admitted: vec![],
        },
    )
    .unwrap();
    assert!(
        !super::settle_apply_startup_failure(root, PREVIOUS, "unrelated failure", "", false)
            .unwrap()
    );
    assert!(journal.exists());
}

#[test]
fn restart_never_requalifies_a_target_with_a_failed_intent() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    install(root, "2.3.4", crate::LEDGER_SCHEMA, true);
    let journal = root.join("update-switch.json");
    fs::write(&journal, serde_json::json!({"previous":"1.2.3", "target":"2.3.4", "schema": crate::LEDGER_SCHEMA, "admitted": []}).to_string()).unwrap();
    let marker = switch::binary_of(root, "2.3.4").with_file_name(switch::FAILED);
    fs::write(&marker, [0xff]).unwrap();
    let error = OpenApply::recover(root, "2.3.4").err().unwrap();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::InvalidData
    );
    assert!(journal.exists());
    assert!(db.runner_version("2.3.4").unwrap().is_none());
    fs::write(marker, "deadline during ledger open\n").unwrap();
    let error = OpenApply::recover(root, "2.3.4").err().unwrap();
    assert!(error.to_string().contains("deadline during ledger open"));
    assert!(OpenApply::recover(root, "1.2.3").unwrap().is_none());
    assert!(
        matches!(db.runner_version("2.3.4").unwrap().unwrap().applied_outcome,
        crate::AppliedOutcome::RolledBack(reason) if reason == "deadline during ledger open")
    );
}

#[test]
fn restart_recovers_an_open_apply() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    install(root, "2.3.4", crate::LEDGER_SCHEMA, true);
    let journal = root.join("update-switch.json");
    fs::write(&journal, serde_json::json!({"previous":"1.2.3", "target":"2.3.4", "schema": crate::LEDGER_SCHEMA, "admitted": []}).to_string()).unwrap();
    let apply = OpenApply::recover(root, "2.3.4").unwrap().unwrap();
    assert_eq!(apply.armed(root).version, "1.2.3");
    assert!(apply.protects("1.2.3") && apply.protects("2.3.4"));
    assert!(OpenApply::recover(root, "1.2.3").unwrap().is_none());
    assert!(
        matches!(db.runner_version("2.3.4").unwrap().unwrap().applied_outcome,
        crate::AppliedOutcome::RolledBack(reason) if reason.contains("restarted"))
    );
    assert!(!journal.exists());
}

// r[verify storage.schema-rollback]
#[test]
fn unsupported_ledger_preserves_the_pending_apply_and_failure() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let next = crate::LEDGER_SCHEMA + 1;
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let db = store.version_build_db();
    db.pragma_update(None, "user_version", next).unwrap();
    // Observe commits from other connections, including writes still in the WAL.
    let revision = || {
        db.pragma_query_value(None, "data_version", |row| row.get::<_, i64>(0))
            .unwrap()
    };
    let before = revision();
    install(root, "2.3.4", next, true);
    let journal = root.join("update-switch.json");
    let intent = serde_json::json!({
        "previous": "1.2.3", "target": "2.3.4", "schema": crate::LEDGER_SCHEMA, "admitted": []
    })
    .to_string();
    fs::write(&journal, &intent).unwrap();
    OpenApply::activate(root, "1.2.3", "2.3.4").unwrap();

    let error = settle_failed_apply(root, "1.2.3", "2.3.4", "timeout").unwrap_err();
    assert!(error
        .to_string()
        .contains(&format!("rollback refused: ledger schema {next}")));
    let retry = super::settle_apply_before_launch(root, "1.2.3").unwrap_err();
    assert!(retry.to_string().contains("rollback refused"));
    assert_eq!(revision(), before);
    assert_eq!(fs::read_to_string(journal).unwrap(), intent);
    let failure = switch::binary_of(root, "2.3.4").with_file_name(switch::FAILED);
    assert_eq!(fs::read_to_string(failure).unwrap().trim(), "timeout");
}

#[test]
fn apply_settlement_healthy_candidate_records_success() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
    )
    .unwrap();
    drop(db);
    install(root, "2.3.4", crate::LEDGER_SCHEMA, true);
    let apply = OpenApply {
        previous: "1.2.3".into(),
        target: "2.3.4".into(),
        schema: crate::LEDGER_SCHEMA,
        interrupted: false,
        admitted: vec!["survivor".into()],
    };
    let journal = root.join("update-switch.json");
    serde_json::to_writer(File::create(&journal).unwrap(), &apply).unwrap();
    OpenApply::activate(root, "1.2.3", "2.3.4").unwrap();
    assert!(!version_history::is_staged(&root.join("versions/2.3.4")));
    let mut startup = crate::update_startup::open(
        root,
        "2.3.4",
        &wrq_runner::RunnerConfig::default(),
        config,
        0,
        None,
    )
    .unwrap();
    let c = &mut startup.coordinator;
    let job = crate::fixtures::container_submission("survivor").unwrap();
    crate::fixtures::submit(c, job, 0).unwrap();
    let survivor = c.state.jobs.get_mut("survivor").unwrap();
    survivor.phase = wrq_runner::Phase::Ended;
    survivor.outcome = Some(wrq_runner::Outcome::Error(wrq_runner::HOST_RESTART.into()));
    let mut announced = false;
    let error = crate::update_startup::announce(root, &mut announced, startup.apply.as_ref(), c)
        .unwrap_err();
    assert!(error.to_string().contains("admitted Job survivor was lost"));
    assert!(!announced && journal.exists());
    c.state.jobs.get_mut("survivor").unwrap().outcome = Some(wrq_runner::Outcome::Passed);
    assert!(
        !crate::update_startup::announce(root, &mut announced, startup.apply.as_ref(), c).unwrap()
    );
    assert!(announced);
    let late = crate::switch_guard::open_update_ledger::<()>(|| {
        panic!("settled update reopened the ledger")
    });
    assert!(late.unwrap_err().to_string().contains("already settled"));
    let db = SqliteStore::open_version_build(&root.join("state.sqlite")).unwrap();
    let record = db.runner_version("2.3.4").unwrap().unwrap();
    assert!(matches!(
        record.applied_outcome,
        crate::AppliedOutcome::Applied
    ));
    assert_eq!(record.replaces.as_deref(), Some("1.2.3"));
    assert!(!journal.exists());
    assert!(!version_history::is_staged(&root.join("versions/2.3.4")));
}

#[test]
fn readiness_failure_leaves_the_intent_for_armed_rollback() {
    check_staged_health(false, true);
}

#[test]
fn health_finalizes_a_staged_target_after_restart() {
    check_staged_health(false, false);
}

#[test]
fn health_refuses_a_recovering_coordinator_and_records_the_reason() {
    check_staged_health(true, false);
}

fn check_staged_health(recovering: bool, blocked_report: bool) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let previous = "1.2.3";
    let target = "2.3.4";
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
    )
    .unwrap();
    install(root, target, crate::LEDGER_SCHEMA, true);
    let journal = root.join("update-switch.json");
    serde_json::to_writer(
        File::create(&journal).unwrap(),
        &OpenApply {
            previous: previous.into(),
            target: target.into(),
            schema: crate::LEDGER_SCHEMA,
            interrupted: false,
            admitted: vec![],
        },
    )
    .unwrap();
    let mut startup = crate::update_startup::open(
        root,
        target,
        &wrq_runner::RunnerConfig::default(),
        config,
        0,
        None,
    )
    .unwrap();
    let apply = startup.apply.as_ref().unwrap();
    let directory = root.join("versions").join(target);
    assert!(version_history::is_staged(&directory));
    if recovering || blocked_report {
        startup.coordinator.recovering = recovering.then_some(1);
        if blocked_report {
            fs::create_dir(root.join(format!("startup.{}.tmp", std::process::id()))).unwrap();
        }
        let error = apply.confirm_health(&mut startup.coordinator).unwrap_err();
        assert_eq!(
            error.to_string(),
            if blocked_report {
                "cannot publish startup readiness"
            } else {
                "runner status is not ready"
            }
        );
        assert!(journal.exists());
        assert_eq!(version_history::is_staged(&directory), recovering);
        assert_eq!(db.runner_version(target).unwrap().unwrap().applied_ms, None);
        assert!(settle_failed_apply(root, previous, target, &error.to_string()).unwrap());
        let record = db.runner_version(target).unwrap().unwrap();
        assert!(
            matches!(record.applied_outcome, crate::AppliedOutcome::RolledBack(reason) if reason == error.to_string())
        );
        assert_eq!(
            fs::read_to_string(directory.join(switch::FAILED))
                .unwrap()
                .trim(),
            error.to_string()
        );
    } else {
        // Recover even when the imported history row was trimmed before settlement.
        assert_eq!(
            db.version_build_db()
                .execute("DELETE FROM runner_versions WHERE version = ?1", [target])
                .unwrap(),
            1
        );
        let mut announced = false;
        assert!(!crate::update_startup::announce(
            root,
            &mut announced,
            Some(apply),
            &mut startup.coordinator
        )
        .unwrap());
        let record = db.runner_version(target).unwrap().unwrap();
        assert!(announced && matches!(record.applied_outcome, crate::AppliedOutcome::Applied));
        assert_eq!(record.replaces.as_deref(), Some(previous));
        assert!(record.applied_ms.is_some() && record.apply_failure.is_none());
        assert!(!directory.join(switch::FAILED).exists());
    }
    assert!(!journal.exists());
}

#[test]
fn switch_errors_preserve_the_open_apply_until_settlement() {
    use std::os::unix::net::UnixListener;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let previous = switch::running_version();
    let target = "2.3.4";
    let listener = UnixListener::bind(root.join("socket")).unwrap();
    let handoff = || {
        let mut switch = switch::Switch::new(root, target.into(), listener.try_clone().unwrap());
        switch.previous = Some(root.join("missing-predecessor"));
        switch.exec(["wrq".into()]).to_string()
    };
    let journal = root.join("update-switch.json");
    assert_eq!(
        OpenApply::read(&root.join("socket"))
            .err()
            .unwrap()
            .downcast::<std::io::Error>()
            .unwrap()
            .kind(),
        std::io::ErrorKind::NotADirectory
    );
    serde_json::to_writer(
        File::create(&journal).unwrap(),
        &OpenApply {
            previous: previous.clone(),
            target: target.into(),
            schema: crate::LEDGER_SCHEMA + 1,
            interrupted: false,
            admitted: vec![],
        },
    )
    .unwrap();
    assert!(handoff().contains("cannot activate staged runner version"));
    assert!(journal.exists());
    let marker = switch::binary_of(root, target).with_file_name(switch::FAILED);
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(&marker, "staged: not yet applied\n").unwrap();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    assert!(handoff().contains("rollback refused"));
    let record = db.runner_version(target).unwrap().unwrap();
    assert!(record
        .apply_failure
        .unwrap()
        .contains("cannot start version"));
    assert!(marker.exists() && !journal.exists());
}

#[test]
fn watchdog_records_rollback_even_when_previous_exec_cannot_start() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let target = switch::running_version();
    let db = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let marker = switch::binary_of(root, &target).with_file_name(switch::FAILED);
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    let apply = OpenApply {
        previous: "1.2.3".into(),
        target: target.clone(),
        schema: crate::LEDGER_SCHEMA,
        interrupted: false,
        admitted: vec![],
    };
    let journal = root.join("update-switch.json");
    serde_json::to_writer(File::create(&journal).unwrap(), &apply).unwrap();
    let error = apply.armed(root).rollback(root, "health deadline", None);
    assert!(error
        .to_string()
        .contains("cannot go back to version 1.2.3"));
    assert!(
        matches!(db.runner_version(&target).unwrap().unwrap().applied_outcome, crate::AppliedOutcome::RolledBack(reason) if reason == "health deadline")
    );
    assert_eq!(fs::read_to_string(marker).unwrap(), "health deadline\n");
    assert!(!journal.exists());
}

#[test]
fn latest_ignores_nonstaged_and_invalid_names() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    for (name, staged) in [
        ("2.0.0-9", true),
        ("2.0.0-10", true),
        ("3.0.0", false),
        ("999-invalid", true),
    ] {
        install(root, name, crate::LEDGER_SCHEMA, staged);
    }
    assert_eq!(latest(root).unwrap().as_deref(), Some("2.0.0-10"));
}

#[test]
fn schedule_requires_a_quiet_point_and_hands_off_only_after_backup() {
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let current = switch::running_version();
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    install(root, &current, crate::LEDGER_SCHEMA, false);
    install(root, "2.0.0", crate::LEDGER_SCHEMA, true);
    let config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let mut coordinator = Manager::open(store, root.into(), config, 0).unwrap();
    let runner =
        Arc::new(wrq_runner::Runner::open(root.join("attempts"), Default::default()).unwrap());
    let prepare = || PreparedApply::prepare(root, None, false).unwrap();
    let engine = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", engine.path());
    crate::base_prune_tests::delay_call(&fake, engine.path(), "image ls");
    let (client, socket) = std::os::unix::net::UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    let mut request = crate::Request::new("images-base-prune");
    request.id = Some("prune".into());
    crate::base_prune::dispatch(&mut coordinator, &request, socket);
    assert!(coordinator.base_prune_apply.strong_count() > 0);
    let refusal = prepare().schedule(&mut coordinator, &runner).unwrap_err();
    fs::write(engine.path().join("release"), "").unwrap();
    let reply: crate::Response = serde_json::from_reader(client).unwrap();
    assert!(reply.error.is_none(), "{:?}", reply.error);
    assert!(refusal.to_string().contains("prune apply"));
    let lock = coordinator.admission_lock.clone();
    let admission = lock.read().unwrap();
    assert!(prepare()
        .schedule(&mut coordinator, &runner)
        .unwrap_err()
        .to_string()
        .contains("admission"));
    assert_eq!(coordinator.switching_to, None);
    drop(admission);
    let reservation = Arc::clone(&coordinator.dispatched_starts);
    let (resume, parked) = std::sync::mpsc::channel();
    let start = std::thread::spawn(move || {
        let _dispatched = reservation;
        parked
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        let _admission = crate::service::admission_guard(&lock).unwrap();
    });
    let pending = prepare().schedule(&mut coordinator, &runner).unwrap_err();
    resume.send(()).unwrap();
    start.join().unwrap();
    assert!(pending.to_string().contains("dispatched start"));

    let source = root.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.test]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='1m'\nimage='test'\n[images.test]\ndockerfile='Dockerfile'\n").unwrap();
    let inputs = wrq_runner::BuildInputs::declared(&source, file.job("test").unwrap())
        .unwrap()
        .unwrap();
    let release = root.join("release-build");
    let release_clone = release.clone();
    fake.on_call(move |_, op| {
        if op.starts_with("build ") {
            while !release_clone.is_file() {
                wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(20));
            }
            return Some(Err(std::io::Error::other("simulated build stop")));
        }
        None
    });
    let mut submission = crate::fixtures::container_submission("probe").unwrap();
    submission.lease = None;
    crate::fixtures::submit(&mut coordinator, submission, crate::service::now()).unwrap();
    let job = coordinator.state.jobs.get("probe").unwrap();
    let (wake, parked) = std::sync::mpsc::channel();
    let (send, received) = std::sync::mpsc::channel();
    let probing_runner = Arc::clone(&runner);
    coordinator.image_checks.track(job, || {
        std::thread::spawn(move || {
            parked.recv_timeout(std::time::Duration::from_secs(2))?;
            send.send(
                probing_runner
                    .builds
                    .request(&inputs, &Default::default())?,
            )?;
            anyhow::bail!("fixture probe finished")
        })
    });
    let pending = prepare().schedule(&mut coordinator, &runner).unwrap_err();
    wake.send(()).unwrap();
    let build = received
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert!(pending.to_string().contains("image build"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while coordinator.image_checks.probing() {
        assert!(std::time::Instant::now() < deadline, "probe did not return");
        std::thread::yield_now();
    }
    assert!(runner.builds.in_flight());
    let refusal = prepare().schedule(&mut coordinator, &runner).unwrap_err();
    fs::write(release, "").unwrap();
    assert!(refusal.to_string().contains("image build"));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while build.result().is_none() {
        assert!(std::time::Instant::now() < deadline, "build did not settle");
        wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(20));
    }
    let stale = prepare();
    let _newer = [prepare(), prepare()];
    let plan = prepare();
    assert_eq!(
        fs::read_dir(root.join("ledger-backups")).unwrap().count(),
        4
    ); // three copies and the lock
    let refusal = stale.schedule(&mut coordinator, &runner).unwrap_err();
    assert!(refusal.to_string().contains("backup"));
    assert_eq!(coordinator.switching_to, None);
    plan.schedule(&mut coordinator, &runner).unwrap();
    assert_eq!(coordinator.switching_to.as_deref(), Some("2.0.0"));
    assert!(version_history::is_staged(&root.join("versions/2.0.0")));
    let mut tasks = std::collections::BTreeMap::new();
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut None,
        true,
        std::time::Duration::ZERO,
    )
    .unwrap();
    assert!(tasks.is_empty());
    assert_eq!(
        coordinator.state.jobs["probe"].phase,
        wrq_runner::Phase::Queued
    );

    // The socket acceptor can still serve a queued reload while draining.
    let config_path = root.join("host.toml");
    fs::write(
        &config_path,
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    coordinator.config_path = Some(config_path);
    assert!(coordinator
        .handle(&crate::Request::new("reload"), crate::service::now())
        .unwrap_err()
        .to_string()
        .contains("switch already planned"));
    coordinator.reload_on_signal();
    assert_eq!(
        coordinator
            .take_switch(&std::sync::atomic::AtomicBool::new(false))
            .as_deref(),
        Some("2.0.0")
    );
}

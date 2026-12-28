use crate::{ArchiveLimits, Request};
use std::{
    fs,
    io::Cursor,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

fn finished_recovery(
    results: Vec<(String, anyhow::Result<wrq_runner::Attempt>)>,
) -> crate::service::Recovery {
    let (send, receive) = std::sync::mpsc::channel();
    for result in results {
        send.send(result).unwrap();
    }
    drop(send);
    let task = std::thread::spawn(|| Ok(()));
    let until = Instant::now() + Duration::from_secs(2);
    while !task.is_finished() && Instant::now() < until {
        std::thread::yield_now();
    }
    assert!(task.is_finished());
    crate::service::Recovery {
        checked: Arc::default(),
        docker_calls: Arc::default(),
        reported_calls: 0,
        results: Some(receive),
        task: Some(task),
        docker_error: None,
        stop: Arc::default(),
    }
}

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
    let mut polled = u64::MAX;
    TEST_NOW.set(Some(start + 59_999));
    tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        1000,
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
        1000,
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
        format!("service up, since {} Unix ms", step.since_ms)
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
        fs::create_dir(root.join(format!("startup.{}.tmp", std::process::id()))).unwrap();
        resume.send(()).unwrap();
        let error = service.join().unwrap().err().unwrap();
        assert_eq!(error.to_string(), "cannot publish startup readiness");
    });
    assert_eq!(crate::Startup::read(&root).unwrap().step, "reconcile");
}

#[test]
fn startup_reconcile_reports_the_coordinator_counts() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut since_ms = None;
    let mut previous = None;
    for (checked, total, expected) in [
        (Some(0), Some(3), 0),
        (Some(2), Some(3), 2),
        (None, None, 2),
    ] {
        crate::service::report_reconcile(dir.path(), previous, checked, total);
        previous = checked;
        let step = crate::Startup::read(dir.path()).unwrap();
        assert_eq!(step.step, "reconcile");
        assert_eq!(step.count, Some(expected));
        assert_eq!(
            step.to_string(),
            format!(
                "reconcile ({expected} completed), since {} Unix ms",
                step.since_ms
            )
        );
        assert_eq!(step.since_ms, *since_ms.get_or_insert(step.since_ms));
    }
}

#[test]
fn dropping_recovery_waits_for_its_attempt_writer() {
    let (send, results) = std::sync::mpsc::sync_channel(1);
    let result = || ("job-1".into(), Err(anyhow::anyhow!("test result")));
    send.send(result()).unwrap();
    let (finished, completion) = std::sync::mpsc::channel();
    let task = std::thread::spawn(move || {
        send.send(result()).unwrap_err();
        finished.send(()).unwrap();
        Ok(())
    });
    drop(crate::service::Recovery {
        checked: Arc::default(),
        docker_calls: Arc::default(),
        reported_calls: 0,
        results: Some(results),
        task: Some(task),
        docker_error: None,
        stop: Arc::default(),
    });
    completion.try_recv().unwrap();
}

#[test]
fn startup_recovery_does_not_apply_a_report_past_the_start_confirmation_deadline() {
    let mut report = crate::pool_service_tests::ended_attempt();
    report.cleaned = true;
    report.level_facts.push(wrq_runner::RunnerFact::Level {
        sequence: 1,
        record: crate::level_facts_tests::record("state", 1),
    });
    assert_startup_requeues_expired_grant(Ok(report));
}

#[test]
fn startup_recovery_does_not_end_an_expired_grant_when_the_attempt_is_absent() {
    assert_startup_requeues_expired_grant(Err(anyhow::anyhow!("attempt missing")));
}

fn assert_startup_requeues_expired_grant(report: anyhow::Result<wrq_runner::Attempt>) {
    use wrq_runner::Phase;
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut config = coordinator.state.ledger.config().clone();
    config.admit_by_load.start_confirm_secs = 120;
    coordinator.state.ledger.reload(config.clone());
    let deadline = crate::service::now();
    let grant = deadline - 120_000;
    let admission = coordinator
        .state
        .ledger
        .admit_if(|_| true, |_| true, || (None, grant))
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = Phase::Running;
    job.record_admission(&admission, None, None);
    job.start_confirmation_instance = Some("original-local-runner".into());
    coordinator.save_now(grant, "test").unwrap();
    drop(coordinator);

    let mut coordinator = crate::Coordinator::open(
        crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    // Startup drains recovery reports before the first expiry scan.
    let mut recovery = finished_recovery(vec![("job-1".into(), report)]);
    crate::service::settle_recovery(&mut recovery, &mut coordinator, &runner).unwrap();
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Running);
    assert_eq!(
        crate::Store::levels(&coordinator.store, "job-1").unwrap(),
        []
    );
    assert_eq!(coordinator.state.ledger.running(), [admission]);
    assert_eq!(
        coordinator
            .requeue_closed_starts(deadline, &[wrq_core::JobId::new("job-1")].into())
            .unwrap(),
        ["job-1"]
    );
    assert_eq!(coordinator.state.jobs["job-1"].phase, Phase::Queued);
    assert_eq!(coordinator.state.jobs["job-1"].attempt_number, 1);
}

#[test]
fn settlement_archive_error_names_path_and_step() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let path = dir.path().join("archives");
    fs::remove_dir_all(&path).unwrap();
    fs::write(&path, "not a directory").unwrap();
    let mut task = finished_recovery(Vec::new());
    let error = crate::service::settle_recovery(&mut task, &mut coordinator, &runner)
        .unwrap_err()
        .to_string();
    assert!(error.contains("list archives"), "{error}");
    assert!(error.contains(&path.display().to_string()), "{error}");
}

#[test]
fn settlement_write_error_names_attempt_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let mut active = crate::pool_service_tests::ended_attempt();
    active.id = "job-1".into();
    active.phase = wrq_runner::Phase::Running;
    wrq_runner::save_attempt_to_db(&dir.path().join("attempts"), &active).unwrap();
    let db = rusqlite::Connection::open(dir.path().join("state.sqlite")).unwrap();
    db.execute_batch("CREATE TRIGGER refuse_recovery BEFORE UPDATE ON state BEGIN SELECT RAISE(ABORT,'write refused'); END;").unwrap();
    let mut task = finished_recovery(vec![(
        "job-1".into(),
        Err(anyhow::anyhow!("recovery fault")),
    )]);
    let error = crate::service::settle_recovery(&mut task, &mut coordinator, &runner)
        .unwrap_err()
        .to_string();
    assert!(error.contains("settle recovery"), "{error}");
    assert!(error.contains("write refused"), "{error}");
}

#[test]
fn docker_failed_absence_check_keeps_the_reservation() {
    let fake = wrq_runner::MockEngine::install();
    fake.on_call(|_, _| {
        Some(Err(std::io::Error::other(
            "database temporarily inaccessible",
        )))
    });
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    let runner =
        wrq_runner::Runner::open(root.join("attempts"), wrq_runner::RunnerConfig::default())
            .unwrap();
    assert_eq!(coordinator.state.ledger.admit_all().len(), 1);
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = wrq_runner::Phase::Running;
    let missing = || Err(anyhow::anyhow!("attempt missing"));
    let mut recovery = finished_recovery(vec![("job-1".into(), missing())]);
    let error =
        crate::service::settle_recovery(&mut recovery, &mut coordinator, &runner).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("database temporarily inaccessible"),
        "{error}"
    );
    crate::service::observe_running(&mut coordinator, &runner, "job-1", missing()).unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
}

#[test]
fn quarantined_attempt_reason_reaches_settled_outcome() {
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let quarantine = runner.directory("job-1.unreadable");
    fs::create_dir(&quarantine).unwrap();
    let path = runner
        .directory("job-1")
        .parent()
        .unwrap()
        .join("attempts.sqlite");
    fs::write(
        quarantine.join("unreadable-error.json"),
        serde_json::to_vec(
            &serde_json::json!({"path": path, "error":"permission denied", "observed_at":123}),
        )
        .unwrap(),
    )
    .unwrap();
    let mut task = finished_recovery(vec![(
        "job-1".into(),
        Err(anyhow::anyhow!("attempt missing")),
    )]);
    crate::service::settle_recovery(&mut task, &mut coordinator, &runner).unwrap();
    let outcome = format!("{:?}", coordinator.state.jobs["job-1"].outcome);
    assert!(
        outcome.contains(&path.display().to_string()) && outcome.contains("permission denied"),
        "{outcome}"
    );
}

#[test]
fn settlement_ignores_older_quarantine_when_latest_evidence_is_broken() {
    let _fake = wrq_runner::MockEngine::install();
    for corrupt in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
        let runner = wrq_runner::Runner::open(
            dir.path().join("attempts"),
            wrq_runner::RunnerConfig::default(),
        )
        .unwrap();
        let old = runner.directory("job-1.unreadable");
        let latest = runner.directory("job-1.unreadable.1");
        fs::create_dir(&old).unwrap();
        fs::create_dir(&latest).unwrap();
        fs::write(
            old.join("unreadable-error.json"),
            serde_json::to_vec(&serde_json::json!({"path":runner.directory("job-1").parent().unwrap().join("attempts.sqlite"),"error":"old failure","observed_at":1})).unwrap(),
        )
        .unwrap();
        if corrupt {
            fs::write(latest.join("unreadable-error.json"), "broken").unwrap();
        }
        let mut task = finished_recovery(vec![(
            "job-1".into(),
            Err(anyhow::anyhow!("attempt missing")),
        )]);
        crate::service::settle_recovery(&mut task, &mut coordinator, &runner).unwrap();
        let outcome = format!("{:?}", coordinator.state.jobs["job-1"].outcome);
        assert!(
            outcome.contains("attempt missing") && !outcome.contains("old failure"),
            "{outcome}"
        );
    }
}

#[test]
fn quarantine_reason_falls_back_for_missing_or_corrupt_sidecar() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let quarantine = runner.directory("job-1.unreadable");
    fs::create_dir(&quarantine).unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1").is_none());
    fs::write(quarantine.join("unreadable-error.json"), "not json").unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1").is_none());
    fs::write(
        quarantine.join("unreadable-error.json"),
        r#"{"path":"/wrong","error":"old","observed_at":1}"#,
    )
    .unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1").is_none());
    let numbered = runner.directory("job-1.unreadable.1");
    fs::create_dir(&numbered).unwrap();
    let path = runner
        .directory("job-1")
        .parent()
        .unwrap()
        .join("attempts.sqlite");
    fs::write(
        numbered.join("unreadable-error.json"),
        serde_json::to_vec(&serde_json::json!({"path":path,"error":"new","observed_at":2}))
            .unwrap(),
    )
    .unwrap();
    fs::create_dir(runner.directory("job-1.unreadable.invalid")).unwrap();
    fs::write(runner.directory("job-1.unreadable.bad"), "not a directory").unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1")
        .unwrap()
        .contains("new"));
    fs::write(runner.directory("job-1.unreadable.2"), "not a directory").unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1").is_none());
    fs::create_dir(runner.directory("job-1")).unwrap();
    assert!(crate::runner_service::quarantine_reason(&runner, "job-1").is_none());
}

#[test]
fn combined_admission_and_maintenance_exclude_each_other() {
    let lock = Arc::new(std::sync::RwLock::new(()));
    let admission = crate::service::admission_guard(&lock).unwrap();
    lock.try_write().unwrap_err();
    drop(admission);
    let maintenance = crate::service::maintenance_guard(&lock).unwrap();
    lock.try_read().unwrap_err();
    drop(maintenance);
    drop(crate::service::admission_guard(&lock).unwrap());
}

#[test]
fn combined_admission_blocks_guarded_adoption() {
    let _fake = wrq_runner::MockEngine::install();
    let lock = Arc::new(std::sync::RwLock::new(()));
    let guard = crate::service::admission_guard(&lock).unwrap();
    let other = Arc::clone(&lock);
    let (send, recv) = std::sync::mpsc::channel();
    let task = std::thread::spawn(move || {
        send.send(()).unwrap();
        wrq_runner::adopt_unlabelled(&[], 0, 0, false, &other, &[]).unwrap()
    });
    recv.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(!task.is_finished());
    drop(guard);
    assert_eq!(task.join().unwrap().removed, Vec::<String>::new());
}

#[test]
fn note_wake_schedules_only_an_eligible_poll() {
    use crate::service::poll_due;
    use wrq_runner::{fast_settle_decision, AttemptView, ExitNote};
    let note = ExitNote {
        container_id: "one".into(),
        exit_ms: 149,
        code: Some(0),
    };
    let view = AttemptView {
        containers: &["one"],
        registered: true,
        poll_in_flight: false,
        cancel_pending: false,
    };
    let decision = |view: &AttemptView<'_>| fast_settle_decision(view, Some(&note));
    let sidecar = AttemptView {
        containers: &["one", "two"],
        ..view
    };
    let in_flight = AttemptView {
        poll_in_flight: true,
        ..view
    };
    assert!(poll_due(150, 100, 1000, decision(&view)));
    assert!(!poll_due(150, 100, 1000, decision(&sidecar)));
    assert!(!poll_due(150, 100, 1000, decision(&in_flight)));
    assert!(!poll_due(1100, 100, 1000, decision(&in_flight)));
    assert!(poll_due(1100, 100, 1000, decision(&sidecar)));
}

#[test]
fn expired_maintenance_does_not_hold_back_a_model_behind_a_stalled_lent_start() {
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let (mut coordinator, model) = crate::lend_reclaim_tests::lent(dir.path(), false);
    // Observe the admission and spawned task without starting a model checker.
    coordinator
        .state
        .jobs
        .get_mut(&model.to_string())
        .unwrap()
        .job_file = "[".into();
    let mut launch = coordinator
        .state
        .ledger
        .running()
        .iter()
        .find(|a| a.id == wrq_core::JobId::new("job-3"))
        .unwrap()
        .clone();
    crate::lend_reclaim::stage_start(&mut coordinator, &mut launch);
    let borrower = coordinator.state.jobs.get_mut("job-3").unwrap();
    borrower.phase = wrq_runner::Phase::Running;
    borrower.attempt = None;
    let runner = Arc::new(
        wrq_runner::Runner::open(dir.path().join("attempts"), Default::default()).unwrap(),
    );
    let (release, held) = std::sync::mpsc::channel::<()>();
    let stall = std::thread::spawn(move || {
        let _ = held.recv_timeout(Duration::from_secs(8));
        anyhow::bail!("fixture released the stalled start")
    });
    let mut tasks = std::collections::BTreeMap::from([("job-3".into(), stall)]);
    let due = crate::service::maintenance_due(
        &mut None,
        &mut 0,
        Duration::ZERO,
        &mut crate::docker_retry::DockerRetry::default(),
        &mut coordinator,
    )
    .unwrap();
    assert!(due);
    crate::service::tick(&mut coordinator, &runner, &mut tasks, &mut 0, !due, 1000).unwrap();
    let started = tasks.remove(&model.to_string());
    drop(release);
    tasks.remove("job-3").unwrap().join().unwrap().unwrap_err();
    assert_eq!(
        coordinator.state.jobs[&model.to_string()].phase,
        wrq_runner::Phase::Running
    );
    started.unwrap().join().unwrap().unwrap_err();
}

#[test]
fn live_cpu_pressure_updates_while_container_sampling_is_stalled() {
    use std::sync::mpsc;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let proc = dir.path().join("proc");
    fs::create_dir_all(proc.join("pressure")).unwrap();
    fs::write(proc.join("stat"), "cpu 1\ncpu0 1\n").unwrap();
    fs::write(proc.join("loadavg"), "1.0 0.0 0.0\n").unwrap();
    let psi = proc.join("pressure/cpu");
    let runner = Arc::new(
        wrq_runner::Runner::open(
            dir.path().join("attempts"),
            wrq_runner::RunnerConfig::default(),
        )
        .unwrap(),
    );
    let (started, listing) = mpsc::channel();
    let (release, blocked) = mpsc::channel::<()>();
    crate::service::sample_apart_with(&runner, proc, move |_| {
        if started.send(()).is_ok() {
            let _released = blocked.recv_timeout(Duration::from_secs(6));
        }
    });
    listing.recv_timeout(Duration::from_secs(2)).unwrap();
    let wait_for = |want| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while runner.cpu_pressure().map(|p| p.avg10) != Some(want) && Instant::now() < deadline {
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        }
        assert_eq!(runner.cpu_pressure().map(|p| p.avg10), Some(want));
    };
    fs::write(&psi, "some avg10=7.00 avg60=2.00 total=100\n").unwrap();
    wait_for(7.0);
    fs::write(&psi, "some avg10=15.00 avg60=4.00 total=200\n").unwrap();
    wait_for(15.0);
    assert!(
        listing.try_recv().is_err(),
        "container sampler still has not returned"
    );
    drop(release);
}

#[test]
fn exit_wake_runs_eligible_poll_before_the_ordinary_round() {
    use std::{collections::BTreeMap, sync::mpsc};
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
            wrq_runner::RunnerConfig::default(),
        )
        .unwrap(),
    );
    let (wake, receive) = mpsc::channel();
    runner.set_exit_wake(wake);
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo done']\n",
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
    receive.recv_timeout(Duration::from_secs(2)).unwrap();
    let mut polled = crate::service::now();
    let mut tasks = BTreeMap::new();
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        60_000,
    )
    .unwrap();
    assert!(
        tasks.contains_key("job-1"),
        "exit wake must launch a poll before the ordinary interval"
    );
    let result = tasks.remove("job-1").unwrap().join().unwrap().unwrap();
    assert_eq!(result.outcome, Some(wrq_runner::Outcome::Passed));
}

#[test]
fn sidecar_exit_wake_waits_for_the_ordinary_round() {
    use std::{collections::BTreeMap, sync::mpsc};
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
            wrq_runner::RunnerConfig::default(),
        )
        .unwrap(),
    );
    let (wake, receive) = mpsc::channel();
    runner.set_exit_wake(wake);
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo done']\n    depends_on: [sidecar]\n  sidecar:\n    image: alpine:3.20\n    command: [sleep, '300']\n").unwrap();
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
    receive.recv_timeout(Duration::from_secs(2)).unwrap();
    let mut polled = crate::service::now();
    let mut tasks = BTreeMap::new();
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        60_000,
    )
    .unwrap();
    assert!(
        tasks.is_empty(),
        "sidecar exit must not start an early poll"
    );
    polled = 0;
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        60_000,
    )
    .unwrap();
    let result = tasks.remove("job-1").unwrap().join().unwrap().unwrap();
    assert_eq!(result.outcome, Some(wrq_runner::Outcome::Passed));
}

#[test]
fn exit_wake_does_not_start_another_poll_while_round_is_in_flight() {
    use std::{collections::BTreeMap, sync::mpsc};
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.state.ledger.admit_all();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.phase = wrq_runner::Phase::Running;
    job.lease = None;
    let runner = Arc::new(
        wrq_runner::Runner::open(
            dir.path().join("attempts"),
            wrq_runner::RunnerConfig::default(),
        )
        .unwrap(),
    );
    let (wake, receive) = mpsc::channel();
    runner.set_exit_wake(wake);
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo done']\n",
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
    receive.recv_timeout(Duration::from_secs(2)).unwrap();
    let note = runner.note_for_poll("job-1").unwrap();
    runner.exit_notes().take(&note.container_id).unwrap();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Mutex::new(Some(release_rx));
    let entered = Arc::new(AtomicBool::new(false));
    let entered_hook = Arc::clone(&entered);
    fake.on_call(move |_engine, op| {
        if op.starts_with("list_containers") && !entered_hook.swap(true, Ordering::SeqCst) {
            if let Some(rx) = release_rx.lock().unwrap().take() {
                let _ = rx.recv();
            }
        }
        None
    });
    let polling_runner = Arc::clone(&runner);
    let task = std::thread::spawn(move || polling_runner.poll("job-1").map_err(Into::into));
    let task_id = task.thread().id();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(Ordering::SeqCst) && Instant::now() < deadline {
        wrq_runner::clock::sleep_blocking(Duration::from_millis(2));
    }
    assert!(
        entered.load(Ordering::SeqCst),
        "poll did not enter the shared round"
    );
    runner.exit_notes().note(&note.container_id, note.code);
    let mut tasks = BTreeMap::from([("job-1".into(), task)]);
    let mut polled = crate::service::now();
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        60_000,
    )
    .unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks.values().next().unwrap().thread().id(), task_id);
    release_tx.send(()).unwrap();
    let result = tasks.remove("job-1").unwrap().join().unwrap().unwrap();
    assert_eq!(result.outcome, Some(wrq_runner::Outcome::Passed));
    let repeated = runner.poll("job-1").unwrap();
    assert_eq!(repeated.ended_ms, result.ended_ms);
    assert_eq!(repeated.outcome, result.outcome);
}

#[test]
fn opening_the_store_propagates_image_schedule_and_database_errors() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let ledger = root.path().join("custom.sqlite");
    let store =
        crate::service::open_store_with_image_schedule(root.path(), &ledger, "1.0.0", &[]).unwrap();
    assert!(ledger.is_file());
    assert!(!root.path().join("state.sqlite").exists());
    drop(store);
    std::fs::create_dir(root.path().join("versions")).unwrap();
    std::fs::write(root.path().join("versions/image-prune-schedule"), "invalid").unwrap();
    assert!(crate::service::open_store_with_image_schedule(
        root.path(),
        &ledger,
        "1.0.0",
        &["wrq-job:current".into()]
    )
    .is_err());
    let other = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::create_dir(other.path().join("state.sqlite")).unwrap();
    assert!(crate::service::open_store_with_image_schedule(
        other.path(),
        &other.path().join("state.sqlite"),
        "1.0.0",
        &[]
    )
    .is_err());
}

#[test]
fn sqlite_maintenance_is_scheduled_without_blocking_the_loop() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let _store = crate::SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut task = None;
    let mut at = Instant::now();
    crate::service::sqlite_maintenance_tick(
        dir.path(),
        &mut task,
        &mut at,
        Duration::from_secs(60),
    );
    assert!(task.is_none());
    crate::service::sqlite_maintenance_tick(dir.path(), &mut task, &mut at, Duration::ZERO);
    task.take().unwrap().join().unwrap();
    let bad = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir(bad.path().join("state.sqlite")).unwrap();
    crate::service::sqlite_maintenance_tick(bad.path(), &mut task, &mut at, Duration::ZERO);
    task.take().unwrap().join().unwrap();
}

#[test]
fn socket_accepts_connections_while_the_loop_is_blocked_and_preserves_order() {
    use std::io::Write;
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_millis(100));
    let mut first = UnixStream::connect(&path).unwrap();
    let mut second = UnixStream::connect(&path).unwrap();
    for (client, verb) in [(&mut first, "status"), (&mut second, "priority")] {
        writeln!(
            client,
            "{verb}\n{}",
            serde_json::to_string(&Request::new(verb)).unwrap()
        )
        .unwrap();
    }
    // No service loop is receiving: the acceptor must parse both requests on its own.
    for expected in ["status", "priority"] {
        let (_, request) = acceptor
            .receive
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert_eq!(request.verb, expected);
    }
    let listener = acceptor
        .stop(|_, _| panic!("unexpected pending request"))
        .unwrap();
    assert_eq!(
        listener.local_addr().unwrap().as_pathname(),
        Some(path.as_path())
    );
}

#[test]
fn deadline_preserves_socket_backlog_wake() {
    use std::io::Write;
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let (send, receive) = std::sync::mpsc::channel();
    let acceptor = crate::service::SocketAcceptor::with_wake(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
        send.clone(),
    );
    let mut clients = Vec::new();
    for _ in 0..2 {
        let mut socket = UnixStream::connect(&path).unwrap();
        writeln!(
            socket,
            "queue-hold\n{}",
            serde_json::to_string(&Request::new("queue-hold")).unwrap()
        )
        .unwrap();
        clients.push(socket);
    }
    receive.recv_timeout(Duration::from_secs(1)).unwrap();
    receive.recv_timeout(Duration::from_secs(1)).unwrap();
    send.send(()).unwrap(); // A second wake is coalesced as the deadline expires.
    let deadline = Instant::now()
        .checked_sub(Duration::from_millis(1))
        .unwrap();
    assert!(!crate::service::coalesce_wakes(&receive, &send, deadline));
    let _first = acceptor.receive.try_recv().unwrap();
    assert!(
        receive.try_recv().is_ok(),
        "remaining socket must wake the next idle wait"
    );
    assert!(acceptor.receive.try_recv().is_ok());
    drop(clients);
    acceptor.stop(|_, _| {}).unwrap();
}

#[test]
fn socket_operation_wakes_the_service_loop() {
    use std::io::Write;
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let (wake, receive) = std::sync::mpsc::channel();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let acceptor = crate::service::SocketAcceptor::with_wake(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
        wake,
    );
    let mut client = UnixStream::connect(&path).unwrap();
    writeln!(
        client,
        "queue-hold\n{}",
        serde_json::to_string(&Request::new("queue-hold")).unwrap()
    )
    .unwrap();
    // A generous deadlock guard, not a responsiveness requirement.
    receive.recv_timeout(Duration::from_secs(3)).unwrap();
    let (_, request) = acceptor.receive.try_recv().unwrap();
    assert_eq!(request.verb, "queue-hold");
    acceptor.stop(|_, _| {}).unwrap();
}

#[test]
fn exit_wake_returns_to_service_pass_before_deadline() {
    use std::os::unix::net::UnixListener;
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let listener = UnixListener::bind(dir.path().join("socket")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let (wake, receive) = std::sync::mpsc::channel();
    let acceptor = crate::service::SocketAcceptor::with_wake(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
        wake.clone(),
    );
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    runner.set_exit_wake(wake.clone());
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo done']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    runner
        .start(wrq_runner::RunRequest {
            id: "wake-test",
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
    let started = Instant::now();
    crate::service::wait_for_tick(
        &mut None,
        &mut coordinator,
        Duration::from_secs(3),
        &receive,
        &wake,
        &acceptor,
        &runner,
        &snapshots,
    )
    .unwrap();
    // Allow loaded hosts time to schedule the exit wake, well before the tick.
    assert!(started.elapsed() < Duration::from_secs(2));
    runner.poll("wake-test").unwrap();
    acceptor.stop(|_, _| {}).unwrap();
}

#[test]
fn idle_service_answers_http_operation_before_tick() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::os::unix::net::UnixListener;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", dir.path(), "fixture").unwrap();
    let address = http.address();
    let wake = http.wake_sender();
    let receive = http.take_wake();
    let listener = UnixListener::bind(dir.path().join("socket")).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::with_wake(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
        wake.clone(),
    );
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    http.poll_bounded(&mut coordinator).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let mut cancel = Request::new("cancel");
    cancel.id = Some("job-1".into());
    let body = serde_json::to_string(&cancel).unwrap();
    let tick = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let service_tick = tick.clone();
    let service_wake = wake.clone();
    let service = std::thread::spawn(move || {
        let start = Instant::now();
        crate::service::wait_for_tick_with_clock(
            &mut Some(http),
            &mut coordinator,
            Duration::from_secs(3600),
            &receive,
            &service_wake,
            &acceptor,
            &runner,
            &snapshots,
            || {
                if service_tick.load(std::sync::atomic::Ordering::SeqCst) {
                    start + Duration::from_secs(3601)
                } else {
                    start
                }
            },
        )
        .unwrap();
        acceptor.stop(|_, _| {}).unwrap();
    });
    let mut socket = TcpStream::connect(address).unwrap();
    // A generous deadlock guard; the test clock independently holds the tick.
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(socket, "POST /api/v1/client/cancel HTTP/1.0\r\nHost: fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut response = String::new();
    let read = socket.read_to_string(&mut response);
    tick.store(true, std::sync::atomic::Ordering::SeqCst);
    let _sent = wake.send(());
    service.join().unwrap();
    read.unwrap();
    assert!(
        response.starts_with("HTTP/1.0 200") || response.starts_with("HTTP/1.1 200"),
        "{response}"
    );
}

#[test]
fn idle_service_answers_socket_operation_before_tick() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("socket");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    let (wake, receive) = std::sync::mpsc::channel();
    let acceptor = crate::service::SocketAcceptor::with_wake(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
        wake.clone(),
    );
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let tick = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let service_tick = tick.clone();
    let service_wake = wake.clone();
    let service = std::thread::spawn(move || {
        let start = Instant::now();
        crate::service::wait_for_tick_with_clock(
            &mut None,
            &mut coordinator,
            Duration::from_secs(3600),
            &receive,
            &service_wake,
            &acceptor,
            &runner,
            &snapshots,
            || {
                if service_tick.load(std::sync::atomic::Ordering::SeqCst) {
                    start + Duration::from_secs(3601)
                } else {
                    start
                }
            },
        )
        .unwrap();
        acceptor.stop(|_, _| {}).unwrap();
    });
    let mut socket = UnixStream::connect(path).unwrap();
    // A generous deadlock guard; the test clock keeps the tick blocked independently.
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    writeln!(
        socket,
        "queue-hold\n{}",
        serde_json::to_string(&Request::new("queue-hold")).unwrap()
    )
    .unwrap();
    let mut line = String::new();
    let read = BufReader::new(socket).read_line(&mut line);
    tick.store(true, std::sync::atomic::Ordering::SeqCst);
    // A disconnected receiver means the service already observed the tick.
    let _sent = wake.send(());
    service.join().unwrap();
    read.unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert!(response.queue_hold.is_some());
}

#[test]
fn socket_status_sees_acknowledged_write_and_never_waits_for_pending_write() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut coordinator = crate::progress_tests::coordinator(&dir);
    let snapshots = crate::http::ListSnapshots::shared("fixture");
    crate::http::publish_list_snapshot(&snapshots, &mut coordinator);
    let acceptor = crate::service::SocketAcceptor::with_snapshots(
        listener,
        4096,
        Duration::from_secs(1),
        &snapshots,
    );
    let mut write = UnixStream::connect(&path).unwrap();
    write
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(
        write,
        "queue-hold\n{}",
        serde_json::to_string(&Request::new("queue-hold")).unwrap()
    )
    .unwrap();
    let (socket, request) = acceptor
        .receive
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    let status = || {
        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        writeln!(
            client,
            "queue-status\n{}",
            serde_json::to_string(&Request::new("queue-status")).unwrap()
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        serde_json::from_str::<crate::Response>(&line).unwrap()
    };
    assert!(status().queue_hold.is_none());
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        crate::service::respond_parsed(
            &mut coordinator,
            &|_, _| anyhow::bail!("unexpected logs"),
            socket,
            &request,
            &|coordinator| {
                crate::http::publish_list_snapshot(&snapshots, coordinator);
                entered_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            },
        );
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(status().queue_hold.is_some());
    write
        .set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let mut byte = [0];
    let error = std::io::Read::read(&mut &write, &mut byte).unwrap_err();
    assert!(matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
    ));
    write
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    release_tx.send(()).unwrap();
    let mut line = String::new();
    BufReader::new(write).read_line(&mut line).unwrap();
    assert!(serde_json::from_str::<crate::Response>(&line)
        .unwrap()
        .queue_hold
        .is_some());
    assert!(status().queue_hold.is_some());
    thread.join().unwrap();
    acceptor
        .stop(|_, _| panic!("unexpected forwarded request"))
        .unwrap();
}

#[test]
fn socket_wait_scopes_lease_renewal_but_not_reads() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let _fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut submission = crate::fixtures::container_submission("owned").unwrap();
    submission.source.worktree = "/owner".into();
    submission.lease = Some("lease".into());
    crate::fixtures::submit(&mut coordinator, submission, 1).unwrap();
    coordinator.store.line(None);
    let revision = coordinator.revision;
    for (tree, lease, code) in [
        (Some("/other"), Some("lease"), 64),
        (Some("/other"), None, 0),
        (Some("/owner"), Some("lease"), 0),
        (None, Some("lease"), 0),
    ] {
        let mut request = Request::new("wait");
        request.id = Some("owned".into());
        request.worktree = tree.map(str::to_owned);
        request.lease = lease.map(str::to_owned);
        let (client, server) = UnixStream::pair().unwrap();
        let reader = std::thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(client).read_line(&mut line).unwrap();
            serde_json::from_str::<crate::Response>(&line).unwrap()
        });
        crate::service::respond_parsed(
            &mut coordinator,
            &|_, _| anyhow::bail!("unexpected logs"),
            server,
            &request,
            &|_| {},
        );
        let response = reader.join().unwrap();
        assert_eq!(response.code, code);
        assert_eq!(coordinator.revision, revision);
        assert!(coordinator.store.line(None).starts_with("saves=0 "));
        if code == 64 {
            assert_eq!(
                response.error.as_deref(),
                Some("job owned belongs to worktree /owner")
            );
        }
    }
}

#[test]
fn socket_wait_without_observed_attempt_preserves_client_cursor() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut submission = crate::fixtures::container_submission("leased").unwrap();
    submission.lease = Some("secret".into());
    crate::fixtures::submit(&mut coordinator, submission, 1).unwrap();
    assert!(coordinator
        .state
        .jobs
        .get("leased")
        .unwrap()
        .attempt
        .is_none());
    let mut request = Request::new("wait");
    request.id = Some("leased".into());
    request.lease = Some("secret".into());
    request.after = 7;
    coordinator.store.line(None);
    let revision = coordinator.revision;
    let (client, server) = UnixStream::pair().unwrap();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        serde_json::from_str::<crate::Response>(&line).unwrap()
    });
    crate::service::respond_parsed(
        &mut coordinator,
        &|_, _| anyhow::bail!("no attempt"),
        server,
        &request,
        &|_| {},
    );
    let reply = reader.join().unwrap();
    assert_eq!(reply.cursor, 7);
    assert_eq!(coordinator.revision, revision);
    assert!(coordinator.store.line(None).starts_with("saves=0 "));
}

#[test]
fn socket_wait_uses_client_cursor_after_lease_renewals() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut submission = crate::fixtures::container_submission("leased").unwrap();
    submission.lease = Some("secret".into());
    crate::fixtures::submit(&mut coordinator, submission, 1).unwrap();
    let job = coordinator.state.jobs.get_mut("leased").unwrap();
    job.attempt = Some(crate::AttemptStatus {
        timeout_ms: None,
        level_series: vec![],
        level_sequence: 0,
        facts: None,
        host: "local".into(),
        started_ms: 0,
        ended_ms: None,
        memory_limit: 0,
        usage: wrq_runner::ResourceUse::default(),
        last_output_ms: None,
        steps: vec![],
        diagnostics: vec![],
        series: vec![],
        cpu_history: crate::model::CpuHistory::default(),
        frozen: false,
        overload_freeze: None,
        runner_instance: None,
        pause_requested: false,
        oom_reason: None,
        scratch_dir: None,
        log_lines: None,
    });
    coordinator.store.line(None);
    let revision = coordinator.revision;
    let mut request = Request::new("wait");
    request.id = Some("leased".into());
    request.lease = Some("secret".into());
    for now in 2..102 {
        coordinator.handle(&request, now).unwrap();
    }
    request.after = 7;
    let (client, server) = UnixStream::pair().unwrap();
    let reader = std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        serde_json::from_str::<crate::Response>(&line).unwrap()
    });
    crate::service::respond_parsed(
        &mut coordinator,
        &|_, after| {
            assert_eq!(after, 7);
            Ok(wrq_runner::LogPage {
                lines: vec![wrq_runner::LogLine {
                    sequence: 8,
                    newline: true,
                    timestamp_ms: 0,
                    service: "job".into(),
                    stream: wrq_runner::Stream::Stdout,
                    text: "second".into(),
                }],
                cursor: 8,
            })
        },
        server,
        &request,
        &|_| {},
    );
    let reply = reader.join().unwrap();
    assert_eq!(reply.cursor, 8);
    assert_eq!(reply.logs[0].text, "second");
    assert_eq!(coordinator.revision, revision);
    assert!(coordinator.store.line(None).starts_with("saves=0 "));
}

#[test]
fn socket_forwards_queue_writes_in_order() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_secs(1));
    let mut coordinator = crate::progress_tests::coordinator(&dir);
    let mut clients = Vec::new();
    for verb in ["queue-hold", "queue-release"] {
        let mut client = UnixStream::connect(&path).unwrap();
        writeln!(
            client,
            "{verb}\n{}",
            serde_json::to_string(&Request::new(verb)).unwrap()
        )
        .unwrap();
        clients.push(client);
    }
    for (client, verb) in clients.iter().zip(["queue-hold", "queue-release"]) {
        let (socket, request) = acceptor
            .receive
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert_eq!(request.verb, verb);
        crate::service::respond_parsed(
            &mut coordinator,
            &|_, _| anyhow::bail!("unexpected logs"),
            socket,
            &request,
            &|_| {},
        );
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        let response: crate::Response = serde_json::from_str(&line).unwrap();
        assert!(response.error.is_none());
        assert_eq!(response.queue_hold.is_some(), verb == "queue-hold");
    }
    acceptor
        .stop(|_, _| panic!("unexpected pending request"))
        .unwrap();
}

#[test]
fn socket_rejects_oversized_silent_and_pending_requests_without_the_loop() {
    use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 512, Duration::from_millis(100));
    let mut oversized = UnixStream::connect(&path).unwrap();
    // The body crosses the cap before the newline, so only the newline can race the close.
    write!(oversized, "ls\n{}", "x".repeat(513)).unwrap();
    if let Err(error) = oversized.write_all(b"\n") {
        assert_eq!(error.kind(), ErrorKind::BrokenPipe, "{error}");
    }
    oversized
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut line = String::new();
    let mut reply = BufReader::new(oversized);
    reply.read_line(&mut line).unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert_eq!(
        response.error.as_deref(),
        Some("JSON request missing or exceeds size cap")
    );
    // Closing with an unread newline can report a reset instead of EOF.
    match reply.read(&mut [0]) {
        Ok(bytes) => assert_eq!(bytes, 0, "unexpected data after size-cap error"),
        Err(error) => assert_eq!(error.kind(), ErrorKind::ConnectionReset, "{error}"),
    }
    let silent = UnixStream::connect(&path).unwrap();
    silent
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    line.clear();
    BufReader::new(&silent).read_line(&mut line).unwrap();
    assert!(line.contains("error"));
    acceptor.receive.try_recv().unwrap_err();
    let mut pending = UnixStream::connect(&path).unwrap();
    pending
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(
        pending,
        "status\n{}",
        serde_json::to_string(&Request::new("status")).unwrap()
    )
    .unwrap();
    // A subsequent malformed request is answered only after the pending one was parsed.
    let mut barrier = UnixStream::connect(&path).unwrap();
    barrier
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    writeln!(barrier, "ls\ninvalid").unwrap();
    line.clear();
    BufReader::new(&barrier).read_line(&mut line).unwrap();
    assert!(line.contains("error"));
    let mut coordinator = crate::progress_tests::coordinator(&dir);
    let listener = acceptor
        .stop(|socket, request| {
            crate::service::respond_parsed(
                &mut coordinator,
                &|_, _| anyhow::bail!("unexpected logs"),
                socket,
                &request,
                &|_| {},
            );
        })
        .unwrap();
    assert_eq!(
        listener.local_addr().unwrap().as_pathname(),
        Some(path.as_path())
    );
    line.clear();
    BufReader::new(&pending).read_line(&mut line).unwrap();
    let response: crate::Response = serde_json::from_str(&line).unwrap();
    assert!(response.error.is_none());
}

#[test]
fn socket_backpressure_keeps_all_requests_in_order() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_secs(1));
    let mut clients = Vec::new();
    for index in 0..40 {
        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = Request::new("status");
        request.id = Some(index.to_string());
        writeln!(
            client,
            "status\n{}",
            serde_json::to_string(&request).unwrap()
        )
        .unwrap();
        clients.push(client);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while acceptor.parsed_count.load(Ordering::Acquire) < 33 {
        assert!(Instant::now() < deadline, "33 requests were not parsed");
        std::thread::yield_now();
    }
    for (index, client) in clients.iter().enumerate() {
        let (mut socket, request) = acceptor
            .receive
            .recv_timeout(Duration::from_secs(3))
            .unwrap();
        assert_eq!(request.id.as_deref(), Some(index.to_string().as_str()));
        writeln!(socket, "ok").unwrap();
        let mut reply = String::new();
        BufReader::new(client).read_line(&mut reply).unwrap();
        assert_eq!(reply, "ok\n");
    }
    acceptor
        .stop(|_, _| panic!("unexpected pending request"))
        .unwrap();
}

#[test]
fn socket_stop_drains_a_request_blocked_on_the_full_channel() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_secs(1));
    let mut clients = Vec::new();
    for index in 0..33 {
        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = Request::new("status");
        request.id = Some(index.to_string());
        writeln!(
            client,
            "status\n{}",
            serde_json::to_string(&request).unwrap()
        )
        .unwrap();
        clients.push(client);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while acceptor.parsed_count.load(Ordering::Acquire) < 33 {
        assert!(Instant::now() < deadline, "33 requests were not parsed");
        std::thread::yield_now();
    }
    let mut seen = 0;
    let listener = acceptor
        .stop(|mut socket, request| {
            assert_eq!(request.id.as_deref(), Some(seen.to_string().as_str()));
            seen += 1;
            writeln!(socket, "ok").unwrap();
        })
        .unwrap();
    assert_eq!(seen, 33);
    assert_eq!(
        listener.local_addr().unwrap().as_pathname(),
        Some(path.as_path())
    );
    for client in &clients {
        let mut reply = String::new();
        BufReader::new(client).read_line(&mut reply).unwrap();
        assert_eq!(reply, "ok\n");
    }
}

#[test]
fn socket_drop_unblocks_a_full_channel() {
    use std::io::Write;
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_secs(1));
    let mut clients = Vec::new();
    for _ in 0..33 {
        let mut client = UnixStream::connect(&path).unwrap();
        writeln!(
            client,
            "status\n{}",
            serde_json::to_string(&Request::new("status")).unwrap()
        )
        .unwrap();
        clients.push(client);
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while acceptor.parsed_count.load(Ordering::Acquire) < 33 {
        assert!(Instant::now() < deadline, "33 requests were not parsed");
        std::thread::yield_now();
    }
    drop(acceptor);
}

#[test]
fn socket_rejects_a_request_after_its_deadline() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("coordinator.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let acceptor = crate::service::SocketAcceptor::new(listener, 1024, Duration::from_nanos(1));
    let mut client = UnixStream::connect(&path).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let _written = writeln!(
        client,
        "ls\n{}",
        serde_json::to_string(&Request::new("ls")).unwrap()
    );
    let mut reply = String::new();
    BufReader::new(&client).read_line(&mut reply).unwrap();
    assert!(reply.contains("request timed out"));
    acceptor.receive.try_recv().unwrap_err();
    acceptor.stop(|_, _| panic!("unexpected request")).unwrap();
}

#[test]
fn service_replay_reports_attempt_identity() {
    use crate::Store;
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    coordinator
        .state
        .jobs
        .get_mut("job-1")
        .unwrap()
        .attempt_number = 2;
    coordinator.store.save(&coordinator.state).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let host = format!("replay-{}", root.file_name().unwrap().to_string_lossy());
    let http = crate::http::HttpServer::bind("127.0.0.1:0", &root, &host).unwrap();
    let address = http.address();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner_with_poll(
                &root,
                config,
                wrq_runner::RunnerConfig {
                    host,
                    ..Default::default()
                },
                120_000,
                ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                None,
                Some(http),
                100,
                None,
                None,
                None,
            )
        });
        wait_recovered(&root);
        let result = ureq::get(&format!(
            "http://{address}/api/v1/client/replay?id=job-1&seq=9&offset=0&attempt=2"
        ))
        .call();
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
        let response: serde_json::Value =
            serde_json::from_reader(result.unwrap().into_reader()).unwrap();
        assert_eq!(response["attempt"], 3);
        assert_eq!(response["attempt_changed"], true);
        assert_eq!(response["next"]["seq"], 0);
    });
}

#[test]
fn service_loop_answers_a_parsed_socket_request() {
    service_with_pending_request(false);
}

#[test]
fn service_stop_answers_a_pending_socket_request() {
    service_with_pending_request(true);
}

fn service_with_pending_request(stop_before_loop: bool) {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let coordinator = crate::fixtures::basic(&root).unwrap();
    let config = coordinator.state.ledger.config().clone();
    drop(coordinator);
    let host = format!("pending-{}", root.file_name().unwrap().to_string_lossy());
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let (entered, ready) = std::sync::mpsc::channel();
    let (release, resume) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let service = scope.spawn(|| {
            crate::service::serve_inner_with_poll(
                &root,
                config,
                wrq_runner::RunnerConfig {
                    host,
                    ..Default::default()
                },
                120_000,
                ArchiveLimits::default(),
                Duration::from_secs(180),
                &stop,
                None,
                None,
                100,
                None,
                None,
                Some(crate::service::LoopPause {
                    fixture: None,
                    after_end: None,
                    entered,
                    release: resume,
                }),
            )
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        let mut socket = UnixStream::connect(root.join("coordinator.sock")).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        writeln!(
            socket,
            "status\n{}",
            serde_json::to_string(&Request::new("status")).unwrap()
        )
        .unwrap();
        // The acceptor processes connections in order. This snapshot-only reply proves
        // the earlier status request was queued before the service loop is released.
        assert!(blocked_socket_ls(&root).error.is_none());
        if stop_before_loop {
            stop.store(true, Ordering::Relaxed);
        }
        release.send(()).unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).unwrap();
        let response: crate::Response = serde_json::from_str(&line).unwrap();
        assert!(response.error.is_none());
        stop.store(true, Ordering::Relaxed);
        service.join().unwrap().unwrap();
    });
}

#[test]
fn socket_only_service_publishes_a_shared_list_snapshot() {
    list_snapshot_while_loop_is_blocked(false);
}

#[test]
fn socket_and_http_answer_from_the_snapshot_while_the_loop_is_blocked() {
    list_snapshot_while_loop_is_blocked(true);
}

fn list_snapshot_while_loop_is_blocked(serve_http: bool) {
    use crate::Store;
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let host = format!("snapshot-{}", root.file_name().unwrap().to_string_lossy());
    let mut coordinator = crate::fixtures::basic(&root).unwrap();
    crate::runner_use_tests::ended_jobs(&mut coordinator, 3, (60, 120));
    coordinator.handle(&Request::new("queue-hold"), 5).unwrap();
    coordinator.store.save(&coordinator.state).unwrap();
    let config = coordinator.state.ledger.config().clone();
    let mut http = crate::http::HttpServer::bind("127.0.0.1:0", &root, &host).unwrap();
    let http_snapshots = crate::http::list_snapshots(Some(&http), &host);
    crate::http::publish_list_snapshot(&http_snapshots, &mut coordinator);
    if serve_http {
        // The receiver opens on the first poll; park the loop after it has started.
        http.poll(&mut coordinator).unwrap();
    }
    let expected = http_snapshots.lock().unwrap().snapshot.load_full().unwrap();
    let expected_jobs: Vec<_> = expected
        .client_jobs
        .iter()
        .map(|job| {
            let mut value = serde_json::to_value(job.public()).unwrap();
            value.as_object_mut().unwrap().remove("lease_until");
            value
        })
        .collect();
    assert_eq!(expected_jobs.len(), 4);
    assert!(expected.ledger.queue_hold().is_some());
    drop(coordinator);
    let address = http.address();
    let http = serve_http.then_some(http);
    let snapshots = crate::http::list_snapshots(http.as_ref(), &host);
    let observed = Arc::clone(&snapshots);
    let client_root = root.clone();
    let shutdown = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&shutdown);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        crate::service::serve_inner_with_poll(
            &root,
            config,
            wrq_runner::RunnerConfig {
                host,
                ..Default::default()
            },
            120_000,
            ArchiveLimits::default(),
            Duration::from_secs(180),
            &stop,
            None,
            http,
            100,
            None,
            Some(snapshots),
            Some(crate::service::LoopPause {
                fixture: None,
                after_end: None,
                entered: entered_tx,
                release: release_rx,
            }),
        )
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let start = Instant::now();
    loop {
        if observed.lock().unwrap().snapshot.load_full().is_some() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "snapshot was not published"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    let actual = observed.lock().unwrap().snapshot.load_full().unwrap();
    let actual_jobs: Vec<_> = actual
        .client_jobs
        .iter()
        .map(|job| {
            let mut value = serde_json::to_value(job.public()).unwrap();
            value.as_object_mut().unwrap().remove("lease_until");
            value
        })
        .collect();
    let leased = actual
        .client_jobs
        .iter()
        .find(|job| job.id == "job-1")
        .unwrap();
    assert!(leased.public().lease_until >= crate::service::now() + 119_000);
    assert_eq!(actual_jobs, expected_jobs);
    assert_eq!(actual.ledger.queue_hold(), expected.ledger.queue_hold());
    let mut output = Vec::new();
    let request = format!(
        "{}\n",
        serde_json::to_string(&Request::new("queue-status")).unwrap()
    );
    crate::proxy(
        &client_root,
        "queue-status",
        Cursor::new(request),
        &mut output,
    )
    .unwrap();
    let response: crate::Response = serde_json::from_slice(&output).unwrap();
    assert!(response.error.is_none());
    assert_eq!(response.queue_hold, expected.ledger.queue_hold().cloned());
    let response = std::thread::scope(|scope| {
        let socket = scope.spawn(|| blocked_socket_ls(&client_root));
        if serve_http {
            let http = ureq::AgentBuilder::new()
                .timeout(Duration::from_secs(2))
                .build();
            let response = http
                .get(&format!("http://{address}/api/v1/status"))
                .call()
                .unwrap();
            let reply: serde_json::Value = serde_json::from_reader(response.into_reader()).unwrap();
            assert_eq!(reply["version"], crate::running_version());
        }
        socket.join().unwrap()
    });
    assert!(response.error.is_none());
    assert_eq!(response.jobs.len(), 4);
    assert_eq!(response.queue_hold, expected.ledger.queue_hold().cloned());
    release_tx.send(()).unwrap();
    shutdown.store(true, Ordering::Relaxed);
    thread.join().unwrap().unwrap();
}

fn blocked_socket_ls(root: &std::path::Path) -> crate::Response {
    use std::io::{BufRead, BufReader, Write};
    let mut socket =
        std::os::unix::net::UnixStream::connect(root.join("coordinator.sock")).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    writeln!(
        socket,
        "ls\n{}",
        serde_json::to_string(&Request::new("ls")).unwrap()
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

#[test]
fn tools_cap_reaches_override_from_admission() {
    use std::path::Path;
    use wrq_core::{
        Compose, HostConfig, JobFile, JobId, JobKind, JobRequest, Ledger, OverrideRequest,
    };
    let config = HostConfig::parse("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[tools]\nmax_size='10GiB'\n").unwrap();
    let mut ledger = Ledger::new(config);
    ledger
        .submit(JobRequest {
            id: JobId::new("j"),
            kind: JobKind::Container,
            priority: None,
            cpus: Some(1),
            memory_mib: Some(1024),
            size: None,
        })
        .unwrap();
    let admission = ledger.admit_all().pop().unwrap();
    let jobs = JobFile::parse("[jobs.j]\nkind='container'\ncpus=1\nmemory='1GiB'\ntimeout='1m'\ncompose='c.yml'\nservice='job'\ntools=true\n").unwrap();
    let job = crate::service::admitted_container_job(jobs.job("j").unwrap(), &admission);
    let compose = Compose::load(Path::new("/tree"), Path::new("c.yml"), &|_| {
        Ok("services:\n  job:\n    image: alpine\n".into())
    })
    .unwrap();
    let yaml = wrq_core::compose_override(&OverrideRequest {
        job: &job,
        compose: &compose,
        job_id: "j",
        project_name: "p",
        host: "h",
        cpu_ids: &admission.cpus,
        tests_pool: admission.tests_pool.as_ref(),
        args: &[],
    })
    .unwrap()
    .to_yaml()
    .unwrap();
    assert!(
        yaml.contains("WRQ_TOOLS_MAX_BYTES: '10737418240'"),
        "{yaml}"
    );
}

#[test]
fn slow_verb_diagnostic_names_verb_job_and_milliseconds() {
    let message =
        crate::service::slow_verb("wait", Some("job-1"), Duration::from_millis(2123)).unwrap();
    assert!(message.contains("wait"));
    assert!(message.contains("job-1"));
    assert!(message.contains("2123"));
    assert!(crate::service::slow_verb("wait", None, Duration::from_secs(2)).is_none());
    let mut log = Vec::new();
    let result = crate::service::timed_verb("wait", Some("job-1"), &mut log, || {
        wrq_runner::clock::sleep_blocking(Duration::from_millis(2100));
        42
    });
    assert_eq!(result, 42);
    let logged = String::from_utf8(log).unwrap();
    let millis = logged
        .split("elapsed_ms=")
        .nth(1)
        .unwrap()
        .trim()
        .parse::<u64>()
        .unwrap();
    assert!(logged.contains("verb=wait job=job-1"), "{logged}");
    assert!(millis >= 2100, "{logged}");
}

#[test]
fn slow_pass_names_each_http_and_socket_request() {
    let stages = [
        ("reload_and_http", Duration::from_millis(100)),
        ("request", Duration::from_millis(200)),
        ("observe", Duration::from_secs(6)),
    ];
    let requests = "requests=[http path=/api/v1/jobs/old client=127.0.0.1:5000 elapsed_ms=100; socket verb=ls elapsed_ms=200]";
    let line =
        crate::service::slow_pass(Duration::from_millis(6300), &stages, Some(requests)).unwrap();
    assert!(line.contains(requests), "{line}");
    let without = crate::service::slow_pass(Duration::from_millis(6300), &stages, None).unwrap();
    assert_eq!(without, "wrq: slow observe loop elapsed_ms=6300 waited_on=reload_and_http=100ms,request=200ms,observe=6000ms");
    let mut timing = crate::service::PassTiming::new();
    timing.add_requests(vec![
        "http path=\"/api/v1/jobs/old\" client=127.0.0.1:5000 elapsed_ms=100".into(),
    ]);
    timing.mark_request(Some("verb=ls".into()));
    let actual = timing.line(Duration::from_secs(6)).unwrap();
    assert!(
        actual.contains("http path=\"/api/v1/jobs/old\" client=127.0.0.1:5000 elapsed_ms=100"),
        "{actual}"
    );
    assert!(actual.contains("socket verb=ls elapsed_ms="), "{actual}");
}

#[test]
fn slow_observe_pass_records_its_stages() {
    let stages = [
        ("observe", Duration::from_millis(5312)),
        ("request", Duration::from_millis(9)),
    ];
    let line =
        crate::service::slow_pass(Duration::from_millis(6000), &stages, Some("verb=ls")).unwrap();
    assert!(line.contains("verb=ls"), "{line}");
    assert!(line.contains("elapsed_ms=6000"), "{line}");
    assert!(line.contains("observe=5312ms"), "{line}");
    assert!(line.contains("request=9ms"), "{line}");
    let slow = [("request", Duration::from_millis(2001))];
    let line = crate::service::slow_pass(Duration::from_millis(6000), &slow, Some("verb=ls job=j"))
        .unwrap();
    assert!(line.contains("verb=ls job=j"), "{line}");
    let boundary = [("request", Duration::from_secs(2))];
    assert!(
        crate::service::slow_pass(Duration::from_secs(6), &boundary, Some("verb=ls"))
            .unwrap()
            .contains("verb=ls")
    );
    assert!(crate::service::slow_pass(Duration::from_secs(5), &stages, None).is_none());
    let mut timing = crate::service::PassTiming::with_started(
        Instant::now().checked_sub(Duration::from_secs(6)).unwrap(),
    );
    timing.mark("observe");
    drop(timing);
}

#[test]
fn socket_response_returns_verb_and_optional_job_for_diagnostics() {
    use std::os::unix::net::UnixStream;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::progress_tests::coordinator(&dir);
    for id in [None, Some("job-1")] {
        let (_client, server) = UnixStream::pair().unwrap();
        let mut request = Request::new("status");
        request.id = id.map(str::to_owned);
        let detail = crate::service::respond_parsed(
            &mut coordinator,
            &|_, _| anyhow::bail!("unexpected log request"),
            server,
            &request,
            &|_| {},
        );
        assert_eq!(
            detail,
            if id.is_some() {
                "verb=status job=job-1"
            } else {
                "verb=status"
            }
        );
    }
}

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
    crate::service::tick(&mut coordinator, &runner, &mut tasks, &mut 0, false, 1000).unwrap();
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
    use crate::{Coordinator, SqliteStore, Store};
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::coordinator_tests::submission();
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

#[test]
fn private_replay_stays_passive_until_ledger_promotion_and_closes_on_shutdown() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    let _docker = wrq_runner::MockEngine::install();
    for enabled in [false, true] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let working = root.join("working.sqlite");
        let legacy = TcpListener::bind("127.0.0.1:0").unwrap();
        let replay = enabled.then(|| TcpListener::bind("127.0.0.1:0").unwrap());
        let mut clients: Vec<_> = std::iter::once(&legacy).chain(replay.as_ref()).map(|listener| {
            let mut socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            socket.set_read_timeout(Some(Duration::from_millis(80))).unwrap();
            write!(socket, "GET /api/v1/client/replay?id=missing&seq=0&offset=0 HTTP/1.1\r\nHost: fixture\r\n\r\n").unwrap();
            socket
        }).collect();
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::clone(&stop);
        let config = crate::store_tests::state().ledger.config().clone();
        let (finished, result) = std::sync::mpsc::channel();
        let task = std::thread::spawn({
            let root = root.clone();
            let working = working.clone();
            move || {
                let result = crate::service::serve_inner_with_poll(
                    &root,
                    config,
                    wrq_runner::RunnerConfig::default(),
                    120_000,
                    ArchiveLimits::default(),
                    Duration::from_secs(180),
                    &shutdown,
                    None,
                    crate::service::HttpStartup::Passive(legacy, replay, working),
                    20,
                    None,
                    None,
                    None,
                );
                finished.send(result.map(|_| ())).unwrap();
            }
        });
        let guard = Instant::now() + Duration::from_secs(2);
        while crate::Startup::read(&root)
            .is_none_or(|report| report.step != "ledger ready for publication")
        {
            assert!(
                Instant::now() < guard,
                "service did not reach the publication fence"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(2));
        }
        for socket in &mut clients {
            assert!(matches!(
                socket.read(&mut [0; 1]).unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ));
        }
        fs::rename(&working, root.join("state.sqlite")).unwrap();
        fs::write(working.with_file_name("published"), "").unwrap();
        for socket in &mut clients {
            use std::io::BufRead;
            socket
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut head = String::new();
            std::io::BufReader::new(socket)
                .read_line(&mut head)
                .unwrap();
            assert!(head.starts_with("HTTP/1.1 404 "), "{head}");
        }
        stop.store(true, Ordering::Relaxed);
        result
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        task.join().unwrap();
        if let Some(private) = clients.get_mut(1) {
            let mut remaining = Vec::new();
            private.read_to_end(&mut remaining).unwrap();
        }
    }
}

#[test]
fn working_ledger_failed_publication_preserves_original_artifacts() {
    use crate::{Coordinator, SqliteStore, Store};
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (runner, _created) = ended_job(&root, false);
    let ledger = root.join("state.sqlite");
    let config = crate::store_tests::state().ledger.config().clone();
    let mut original = Coordinator::open(
        SqliteStore::open(&ledger).unwrap(),
        root.clone(),
        config.clone(),
        120_000,
    )
    .unwrap();
    let job = original.state.jobs.get_mut("job-1").unwrap();
    let tree = job.tree.clone();
    let archive = tree.with_extension("tar.gz");
    fs::write(&archive, "input").unwrap();
    let checkpoint = root.join("attempts/checkpoints/job-1-prior");
    fs::create_dir_all(&checkpoint).unwrap();
    fs::write(checkpoint.join("proof"), "checkpoint").unwrap();
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: "job-1-prior".into(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    original.store.save(&original.state).unwrap();
    drop(original);
    let working = root.join("working.sqlite");
    fs::copy(&ledger, &working).unwrap();
    // Fail the readiness report after private reconciliation, without publishing the copy.
    fs::create_dir(root.join("startup.json")).unwrap();
    let result = crate::service::serve_inner_with_poll(
        &root,
        config,
        runner,
        120_000,
        ArchiveLimits::default(),
        Duration::from_secs(180),
        &Arc::default(),
        None,
        crate::service::HttpStartup::Passive(
            std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
            None,
            working.clone(),
        ),
        20,
        None,
        None,
        None,
    );
    assert!(result
        .err()
        .unwrap()
        .to_string()
        .contains("publication readiness"));
    let published = SqliteStore::open(&ledger).unwrap().load().unwrap().unwrap();
    let private = SqliteStore::open(&working)
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(private.jobs["job-1"].phase, wrq_runner::Phase::Ended);
    let job = &published.jobs["job-1"];
    assert_eq!(job.phase, wrq_runner::Phase::Running);
    assert_eq!(job.checkpoint.as_ref().unwrap().attempt, "job-1-prior");
    assert!(tree.is_dir());
    assert_eq!(fs::read_to_string(archive).unwrap(), "input");
    assert_eq!(
        fs::read_to_string(checkpoint.join("proof")).unwrap(),
        "checkpoint"
    );
}

fn query_service(
    root: &std::path::Path,
    config: wrq_runner::RunnerConfig,
    request: &Request,
) -> crate::Response {
    let thread_root = root.to_owned();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread = std::thread::spawn(move || {
        crate::service::serve_inner(
            &thread_root,
            crate::store_tests::state().ledger.config().clone(),
            config,
            120_000,
            ArchiveLimits::default(),
            Duration::from_secs(180),
            &thread_stop,
            None,
            None,
        )
    });
    wait_recovered(root);
    let mut output = Vec::new();
    crate::proxy(
        root,
        &request.verb,
        Cursor::new(format!("{}\n", serde_json::to_string(request).unwrap())),
        &mut output,
    )
    .unwrap();
    stop.store(true, Ordering::Relaxed);
    thread.join().unwrap().unwrap();
    serde_json::from_slice(&output).unwrap()
}

#[test]
fn docker_wait_preserves_outcome_after_age_eviction() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (mut config, _created) = ended_job(&root, true);
    config.retention_age = Duration::ZERO;
    let mut request = Request::new("wait");
    request.id = Some("job-1".into());
    let response = query_service(&root, config.clone(), &request);
    assert_eq!(response.error, None);
    assert_eq!(
        response.jobs[0].outcome,
        Some(wrq_runner::Outcome::Failed(23))
    );
    assert!(response.logs.iter().any(
        |line| line.stream == wrq_runner::Stream::Marker && line.text.contains("logs expired")
    ));
    assert!(!root.join("attempts/job-1").exists());
    let response = query_service(&root, config.clone(), &request);
    assert_eq!(
        response.jobs[0].outcome,
        Some(wrq_runner::Outcome::Failed(23))
    );
    let facts: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("attempts/expired/job-1")).unwrap()).unwrap();
    assert_eq!(facts["log"], serde_json::json!([]));
    let runner = wrq_runner::Runner::new(root.join("attempts"), config).unwrap();
    let declaration = crate::coordinator_tests::submission().job_file;
    let file = wrq_core::JobFile::parse(&declaration).unwrap();
    let error = runner
        .start(wrq_runner::RunRequest {
            id: "job-1",
            tree: &root,
            job: file.job("gate").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap_err();
    assert!(error.to_string().contains("expired attempt"));
}

#[test]
fn docker_unexpected_log_file_loss_remains_a_host_fault() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (config, _created) = ended_job(&root, true);
    let db = wrq_runner::SqliteAttemptDb::open(&root.join("attempts")).unwrap();
    wrq_runner::AttemptStore::delete_attempt(&db, "job-1").unwrap();
    wrq_runner::AttemptLogStore::delete_logs(&db, "job-1").unwrap();
    let mut request = Request::new("wait");
    request.id = Some("job-1".into());
    let response = query_service(&root, config, &request);
    assert_eq!(response.code, 70);
    response.error.unwrap();
}

#[test]
fn docker_resumed_wait_warns_once_for_each_new_retention_gap() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (config, _created) = ended_job(&root, true);
    let attempts = root.join("attempts");
    let mut state: serde_json::Value = serde_json::to_value(
        wrq_runner::read_attempt_readonly(&attempts, "job-1")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    let line = if state["log"].as_array().is_some_and(|a| !a.is_empty()) {
        state["log"][0].clone()
    } else {
        serde_json::json!({
            "sequence": 1,
            "newline": true,
            "timestamp_ms": 0,
            "service": "job",
            "stream": "Stdout",
            "text": "line"
        })
    };
    let mut retained = Vec::new();
    for sequence in [1, 3] {
        let mut line = line.clone();
        line["sequence"] = sequence.into();
        retained.push(line);
    }
    state["log"] = retained.into();
    state["omitted"] = 1.into();
    state["next_log_sequence"] = 3.into();
    let updated: wrq_runner::Attempt = serde_json::from_value(state).unwrap();
    wrq_runner::save_attempt_to_db(&attempts, &updated).unwrap();
    let mut request = Request::new("wait");
    request.id = Some("job-1".into());
    request.after = 1;
    let response = query_service(&root, config.clone(), &request);
    assert_eq!(
        response
            .logs
            .iter()
            .filter(|line| line.stream == wrq_runner::Stream::Marker)
            .count(),
        1
    );
    assert_eq!(
        response
            .logs
            .iter()
            .filter(|line| line.stream == wrq_runner::Stream::Stdout)
            .map(|line| line.sequence)
            .collect::<Vec<_>>(),
        [3]
    );
    request.after = response.cursor;
    assert_eq!(query_service(&root, config, &request).logs.len(), 0);
}

#[test]
fn low_disk_before_coordinator_observation_does_not_prune_the_attempt() {
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (mut config, _created) = ended_job(&root, false);
    config.disk_floor = u64::MAX;
    let mut request = Request::new("wait");
    request.id = Some("job-1".into());
    let response = query_service(&root, config, &request);
    assert_eq!(response.error, None);
    assert_eq!(
        response.jobs[0].outcome,
        Some(wrq_runner::Outcome::Failed(23))
    );
}

#[test]
fn recovery_clears_cached_lines_after_confirmed_eviction() {
    use crate::Store as _;
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let (mut config, _created) = ended_job(&root, false);
    config.retention_age = Duration::ZERO;
    let runner = Arc::new(wrq_runner::Runner::open(root.join("attempts"), config).unwrap());
    let mut coordinator = crate::Coordinator::open(
        crate::SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        crate::store_tests::state().ledger.config().clone(),
        120_000,
    )
    .unwrap();
    let attempt = runner.recover_attempt("job-1").unwrap();
    let output_records = attempt.replay_line_count().unwrap();
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    // Seed the known output count that a resumed job would carry alongside its retained-log count.
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.attempt_lines = Some(output_records);
    assert!(job.attempt.as_ref().unwrap().log_lines.unwrap() > 0);
    let ended_ms = job.ended_ms;
    coordinator.local_runner = Some(Arc::clone(&runner));
    coordinator.retain_archives().unwrap();
    assert!(crate::http_logs::open(&root, "job-1")
        .unwrap_err()
        .is::<crate::http_logs::Expired>());
    let mut recovery = finished_recovery(Vec::new());
    crate::service::settle_recovery(&mut recovery, &mut coordinator, &runner).unwrap();
    let saved = coordinator.store.load().unwrap().unwrap();
    let job = &saved.jobs["job-1"];
    assert_eq!(job.attempt.as_ref().unwrap().log_lines, None);
    assert_eq!(job.attempt_lines, Some(output_records));
    assert_eq!(job.outcome, Some(wrq_runner::Outcome::Failed(23)));
    assert_eq!(job.ended_ms, ended_ms);
}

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
    use crate::{Coordinator, SqliteStore};
    let _docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        config.clone(),
        120_000,
    )
    .unwrap();
    let mut request = Request::new("submit");
    let mut submission = crate::coordinator_tests::submission();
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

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
    assert!(poll_due(false, decision(&view)));
    assert!(!poll_due(false, decision(&sidecar)));
    assert!(!poll_due(false, decision(&in_flight)));
    assert!(!poll_due(true, decision(&in_flight)));
    assert!(poll_due(true, decision(&sidecar)));
}

#[tokio::test(start_paused = true)]
async fn expired_maintenance_does_not_hold_back_a_model_behind_a_stalled_lent_start() {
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
    let mut last_maintenance = wrq_runner::clock::std_instant();
    let mut due = |coordinator: &mut _| {
        crate::service::maintenance_due(
            &mut None,
            &mut last_maintenance,
            Duration::from_secs(180),
            &mut crate::docker_retry::DockerRetry::default(),
            coordinator,
        )
        .unwrap()
    };
    assert!(!due(&mut coordinator));
    tokio::time::advance(Duration::from_secs(180)).await;
    assert!(due(&mut coordinator));
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut None,
        false,
        Duration::from_secs(1),
    )
    .unwrap();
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
    let (publish, samples) = tokio::sync::watch::channel(Arc::default());
    crate::service::sample_apart_with(
        &runner,
        proc,
        move |_| {
            if started.send(()).is_ok() {
                let _released = blocked.recv_timeout(Duration::from_secs(6));
            }
        },
        Some(publish),
    );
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
    assert!(samples.borrow().1.is_some());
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
    let mut polled = Some(wrq_runner::clock::std_instant());
    let mut tasks = BTreeMap::new();
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        Duration::from_secs(60),
    )
    .unwrap();
    assert!(
        tasks.contains_key("job-1"),
        "exit wake must launch a poll before the ordinary interval"
    );
    let result = tasks.remove("job-1").unwrap().join().unwrap().unwrap();
    assert_eq!(result.outcome, Some(wrq_runner::Outcome::Passed));
}

#[tokio::test(start_paused = true)]
async fn sidecar_exit_wake_waits_for_the_ordinary_round() {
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
    let mut polled = Some(wrq_runner::clock::std_instant());
    let mut tasks = BTreeMap::new();
    tokio::time::advance(Duration::from_millis(59_999)).await;
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        Duration::from_secs(60),
    )
    .unwrap();
    assert!(
        tasks.is_empty(),
        "sidecar exit must not start an early poll"
    );
    tokio::time::advance(Duration::from_millis(1)).await;
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        Duration::from_secs(60),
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
    let mut polled = Some(wrq_runner::clock::std_instant());
    crate::service::tick(
        &mut coordinator,
        &runner,
        &mut tasks,
        &mut polled,
        true,
        Duration::from_secs(60),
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

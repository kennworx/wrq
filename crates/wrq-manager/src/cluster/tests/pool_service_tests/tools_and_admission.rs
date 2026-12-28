#[test]
fn foreign_tools_probe_needs_launch_proof_even_outside_the_lent_pool() {
    foreign_tools_launch_settlement(None);
}

#[test]
fn foreign_tools_pre_launch_refusal_releases_the_reservation() {
    foreign_tools_launch_settlement(Some(false));
}

#[test]
fn foreign_tools_pre_launch_refusal_under_image_reservation_releases() {
    foreign_tools_launch_settlement(Some(true));
}

fn foreign_tools_launch_settlement(refusal: Option<bool>) {
    use crate::runner_transport::{runner_result, RunnerReply};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::pool_config_tests::pool(&["linux/amd64"]),
        120_000,
    )
    .unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-1").unwrap(),
        1000,
    )
    .unwrap();
    let placed = coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.phase = wrq_runner::Phase::Running;
    job.cpu_ids.clone_from(&placed.admission.cpus);
    job.job_file.push_str("\noutputs=['logs', 'logs/child']\nimage='minimal'\ntools=true\n[images.minimal]\ndockerfile='Dockerfile'\n");
    assert!(job.direct_lent_launch_cpus.is_none());
    let request = crate::pool_service::observing(
        &coordinator,
        "runner-poll",
        &coordinator.state.jobs["job-1"],
    )
    .unwrap();
    assert!(request.check_lent_create);
    assert_eq!(request.expected_host.as_deref(), Some("0"));
    let absent = || RunnerReply {
        host: Some("0".into()),
        error: Some("overlapping outputs".into()),
        safe_to_release: true,
        ..Default::default()
    };
    crate::pool_service::settle_task(
        &mut coordinator,
        "job-1",
        runner_result("runner-poll", absent()),
        2000,
    )
    .unwrap();
    assert_ne!(
        coordinator.state.jobs["job-1"].phase,
        wrq_runner::Phase::Ended
    );
    if let Some(fenced) = refusal {
        use crate::runner_service_tests::respond_to;
        use crate::runner_transport::RunnerRequest;
        use base64::Engine;
        let _fake = wrq_runner::MockEngine::install();
        let run_root = root.path().join("runner");
        let runner = wrq_runner::Runner::open(
            run_root.join("attempts"),
            wrq_runner::RunnerConfig {
                host: "0".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let job = &coordinator.state.jobs["job-1"];
        let mut start = RunnerRequest::new("runner-start", &job.id);
        start.archive = Some(
            base64::engine::general_purpose::STANDARD
                .encode(std::fs::read(job.tree.with_extension("tar.gz")).unwrap()),
        );
        start.job = Some(job.clone());
        start.admission = Some(placed.admission);
        if fenced {
            std::env::set_var("WRQ_IMAGE_FENCE_DIR", &run_root);
            let mut reserve = RunnerRequest::new("runner-images-reserve", &job.id);
            reserve.image_reservation = Some("epoch".into());
            reserve.expected_host = Some("0".into());
            assert!(respond_to(&run_root, &runner, &reserve).error.is_none());
            start.bind_image_reservation(reserve.image_reservation);
            start.expected_host = reserve.expected_host;
        }
        let reply = respond_to(&run_root, &runner, &start);
        assert!(
            reply
                .error
                .as_deref()
                .is_some_and(|message| message.contains("overlaps another declared output")),
            "{reply:?}"
        );
        assert!(reply.safe_to_release);
        assert!(!runner.directory("job-1").exists());
        crate::pool_service::settle_task(
            &mut coordinator,
            "job-1",
            runner_result(&start.verb, reply),
            2000,
        )
        .unwrap();
        assert_eq!(
            coordinator.state.jobs["job-1"].phase,
            wrq_runner::Phase::Ended
        );
        assert!(coordinator.state.pool.as_ref().unwrap().hosts["0"]
            .ledger
            .running()
            .is_empty());
        return;
    }
    let mut attempt = ended_attempt();
    attempt.outcome = Some(wrq_runner::Outcome::Error(
        "probe removal unanswered".into(),
    ));
    attempt.cleaned = true;
    for proof in [false, true] {
        crate::pool_service::settle_task(
            &mut coordinator,
            "job-1",
            Ok(RunnerReply {
                host: Some("0".into()),
                attempt: Some(attempt.clone()),
                lent_create_settled: proof,
                ..Default::default()
            }),
            2000,
        )
        .unwrap();
        assert_eq!(
            coordinator.state.jobs["job-1"].phase == wrq_runner::Phase::Ended,
            proof
        );
    }
}

#[test]
fn host_pool_admission_uses_profiles_and_host_settings() {
    use crate::sample_store::SampleStore;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64"]);
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[admit_by_history]\ncpu=true\ncpu_profile=true\ncpu_history_attempts=1\ncpu_min_attempts=1\ncpu_profile_horizon_secs=10\n").unwrap();
    pool.hosts.get_mut("0").unwrap().ledger.reload(config);
    let mut coordinator = crate::Manager::open_pool(
        crate::SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        pool,
        120_000,
    )
    .unwrap();
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-1").unwrap(),
        1000,
    )
    .unwrap();
    coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .admit_next(|_| true)
        .unwrap();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.host = Some("0".into());
    job.phase = wrq_runner::Phase::Running;
    let mut attempt = ended_attempt();
    attempt.phase = wrq_runner::Phase::Running;
    attempt.started_ms = 0;
    job.attempt = Some(crate::AttemptStatus::from(&attempt));
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-2").unwrap(),
        2000,
    )
    .unwrap();
    let key = crate::run_figures::FiguresKey::Container {
        project: "test".into(),
        job: "gate".into(),
    };
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        let figures = crate::run_figures::RunFigures {
            cpu_mean: 1.0,
            cpu_median: 1.0,
            cpu_p90: 1.0,
            cpu_peak: 1.0,
            memory_peak: 0,
            throttled_usec: 0,
            contended_share: None,
            frozen_usec: 0,
            memory_summed: false,
        };
        store
            .save_figures("old", 0, Some(&key), "passed", 1, &figures)
            .unwrap();
        store
            .store_profile("old", 0, &[Some(0.9), Some(0.1)])
            .unwrap();
    }
    let runner = std::sync::Arc::new(Retaining(std::sync::Mutex::default()));
    let remotes: crate::runner_transport::Runners = [("0".to_owned(), runner as _)].into();
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 0).unwrap();
    assert_eq!(
        coordinator.state.jobs["job-2"].phase,
        wrq_runner::Phase::Queued
    );
    for (_, task) in std::mem::take(&mut tasks) {
        task.join().unwrap().unwrap();
    }
    crate::pool_service::tick(&mut coordinator, &remotes, &mut tasks, 10_000).unwrap();
    assert_eq!(
        coordinator.state.jobs["job-2"].phase,
        wrq_runner::Phase::Running
    );
    assert_eq!(coordinator.state.jobs["job-2"].host.as_deref(), Some("0"));
    for (_, task) in tasks {
        task.join().unwrap().unwrap();
    }
}

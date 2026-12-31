fn sleeping_archive() -> String {
    use base64::Engine;
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    let compose = b"services:\n  job:\n    image: alpine:3.20\n    command: ['sleep', '300']\n";
    let mut header = tar::Header::new_gnu();
    header.set_size(compose.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, "compose.yml", &compose[..])
        .unwrap();
    base64::engine::general_purpose::STANDARD.encode(tar.into_inner().unwrap().finish().unwrap())
}

#[test]
fn docker_a_pool_runner_samples_its_containers_and_hands_the_last_reading_to_the_coordinator() {
    let docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let coordinator_root = root.join("client");
    fs::create_dir(&coordinator_root).unwrap();
    let runner_root = root.join("runner");
    fs::create_dir(&runner_root).unwrap();
    let (job, _) = submitted(&coordinator_root);
    let config = wrq_runner::RunnerConfig {
        host: format!("samples-{}", root.file_name().unwrap().to_string_lossy()),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_root = runner_root.clone();
    // Maintenance (which also samples) is an hour away: only the sampler thread reads.
    let task = std::thread::spawn(move || {
        crate::runner_service::serve_inner(
            &thread_root,
            config,
            ArchiveLimits::default(),
            &thread_stop,
            Duration::from_secs(3600),
        )
        .unwrap();
    });
    wait_for("the runner service up", || {
        let ready =
            crate::Startup::read(&runner_root).is_some_and(|status| status.step == "service up");
        if ready && runner_root.join("runner.sock").exists() {
            Ok(())
        } else {
            Err("runner not ready".to_owned())
        }
    });
    let call = |request: &RunnerRequest| {
        let mut out = Vec::new();
        crate::proxy(
            &runner_root,
            &request.verb,
            Cursor::new(serde_json::to_vec(request).unwrap()),
            &mut out,
        )
        .unwrap();
        serde_json::from_slice::<crate::runner_transport::RunnerReply>(&out).unwrap()
    };
    let mut start = RunnerRequest::new("runner-start", &job.id);
    start.job = Some(job.clone());
    start.archive = Some(sleeping_archive());
    start.admission = Some(wrq_core::Admission {
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
        id: wrq_core::JobId::new(&job.id),
        cpus: vec![0],
        borrowed: vec![],
        memory_mib: 128,
        tests_pool: None,
    });
    let reply = call(&start);
    assert!(reply.error.is_none(), "{:?}", reply.error);
    let container = format!("{}-job-1", reply.attempt.unwrap().project_name);
    docker.set_memory_use(&container, 4 << 20);
    docker.set_cpu_usec(&container, 2_000_000);
    let poll = RunnerRequest::new("runner-poll", &job.id);
    let mut samples = Vec::new();
    wait_for("a reading of the running container", || {
        let attempt = call(&poll).attempt.unwrap();
        samples.extend(attempt.usage.samples);
        (attempt.usage.memory > 0)
            .then_some(())
            .ok_or_else(|| "no reading yet".to_owned())
    });
    let inspect: serde_json::Value =
        serde_json::from_str(&docker.docker(&["inspect", &container]).text()).unwrap();
    let container_id = inspect[0]["Id"].as_str().unwrap();
    let recovered = call(&RunnerRequest::new("runner-recover", &job.id))
        .attempt
        .unwrap();
    assert!(recovered.usage.running_container_ids.is_none());
    remote_poll_admission(&root, call(&poll).attempt.unwrap(), container_id);
    docker.docker(&["stop", "--time", "0", &container]);
    let last = wait_for("the final sample", || {
        samples.extend(call(&poll).attempt.unwrap().usage.samples);
        samples
            .iter()
            .find(|sample| sample.final_sample)
            .cloned()
            .ok_or_else(|| format!("{} samples, none final", samples.len()))
    });
    assert_eq!(
        (last.usage_usec, last.memory_usage),
        (Some(2_000_000), 4 << 20)
    );
    stop.store(true, Ordering::Relaxed);
    task.join().unwrap();
}

fn remote_poll_admission(
    root: &std::path::Path,
    mut attempt: wrq_runner::Attempt,
    container_id: &str,
) {
    use crate::sample_store::SampleStore;
    let path = root.join("load");
    fs::create_dir(&path).unwrap();
    let mut coordinator = crate::fixtures::basic(&path).unwrap();
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n[admit_by_load]\nenabled=true\n[admit_by_history]\ncpu_min_attempts=1\n").unwrap();
    coordinator.state.ledger.reload(config);
    coordinator
        .state
        .ledger
        .observe_cpu_loads([(0, [0.0; 2]), (1, [0.0; 2])].into(), attempt.started_ms);
    coordinator.state.ledger.admit_next().unwrap();
    let now = attempt.started_ms + 400_000;
    attempt.usage.samples = vec![wrq_runner::WireSample {
        container_id: container_id.into(),
        job_id: "job-1".into(),
        ts_ms: now,
        interval_ms: Some(10_000),
        cpu_usage: 100,
        ..Default::default()
    }];
    attempt.usage.cpu_millis = 100;
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    let key = coordinator.state.jobs["job-1"].figures_key().unwrap();
    {
        let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
        let figures = crate::run_figures::RunFigures {
            cpu_mean: 0.1,
            cpu_median: 0.1,
            cpu_p90: 0.5,
            cpu_peak: 0.5,
            memory_peak: 0,
            throttled_usec: 0,
            frozen_usec: 0,
            contended_share: Some(0.0),
            memory_summed: false,
        };
        store
            .save_figures("history", 0, Some(&key), "passed", 1, &figures)
            .unwrap();
        store.store_profile("history", 0, &[Some(0.1); 70]).unwrap();
    }
    crate::fixtures::submit(
        &mut coordinator,
        crate::fixtures::container_submission("job-2").unwrap(),
        now,
    )
    .unwrap();
    coordinator
        .state
        .ledger
        .observe_cpu_loads([(0, [10.0; 2]), (1, [10.0; 2])].into(), now);
    crate::admission_cpu::refresh_load_demand(
        &mut coordinator,
        wrq_core::UnixMillis::from_millis(now),
    );
    assert!(
        coordinator.state.ledger.admit_next().is_some(),
        "there is room for the declaration after the ramp"
    );
}

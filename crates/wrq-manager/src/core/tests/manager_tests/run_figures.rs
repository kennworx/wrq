#[test]
fn observed_samples_keep_the_attempt_host() {
    use crate::sample_store::{ContainerId, SampleStore};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
    attempt.host = "host1".into();
    attempt.usage.samples.push(wrq_runner::WireSample {
        container_id: "container".into(),
        ts_ms: 100,
        pool: Some("lent".into()),
        ..Default::default()
    });
    coordinator.observed("job-1", Ok(attempt), false).unwrap();
    let store = coordinator.samples.as_ref().unwrap().lock().unwrap();
    let rows = store
        .read(
            &ContainerId {
                job_id: "job-1".into(),
                container_id: "container".into(),
            },
            0,
            200,
        )
        .unwrap();
    assert_eq!(rows[0].host.as_deref(), Some("host1"));
    assert_eq!(rows[0].pool.as_deref(), Some("lent"));
}

#[test]
fn settled_written_bytes_survive_store_and_restart() {
    for expected in [None, Some(0), Some(123)] {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
        let mut attempt = crate::level_facts_tests::attempt_after("job-1", 0, &[]);
        attempt.phase = Phase::Ended;
        attempt.cleaned = true;
        attempt.outcome = Some(Outcome::Passed);
        attempt.written_bytes = expected;
        coordinator.observed("job-1", Ok(attempt), false).unwrap();
        let job = &coordinator.state.jobs["job-1"];
        let json = serde_json::to_value(job).unwrap();
        assert_eq!(
            json.get("written_bytes")
                .and_then(serde_json::Value::as_u64),
            expected
        );
        coordinator.store.save(&coordinator.state).unwrap();
        drop(coordinator);
        let reopened = Manager::open(
            SqliteStore::open(&dir.path().join("state.sqlite")).unwrap(),
            dir.path().into(),
            crate::store_tests::state().ledger.config().clone(),
            120_000,
        )
        .unwrap();
        let json = serde_json::to_value(&reopened.state.jobs["job-1"]).unwrap();
        assert_eq!(
            json.get("written_bytes")
                .and_then(serde_json::Value::as_u64),
            expected
        );
    }
}

fn figures_from_stopped_sampled_attempt(
    regular_samples: usize,
    cancel: bool,
) -> crate::run_figures::RunFigures {
    use crate::sample_store::SampleStore;
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = dir.path().join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: ['sleep', '300']\n",
    )
    .unwrap();
    let declaration = "[jobs.gate]\nkind='container'\ncpus=1\nmemory='128MiB'\ntimeout='300s'\ncompose='compose.yml'\nservice='job'\n";
    let file = wrq_core::JobFile::parse(declaration).unwrap();
    let runner = wrq_runner::Runner::new(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig {
            stop_grace: std::time::Duration::ZERO,
            ..wrq_runner::RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start(wrq_runner::RunRequest {
            id: "job-1",
            tree: &tree,
            job: file.job("gate").unwrap(),
            cpu_ids: &[],
            args: &[],
            project: "test",
            worktree: "/a",
            owner: None,
            tests_pool: Some(&wrq_core::TestsShare {
                ids: vec![0, 1],
                cpus: 1,
                lent: true,
            }),
        })
        .unwrap();
    assert_eq!(attempt.phase, Phase::Running);
    let container = format!("{}-job-1", attempt.project_name);
    fake.set_memory_use(&container, 2 << 20);
    fake.set_cpu_usec(&container, 1_000_000);
    for _ in 0..regular_samples {
        runner.sample_stats();
    }
    wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(10));
    fake.set_memory_use(&container, 9 << 20);
    fake.set_cpu_usec(&container, 2_000_000);
    runner.sample_stats();
    let mut ended = if cancel {
        assert_eq!(runner.poll("job-1").unwrap().phase, Phase::Running);
        runner.cancel("job-1").unwrap()
    } else {
        attempt.stop_reason = Some(Outcome::Timeout);
        runner.save_attempt(&attempt).unwrap();
        runner.poll("job-1").unwrap()
    };
    assert_eq!(ended.phase, Phase::Ended);
    assert_eq!(
        ended.outcome,
        Some(if cancel {
            Outcome::Cancelled
        } else {
            Outcome::Timeout
        })
    );
    ended.usage.samples = runner.take_samples("job-1");
    assert!(ended.usage.samples.iter().any(|sample| sample.final_sample
        && sample.memory_max == Some(9 << 20)
        && sample.pool.as_deref() == Some("lent")));
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    coordinator.observed("job-1", Ok(ended), false).unwrap();
    let figures = coordinator
        .samples
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .attempt_figures("job-1", 0)
        .unwrap()
        .expect("the stopped attempt has figures");
    figures
}

#[test]
fn pending_quota_removal_does_not_hold_the_grant() {
    use std::{fs, os::unix::net::UnixListener};
    let fake = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(dir.path()).unwrap();
    let id = "job-1";
    coordinator.state.ledger.admit_all();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    coordinator.state.jobs.get_mut(id).unwrap().phase = Phase::Running;
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    let mut ended = crate::pool_service_tests::ended_attempt();
    ended.id = id.into();
    ended.host.clone_from(&runner.config().host);
    ended.cleaned = false;
    let attempt_dir = runner.directory(id);
    fs::create_dir(&attempt_dir).unwrap();
    wrq_runner::save_attempt_to_db(&dir.path().join("attempts"), &ended).unwrap();
    let socket = dir.path().join("engine.sock");
    let helper = UnixListener::bind(&socket).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", &socket);
    let pod = format!(
        "wrqquota{:x}",
        <sha2::Sha256 as sha2::Digest>::digest(format!("{}/{id}", runner.instance()))
    );
    let marker = attempt_dir.join("cpu-quota-slice");
    fs::write(&marker, format!("{pod}\n/user.slice/{pod}.slice")).unwrap();
    let container = fake.docker(&[
        "create",
        "--label",
        &format!("wrq.runner={}", runner.instance()),
        "--label",
        "wrq.job=job-1",
        "--label",
        &format!("wrq.host={}", ended.host),
        "alpine:3.20",
        "true",
    ]);
    assert_eq!(container.code, 0);
    let helper = std::thread::spawn(move || {
        use std::io::{BufRead, BufReader, Write};
        for (status, body) in [
            ("500 Internal Server Error", "busy"),
            ("204 No Content", ""),
        ] {
            let (mut client, _) = helper.accept().unwrap();
            let mut reader = BufReader::new(client.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(
                line.starts_with(&format!("DELETE /v5.0.0/libpod/pods/{pod}?force=true ")),
                "{line}"
            );
            loop {
                let mut hdr = String::new();
                reader.read_line(&mut hdr).unwrap();
                if hdr == "\r\n" || hdr.is_empty() {
                    break;
                }
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            client.write_all(reply.as_bytes()).unwrap();
        }
    });
    // Container cleanup must be enough for the coordinator to settle and release capacity.
    let result = runner.poll(id).unwrap();
    assert!(
        result.cleaned,
        "pod removal must not hold container cleanup pending"
    );
    coordinator.observed(id, Ok(result), false).unwrap();
    assert_eq!(coordinator.state.jobs[id].phase, Phase::Ended);
    assert_eq!(coordinator.state.ledger.running(), []);
    let calls = fake.calls();
    assert!(calls.iter().any(|call| call.starts_with("list_containers")));

    runner.reap_cpu_quotas(); // Busy: pod removal returned 500.
    assert!(marker.is_file());
    assert_eq!(fake.calls(), calls);
    assert!(runner
        .prune_attempt(id, u64::MAX, || true)
        .unwrap()
        .is_none());

    // Recovery picks up the saved marker and an already-cleaned attempt needs no inventory.
    drop(runner);
    let runner = wrq_runner::Runner::open(
        dir.path().join("attempts"),
        wrq_runner::RunnerConfig::default(),
    )
    .unwrap();
    assert!(runner.poll(id).unwrap().cleaned);
    runner.reap_cpu_quotas();
    assert!(!marker.exists());
    assert_eq!(fake.calls(), calls);
    helper.join().unwrap();
    std::env::remove_var("WRQ_CONTAINER_SOCKET");
}

#[test]
fn a_short_stopped_attempt_keeps_its_only_sample_in_figures() {
    let figures = figures_from_stopped_sampled_attempt(0, false);
    assert_eq!(figures.memory_peak, 9 << 20);
}

#[test]
fn a_longer_stopped_attempt_includes_its_last_reading_in_figures() {
    let figures = figures_from_stopped_sampled_attempt(5, false);
    assert_eq!(figures.memory_peak, 9 << 20);
}

#[test]
fn a_cancelled_attempt_keeps_its_last_sample_in_figures() {
    let figures = figures_from_stopped_sampled_attempt(0, true);
    assert_eq!(figures.memory_peak, 9 << 20);
}

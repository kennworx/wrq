// r[verify ci.forge-conclusion]
#[test]
fn forgejo_task_conclusion_selects_the_id_and_bounds_unreadable_results() {
    use wrq_runner::Outcome;
    let dir = root();
    let fake = FakeForgejo::start(&[]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg")
        .only_forgejo()
        .unwrap()
        .clone();
    let settle = |config| {
        crate::forgejo_conclusion::settle(
            crate::pool_service_tests::ended_attempt(),
            Ok((7, "owner/repo".into())),
            config,
            Duration::ZERO,
        )
        .outcome
    };
    for (body, expected, reads) in [
        (
            r#"{"workflow_runs":[{"id":9,"status":"failure"},{"id":7,"status":"success"}]}"#,
            Some(Outcome::Passed),
            1,
        ),
        (
            r#"{"workflow_runs":[{"id":7,"status":"cancelled"}]}"#,
            Some(Outcome::Cancelled),
            1,
        ),
        (
            r#"{"workflow_runs":[{"id":7,"status":"running"}]}"#,
            None,
            3,
        ),
        (
            r#"{"workflow_runs":[{"id":9,"status":"success"}]}"#,
            None,
            3,
        ),
        (r#"{"wrong_shape":[]}"#, None, 3),
    ] {
        *fake.task_body.lock().unwrap() = body.into();
        let before = fake.task_requests.load(Ordering::SeqCst);
        let outcome = settle(Some(&config));
        assert_eq!(fake.task_requests.load(Ordering::SeqCst) - before, reads);
        if let Some(expected) = expected {
            assert_eq!(outcome, Some(expected));
        } else {
            assert!(
                matches!(outcome, Some(Outcome::Error(reason)) if reason.starts_with("forgejo task 7:"))
            );
        }
    }
    let first_page: Vec<_> = (100..150)
        .map(|id| serde_json::json!({"id":id,"status":"success"}))
        .collect();
    *fake.task_body.lock().unwrap() = serde_json::json!({"workflow_runs":first_page}).to_string();
    assert!(
        matches!(settle(Some(&config)), Some(Outcome::Error(reason)) if reason.contains("task not found"))
    );
    assert!(
        matches!(settle(None), Some(Outcome::Error(reason)) if reason.contains("configuration is unavailable"))
    );
}

#[test]
fn forgejo_missing_conclusion_keeps_runner_interruption_reason() {
    use wrq_runner::Outcome;
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.outcome = Some(Outcome::Error("interrupted by a runner stop".into()));
    let settled = crate::forgejo_conclusion::settle(
        attempt,
        Ok((7, "owner/repo".into())),
        None,
        Duration::ZERO,
    );
    assert!(matches!(settled.outcome, Some(Outcome::Error(reason))
        if reason.contains("interrupted by a runner stop")
            && reason.contains("Forgejo configuration is unavailable")));
}

// r[verify ci.restart-adoption]
// r[verify ci.reservation-release]
#[test]
fn forgejo_switch_adopts_the_started_one_job_despite_a_stale_waiting_list() {
    one_job_across_switch(
        "echo 'task 7 repo is owner/repo' >&2; until test -f release; do sleep 0.02; done",
        &wrq_runner::Outcome::Passed,
    );
}

// r[verify ci.no-task]
#[test]
fn forgejo_info_only_no_task_ends_locally_without_contacting_the_run() {
    one_job_across_switch(
        r#"printf '%s\n' 'level=info msg="single task poller launched"' \
            'level=info msg="single task poller is shutting down"' 'Error: no task received' >&2
exit 2"#,
        &wrq_runner::Outcome::Cancelled,
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "exercise admission through settlement across one service switch"
)]
fn one_job_across_switch(command: &str, expected: &wrq_runner::Outcome) {
    use crate::service::{advance_startup, tick, PassTiming, Recovery};
    use std::collections::BTreeMap;
    use wrq_runner::{Runner, RunnerConfig};
    let docker = wrq_runner::MockEngine::install();
    let dir = root();
    let image = dir.path().join("image");
    let bin = image.join("usr/local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    private_file(
        &bin.join("forgejo-runner"),
        0o700,
        &format!("#!/bin/sh\n{command}\n"),
    );
    docker.image("runner:1", &image);
    let forge = FakeForgejo::start(&["switch"]);
    *forge.task_body.lock().unwrap() = r#"{"workflow_runs":[{"id":7,"status":"success"}]}"#.into();
    let mut config = host(
        &forge.url,
        &token_file(dir.path()),
        dir.path().to_str().unwrap(),
    );
    let registration = dir.path().join("registration");
    private_file(&registration, 0o600, &runner_json());
    let settings = config.forgejo_mut("forgejo").unwrap();
    settings.registration_file = registration.to_str().unwrap().into();
    let upstream = dir.path().join("engine.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&upstream).unwrap();
    settings.docker_socket = upstream.to_str().unwrap().into();
    let poll = |coordinator: &mut Manager<SqliteStore>| {
        let (jobs, complete) = poll_all(config.only_forgejo().unwrap()).unwrap();
        assert!(complete);
        assert!(coordinator
            .place_ci_jobs(&jobs, crate::service::now(), FORGET_AFTER_MS)
            .unwrap()
            .is_none());
    };
    let runner =
        || Arc::new(Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap());
    let id = ci_job_id("switch");
    let live = *expected == wrq_runner::Outcome::Passed;
    let mut container = None;
    {
        let runner = runner();
        let mut old = open(dir.path(), config.clone());
        poll(&mut old);
        let mut tasks = BTreeMap::new();
        tick(&mut old, &runner, &mut tasks, &mut None, true, Duration::ZERO).unwrap();
        // Switch after the admitted one-job starts, before its start reply reaches the ledger.
        assert_eq!(
            crate::service::join(tasks.remove(&id).unwrap())
                .unwrap()
                .phase,
            Phase::Running
        );
        if live {
            let until = Instant::now() + Duration::from_secs(2);
            loop {
                let attempt = runner.poll(&id).unwrap();
                assert_eq!(attempt.phase, Phase::Running);
                if attempt.forgejo_task() == Some((7, "owner/repo")) {
                    break;
                }
                assert!(Instant::now() < until);
                wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
            }
            container = runner.resources(&id).unwrap().into_iter().next();
            assert!(container.is_some());
            runner.note_runner_stop(&id).unwrap();
        } else {
            runner.note_runner_stop(&id).unwrap();
        }
    }
    let runner = runner();
    let mut new = open(dir.path(), config.clone());
    poll(&mut new); // Forgejo still (incorrectly) lists the same handle as waiting.
    assert_eq!(new.state.jobs.len(), 1);
    assert_eq!(new.state.jobs[&id].phase, Phase::Running);
    new.recovering = Some(1);
    let mut recovery = Recovery {
        checked: Arc::default(),
        docker_calls: Arc::default(),
        reported_calls: 0,
        results: None,
        task: None,
        docker_error: None,
        stop: Arc::default(),
    };
    let mut retry = crate::docker_retry::DockerRetry::default();
    let limit = Instant::now() + Duration::from_secs(4);
    while new.recovering.is_some() {
        advance_startup(
            &mut recovery,
            &mut retry,
            &mut new,
            &runner,
            &mut PassTiming::new(),
        )
        .unwrap();
        assert!(Instant::now() < limit);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    let mut tasks = BTreeMap::new();
    if let Some(container) = container {
        assert_eq!(new.state.jobs[&id].phase, Phase::Running);
        let adopted = runner.poll(&id).unwrap();
        assert_eq!(adopted.phase, Phase::Running);
        assert_eq!(adopted.forgejo_task(), Some((7, "owner/repo")));
        assert_eq!(runner.resources(&id).unwrap(), [container.as_str()]);
        tick(&mut new, &runner, &mut tasks, &mut None, true, Duration::ZERO).unwrap();
        assert_eq!(
            docker
                .docker(&["exec", &container, "touch", "/data/release"])
                .code,
            0
        );
    }
    while new.state.jobs[&id].phase != Phase::Ended {
        tick(&mut new, &runner, &mut tasks, &mut None, true, Duration::ZERO).unwrap();
        assert!(Instant::now() < limit);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
    }
    assert_eq!(new.state.jobs[&id].outcome.as_ref(), Some(expected));
    assert_eq!(
        forge.task_requests.load(Ordering::SeqCst),
        usize::from(live)
    );
    assert_eq!(forge.writes.load(Ordering::SeqCst), 0);
    assert_eq!(new.state.ledger.running(), []);
    assert_eq!(
        docker
            .calls()
            .iter()
            .filter(|call| {
                call.starts_with("compose ") && call.split_whitespace().any(|arg| arg == "start")
            })
            .count(),
        1
    );
    if *expected == wrq_runner::Outcome::Cancelled {
        let attempt = runner.attempt(&id).unwrap();
        assert!(attempt.forgejo_no_task_reported());
        assert!(!attempt.forgejo_claim_refused());
        assert!(runner.logs(&id).unwrap().iter().any(|line| line
            .text
            .contains("ending this wrq job only; Forgejo task may remain claimed")));
    }
    assert_eq!(docker.docker(&["volume", "rm", "wrq-tools"]).code, 0);
    assert_eq!(docker.docker(&["image", "rm", "runner:1"]).code, 0);
}

// r[verify ci.reservation-release]
// r[verify ci.no-task]
#[test]
fn forgejo_claim_refusal_bypasses_conclusion_and_releases_reservation() {
    let dir = root();
    let fake = FakeForgejo::start(&["refused"]);
    let config = host(&fake.url, &token_file(dir.path()), "/cfg");
    let mut coordinator = open(dir.path(), config);
    coordinator
        .place_ci_jobs(&waiting(&["refused"]), 1, FORGET_AFTER_MS)
        .unwrap();
    let id = ci_job_id("refused");
    coordinator.state.ledger.admit_next().unwrap();
    coordinator.state.jobs.get_mut(&id).unwrap().phase = Phase::Running;
    let mut value = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
    value["forgejo_cleanup"] = serde_json::json!({"claim_refused": true,
        "prepared": true, "reported": false, "containers": [], "volumes": []});
    let mut attempt: wrq_runner::Attempt = serde_json::from_value(value).unwrap();
    coordinator
        .receive_observation(&id, Ok(attempt.clone()), false)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 1);
    attempt.cleaned = true;
    coordinator
        .receive_observation(&id, Ok(attempt), false)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running().len(), 0);
    let begin = Instant::now();
    while coordinator.forgejo_ends.contains_key(&id) {
        coordinator.collect_forgejo_ends().unwrap();
        assert!(begin.elapsed() < Duration::from_secs(1));
        std::thread::yield_now();
    }
    assert_eq!(
        coordinator.state.jobs[&id].outcome,
        Some(wrq_runner::Outcome::Cancelled)
    );
    assert_eq!(fake.task_requests.load(Ordering::SeqCst), 0);
}

// r[verify ci.replay-identity]
#[test]
fn forgejo_cleaned_attempt_with_missing_or_mismatched_identity_ends_error_on_replay() {
    let dir = root();
    let mut coordinator = open(dir.path(), host("http://unused", "/t", "/cfg"));
    let mut jobs = waiting(&["missing-id", "wrong-repo"]);
    jobs.iter_mut().for_each(|(_, job)| job.repo_id = 42);
    coordinator
        .place_ci_jobs(&jobs, 1, FORGET_AFTER_MS)
        .unwrap();
    for (handle, log, reason) in [
        (
            "missing-id",
            serde_json::json!([]),
            "did not log a Forgejo task id",
        ),
        (
            "wrong-repo",
            serde_json::json!([{"sequence":1,"newline":true,"timestamp":"1970-01-01T00:00:00.000Z","service":"job","stream":"Stderr","text":"task 7 repo is other/repo"}]),
            "repository does not match",
        ),
    ] {
        let id = ci_job_id(handle);
        let mut value = serde_json::to_value(crate::pool_service_tests::ended_attempt()).unwrap();
        value["cleaned"] = true.into();
        value["log"] = log;
        let attempt: wrq_runner::Attempt = serde_json::from_value(value).unwrap();
        let source = coordinator
            .state
            .jobs
            .get_mut(&id)
            .unwrap()
            .forgejo
            .as_mut()
            .unwrap();
        source.project = "owner/repo".into();
        source.resolved_repository = true;
        for _ in 0..2 {
            coordinator
                .receive_observation(&id, Ok(attempt.clone()), false)
                .unwrap();
        }
        let begin = Instant::now();
        while coordinator.forgejo_ends.contains_key(&id) {
            coordinator.collect_forgejo_ends().unwrap();
            assert!(begin.elapsed() < Duration::from_secs(1));
            std::thread::yield_now();
        }
        coordinator
            .receive_observation(&id, Ok(attempt), false)
            .unwrap();
        assert!(
            matches!(&coordinator.state.jobs[&id].outcome, Some(wrq_runner::Outcome::Error(error)) if error.contains(reason))
        );
    }
}

pub(crate) fn token_file(dir: &Path) -> String {
    let path = dir.join("token");
    std::fs::write(&path, "secret\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    path.to_string_lossy().into_owned()
}

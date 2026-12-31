use crate::*;

fn model_check_backstop(
    engine: wrq_core::Engine,
    elapsed_ms: u64,
    quint: bool,
    prior_running_ms: u64,
    restart: bool,
) -> (wrq_runner::Attempt, Vec<String>) {
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("while :; do sleep 300; done");
    cap_stop_clock::control(&fake, &runner.directory("acceptance"));
    job.timeout = Duration::from_secs(3 * 3600);
    job.outputs = vec!["state".into()];
    let exec = wrq_runner::ExecRequest {
        quint: quint.then(|| wrq_runner::QuintPrepare {
            model: "model.qnt".into(),
            module: "Model".into(),
            init: "init".into(),
            step: "step".into(),
            invariants: vec![],
            temporal: None,
            constraint: None,
        }),
        prior_levels: Vec::new(),
        prior_running_ms,
        recovery: None,
        engine,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 32,
        cap_secs: 3 * 3600,
        disk_cap_bytes: None,
        identity: "tlc fixture".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    let started = runner
        .start_tla(
            RunRequest {
                id: "acceptance",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
            &exec,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    // Move the saved start relative to the real clock: no three-hour wait is needed.
    edit_state(&runner, |state| {
        state["started_at"] = wrq_core::UnixMillis::from_millis(started.started_ms - elapsed_ms)
            .to_utc_text()
            .unwrap()
            .into()
    });
    let runner = if restart {
        runner.note_runner_stop("acceptance").unwrap();
        Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap()
    } else {
        runner
    };
    let result = if restart {
        runner.attempt("acceptance").unwrap()
    } else {
        runner.poll("acceptance").unwrap()
    };
    let calls = fake.calls();
    if result.phase != Phase::Ended {
        runner.cancel("acceptance").unwrap();
    }
    (result, calls)
}

#[test]
fn a_restarted_runner_keeps_the_attempts_original_start() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("sleep 300");
    job.timeout = Duration::from_hours(3);
    let exec = wrq_runner::ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 3_600_000,
        recovery: None,
        engine: wrq_core::Engine::Tlc,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 32,
        cap_secs: 3 * 3600,
        disk_cap_bytes: None,
        identity: "tlc fixture".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    let started = runner
        .start_tla(
            RunRequest {
                id: "acceptance",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
            &exec,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    let original = started.started_ms - 7_200_000;
    edit_state(&runner, |state| {
        state["started_at"] = wrq_core::UnixMillis::from_millis(original)
            .to_utc_text()
            .unwrap()
            .into()
    });
    runner.note_runner_stop("acceptance").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), runner.config().clone()).unwrap();
    let recovered = runner.attempt("acceptance").unwrap();
    assert_eq!(recovered.started_ms, original);
    let restored: wrq_runner::ExecRequest = serde_json::from_slice(
        &fs::read(runner.directory("acceptance").join("exec.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(restored.prior_running_ms, 3_600_000);
    runner.cancel("acceptance").unwrap();
}

#[test]
fn a_recovered_attempt_past_its_cap_is_stopped_at_recovery() {
    let (result, calls) =
        model_check_backstop(wrq_core::Engine::Tlc, 7_261_000, false, 3_600_000, true);
    assert_eq!(result.phase, Phase::Ended);
    assert!(matches!(result.outcome, Some(Outcome::Error(_))));
    assert_eq!(result.end.unwrap().reason, wrq_runner::EndReason::Cap);
    assert!(
        calls.iter().any(|call| call.starts_with("stop ")),
        "{calls:?}"
    );
}

// r[verify jobs.model-backstop]
#[test]
fn a_model_check_still_running_a_minute_past_cap_plus_grace_is_stopped_by_the_backstop() {
    let (result, calls) = model_check_backstop(wrq_core::Engine::Tlc, 10_861_000, false, 0, false);
    assert_eq!(result.phase, Phase::Ended);
    assert!(matches!(result.outcome, Some(Outcome::Error(_))));
    assert_eq!(result.end.unwrap().reason, wrq_runner::EndReason::Cap);
    assert!(
        calls.iter().any(|call| call.starts_with("stop ")),
        "{calls:?}"
    );
}

// r[verify jobs.model-backstop]
#[test]
fn a_model_check_inside_its_grace_is_not_stopped_by_the_backstop() {
    // Three hours plus tlx's eleven-minute checkpoint grace, but not the extra minute.
    let (result, _) = model_check_backstop(wrq_core::Engine::Tlx, 11_460_000, false, 0, false);
    assert_eq!(result.phase, Phase::Running);
}

#[test]
fn quint_tlx_backstop_stops_within_a_minute_of_cap() {
    let (inside, _) = model_check_backstop(wrq_core::Engine::Tlx, 10_820_000, true, 0, false);
    assert_eq!(inside.phase, Phase::Running);
    let (outside, _) = model_check_backstop(wrq_core::Engine::Tlx, 10_861_000, true, 0, false);
    assert_eq!(outside.phase, Phase::Ended);
    assert_eq!(outside.end.unwrap().reason, wrq_runner::EndReason::Cap);
}

// r[verify jobs.resume-state]
// r[verify jobs.model-backstop]
#[test]
fn recovered_model_backstop_counts_prior_attempt_time() {
    let (inside, _) =
        model_check_backstop(wrq_core::Engine::Tlc, 3_600_000, false, 7_200_000, true);
    assert_eq!(inside.phase, Phase::Running);
    let (overdue, _) =
        model_check_backstop(wrq_core::Engine::Tlc, 3_661_000, false, 7_200_000, true);
    assert_eq!(overdue.phase, Phase::Ended);
    assert_eq!(overdue.end.unwrap().reason, wrq_runner::EndReason::Cap);
}

#[test]
fn a_normal_job_is_unchanged() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("sleep 300");
    job.timeout = Duration::from_secs(300);
    start(&dir, &runner, &job);
    let started = runner.attempt("acceptance").unwrap().started_ms;
    edit_state(&runner, |state| {
        state["started_at"] = wrq_core::UnixMillis::from_millis(started - 301_000)
            .to_utc_text()
            .unwrap()
            .into()
    });
    let result = runner.poll("acceptance").unwrap();
    if result.phase != Phase::Ended {
        runner.cancel("acceptance").unwrap();
    }
    assert_eq!(result.outcome, Some(Outcome::Timeout));
}

#[test]
fn docker_copied_files_keep_the_ordinary_container_timeout() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, _, job) = fixture("test -f /work/input");
    let runner = Runner::new(
        dir.path().join("other"),
        RunnerConfig {
            host: format!(
                "files-{}",
                dir.path().file_name().unwrap().to_string_lossy()
            ),
            timeout_cap: Duration::from_secs(100),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let input = dir.path().join("input");
    fs::write(&input, "input").unwrap();
    let attempt = runner
        .start_with_files(
            RunRequest {
                id: "acceptance",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/source/test",
                owner: None,
                tests_pool: None,
            },
            &[(input, "/work/input".into())],
        )
        .unwrap();
    assert_eq!(attempt.timeout_ms, 100_000);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_clean(&runner);
}

#[test]
fn docker_tla_rejects_checkpoint_links_without_publishing_a_snapshot() {
    let _docker = wrq_runner::MockEngine::install();
    let script = "mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; ln -s checkpoint/MANIFEST state/scratch/link";
    let (dir, runner, mut job) = fixture(script);
    job.outputs = vec!["state".into()];
    let exec = wrq_runner::ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 0,
        recovery: None,
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 32,
        cap_secs: 30,
        disk_cap_bytes: None,
        identity: "tlx fixture".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    runner
        .start_tla(
            RunRequest {
                id: "acceptance",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
            &exec,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    let error = loop {
        match runner.poll("acceptance") {
            Err(error) => break error,
            Ok(attempt) => assert_ne!(
                attempt.phase,
                Phase::Ended,
                "unsupported checkpoint was accepted"
            ),
        }
        assert!(std::time::Instant::now() < deadline);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(30));
    };
    assert!(error
        .to_string()
        .contains("checkpoint contains a non-regular file"));
    let checkpoint = wrq_runner::Checkpoint {
        attempt: "acceptance".into(),
        recovery: wrq_runner::Recovery {
            cpus: 1,
            fingerprint: None,
        },
    };
    assert!(!runner.checkpoint_directory(&checkpoint).unwrap().exists());
    // The failed publication intentionally leaves the attempt for observation to retry. This
    // fixture removes only that attempt's project before its temporary storage disappears.
    let attempt = runner.attempt("acceptance").unwrap();
    docker(&[
        "compose",
        "--project-name",
        &attempt.project_name,
        "--project-directory",
        &attempt.tree.to_string_lossy(),
        "--file",
        &attempt.compose.to_string_lossy(),
        "--file",
        &runner
            .directory("acceptance")
            .join("override.yml")
            .to_string_lossy(),
        "down",
        "--volumes",
    ]);
    // Compose knows nothing of the volume that holds the project's name.
    docker(&["volume", "rm", &attempt.project_name]);
    assert_clean(&runner);
}

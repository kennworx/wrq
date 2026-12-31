#[test]
fn running_jobs_carries_optional_service_and_kind_labels() {
    let entries = crate::docker::parse_running_jobs(
        "a\tj\tmain\ttla\t/task\nb\tj\t\t\tother\nc\tj\tdb\t\tsidecar\n",
    );
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].job, "j");
    assert_eq!(entries[0].name, "task");
    assert_eq!(entries[0].service.as_deref(), Some("main"));
    assert_eq!(entries[0].kind.as_deref(), Some("tla"));
    assert_eq!(entries[1].service, None);
    assert_eq!(entries[1].kind, None);
    assert_eq!(entries[2].service.as_deref(), Some("db"));
    assert_eq!(entries[2].kind, None);
}

// r[verify jobs.model-backstop]
#[test]
fn quint_cap_backstop_stops_a_container_that_ignores_term() {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::{fs, time::Duration};
    let fake = crate::MockEngine::install();
    std::env::set_var("FAKE_DOCKER_IGNORE_STOP", "1");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            stop_grace: Duration::from_secs(1),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap",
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
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    attempt.started_ms = 0; // Legacy attempt without a saved start time.
    runner.save(&attempt).unwrap();
    let exec = crate::ExecRequest {
        quint: Some(crate::QuintPrepare {
            model: "model.qnt".into(),
            module: "model".into(),
            init: "init".into(),
            step: "step".into(),
            invariants: vec![],
            temporal: None,
            constraint: None,
        }),
        prior_levels: vec![],
        prior_running_ms: 600_000,
        recovery: None,
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "model".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 64,
        cap_secs: 300,
        disk_cap_bytes: None,
        identity: "tlx pinned".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    fs::write(
        runner.directory("cap").join("exec.json"),
        serde_json::to_vec(&exec).unwrap(),
    )
    .unwrap();
    fake.set_stop_finished_offset_ms(Some(1));
    let before = fake.calls().len();
    let result = runner.poll("cap").unwrap();
    let calls = fake.calls();
    let calls = &calls[before..];
    assert!(
        calls
            .iter()
            .position(|c| c.starts_with("list_containers"))
            .unwrap()
            < calls
                .iter()
                .position(|c| c.starts_with("stop -t "))
                .unwrap()
    );
    assert_eq!(result.phase, crate::Phase::Ended);
    let end = result.end.unwrap();
    assert_eq!(end.reason, crate::EndReason::Cap);
    assert_eq!(end.exit_code, Some(137));
    assert!(fake
        .calls()
        .iter()
        .any(|call| call.starts_with("stop -t 1 ")));
    std::env::remove_var("FAKE_DOCKER_IGNORE_STOP");
}

#[test]
fn interrupted_model_start_recovers_without_exec_json() {
    use crate::{Outcome, Phase, Runner, RunnerConfig};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().join("attempts");
    let runner = Runner::open(root.clone(), RunnerConfig::default()).unwrap();
    let mut attempt = crate::retention_tests::attempt();
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    attempt.phase = Phase::Queued;
    attempt.host = runner.config().host.clone();
    attempt.boot_id = boot_id().unwrap();
    fs::create_dir_all(runner.directory(&attempt.id)).unwrap();
    runner.save(&attempt).unwrap();
    let runner_label = format!("wrq.runner={}", runner.instance());
    let host_label = format!("wrq.host={}", runner.config().host);
    fake.docker(&[
        "volume",
        "create",
        "--label",
        &runner_label,
        "--label",
        &host_label,
        "--label",
        "wrq.job=j",
        "interrupted-volume",
    ]);
    drop(runner);
    let recovered = Runner::new(root, RunnerConfig::default()).unwrap();
    let attempt = recovered.attempt("j").unwrap();
    assert_eq!(attempt.phase, Phase::Ended);
    assert!(
        matches!(attempt.outcome, Some(Outcome::Error(ref reason)) if reason == "attempt container missing or start interrupted")
    );
    assert!(attempt.cleaned);
    assert!(fake
        .calls()
        .iter()
        .any(|call| call.starts_with("remove_volume interrupted-volume")));
}

#[test]
fn cap_poll_settles_an_already_exited_main_as_an_exit() {
    check_cap_poll_exited(false, false);
}

#[test]
fn legacy_cap_poll_settles_an_already_exited_main_as_an_exit() {
    check_cap_poll_exited(true, false);
}

#[test]
fn cap_poll_after_restart_preserves_an_exit_before_stop_request() {
    check_cap_poll_exited(false, true);
}

fn check_cap_poll_exited(legacy: bool, retry: bool) {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'exit 1']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap-exit",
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
    let main = runner.resources("cap-exit").unwrap().remove(0);
    assert_eq!(fake.docker(&["wait", &main]).code, 0);
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    attempt.started_ms = attempt.started_ms.saturating_sub(600_000);
    if legacy {
        attempt.container_identities = None;
    }
    if retry {
        attempt.stop_reason = Some(crate::Outcome::Paused(crate::Pause::new(
            crate::PauseKind::Cap,
            "cap",
        )));
        attempt.cap_stop_requested_ms =
            Some(crate::clock::now_unix().saturating_add(std::time::Duration::from_secs(1)));
        attempt.phase = crate::Phase::Stopping;
    }
    runner.save(&attempt).unwrap();
    let exec = crate::ExecRequest {
        quint: Some(crate::QuintPrepare {
            model: "model.qnt".into(),
            module: "model".into(),
            init: "init".into(),
            step: "step".into(),
            invariants: vec![],
            temporal: None,
            constraint: None,
        }),
        prior_levels: vec![],
        prior_running_ms: 0,
        recovery: None,
        engine: wrq_core::Engine::Tlx,
        autosymmetry: true,
        spec: "model".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 64,
        cap_secs: 300,
        disk_cap_bytes: None,
        identity: "tlx pinned".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    fs::write(
        runner.directory("cap-exit").join("exec.json"),
        serde_json::to_vec(&exec).unwrap(),
    )
    .unwrap();
    let result = runner.poll("cap-exit").unwrap();
    assert_eq!(result.phase, crate::Phase::Ended);
    assert_eq!(result.end.unwrap().reason, crate::EndReason::Exited);
    assert!(result.stop_reason.is_none());
}

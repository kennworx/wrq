#[test]
fn cap_inspect_stall_at_threshold_stops_first() {
    check_cap_inspection_deadline(true, false, 0);
}

#[test]
fn cap_inspect_normal_settles() {
    check_cap_inspection_deadline(false, false, 0);
}

#[test]
fn cap_inspect_legacy_start_retries() {
    check_cap_inspection_deadline(true, true, 0);
}

// r[verify jobs.timeout]
#[test]
fn cap_stop_full_grace_is_not_timed_out() {
    check_cap_inspection_deadline(false, false, 1);
}

#[test]
fn cap_stop_timeout_retries_with_first_request_time() {
    check_cap_inspection_deadline(false, false, 2);
}

#[test]
fn cap_stop_after_stalled_ordinary_inspect() {
    check_cap_inspection_deadline(false, false, 3);
}

#[test]
fn cap_stop_frozen_model_does_not_unpause() {
    check_cap_inspection_deadline(false, false, 4);
}

#[test]
fn cap_stop_stalled_legacy_listing_retries() {
    let start = std::time::Instant::now();
    check_cap_inspection_deadline(false, false, 5);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "legacy cap stop test exceeded its overall bound"
    );
}

#[test]
fn cap_stop_legacy_frozen_model_does_not_unpause() {
    check_cap_inspection_deadline(false, false, 6);
}

#[expect(
    clippy::too_many_lines,
    reason = "shared fixture covers both cap and legacy inspection retries"
)]
fn check_cap_inspection_deadline(stall: bool, legacy: bool, stop_delay: u8) {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::{
        fs,
        time::{Duration, Instant},
    };
    let fake = crate::MockEngine::install();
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
            docker_call_deadline: Duration::from_millis(100),
            stop_grace: if stop_delay == 1 {
                // Keep the stop longer than the call deadline, with room for scheduling delays.
                Duration::from_secs(1)
            } else if stop_delay == 2 {
                Duration::from_millis(200)
            } else {
                Duration::from_secs(10)
            },
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap-inspect",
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
    if stop_delay == 4 || stop_delay == 6 {
        attempt = runner.set_frozen("cap-inspect", true).unwrap();
    }
    if stop_delay == 5 || stop_delay == 6 {
        attempt.container_identities = None;
    }
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    attempt.started_ms = if legacy {
        0
    } else {
        attempt
            .started_ms
            .saturating_sub(if stop_delay == 3 { 300_000 } else { 340_000 })
    };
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
        runner.directory("cap-inspect").join("exec.json"),
        serde_json::to_vec(&exec).unwrap(),
    )
    .unwrap();
    let shim_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let stopped = shim_dir.path().join("stopped");
    let blocked = shim_dir.path().join("blocked");
    fake.set_stop_finished_offset_ms(Some(1));
    let released = shim_dir.path().join("listing-released");
    let stopped_hook = stopped.clone();
    let blocked_hook = blocked.clone();
    let released_hook = released.clone();
    fake.on_call(move |_engine, op| {
        if matches!(stop_delay, 4 | 6) && op.starts_with("unpause ") && !blocked_hook.exists() {
            let _ = fs::write(&blocked_hook, "");
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "unpause timed out",
            )));
        }
        if stop_delay == 5 && op.starts_with("list_containers") && !released_hook.exists() {
            let _ = fs::write(&blocked_hook, "");
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "list_containers timed out",
            )));
        }
        if op.starts_with("stop ") && !stopped_hook.exists() {
            let _ = fs::write(&stopped_hook, "");
            if stop_delay == 1 {
                crate::clock::sleep_blocking(Duration::from_millis(250));
            } else if stop_delay == 2 {
                return Some(Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "stop timed out",
                )));
            }
        }
        if (stall || stop_delay == 3)
            && (op.starts_with("inspect ")
                || (stop_delay == 3 && op.starts_with("list_containers")))
            && (legacy || stop_delay == 3 || stopped_hook.exists())
            && !blocked_hook.exists()
        {
            let _ = fs::write(&blocked_hook, "");
            if stop_delay == 3 {
                crate::clock::sleep_blocking(Duration::from_millis(250));
            }
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "inspect timed out",
            )));
        }
        None
    });
    if stop_delay == 3 {
        let start = Instant::now();
        let before = runner.poll("cap-inspect").unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "ordinary inspection blocked"
        );
        assert!(before
            .log
            .iter()
            .any(|line| line.text.contains("docker inspect") && line.text.contains("retrying")));
        let mut advanced = runner.attempt("cap-inspect").unwrap();
        advanced.started_ms = advanced.started_ms.saturating_sub(40_000);
        runner.save(&advanced).unwrap();
    }
    if matches!(stop_delay, 4 | 6) {
        let result = poll_cap_until(&runner, Duration::from_secs(2), |_| blocked.exists());
        assert_eq!(result.phase, crate::Phase::Ended);
        assert!(result.cleaned);
        assert!(
            !blocked.exists(),
            "cap stop attempted to unpause a frozen model"
        );
        return;
    }
    if stop_delay == 5 {
        // Keep the legacy listing stalled until a poll has recorded the retry.
        let pending = poll_cap_until(&runner, Duration::from_secs(1), |_| blocked.exists());
        assert!(blocked.exists());
        assert_eq!(pending.phase, crate::Phase::Stopping);
        assert!(!stopped.exists(), "stop needs the legacy listing first");
        assert!(pending.log.iter().any(|line| {
            line.text.contains("docker inspect") && line.text.contains("retrying next poll")
        }));
        fs::write(released, "").unwrap();
        let ended = poll_cap_until(&runner, Duration::from_secs(2), |_| false);
        assert!(
            stopped.exists(),
            "the cap must stop the attempt after retrying"
        );
        assert_eq!(ended.phase, crate::Phase::Ended);
        assert!(ended.cleaned);
        fake.clear_hook();
        return;
    }
    let result = {
        let start = Instant::now();
        let result = runner.poll("cap-inspect").unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
        result
    };
    if !legacy {
        assert!(stopped.exists(), "stop must precede inspect");
    }
    if stop_delay == 2 {
        assert_ne!(result.phase, crate::Phase::Ended);
        assert!(result
            .log
            .iter()
            .any(|line| line.text.contains("docker stop") && line.text.contains("retrying")));
        let first = result.cap_stop_requested_ms.unwrap();
        let retried = runner.poll("cap-inspect").unwrap();
        assert_eq!(retried.phase, crate::Phase::Ended);
        assert_eq!(retried.cap_stop_requested_ms, Some(first));
    } else if stall {
        assert!(blocked.exists());
        assert_ne!(result.phase, crate::Phase::Ended);
        assert!(result
            .log
            .iter()
            .any(|line| line.text.contains("docker inspect") && line.text.contains("retrying")));
        let retried = runner.poll("cap-inspect").unwrap();
        if legacy {
            assert_eq!(retried.phase, crate::Phase::Running);
            runner.cancel("cap-inspect").unwrap();
        } else {
            assert_eq!(retried.phase, crate::Phase::Ended);
        }
    } else {
        assert_eq!(result.phase, crate::Phase::Ended);
    }
    fake.clear_hook();
}

fn poll_cap_until(
    runner: &crate::Runner,
    bound: std::time::Duration,
    reached: impl Fn(&crate::Attempt) -> bool,
) -> crate::Attempt {
    let start = std::time::Instant::now();
    loop {
        let attempt = runner.poll("cap-inspect").unwrap();
        let reached = reached(&attempt) || attempt.phase == crate::Phase::Ended;
        assert!(
            start.elapsed() < bound,
            "cap poll exceeded {bound:?} in {:?}: {:?}",
            attempt.phase,
            attempt.log
        );
        if reached {
            return attempt;
        }
    }
}

#[test]
fn cap_stop_retry_keeps_first_request_time_after_reopening() {
    use crate::{Outcome, Pause, PauseKind, RunRequest, Runner, RunnerConfig};
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let root = dir.path().join("attempts");
    let runner = Runner::new(root.clone(), RunnerConfig::default()).unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "cap-retry",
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
    let shim_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let marker = shim_dir.path().join("failed");
    fake.set_stop_finished_offset_ms(Some(1));
    let marker_hook = marker.clone();
    fake.on_call(move |_engine, op| {
        if op.starts_with("stop ") && !marker_hook.exists() {
            let _ = fs::write(&marker_hook, "");
            return Some(Err(std::io::Error::other("stop failed")));
        }
        None
    });
    let reason = Outcome::Paused(Pause::new(PauseKind::Cap, "cap"));
    runner.stop(&mut attempt, reason.clone()).unwrap();
    assert!(attempt
        .log
        .iter()
        .any(|line| line.text.contains("docker stop") && line.text.contains("retrying")));
    let first = runner
        .attempt("cap-retry")
        .unwrap()
        .cap_stop_requested_ms
        .expect("first request time saved");
    assert!(first > wrq_core::UnixMillis::from_millis(0));
    drop(runner);
    let runner = Runner::new(root, RunnerConfig::default()).unwrap();
    let reopened = runner.attempt("cap-retry").unwrap();
    assert_eq!(reopened.phase, crate::Phase::Ended);
    fake.clear_hook();
    assert_eq!(reopened.cap_stop_requested_ms, Some(first));
}

#[test]
fn exited_attempt_captures_logs_once_after_the_exit_decision() {
    use crate::{RunRequest, Runner, RunnerConfig};
    use std::{
        fs,
        time::{Duration, Instant},
    };
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'exit 0']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let started = runner
        .start(RunRequest {
            id: "slow-log",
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
    fake.docker(&["wait", started.main_container_id.as_deref().unwrap()]);
    std::env::set_var("FAKE_DOCKER_LOG_BLOCK_SECS", "1");
    let start = Instant::now();
    let result = runner.poll("slow-log").unwrap();
    let elapsed = start.elapsed();
    std::env::remove_var("FAKE_DOCKER_LOG_BLOCK_SECS");
    assert_eq!(result.phase, crate::Phase::Ended);
    assert!(
        elapsed < Duration::from_millis(3500),
        "poll took {elapsed:?}"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario covers a blocked facts copy, log read and cap stop"
)]
fn a_quint_job_past_its_cap_is_stopped_within_a_minute() {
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
            stop_grace: Duration::from_secs(10),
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
    attempt.started_ms = attempt.started_ms.saturating_sub(310_000);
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
        runner.directory("cap").join("exec.json"),
        serde_json::to_vec(&exec).unwrap(),
    )
    .unwrap();
    let shim_dir = tempfile::tempdir_in("../../tmp").unwrap();
    fake.on_call(|_engine, op| {
        if op.starts_with("cp ") {
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "cp timed out",
            )));
        }
        if op.starts_with("logs ") {
            crate::clock::sleep_blocking(Duration::from_millis(200));
        }
        None
    });
    let started = std::time::Instant::now();
    let before_cap = runner.poll("cap").unwrap();
    let elapsed = started.elapsed();
    fake.clear_hook();
    assert!(
        elapsed < Duration::from_millis(4500),
        "blocked poll took {elapsed:?}"
    );
    assert_eq!(before_cap.phase, crate::Phase::Running);
    let mut advanced = runner.attempt("cap").unwrap();
    advanced.started_ms = advanced.started_ms.saturating_sub(25_000);
    runner.save(&advanced).unwrap();
    fake.set_stop_finished_offset_ms(Some(1));
    let stalled = shim_dir.path().join("stalled");
    let stopped = shim_dir.path().join("stopped");
    let stalled_hook = stalled.clone();
    let stopped_hook = stopped.clone();
    fake.on_call(move |_engine, op| {
        if op.starts_with("list_containers") && !stopped_hook.exists() {
            let _ = fs::write(&stalled_hook, "");
            crate::clock::sleep_blocking(std::time::Duration::from_millis(100));
        }
        if op.starts_with("stop ") {
            let _ = fs::write(&stopped_hook, "");
        }
        None
    });
    let earlier_calls = fake.calls().len();
    let result = runner.poll("cap").unwrap();
    fake.clear_hook();
    assert!(!stalled.exists(), "inspection preceded the cap stop");
    let calls = fake.calls();
    let calls = &calls[earlier_calls..];
    let stop = calls
        .iter()
        .position(|call| call.starts_with("stop "))
        .unwrap();
    let logs = calls
        .iter()
        .position(|call| call.starts_with("logs "))
        .unwrap();
    assert!(stop < logs, "{calls:?}");
    assert_eq!(result.phase, crate::Phase::Ended);
    let end = result.end.unwrap();
    assert_eq!(end.reason, crate::EndReason::Cap);
    assert_eq!(end.exit_code, Some(137));
    assert!(fake.calls().iter().any(|call| call.starts_with("stop -t ")));
    std::env::remove_var("FAKE_DOCKER_IGNORE_STOP");
}

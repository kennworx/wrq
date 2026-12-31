#[test]
fn slow_teardown_warns_and_returns_the_original_failure() {
    let (send, receive) = std::sync::mpsc::channel();
    let result = crate::lifecycle::watch_teardown(
        "cleanup",
        "job-123-2",
        std::time::Duration::from_millis(1),
        move |message| {
            send.send(message).unwrap();
        },
        || {
            let message = receive
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap();
            assert_eq!(
                message,
                "teardown step cleanup still running after 30 s job=job-123-2"
            );
            Err::<(), _>("cleanup failed")
        },
    );
    assert_eq!(result, Err("cleanup failed"));
}

#[test]
fn repeated_cap_stop_timeouts_reap_docker_children() {
    use std::{fs, os::unix::fs::PermissionsExt, process::Command, time::Duration};
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(
        dir.path().join("attempts"),
        crate::RunnerConfig {
            docker_call_deadline: Duration::from_millis(100),
            stop_grace: Duration::ZERO,
            ..crate::RunnerConfig::default()
        },
    )
    .unwrap();
    let mut value = attempt();
    fs::create_dir_all(runner.directory(&value.id)).unwrap();
    let shim = dir.path().join("docker");
    let pids = dir.path().join("pids");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' $$ >> '{}'\nexec sleep 10\n",
        pids.display()
    );
    fs::write(&shim, script).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH").unwrap();
    let mut paths = vec![dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(&old_path));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let cap = Outcome::Paused(Pause::new(PauseKind::Cap, "cap"));
    let (finished, receive) = std::sync::mpsc::channel();
    crate::bounded::CALL_FINISHED.set(Some(finished));
    for _ in 0..2 {
        let (started, child) = std::sync::mpsc::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        crate::bounded::BEFORE_KILL.set(Some((started, proceed)));
        assert!(!runner
            .settlement_stop(&mut value, &cap, crate::docker::words(&["stop", "id"]))
            .unwrap());
        let pid = child.recv_timeout(Duration::from_secs(3)).unwrap();
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap()
            .success();
        release.send(()).unwrap();
        // The old observation at the outer deadline would see this child alive.
        assert!(alive, "child exited before the controlled kill: {pid}");
        receive.recv_timeout(Duration::from_secs(3)).unwrap();
    }
    crate::bounded::CALL_FINISHED.set(None);
    std::env::set_var("PATH", old_path);
    let mut alive = Vec::new();
    for pid in fs::read_to_string(pids).unwrap().lines() {
        let status = Command::new("kill").args(["-0", pid]).status().unwrap();
        if status.success() {
            Command::new("kill").args(["-9", pid]).status().unwrap();
            alive.push(pid.to_owned());
        }
    }
    assert!(
        alive.is_empty(),
        "timed-out Docker children survived: {alive:?}"
    );
}

#[test]
fn settlement_stop_handles_cap_and_noncap_calls() {
    let _engine = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let mut value = attempt();
    std::fs::create_dir_all(runner.directory(&value.id)).unwrap();
    let cap = Outcome::Paused(Pause::new(PauseKind::Cap, "cap"));
    assert!(!runner
        .settlement_stop(
            &mut value,
            &cap,
            crate::docker::words(&["inspect", "missing"])
        )
        .unwrap());
    assert!(runner
        .settlement_stop(
            &mut value,
            &Outcome::Passed,
            crate::docker::words(&["inspect", "missing"])
        )
        .is_err());
    assert!(runner
        .settlement_stop(
            &mut value,
            &Outcome::Passed,
            crate::docker::words(&["info", "--format", "{{.DockerRootDir}}"])
        )
        .unwrap());
    assert!(runner
        .settlement_stop(
            &mut value,
            &cap,
            crate::docker::words(&["info", "--format", "{{.DockerRootDir}}"])
        )
        .unwrap());
}

#[test]
fn cap_deadline_follows_outcome_or_persisted_request() {
    let mut value = attempt();
    let cap = Outcome::Paused(Pause::new(PauseKind::Cap, "cap"));
    assert!(!crate::lifecycle::uses_cap_deadline(
        &value,
        &Outcome::Passed
    ));
    assert!(crate::lifecycle::uses_cap_deadline(&value, &cap));
    value.cap_stop_requested_ms = Some(wrq_core::UnixMillis::from_millis(1));
    assert!(crate::lifecycle::uses_cap_deadline(
        &value,
        &Outcome::Passed
    ));
}

#[test]
fn exit_at_stop_request_time_takes_precedence_over_cap() {
    let ms = wrq_core::UnixMillis::from_millis;
    let mut main = container("job");
    main.state.running = false;
    main.state.finished_at = "1970-01-01T00:00:01.000Z".into();
    assert!(crate::lifecycle::exited_before_cap_stop(&main, ms(1_000)));
    main.state.finished_at = "1970-01-01T00:00:01.001Z".into();
    assert!(!crate::lifecycle::exited_before_cap_stop(&main, ms(1_000)));
    main.state.running = true;
    assert!(!crate::lifecycle::exited_before_cap_stop(&main, ms(1_001)));
}

#[test]
fn attempt_timestamps_and_timeout_use_explicit_text() {
    let ms = wrq_core::UnixMillis::from_millis;
    let mut value = attempt();
    value.placement_prepare_until_ms = Some(ms(5_000));
    value.cap_stop_requested_ms = Some(ms(1_000));
    let json = serde_json::to_value(value).unwrap();
    assert_eq!(json["placement_prepare_until"], "1970-01-01T00:00:05.000Z");
    assert_eq!(json["cap_stop_requested_at"], "1970-01-01T00:00:01.000Z");
    let typed: crate::Attempt = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(typed.cap_stop_requested_ms, Some(ms(1_000)));
    for field in ["started_at", "ended_at", "last_output_at", "placement_prepare_until", "cap_stop_requested_at", "timeout"] {
        let mut invalid = json.clone();
        invalid[field] = 1_000.into();
        assert!(serde_json::from_value::<crate::Attempt>(invalid).is_err(), "{field}");
    }
}

#[test]
fn quint_cap_stop_budget_under_default_timing_assumptions() {
    use crate::lifecycle::{
        cap_stop_due, CAP_STOP_ALLOWANCE, RUNNING_CAPTURE_BOUND, RUNNING_FACTS_COPY_BOUND,
    };
    use std::time::Duration;
    let grace = crate::RunnerConfig::default().stop_grace;
    assert!(grace <= Duration::from_secs(30));
    let offset = CAP_STOP_ALLOWANCE.saturating_sub(grace);
    let cap = Duration::from_secs(300);
    assert!(!cap_stop_due(
        cap + offset - Duration::from_nanos(1),
        cap,
        grace
    ));
    assert!(cap_stop_due(cap + offset, cap, grace));
    // The previous poll's facts copy, capture and ordinary read, then the next poll and stop.
    // Legacy discovery or recorded frozen-state inspection shares one deadline; then unpause.
    let docker = crate::model::DOCKER_CALL_DEADLINE;
    assert_eq!(crate::RunnerConfig::default().docker_call_deadline, docker);
    let worst = offset
        + RUNNING_FACTS_COPY_BOUND
        + RUNNING_CAPTURE_BOUND
        + docker
        + Duration::from_millis(crate::POLL_EVERY_MS)
        + docker // legacy discovery or recorded frozen-state inspection
        + docker // unpause
        + grace
        + docker;
    assert_eq!(worst, Duration::from_secs(59));
    assert!(worst < Duration::from_secs(60), "{worst:?}");
}

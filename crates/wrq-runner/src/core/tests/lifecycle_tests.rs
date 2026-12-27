use crate::{
    docker::{Container, ContainerConfig, ContainerState},
    lifecycle::decide,
    retention_tests::attempt,
    Outcome, Pause, PauseKind,
};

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
    value.cap_stop_requested_ms = Some(1);
    assert!(crate::lifecycle::uses_cap_deadline(
        &value,
        &Outcome::Passed
    ));
}

#[test]
fn exit_at_stop_request_time_takes_precedence_over_cap() {
    let mut main = container("job");
    main.state.running = false;
    main.state.finished_at = "1970-01-01T00:00:01.000Z".into();
    assert!(crate::lifecycle::exited_before_cap_stop(&main, 1_000));
    main.state.finished_at = "1970-01-01T00:00:01.001Z".into();
    assert!(!crate::lifecycle::exited_before_cap_stop(&main, 1_000));
    main.state.running = true;
    assert!(!crate::lifecycle::exited_before_cap_stop(&main, 1_001));
}

#[test]
fn quint_cap_stop_budget_under_default_timing_assumptions() {
    use crate::lifecycle::{
        cap_stop_due, CAP_STOP_ALLOWANCE, RUNNING_CAPTURE_BOUND, RUNNING_FACTS_COPY_BOUND_SECS,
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
        + Duration::from_secs(RUNNING_FACTS_COPY_BOUND_SECS)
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

#[test]
fn unavailable_recovery_reports_without_changing_a_completed_outcome() {
    let mut attempt = attempt();
    let mut outcome = Outcome::Passed;
    let no_state = crate::Error::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "no recoverable state",
    ));
    assert!(crate::lifecycle::record_output_error(
        &mut attempt,
        &mut outcome,
        &no_state
    ));
    assert_eq!(outcome, Outcome::Passed);
    assert!(attempt
        .diagnostics
        .iter()
        .any(|note| note.contains("no recoverable state")));
    let broken = crate::Error::Docker("copy failed".into());
    assert!(!crate::lifecycle::record_output_error(
        &mut attempt,
        &mut outcome,
        &broken
    ));
    assert_eq!(outcome, Outcome::Error("copy failed".into()));
    let mut failed = Outcome::Failed(9);
    assert!(!crate::lifecycle::record_output_error(
        &mut attempt,
        &mut failed,
        &broken
    ));
    assert_eq!(failed, Outcome::Failed(9));
    for original in [
        Outcome::Oom,
        Outcome::Timeout,
        Outcome::Paused(Pause::new(PauseKind::Cap, "cap")),
    ] {
        let mut outcome = original.clone();
        assert!(!crate::lifecycle::record_output_error(
            &mut attempt,
            &mut outcome,
            &broken
        ));
        assert_eq!(outcome, original);
    }
}

#[test]
fn attempt_end_log_formats_evidence_and_bounds_error() {
    use crate::{EndReason, Signal};
    let mut a = attempt();
    a.id = format!("{}-2", "a".repeat(64));
    let mut c = container("job");
    c.state.running = false;
    c.state.started_at = "2026-01-01T00:00:00Z".into();
    c.state.finished_at = "2026-01-01T00:00:00Z".into();
    c.state.exit_code = 137;
    c.state.oom = false;
    c.state.error = "é".repeat(101);
    let end = crate::lifecycle::attempt_end(&a, Some(&c), &Outcome::Failed(137));
    assert_eq!(end.attempt, 2);
    assert_eq!(end.signal, Signal::Unknown);
    assert_eq!(end.reason, EndReason::Exited);
    assert_eq!(end.error.unwrap().len(), 200);
    let end = crate::lifecycle::attempt_end(&a, Some(&c), &Outcome::Failed(137));
    assert_eq!(crate::lifecycle::end_line(&a, &end), format!("attempt_end job={} attempt=2 exit_code=137 signal=unknown oom_killed=false reason=exited ran_s=0", "a".repeat(64)));
    c.state.exit_code = 0;
    assert_eq!(
        crate::lifecycle::attempt_end(&a, Some(&c), &Outcome::Passed).signal,
        Signal::None
    );
    c.state.oom = true;
    assert_eq!(
        crate::lifecycle::attempt_end(&a, Some(&c), &Outcome::Oom).signal,
        Signal::Named("SIGKILL".into())
    );
    c.state.oom = false;
    c.kernel_oom = true;
    let kernel_end = crate::lifecycle::attempt_end(&a, Some(&c), &Outcome::Oom);
    assert!(kernel_end.oom_killed);
    assert_eq!(kernel_end.signal, Signal::Named("SIGKILL".into()));
    for (kind, reason) in [
        (PauseKind::Interrupted, EndReason::Recovered),
        (PauseKind::Cap, EndReason::Cap),
        (PauseKind::Requested, EndReason::Paused),
    ] {
        assert_eq!(
            crate::lifecycle::attempt_end(
                &a,
                None,
                &Outcome::Paused(Pause::new(kind, "checkpoint"))
            )
            .reason,
            reason
        );
    }
}

#[test]
fn a_job_that_ends_by_itself_past_its_cap_says_over_cap_s_in_its_attempt_end() {
    let mut a = attempt();
    a.timeout_ms = 10_800_000;
    let mut c = container("job");
    c.state.running = false;
    c.state.started_at = "2026-11-25T00:00:00Z".into();
    c.state.finished_at = "2026-11-25T03:37:00Z".into();
    c.state.exit_code = 0;
    let end = crate::lifecycle::attempt_end(&a, Some(&c), &Outcome::Passed);
    let line = crate::lifecycle::end_line(&a, &end);
    assert!(line.contains("reason=exited"), "{line}");
    assert!(line.contains("over_cap_s=2220"), "{line}");
    a.timeout_ms = 13_020_000;
    assert!(!crate::lifecycle::end_line(&a, &end).contains("over_cap_s"));
    a.timeout_ms += 1_000;
    assert!(!crate::lifecycle::end_line(&a, &end).contains("over_cap_s"));
}

#[test]
fn checkpointless_settlement_keeps_the_original_decision() {
    use crate::{EndReason, HOST_RESTART, RUNNER_STOP};
    let a = attempt();
    for (outcome, reason) in [
        (
            Outcome::Paused(Pause::new(PauseKind::Cap, "at its cap")),
            EndReason::Cap,
        ),
        (Outcome::Error(HOST_RESTART.into()), EndReason::Recovered),
        (Outcome::Error(RUNNER_STOP.into()), EndReason::Recovered),
    ] {
        let (settled, end) = crate::lifecycle::checkpoint_end(&a, None, outcome, false);
        assert!(matches!(settled, Outcome::Error(_)));
        assert_eq!(end.reason, reason);
    }
}

#[test]
fn late_exit_summary_uses_fake_clock_and_names_waits() {
    let mut main: Container = serde_json::from_str(
        r#"{"Id":"probe","State":{"Running":false,"Status":"exited","FinishedAt":"1970-01-01T00:00:01Z","OOMKilled":false,"ExitCode":0,"Error":""},"Config":{"Labels":{},"WorkingDir":""}}"#,
    )
    .unwrap();
    let trace = crate::lifecycle::ExitTrace {
        id: "job-1",
        service: "runner",
        poll_start: 1_100,
        round_start: 1_200,
        round_end: 1_400,
        inspect_start: 1_200,
        inspect_end: 1_400,
        log_start: 1_500,
        log_end: 1_600,
    };
    trace.emit(&main, || 3_000);
    trace.emit(&main, || 1_500);
    let line = trace.line(&main, || 3_000).unwrap();
    for field in [
        "phase job=job-1 name=late_exit",
        "service=runner",
        "poll_start_ms=1100",
        "round_start_ms=1200",
        "round_end_ms=1400",
        "inspection_ms=200",
        "log_capture_ms=100",
        "lock_ms=unknown",
        "sleep_ms=unknown",
        "exit_seen_ms=3000",
        "process_exited_ms=1000",
    ] {
        assert!(line.contains(field), "{line}");
    }
    assert_eq!(line.lines().count(), 1);
    assert!(trace.line(&main, || 1_500).is_none());
    assert!(trace.line(&main, || 2_200).is_none());
    main.state.finished_at = "not-a-date".into();
    assert!(trace.line(&main, || 3_000).is_none());
    main.state.finished_at = "1969-12-31T23:59:59Z".into();
    assert!(trace.line(&main, || 3_000).is_none());
}

#[test]
fn missing_supervisor_facts_use_status_and_log() {
    use crate::logs::{LogLine, Stream};
    let line = |text: &str| LogLine {
        sequence: 0,
        newline: true,
        timestamp_ms: 0,
        service: "job".into(),
        stream: Stream::Stderr,
        text: text.into(),
    };
    assert_eq!(crate::lifecycle::missing_supervisor_facts(0, &[]), None);
    let (code, note) = crate::lifecycle::missing_supervisor_facts(23, &[line("stopped")]).unwrap();
    assert_eq!(code, 23);
    assert!(note.contains("status 23: stopped"));
    let lines = [
        line("Error [QNT200]: bad model"),
        line("error: typechecking failed"),
        line("wrq: Quint preparation failed: exit status: 1"),
    ];
    let (code, note) = crate::lifecycle::missing_supervisor_facts(1, &lines).unwrap();
    assert_eq!(code, 1);
    assert!(note.contains("Quint preparation failed: typechecking failed"));
    assert!(note.contains("Error [QNT200]: bad model"));
    let (_, note) = crate::lifecycle::missing_supervisor_facts(1, &lines[1..]).unwrap();
    assert!(!note.contains("; error: typechecking failed"), "{note}");
    assert_eq!(
        crate::lifecycle::missing_supervisor_facts(0, &lines)
            .unwrap()
            .0,
        1
    );
    let (_, note) =
        crate::lifecycle::missing_supervisor_facts(2, &[line("preparation failed")]).unwrap();
    assert!(note.contains("preparation failed"));
}

#[test]
fn attempt_carries_observed_level_series() {
    let mut a = attempt();
    assert_eq!(a.level_series, []);
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut db = crate::series::Series::open(&root.path().join("series"), 10).unwrap();
    db.level(
        crate::Counts {
            depth: 1,
            distinct: 2,
            generated: 3,
            queue: 1,
        },
        100,
        10_000,
    )
    .unwrap();
    a.level_series = crate::series::read_facts(&root.path().join("series.facts.jsonl"))
        .unwrap()
        .into_iter()
        .map(|f| match f {
            crate::RunnerFact::Level { record, .. } => record,
        })
        .collect();
    let restored: crate::Attempt =
        serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert_eq!(restored.level_series[0].counts.distinct, 2);
}

#[test]
fn settled_spool_is_read_without_a_live_checker() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let path = root.path().join("series");
    let mut db = crate::series::Series::open(&path, 10).unwrap();
    db.level(
        crate::Counts {
            depth: 3,
            distinct: 5,
            generated: 9,
            queue: 2,
        },
        200,
        60_000,
    )
    .unwrap();
    drop(db);
    let rows = crate::series::read_facts(&path.with_extension("facts.jsonl")).unwrap();
    assert!(
        matches!(&rows[0], crate::RunnerFact::Level { record, .. } if (record.to_depth, record.resolution_ms) == (3, 60_000))
    );
}

#[test]
fn corrupt_log_frame_ends_and_persists_only_its_attempt() {
    let _engine = crate::MockEngine::install();
    use crate::{
        docker_logs::{response, LogFrames},
        logs::{read_stream, Stream},
        Phase, Runner, RunnerConfig,
    };
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    std::fs::create_dir_all(&scratch).unwrap();
    let root = tempfile::tempdir_in(scratch).unwrap();
    let runner = Runner {
        start_clock: ("fixture".into(), std::time::Instant::now()),
        builds: crate::Builds::new(root.path(), "0123456789abcdef", 512),
        root: root.path().into(),
        config: RunnerConfig::default(),
        instance: "0123456789abcdef".into(),
        oom: crate::oom::Observer::new(None),
        sampled: crate::stats::Sampled::default(),
        waiters: crate::waiters::Waiters::default(),
        container_api_proxies: Default::default(),
        device_writes: None,
        teardown_images: Default::default(),
        configured_images: Default::default(),
        image_report: Default::default(),
        image_sweep_after: Default::default(),
        remote_sweep_keys: Default::default(),
        remote_sweep_keys_at: Default::default(),
        image_use_coverage: None,
        state_volume: std::sync::Mutex::default(),
        symlink_faults: Default::default(),
        quota_removals: crate::job_cpu_quota::Removals::default(),
        cleaning_attempts: std::sync::Mutex::default(),
        attempt_locks: crate::identity_locks::IdentityLocks::default(),
        volume_locks: crate::identity_locks::IdentityLocks::default(),
        attempt_stores: std::sync::Mutex::new(None),
        scratch: None,
        job_logs: crate::job_logs::JobLogs::default(),
    };
    let mut a = attempt();
    // This data-only attempt owns no runtime resources, so cleanup needs no daemon.
    a.cleaned = true;
    std::fs::create_dir(runner.directory(&a.id)).unwrap();
    let raw = b"HTTP/1.0 200 OK\r\n\r\n\x01\x01\x00\x00\x00\x00\x00\x20not a valid frame";
    let captured = read_stream(
        LogFrames::new(response(raw.as_slice()).unwrap(), 1),
        "job",
        Stream::Stdout,
        0,
        4096,
        true,
    )
    .map(|_| ());
    assert!(runner.finish_log_capture(&mut a, captured).unwrap());
    assert_eq!(a.phase, Phase::Running);
    assert!(a.outcome.is_none());
    assert!(a.diagnostics[0].contains("invalid Docker log frame"));
    let mut healthy = attempt();
    assert!(runner.finish_log_capture(&mut healthy, Ok(())).unwrap());
    assert_eq!(healthy.phase, Phase::Running);
    assert!(healthy.outcome.is_none());
}

fn container(service: &str) -> Container {
    Container {
        id: "id".into(),
        name: String::new(),
        image: String::new(),
        kernel_oom: false,
        config: ContainerConfig {
            stop_signal: None,
            working_dir: "/work".into(),
            labels: std::collections::BTreeMap::from([(
                "com.docker.compose.service".into(),
                service.into(),
            )]),
        },
        state: ContainerState {
            running: true,
            status: "exited".into(),
            started_at: String::new(),
            finished_at: String::new(),
            oom: false,
            exit_code: 0,
            error: String::new(),
        },
    }
}

// The first three partial states are verbatim comment 65322; created is
// synthetic. The comment omitted StartedAt and the envelope, supplied here for decide.
fn podman_containers() -> Vec<Container> {
    let states: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/podman-inspect-states.json"
    ))
    .unwrap();
    states
        .into_iter()
        .map(|state| {
            let mut value = serde_json::json!({
                "Id": "id",
                "Config": {"WorkingDir": "/work", "Labels": {"com.docker.compose.service": "job"}},
                "State": {"StartedAt": "2026-11-15T10:39:54Z", "OOMKilled": false, "Error": ""}
            });
            value["State"]
                .as_object_mut()
                .unwrap()
                .extend(state.as_object().unwrap().clone());
            serde_json::from_value(value).unwrap()
        })
        .collect()
}

#[test]
fn recorded_podman_inspect_states_settle_only_completed_containers() {
    let mut a = attempt();
    a.started_ms = 1_794_738_000_000; // 2026-11-15T10:20:00Z, before the recorded finish.
    a.timeout_ms = 3_600_000;
    let containers = podman_containers();
    assert_eq!(containers.len(), 4);
    for (main, expected) in containers.into_iter().zip([
        None,
        Some(Outcome::Passed),
        Some(Outcome::Passed),
        Some(Outcome::Error("attempt start interrupted".into())),
    ]) {
        assert_eq!(decide(&a, &[main], false), expected);
    }
}

#[test]
fn stopped_requires_valid_completed_timestamps_and_not_running() {
    let a = attempt();
    for (started, finished) in [
        ("", "2026-11-15T10:39:55Z"),
        ("invalid", "2026-11-15T10:39:55Z"),
        ("0001-01-01T00:00:00Z", "2026-11-15T10:39:55Z"),
        ("2026-11-15T10:39:54Z", ""),
        ("2026-11-15T10:39:54Z", "invalid"),
        ("2026-11-15T10:39:54Z", "0001-01-01T00:00:00Z"),
        ("2026-11-15T10:39:55Z", "2026-11-15T10:39:55Z"),
        ("2026-11-15T10:39:56Z", "2026-11-15T10:39:55Z"),
        // Finish is earlier in real time despite the later wall-clock spelling.
        ("2026-11-15T10:39:54Z", "2026-11-15T11:39:55+02:00"),
    ] {
        let mut main = podman_containers().swap_remove(1);
        main.state.started_at = started.into();
        main.state.finished_at = finished.into();
        assert_eq!(
            decide(&a, &[main], false),
            Some(Outcome::Error("attempt start interrupted".into())),
            "start={started}, finish={finished}"
        );
    }
    let mut main = podman_containers().swap_remove(1);
    main.state.running = true;
    assert_eq!(decide(&a, std::slice::from_ref(&main), false), None);
    main.state.running = false;
    main.state.status = "created".into();
    assert_eq!(
        decide(&a, &[main], false),
        Some(Outcome::Error("attempt start interrupted".into()))
    );
}

#[test]
fn stopped_preserves_exited_outcomes_and_precedence() {
    for status in ["stopped", "exited", "dead"] {
        let mut a = attempt();
        a.started_ms = 1_794_738_000_000;
        a.timeout_ms = 3_600_000;
        let mut main = podman_containers().swap_remove(1);
        main.state.status = status.into();
        // A one-nanosecond attempt, with start expressed in another offset.
        main.state.started_at = "2026-11-15T11:39:55.442896829+01:00".into();
        assert_eq!(
            decide(&a, std::slice::from_ref(&main), false),
            Some(Outcome::Passed)
        );
        main.state.exit_code = 23;
        assert_eq!(
            decide(&a, std::slice::from_ref(&main), false),
            Some(Outcome::Failed(23))
        );
        main.state.exit_code = 137;
        assert_eq!(
            decide(&a, std::slice::from_ref(&main), false),
            Some(Outcome::Failed(137))
        );
        a.timeout_ms = 1;
        assert_eq!(
            decide(&a, std::slice::from_ref(&main), false),
            Some(Outcome::Timeout)
        );
        main.state.oom = true;
        assert_eq!(
            decide(&a, std::slice::from_ref(&main), false),
            Some(Outcome::Oom)
        );
        for reason in [Outcome::Cancelled, Outcome::Timeout] {
            a.stop_reason = Some(reason.clone());
            assert_eq!(decide(&a, std::slice::from_ref(&main), false), Some(reason));
        }
    }
}

#[test]
fn retained_kernel_evidence_and_plain_137() {
    let mut a = attempt();
    let mut main = container("job");
    main.state.running = false;
    main.state.exit_code = 137;
    assert_eq!(decide(&a, &[main], false), Some(Outcome::Failed(137)));

    main = container("job");
    main.state.running = false;
    main.state.exit_code = 137;
    main.kernel_oom = true;
    assert_eq!(decide(&a, &[main], false), Some(Outcome::Oom));

    for reason in [Outcome::Timeout, Outcome::Cancelled] {
        a.stop_reason = Some(reason.clone());
        main = container("job");
        main.state.running = false;
        main.kernel_oom = true;
        assert_eq!(decide(&a, &[main], false), Some(reason));
    }
    a.stop_reason = None;
    let mut sidecar = container("db");
    sidecar.kernel_oom = true;
    assert_eq!(
        decide(&a, &[container("job"), sidecar], false),
        Some(Outcome::Oom)
    );
}

#[test]
fn settle_precedence_and_sidecar_facts() {
    let mut a = attempt();
    let mut main = container("job");
    assert_eq!(
        decide(&a, &[container("db")], false),
        Some(Outcome::Error("interrupted by a host restart".into()))
    );
    assert_eq!(
        decide(&a, &[], true),
        Some(Outcome::Error("interrupted by a host restart".into()))
    );
    assert_eq!(decide(&a, &[main], false), None);
    main = container("job");
    main.state.running = false;
    assert_eq!(
        decide(&a, &[container("db"), main], false),
        Some(Outcome::Passed)
    );
    main = container("job");
    main.state.running = false;
    main.state.exit_code = 23;
    assert_eq!(decide(&a, &[main], false), Some(Outcome::Failed(23)));
    let mut db = container("db");
    db.state.oom = true;
    assert_eq!(
        decide(&a, &[container("job"), db], false),
        Some(Outcome::Oom)
    );
    db = container("db");
    db.state.error = "host fault".into();
    assert_eq!(
        decide(&a, &[container("job"), db], false),
        Some(Outcome::Error("host fault".into()))
    );
    a.stop_reason = Some(Outcome::Cancelled);
    assert_eq!(decide(&a, &[container("job")], false), None);
    assert_eq!(decide(&a, &[], false), Some(Outcome::Cancelled));
}

#[test]
fn late_observation_uses_finish_time_and_created_is_not_passed() {
    let a = attempt();
    let mut main = container("job");
    main.state.running = false;
    main.state.status = "created".into();
    assert_eq!(
        decide(&a, &[main], false),
        Some(Outcome::Error("attempt start interrupted".into()))
    );
    main = container("job");
    main.state.running = false;
    main.state.finished_at = "1970-01-01T00:00:01.101Z".into();
    assert_eq!(decide(&a, &[main], false), Some(Outcome::Timeout));
    main = container("job");
    main.state.running = false;
    main.state.finished_at = "1970-01-01T00:00:01.100Z".into();
    assert_eq!(decide(&a, &[main], false), Some(Outcome::Passed));

    let mut frozen = a;
    frozen.overload_freeze.total_ms = 350;
    let mut main = container("job");
    main.state.running = false;
    main.state.finished_at = "1970-01-01T00:00:01.450Z".into();
    assert_eq!(decide(&frozen, &[main], false), Some(Outcome::Passed));
}

#[test]
fn a_job_the_runner_stopped_on_is_interrupted_when_its_containers_are_gone() {
    use crate::RUNNER_STOP;
    let stopped_reason = Some(Outcome::Error(RUNNER_STOP.into()));
    let mut a = attempt();
    // Without the marker the reason is the host restart's, for a changed boot id or a lost container.
    assert_eq!(
        decide(&a, &[], false),
        Some(Outcome::Error("interrupted by a host restart".into()))
    );
    assert_eq!(
        decide(&a, &[], true),
        Some(Outcome::Error("interrupted by a host restart".into()))
    );
    a.runner_stopped = true;
    assert_eq!(decide(&a, &[], false), stopped_reason);
    assert_eq!(decide(&a, &[], true), stopped_reason);
    // Containers that survived the stop are not gone: the job carries on.
    let mut main = podman_containers().swap_remove(0);
    main.state.running = true;
    assert_eq!(decide(&a, &[main], false), None);
}

#[test]
fn a_container_job_with_no_container_ends_70_naming_the_restart() {
    use crate::{lifecycle::HOST_RESTART, Phase};
    let mut a = attempt();
    assert_eq!(a.phase, Phase::Running);
    // A changed boot id, and a started job found gone with no marker (a killed runner, a daemon
    // restart), end the same way: exit code 70 and a reason that names the restart.
    for rebooted in [true, false] {
        let ended = decide(&a, &[], rebooted).unwrap();
        assert_eq!(
            ended,
            Outcome::Error("interrupted by a host restart".into())
        );
        assert_eq!(ended.exit_code(), 70);
    }
    assert_eq!(HOST_RESTART, "interrupted by a host restart");
    // A start that was cut off never created its containers: that is the truer reason there.
    a.phase = Phase::Queued;
    assert_eq!(
        decide(&a, &[], false),
        Some(Outcome::Error(
            "attempt container missing or start interrupted".into()
        ))
    );
}

#[test]
fn a_tla_job_with_a_complete_checkpoint_becomes_paused_after_a_host_restart() {
    use crate::lifecycle::{with_checkpoint, HOST_RESTART, RUNNER_STOP};
    let lost = |reason: &str| Outcome::Error(reason.into());
    for reason in [HOST_RESTART, RUNNER_STOP] {
        let paused = with_checkpoint(lost(reason), true);
        assert!(matches!(paused, Outcome::Paused(_)), "{reason}: {paused:?}");
        assert_eq!(paused.exit_code(), 75);
    }
    assert_eq!(
        with_checkpoint(lost(HOST_RESTART), true),
        Outcome::Paused(Pause::new(PauseKind::Interrupted, HOST_RESTART))
    );
    // Other faults keep their outcome, with or without a checkpoint.
    assert_eq!(
        with_checkpoint(lost("host fault"), true),
        lost("host fault")
    );
}

#[test]
fn a_quint_job_without_a_checkpoint_ends_interrupted() {
    use crate::lifecycle::{with_checkpoint, HOST_RESTART};
    let ended = with_checkpoint(Outcome::Error(HOST_RESTART.into()), false);
    assert_eq!(ended, Outcome::Error(HOST_RESTART.into()));
    assert_eq!(ended.exit_code(), 70);
    // A cap pause that kept no checkpoint is a fault, as before.
    assert!(matches!(
        with_checkpoint(Outcome::Paused("at its cap".into()), false),
        Outcome::Error(_)
    ));
}

#[test]
fn a_supervisors_stop_gets_the_kind_it_recorded_or_the_one_its_text_means() {
    use crate::lifecycle::cap_stop;
    let facts = |reason: Option<&str>, kind| crate::ExecFacts {
        output_truncated: false,
        exit_status: None,
        signal: Some(9),
        elapsed_ms: 0,
        cap_exhausted: true,
        cap_reason: reason.map(Into::into),
        pause_kind: kind,
        simulate_capped: false,
        tla: crate::TlaFacts::default(),
    };
    for (reason, kind, want) in [
        (
            Some("paused on request; x"),
            Some(PauseKind::Requested),
            PauseKind::Requested,
        ),
        (
            Some("at its 60s cap; x"),
            Some(PauseKind::Cap),
            PauseKind::Cap,
        ),
        // Facts written before the kind: the text decides.
        (Some("paused on request; x"), None, PauseKind::Requested),
        (Some("at its 60s cap; x"), None, PauseKind::Cap),
        (None, None, PauseKind::Cap),
    ] {
        let pause = cap_stop(&facts(reason, kind), 60_000);
        assert_eq!(pause.kind, want, "{reason:?} {kind:?}");
        assert_eq!(pause.text, reason.unwrap_or("at its 60s cap"));
    }
}

#[test]
fn runner_rejects_new_tla_fields_without_installed_supervisor() {
    let dir = tempfile::tempdir().unwrap();
    let runner = crate::Runner::open(
        dir.path().join("attempts"),
        crate::RunnerConfig {
            supervisor: None,
            ..crate::RunnerConfig::default()
        },
    )
    .unwrap();
    let mut exec = crate::ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 0,
        recovery: None,
        engine: wrq_core::Engine::Tlc,
        autosymmetry: true,
        spec: "M".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 512,
        cap_secs: 30,
        disk_cap_bytes: None,
        identity: "tlc 1".into(),
        simulate: Some(wrq_core::Simulate {
            depth: Some(10),
            num: None,
            seed: None,
        }),
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    let job = wrq_core::ContainerJob {
        platforms: None,
        name: "m".into(),
        priority: None,
        timeout: std::time::Duration::from_secs(30),
        resources: wrq_core::Resources {
            cpus: 1,
            memory: "512MiB".parse().unwrap(),
        },
        compose: "compose.yml".into(),
        service: "job".into(),
        command: vec![],
        sidecars: std::collections::BTreeMap::new(),
        privileged_services: std::collections::BTreeSet::new(),
        freeze: false,
        rerun_on_loss: false,
        scratch: true,
        image: None,
        tools: false,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
        volumes: vec![],
        outputs: vec!["state".into()],
        env: wrq_core::JobEnv::default(),
    };
    let req = crate::RunRequest {
        id: "sim-nosup",
        tree: dir.path(),
        job: &job,
        cpu_ids: &[0],
        tests_pool: None,
        args: &[],
        project: "wrq",
        worktree: "/tmp/wt",
        owner: None,
    };
    let err = runner
        .start_tla_from_marked(
            req,
            "services: {}",
            &exec,
            &wrq_core::Expectation::Pass,
            None,
            || Ok(()),
        )
        .unwrap_err();
    assert!(err.to_string().contains("runner-installed supervisor"));
    exec.simulate = None;
    exec.env.insert("FOO".into(), "bar".into());
    let err2 = runner
        .start_tla_from_marked(
            req,
            "services: {}",
            &exec,
            &wrq_core::Expectation::Pass,
            None,
            || Ok(()),
        )
        .unwrap_err();
    assert!(err2.to_string().contains("runner-installed supervisor"));
}

#[test]
fn simulate_capped_settles_cleanly_without_pausing() {
    use crate::lifecycle::settle_tla_facts;
    let mk = |cap_exhausted: bool, simulate_capped: bool, errors: Vec<String>, oom: bool| {
        crate::ExecFacts {
            output_truncated: false,
            exit_status: (!cap_exhausted).then_some(0),
            signal: cap_exhausted.then_some(9),
            elapsed_ms: 1000,
            cap_exhausted,
            cap_reason: cap_exhausted.then(|| "at its 1s cap".into()),
            pause_kind: cap_exhausted.then_some(PauseKind::Cap),
            simulate_capped,
            tla: crate::TlaFacts {
                errors,
                out_of_memory: oom,
                ..crate::TlaFacts::default()
            },
        }
    };
    assert_eq!(
        settle_tla_facts(
            &mk(true, true, vec![], false),
            &wrq_core::Expectation::Pass,
            1000
        ),
        Outcome::Passed
    );
    assert_eq!(
        settle_tla_facts(
            &mk(
                true,
                true,
                vec!["Error: Invariant Safe is violated.".into()],
                false,
            ),
            &wrq_core::Expectation::Pass,
            1000,
        ),
        Outcome::Unexpected
    );
    assert_eq!(
        settle_tla_facts(
            &mk(true, true, vec![], true),
            &wrq_core::Expectation::Pass,
            1000
        ),
        Outcome::Error("engine ran out of memory".into())
    );
    assert!(matches!(
        settle_tla_facts(
            &mk(true, false, vec![], false),
            &wrq_core::Expectation::Pass,
            1000
        ),
        Outcome::Paused(_)
    ));
    assert_eq!(
        settle_tla_facts(
            &mk(false, false, vec![], false),
            &wrq_core::Expectation::Pass,
            1000
        ),
        Outcome::Passed
    );
}

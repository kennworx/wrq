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
    let ms = wrq_core::UnixMillis::from_millis;
    let mut main: Container = serde_json::from_str(
        r#"{"Id":"probe","State":{"Running":false,"Status":"exited","FinishedAt":"1970-01-01T00:00:01Z","OOMKilled":false,"ExitCode":0,"Error":""},"Config":{"Labels":{},"WorkingDir":""}}"#,
    )
    .unwrap();
    let trace = crate::lifecycle::ExitTrace {
        id: "job-1",
        service: "runner",
        poll_start: ms(1_100),
        round_start: ms(1_200),
        round_end: Some(ms(1_400)),
        inspect_start: ms(1_200),
        inspect_end: ms(1_400),
        log_start: ms(1_500),
        log_end: ms(1_600),
    };
    trace.emit(&main, || ms(3_000));
    trace.emit(&main, || ms(1_500));
    let line = trace.line(&main, || ms(3_000)).unwrap();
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
    assert!(trace.line(&main, || ms(1_500)).is_none());
    assert!(trace.line(&main, || ms(2_200)).is_none());
    let trace = crate::lifecycle::ExitTrace {
        round_end: None,
        log_end: ms(1_499),
        ..trace
    };
    let line = trace.line(&main, || ms(3_000)).unwrap();
    assert!(line.contains("round_end_ms=0"));
    assert!(line.contains("log_capture_ms=0"));
    main.state.finished_at = "not-a-date".into();
    assert!(trace.line(&main, || ms(3_000)).is_none());
    main.state.finished_at = "1969-12-31T23:59:59Z".into();
    assert!(trace.line(&main, || ms(3_000)).is_none());
}

#[tokio::test(start_paused = true)]
async fn cloned_poll_rounds_share_the_first_completion_stamp() {
    use std::time::Duration;
    let _mock = crate::MockEngine::install();
    let round = crate::Round::new("instance", "host");
    let clone = round.clone();
    let (started, done) = round.times();
    assert_eq!(done, None);
    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(clone.containers_of("no-containers", false).is_empty());
    let expected = (
        started,
        Some(started.saturating_add(Duration::from_secs(2))),
    );
    assert_eq!(round.times(), expected);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(round.containers_of("no-containers", false).is_empty());
    assert_eq!(clone.times(), expected);
}

// r[verify jobs.supervisor-exit]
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
        std::time::Duration::from_millis(100),
        std::time::Duration::from_secs(10),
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
        std::time::Duration::from_millis(200),
        std::time::Duration::from_secs(60),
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

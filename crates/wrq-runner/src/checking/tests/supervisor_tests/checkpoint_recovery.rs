#[test]
fn tla_recovery_snapshots_use_the_engine_metadir_after_accepted_recovery() {
    use std::{fs, process::Command, time::Duration};
    for retained in [true, false] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        fs::create_dir_all(root.path().join("state/recover/checkpoint")).unwrap();
        fs::write(
            root.path().join("state/recover/checkpoint/MANIFEST"),
            "input",
        )
        .unwrap();
        let mut request = request();
        request.cap_secs = 0;
        request.recovery = Some(crate::Recovery {
            cpus: 1,
            fingerprint: None,
        });
        let mut command = Command::new("sh");
        command.args(["-c", if retained { "echo 'Recovery completed.'; sleep 0.1; rm -r state/recover/checkpoint; mkdir -p state/recover/checkpoint; touch state/recover/checkpoint/MANIFEST; exec sleep 5" } else { "echo 'Error: cannot recover'; exit 255" }]);
        crate::supervisor::supervise_with_grace(
            &request,
            root.path(),
            &mut command,
            Duration::from_millis(300),
        )
        .unwrap();
        let facts = crate::ExecFacts::load(&root.path().join("state/facts.sqlite")).unwrap();
        assert_eq!(facts.tla.checkpoint.is_some(), retained);
    }
}

#[test]
fn tla_expired_cap_allows_checkpoint_grace_when_the_engine_starts() {
    use std::{process::Command, time::Duration};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut request = request();
    request.cap_secs = 0;
    request.prior_running_ms = 10_000;
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 0.1; mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; exec sleep 5"]);
    crate::supervisor::supervise_with_grace(
        &request,
        root.path(),
        &mut command,
        Duration::from_millis(300),
    )
    .unwrap();
    let facts = crate::ExecFacts::load(&root.path().join("state/facts.sqlite")).unwrap();
    assert!(facts.cap_exhausted);
    assert!(facts.tla.checkpoint.is_some());
    assert!(facts.elapsed_ms >= 100);
}

#[test]
fn tla_grace_falls_back_to_snapshot_deleted_during_restart() {
    use std::{fs, process::Command, time::Duration};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut request = request();
    request.cap_secs = 1;
    let mut command = Command::new("sh");
    command.args(["-c", "mkdir -p state/scratch/checkpoint; printf first > state/scratch/checkpoint/MANIFEST; echo 'Checkpointing completed.'; sleep 0.4; rm -r state/scratch/checkpoint; echo restarting; exec sleep 5"]);
    crate::supervisor::supervise_with_grace(
        &request,
        root.path(),
        &mut command,
        Duration::from_millis(100),
    )
    .unwrap();
    let facts = crate::ExecFacts::load(&root.path().join("state/facts.sqlite")).unwrap();
    assert!(facts.cap_exhausted);
    let checkpoint = facts.tla.checkpoint.unwrap();
    assert_eq!(
        fs::read(
            root.path()
                .join("state")
                .join(&checkpoint)
                .join("checkpoint/MANIFEST")
        )
        .unwrap(),
        b"first"
    );
    assert!(facts
        .cap_reason
        .as_ref()
        .unwrap()
        .contains(&checkpoint.display().to_string()));
    assert!(facts.cap_reason.unwrap().contains("ms old"));
    assert!(facts.elapsed_ms >= 1100 && facts.elapsed_ms < 3000);
}

// r[verify jobs.model-time-cap]
#[test]
fn tla_grace_without_checkpoint_is_explicit_and_a_verdict_wins() {
    use std::{process::Command, time::Duration};
    for (script, exhausted) in [
        ("echo 'Checkpointing completed.'; exec sleep 5", true),
        ("exit 0", false),
    ] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut request = request();
        request.cap_secs = 0;
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        crate::supervisor::supervise_with_grace(
            &request,
            root.path(),
            &mut command,
            Duration::from_millis(100),
        )
        .unwrap();
        let facts = crate::ExecFacts::load(&root.path().join("state/facts.sqlite")).unwrap();
        assert_eq!(facts.cap_exhausted, exhausted);
        assert!(facts.tla.checkpoint.is_none());
        if exhausted {
            assert!(facts.cap_reason.unwrap().contains("no complete checkpoint"));
            assert!(facts.elapsed_ms < 3000);
        } else {
            assert_eq!(facts.exit_status, Some(0));
            assert!(facts.cap_reason.is_none());
        }
    }
}

fn request() -> ExecRequest {
    ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 0,
        recovery: None,
        engine: Engine::Tlx,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec![],
        cpus: 1,
        memory_mib: 128,
        cap_secs: 5,
        disk_cap_bytes: None,
        identity: "tlx pinned".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    }
}

#[test]
fn checkpoint_retry_restores_the_original_facts_and_rejects_another_attempts_record() {
    use crate::{ExecFacts, PauseKind, Recovery, Runner, RunnerConfig, TlaFacts};
    use std::fs;

    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let open = || Runner::open(root.path().to_owned(), RunnerConfig::default()).unwrap();
    let runner = open();
    let mut attempt = crate::retention_tests::attempt();
    let dir = runner.directory(&attempt.id);
    let state = dir.join("outputs/state");
    fs::create_dir_all(state.join("scratch/tlc")).unwrap();
    fs::write(state.join("scratch/tlc/queue.chkpt"), "complete").unwrap();
    fs::write(
        state.join("engine.log"),
        "Running check with fp 19 and seed 0\nCheckpointing completed.\n",
    )
    .unwrap();
    let exec = ExecRequest {
        engine: Engine::Tlc,
        recovery: Some(Recovery {
            cpus: 4,
            fingerprint: Some(19),
        }),
        ..request()
    };
    exec.publish(&dir.join("exec.sqlite")).unwrap();
    let facts = ExecFacts {
        output_truncated: true,
        exit_status: None,
        signal: Some(9),
        elapsed_ms: u64::MAX,
        cap_exhausted: true,
        cap_reason: Some("paused on request".into()),
        pause_kind: Some(PauseKind::Requested),
        simulate_capped: false,
        tla: TlaFacts {
            errors: vec!["Error: first".into(), "Error: second".into()],
            checkpoint: Some("scratch/tlc".into()),
            ..TlaFacts::default()
        },
    };
    attempt.facts = Some(facts.clone());
    let saved = runner.keep_checkpoint(&mut attempt, true).unwrap().unwrap();
    assert_eq!(saved.recovery, exec.recovery.unwrap());
    let snapshot = runner.checkpoint_directory(&saved).unwrap();
    drop(runner);
    fs::remove_dir_all(dir).unwrap();

    let runner = open();
    attempt.facts = None;
    let restored = runner
        .keep_checkpoint(&mut attempt, false)
        .unwrap()
        .unwrap();
    assert_eq!(restored, saved);
    assert_eq!(attempt.facts, Some(facts));

    attempt.id = "different".into();
    fs::rename(&snapshot, snapshot.with_file_name(&attempt.id)).unwrap();
    assert!(runner.keep_checkpoint(&mut attempt, false).is_err());
}

#[test]
fn legacy_checkpoint_selection_and_explicit_snapshot_absence() {
    use std::fs;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path();
    fs::create_dir_all(state.join("scratch")).unwrap();
    assert_eq!(crate::supervisor::checkpoint(state).unwrap(), None);
    fs::create_dir_all(state.join("recover/checkpoint")).unwrap();
    fs::write(state.join("recover/queue.chkpt"), "tlc").unwrap();
    assert_eq!(
        crate::supervisor::checkpoint(state).unwrap(),
        Some("recover".into())
    );
    fs::remove_file(state.join("recover/queue.chkpt")).unwrap();
    fs::write(state.join("recover/checkpoint/MANIFEST"), "tlx").unwrap();
    assert_eq!(
        crate::supervisor::checkpoint(state).unwrap(),
        Some("recover".into())
    );
    fs::create_dir_all(state.join("scratch/checkpoint")).unwrap();
    fs::write(state.join("scratch/checkpoint/MANIFEST"), "current").unwrap();
    assert_eq!(
        crate::supervisor::checkpoint(state).unwrap(),
        Some("scratch".into())
    );
    crate::supervisor_snapshot::Snapshots::start(state, false).unwrap();
    assert_eq!(crate::supervisor::checkpoint(state).unwrap(), None);
}

#[test]
fn tlc_keeps_waiting_for_its_log_gated_checkpoint() {
    use std::{process::Command, time::Duration};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut request = request();
    request.engine = Engine::Tlc;
    request.cap_secs = 0;
    let mut command = Command::new("sh");
    command.args(["-c", "mkdir -p state/scratch/tlc; touch state/scratch/tlc/queue.chkpt; echo 'Checkpointing of run'; sleep 0.2; exit 0"]);
    crate::supervisor::supervise_with_grace(&request, root.path(), &mut command, Duration::ZERO)
        .unwrap();
    let facts = crate::ExecFacts::load(&root.path().join("state/facts.sqlite")).unwrap();
    assert_eq!(facts.exit_status, Some(0));
    assert!(!facts.cap_exhausted);
}

#[test]
fn tla_snapshot_storage_fault_stops_the_engine() {
    use std::{process::Command, time::Instant};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "rmdir state/scratch; touch state/scratch; exec sleep 5",
    ]);
    let start = Instant::now();
    let error = crate::supervisor::supervise(&request(), root.path(), &mut command).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::NotADirectory);
    assert!(start.elapsed().as_secs() < 3);
}

#[test]
fn tla_cap_during_layout_restart_waits_for_usable_checkpoint_files() {
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut request = request();
    request.cap_secs = 1;
    let mut command = Command::new("sh");
    command.args(["-c", include_str!("../../../../fixtures/layout-restart.sh")]);
    crate::supervisor::supervise(&request, root.path(), &mut command).unwrap();
    let facts = crate::ExecFacts::load(&root.path().join("state/facts.sqlite")).unwrap();
    assert!(facts.cap_exhausted);
    let checkpoint = facts
        .tla
        .checkpoint
        .expect("a completed checkpoint must survive the layout restart");
    assert_eq!(
        fs::read(
            root.path()
                .join("state")
                .join(checkpoint)
                .join("checkpoint/queue")
        )
        .unwrap(),
        b"second"
    );
    assert!(facts.elapsed_ms >= 1500);
}

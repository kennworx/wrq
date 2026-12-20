use crate::supervisor::{engine_command, ExecRequest};
use std::path::Path;
use wrq_core::Engine;

#[test]
fn heartbeat_interval_accepts_test_override_and_defaults() {
    use crate::supervisor::heartbeat_interval;
    use std::time::Duration;

    std::env::remove_var("WRQ_HEARTBEAT_INTERVAL_MS");
    assert_eq!(heartbeat_interval(), Duration::from_secs(10));
    std::env::set_var("WRQ_HEARTBEAT_INTERVAL_MS", "200");
    assert_eq!(heartbeat_interval(), Duration::from_millis(200));
    std::env::set_var("WRQ_HEARTBEAT_INTERVAL_MS", "garbage");
    assert_eq!(heartbeat_interval(), Duration::from_secs(10));
    std::env::remove_var("WRQ_HEARTBEAT_INTERVAL_MS");
}

#[test]
fn quint_expansion_uses_emitted_wrapper_and_prepare_inputs() {
    let file = wrq_core::JobFile::parse("[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']\nconstraint='now <= 6'").unwrap();
    let expansion = crate::expand_quint(
        "q",
        file.quint("q").unwrap().unwrap(),
        &wrq_core::TlaInput {
            configuration: "holder.qnt".into(),
            size: None,
            identity: "tlx abc; quint 8f5ca049111972f3cb64e7b4e5c18e71275b4dd3; apalache 0.62.4"
                .into(),
        },
        &wrq_core::Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: wrq_core::JobId::new("q"),
            cpus: vec![0],
            borrowed: vec![],
            memory_mib: 512,
            tests_pool: None,
        },
        &wrq_core::SizeSpec {
            cpus: 1,
            memory_mib: 512,
            time_cap_secs: 30,
            may_borrow: false,
            disk_cap_mib: None,
        },
    )
    .unwrap();
    assert!(expansion.job.scratch);
    assert_eq!(expansion.exec.spec, "holder_Quint");
    let (_, args) = crate::supervisor::quint_command(&expansion.exec, Path::new("/job")).unwrap();
    assert_eq!(
        args,
        [
            "verify",
            "/job/model/holder.qnt",
            "--emit-dir",
            "/job/state/emit",
            "--main",
            "holder",
            "--init",
            "init",
            "--step",
            "step",
            "--invariants",
            "Safe",
            "--constraint",
            "now <= 6",
        ]
    );
    let mut temporal = expansion.exec;
    let prepare = temporal.quint.as_mut().unwrap();
    prepare.invariants.clear();
    prepare.temporal = Some("Eventually".into());
    prepare.constraint = None;
    let (_, args) = crate::supervisor::quint_command(&temporal, Path::new("/job")).unwrap();
    assert!(args.contains(&"Eventually".to_owned()));
    assert!(!args.contains(&"--invariants".to_owned()));
}

#[test]
fn quint_supervisor_refuses_identity_mismatch_and_prepare_failure() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let engines = root.path().join("engines");
    let job = root.path().join("job");
    fs::create_dir_all(&engines).unwrap();
    fs::create_dir_all(&job).unwrap();
    fs::write(engines.join("tlx.rev"), "abc").unwrap();
    fs::write(engines.join("quint.rev"), "revision").unwrap();
    fs::write(engines.join("apalache.version"), "version").unwrap();
    fs::write(engines.join("quint"), "#!/bin/sh\nexit 3\n").unwrap();
    fs::set_permissions(engines.join("quint"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut request = request();
    request.quint = Some(crate::QuintPrepare {
        model: "holder.qnt".into(),
        module: "holder".into(),
        init: "init".into(),
        step: "step".into(),
        invariants: vec![],
        temporal: None,
        constraint: None,
    });
    fs::write(job.join("exec.json"), serde_json::to_vec(&request).unwrap()).unwrap();
    assert!(crate::exec(&job, &engines)
        .unwrap_err()
        .to_string()
        .contains("identity"));
    request.identity = "tlx abc; quint revision; apalache version".into();
    fs::write(job.join("exec.json"), serde_json::to_vec(&request).unwrap()).unwrap();
    assert!(crate::exec(&job, &engines)
        .unwrap_err()
        .to_string()
        .contains("preparation failed"));
}

fn capped_quint_preparation(prior_running_ms: u64) -> crate::ExecFacts {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let engines = root.path().join("engines");
    let job = root.path().join("job");
    fs::create_dir_all(&engines).unwrap();
    fs::create_dir_all(&job).unwrap();
    fs::write(engines.join("tlx.rev"), "abc").unwrap();
    fs::write(engines.join("quint.rev"), "revision").unwrap();
    fs::write(engines.join("apalache.version"), "version").unwrap();
    fs::write(
        engines.join("quint"),
        "#!/bin/sh\ntouch state/prepare-started\nexec sleep 3\n",
    )
    .unwrap();
    fs::write(
        engines.join("tlx"),
        "#!/bin/sh\ntouch state/checker-started\n",
    )
    .unwrap();
    for name in ["quint", "tlx"] {
        fs::set_permissions(engines.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut request = request();
    request.identity = "tlx abc; quint revision; apalache version".into();
    request.quint = Some(crate::QuintPrepare {
        model: "holder.qnt".into(),
        module: "holder".into(),
        init: "init".into(),
        step: "step".into(),
        invariants: vec![],
        temporal: None,
        constraint: None,
    });
    request.cap_secs = 1;
    request.prior_running_ms = prior_running_ms;
    fs::write(job.join("exec.json"), serde_json::to_vec(&request).unwrap()).unwrap();
    crate::exec(&job, &engines).unwrap();
    if prior_running_ms < 1_000 {
        assert!(job.join("state/prepare-started").exists());
    }
    assert!(!job.join("state/checker-started").exists());
    serde_json::from_slice(&fs::read(job.join("state/facts.json")).unwrap()).unwrap()
}

#[test]
fn quint_preparation_past_its_cap_is_stopped() {
    let facts = capped_quint_preparation(1_000);
    assert!(facts.cap_exhausted);
    assert_eq!(facts.pause_kind, Some(crate::PauseKind::Cap));
}

#[test]
fn quint_preparation_crosses_its_cap_while_running() {
    let facts = capped_quint_preparation(0);
    assert!(facts.elapsed_ms >= 1_000);
    assert!(facts.cap_exhausted);
    assert_eq!(facts.pause_kind, Some(crate::PauseKind::Cap));
    assert!(facts.tla.checkpoint.is_none());
}

#[test]
fn a_stopped_preparation_settles_with_reason_cap_and_the_existing_error() {
    let facts = capped_quint_preparation(1_000);
    let pause = crate::lifecycle::cap_stop(&facts, 30_000);
    let (outcome, end) = crate::lifecycle::checkpoint_end(
        &crate::retention_tests::attempt(),
        None,
        crate::Outcome::Paused(pause),
        false,
    );
    assert_eq!(end.reason, crate::EndReason::Cap);
    assert!(
        crate::lifecycle::end_line(&crate::retention_tests::attempt(), &end).contains("reason=cap")
    );
    assert_eq!(
        outcome,
        crate::Outcome::Error("cap reached but no complete checkpoint was retained".into())
    );
}

#[test]
fn quint_preparation_inside_its_cap_is_not_stopped() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let engines = root.path().join("engines");
    let job = root.path().join("job");
    fs::create_dir_all(&engines).unwrap();
    fs::create_dir_all(job.join("model")).unwrap();
    fs::write(engines.join("tlx.rev"), "abc").unwrap();
    fs::write(
        engines.join("quint.rev"),
        "8f5ca049111972f3cb64e7b4e5c18e71275b4dd3",
    )
    .unwrap();
    fs::write(engines.join("apalache.version"), "0.62.4").unwrap();
    fs::write(engines.join("quint"), "#!/bin/sh\nsleep 0.2\nmkdir -p state/emit\necho compiled >> state/compiles\ntouch state/emit/holder_Quint.tla\nprintf 'INIT q_init\\nINVARIANT q_inv\\nINVARIANT q_inv_Safe\\n' > state/emit/holder_Quint.cfg\n").unwrap();
    fs::write(
        engines.join("tlx"),
        "#!/bin/sh\necho 'Progress(3) at now: 10 states generated, 8 distinct states found, 2 states left on queue.'\n",
    )
    .unwrap();
    for program in ["quint", "tlx"] {
        fs::set_permissions(engines.join(program), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut request = request();
    request.identity =
        "tlx abc; quint 8f5ca049111972f3cb64e7b4e5c18e71275b4dd3; apalache 0.62.4".into();
    request.spec = "holder_Quint".into();
    request.cap_secs = 30;
    request.quint = Some(crate::QuintPrepare {
        model: "holder.qnt".into(),
        module: "holder".into(),
        init: "init".into(),
        step: "step".into(),
        invariants: vec!["Safe".into()],
        temporal: None,
        constraint: None,
    });
    fs::write(job.join("exec.json"), serde_json::to_vec(&request).unwrap()).unwrap();
    crate::exec(&job, &engines).unwrap();
    crate::exec(&job, &engines).unwrap();
    assert_eq!(
        fs::read_to_string(job.join("state/compiles")).unwrap(),
        "compiled\n"
    );
    assert_eq!(
        fs::read_to_string(job.join("state/emit/holder_Quint.cfg")).unwrap(),
        "INIT q_init\nINVARIANT q_inv_Safe\n"
    );
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(job.join("state/facts.json")).unwrap()).unwrap();
    assert_eq!(facts.exit_status, Some(0));
    let _series = crate::series::Series::open(&job.join("state/series"), 1000).unwrap();
    let records: Vec<_> = crate::series::read_facts(&job.join("state/series.facts.jsonl"))
        .unwrap()
        .into_iter()
        .map(|f| match f {
            crate::RunnerFact::Level { record, .. } => record,
        })
        .collect();
    assert_eq!(records.last().unwrap().counts.depth, 3);
    assert_eq!(records.last().unwrap().counts.distinct, 8);
}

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
        let facts: crate::ExecFacts =
            serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap())
                .unwrap();
        assert_eq!(facts.tla.checkpoint.is_some(), retained);
    }
}

#[test]
fn tla_expired_cap_allows_checkpoint_grace_when_the_engine_starts() {
    use std::{fs, process::Command, time::Duration};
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
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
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
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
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

#[test]
fn tla_grace_without_checkpoint_is_explicit_and_a_verdict_wins() {
    use std::{fs, process::Command, time::Duration};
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
        let facts: crate::ExecFacts =
            serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap())
                .unwrap();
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
    use std::{fs, process::Command, time::Duration};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut request = request();
    request.engine = Engine::Tlc;
    request.cap_secs = 0;
    let mut command = Command::new("sh");
    command.args(["-c", "mkdir -p state/scratch/tlc; touch state/scratch/tlc/queue.chkpt; echo 'Checkpointing of run'; sleep 0.2; exit 0"]);
    crate::supervisor::supervise_with_grace(&request, root.path(), &mut command, Duration::ZERO)
        .unwrap();
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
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
    command.args(["-c", include_str!("../../../fixtures/layout-restart.sh")]);
    crate::supervisor::supervise(&request, root.path(), &mut command).unwrap();
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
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

#[test]
fn supervisor_records_progress_while_checker_runs() {
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Progress(1) at now: 10 states generated, 5 distinct states found, 3 states left on queue.'; sleep 0.2; echo 'Progress(3) at now: 30 states generated, 15 distinct states found, 7 states left on queue.'; echo '  accounted at search end  1.5 MiB'; sleep 0.2"]);
    crate::supervisor::supervise(&request(), root.path(), &mut command).unwrap();
    let _series = crate::series::Series::open(&root.path().join("state/series"), 1000).unwrap();
    let rows: Vec<_> = crate::series::read_facts(&root.path().join("state/series.facts.jsonl"))
        .unwrap()
        .into_iter()
        .map(|f| match f {
            crate::RunnerFact::Level { record, .. } => record,
        })
        .collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        (rows[1].from_depth, rows[1].to_depth, rows[1].size),
        (2, 3, 10)
    );
    assert!(rows[1].running_ms > rows[0].running_ms);
    assert_eq!(rows[2].resources.engine_accounted, Some(1_572_864));
    assert!(
        fs::metadata(root.path().join("state/series.facts.jsonl"))
            .unwrap()
            .len()
            > 0
    );
}

#[test]
fn tlc_levels_are_recorded_once_a_minute_and_flagged_coarse() {
    use std::process::Command;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut tlc = request();
    tlc.engine = Engine::Tlc;
    // TLC's minute lines carry a timestamp and rates, and one can span several levels.
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Progress(2) at 2026-11-17 10:00:00: 1,234 states generated (5,678 s/min), 456 distinct states found (789 ds/min), 12 states left on queue.'; sleep 0.2; echo 'Progress(7) at 2026-11-17 10:01:00: 9,000 states generated (7,766 s/min), 3,000 distinct states found (2,544 ds/min), 40 states left on queue.'; sleep 0.2"]);
    crate::supervisor::supervise(&tlc, root.path(), &mut command).unwrap();
    let rows = series_rows(root.path());
    let levels: Vec<_> = rows.iter().filter(|row| row.kind == "level").collect();
    assert_eq!(levels.len(), 2);
    assert_eq!(
        (levels[1].from_depth, levels[1].to_depth, levels[1].size),
        (3, 7, 2544)
    );
    assert!(rows
        .iter()
        .all(|row| row.resolution_ms == 60_000 && row.coarse));
    // tlx without a profiling report still records fine progress and resources.
    let finer = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = finer.path().join("state/scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    std::fs::write(scratch.join("queue"), b"data").unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Progress(1) at now: 10 states generated, 5 distinct states found, 3 states left on queue.'"]);
    crate::supervisor::supervise(&request(), finer.path(), &mut command).unwrap();
    let rows = series_rows(finer.path());
    let [level] = rows.as_slice() else {
        panic!("expected one level row, got {rows:?}");
    };
    assert_eq!(level.kind, "level");
    assert_eq!(level.resolution_ms, 10_000);
    assert!(!level.coarse);
    assert_eq!(level.counts.distinct, 5);
    assert_eq!(level.resources.disk_bytes, 4);
    assert_eq!(level.resources.engine_accounted, None);
}

fn series_rows(root: &Path) -> Vec<crate::LevelRecord> {
    crate::series::read_facts(&root.join("state/series.facts.jsonl"))
        .unwrap()
        .into_iter()
        .map(|f| match f {
            crate::RunnerFact::Level { record, .. } => record,
        })
        .collect()
}

#[test]
fn supervisor_records_heartbeat_during_a_long_level() {
    use std::process::Command;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    // A one-second heartbeat and a two-second level, not ten and eleven.
    crate::supervisor::SHORT_HEARTBEAT.set(Some(std::time::Duration::from_secs(1)));
    let mut request = request();
    request.cap_secs = 30;
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Progress(1) at now: 10 states generated, 5 distinct states found, 3 states left on queue.'; sleep 2"]);
    crate::supervisor::supervise(&request, root.path(), &mut command).unwrap();
    let rows: Vec<_> = crate::series::read_facts(&root.path().join("state/series.facts.jsonl"))
        .unwrap()
        .into_iter()
        .map(|f| match f {
            crate::RunnerFact::Level { record, .. } => record,
        })
        .collect();
    assert!(rows
        .iter()
        .any(|row| row.kind == "heartbeat" && row.running_ms >= 1_000));
}

#[test]
fn supervisor_resumes_the_prior_series() {
    use std::{fs, process::Command};
    let first = tempfile::tempdir_in("../../tmp").unwrap();
    let mut initial = request();
    initial.cap_secs = 0;
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Progress(1) at now: 10 states generated, 5 distinct states found, 3 states left on queue.'; mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; echo 'Checkpointing completed.'; exec sleep 5"]);
    crate::supervisor::supervise(&initial, first.path(), &mut command).unwrap();
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(first.path().join("state/facts.json")).unwrap()).unwrap();
    assert!(facts.cap_exhausted);
    let mut failed_resume =
        crate::series::Series::open(&first.path().join("state/series"), 1000).unwrap();
    failed_resume
        .resume(facts.elapsed_ms.saturating_add(1), 10_000)
        .unwrap();
    let prior_levels: Vec<_> =
        crate::series::read_facts(&first.path().join("state/series.facts.jsonl"))
            .unwrap()
            .into_iter()
            .map(|f| match f {
                crate::RunnerFact::Level { record, .. } => record,
            })
            .collect();
    // A resumed attempt starts in a fresh directory: the checkpoint carries no spool, and the
    // coordinator hands the earlier attempts' series back as `prior_levels`.
    let second = tempfile::tempdir_in("../../tmp").unwrap();
    let mut resumed = request();
    resumed.prior_levels = prior_levels.clone();
    resumed.prior_running_ms = facts.elapsed_ms.saturating_add(2);
    resumed.recovery = Some(crate::Recovery {
        cpus: 1,
        fingerprint: None,
    });
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 0.1; echo 'Progress(3) at now: 30 states generated, 15 distinct states found, 7 states left on queue.'; sleep 0.1"]);
    crate::supervisor::supervise(&resumed, second.path(), &mut command).unwrap();
    let facts = crate::series::read_facts(&second.path().join("state/series.facts.jsonl")).unwrap();
    let rows: Vec<_> = facts
        .iter()
        .map(|f| match f {
            crate::RunnerFact::Level { sequence, record } => (*sequence, record),
        })
        .collect();
    // This attempt reports only its own records, numbered from 1; the earlier attempts' stay with
    // the coordinator, so nothing is reported twice.
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].0, rows[0].1.kind.as_str()), (1, "resume"));
    assert_eq!(rows[0].1.counts.depth, 1);
    assert_eq!(rows[1].0, 2);
    assert_eq!(
        (rows[1].1.from_depth, rows[1].1.to_depth, rows[1].1.size),
        (2, 3, 10)
    );
    let before = prior_levels.last().unwrap().running_ms;
    assert!(rows[0].1.running_ms >= before);
    assert!(rows[1].1.running_ms > before);
}

#[test]
fn supervisor_refuses_an_unwritable_database_before_starting_the_checker() {
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir_all(root.path().join("state/series.facts.jsonl")).unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "touch checker-started"]);
    assert!(crate::supervisor::supervise(&request(), root.path(), &mut command).is_err());
    crate::clock::sleep_blocking(std::time::Duration::from_millis(100));
    assert!(!root.path().join("checker-started").exists());
}

#[test]
fn supervisor_stops_the_checker_if_recording_fails() {
    use std::{process::Command, time::Duration};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut command = Command::new("sh");
    // The spool opens fine; the checker then makes it unwritable before its first progress line.
    command.args(["-c", "touch checker-ran; mkdir state/series.facts.jsonl; echo 'Progress(1) at now: 1 states generated, 1 distinct states found, 1 states left on queue.'; sleep 0.3; touch checker-continued"]);
    assert!(crate::supervisor::supervise(&request(), root.path(), &mut command).is_err());
    crate::clock::sleep_blocking(Duration::from_millis(400));
    assert!(root.path().join("checker-ran").exists());
    assert!(!root.path().join("checker-continued").exists());
}

#[test]
fn tla_cap_waits_for_the_next_complete_checkpoint() {
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut request = request();
    request.cap_secs = 1;
    request.prior_running_ms = 1000;
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 0.2; mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; echo 'Checkpointing completed.'; exec sleep 5"]);
    crate::supervisor::supervise(&request, root.path(), &mut command).unwrap();
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
    assert!(facts.cap_exhausted);
    assert_eq!(facts.tla.checkpoint, Some("snapshot-1".into()));
    assert!(facts.elapsed_ms >= 200);
}

#[test]
fn tla_supervisor_records_engine_facts_and_checkpoints() {
    use crate::supervisor::{supervise, ExecFacts};
    use std::{fs, process::Command};
    fs::create_dir_all("../../tmp").unwrap();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; echo 'Error: Invariant Safety is violated.'; echo '5 states generated, 3 distinct states found, 1 states left on queue.'; exit 12"]);
    supervise(&request(), root.path(), &mut command).unwrap();
    let facts: ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
    assert_eq!(facts.exit_status, Some(12));
    assert!(!facts.cap_exhausted);
    assert_eq!(facts.tla.checkpoint, Some("snapshot-1".into()));
    assert_eq!(facts.tla.counts.unwrap().distinct, 3);
    assert_eq!(
        crate::settle_tla(
            facts.exit_status,
            &wrq_core::Expectation::Fail("Safety".into()),
            &facts.tla
        ),
        crate::Outcome::Passed
    );
    fs::remove_dir_all(root.path().join("state")).unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "echo OutOfMemoryError >&2; exit 255"]);
    supervise(&request(), root.path(), &mut command).unwrap();
    let facts: ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
    assert!(facts.tla.out_of_memory);
    assert!(facts.tla.checkpoint.is_none());
}

#[test]
fn tlc_publishes_during_a_running_attempt() {
    use std::{
        fs,
        process::Command,
        time::{Duration, Instant},
    };
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("scratch/tlc-run")).unwrap();
    fs::write(state.join("scratch/tlc-run/queue.chkpt"), "durable").unwrap();
    let path = root.path().to_path_buf();
    let task = std::thread::spawn(move || {
        let mut request = request();
        request.engine = Engine::Tlc;
        request.cap_secs = 300;
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "echo 'Checkpointing completed.'; while [ ! -f state/release ]; do sleep 0.05; done",
        ]);
        crate::supervisor::supervise_started(
            &request,
            &path,
            &mut command,
            Instant::now().checked_sub(Duration::from_secs(60)).unwrap(),
            false,
            Duration::ZERO,
            crate::supervisor_tlc_snapshot::INTERVAL,
        )
        .unwrap();
    });
    let started = Instant::now();
    while !state.join("tlc-snapshot.json").exists() {
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "live publication timed out"
        );
        crate::clock::sleep_blocking(Duration::from_millis(10));
    }
    assert_eq!(
        fs::read_to_string(state.join("snapshot-1/queue.chkpt")).unwrap(),
        "durable"
    );
    fs::write(state.join("release"), "").unwrap();
    task.join().unwrap();
}

#[test]
fn tlc_failed_first_publication_keeps_legacy_checkpoint_at_cap() {
    use crate::supervisor::{supervise, ExecFacts};
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("scratch/tlc-run")).unwrap();
    fs::write(state.join("scratch/tlc-run/queue.chkpt"), "checkpoint").unwrap();
    let mut short = request();
    short.engine = Engine::Tlc;
    short.cap_secs = 0;
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "mkdir state/tlc-snapshot.new.1; echo 'Checkpointing completed.'; exec sleep 5",
    ]);
    supervise(&short, root.path(), &mut command).unwrap();
    let facts: ExecFacts =
        serde_json::from_slice(&fs::read(state.join("facts.json")).unwrap()).unwrap();
    assert!(facts.cap_exhausted);
    assert_eq!(facts.tla.checkpoint, Some("scratch/tlc-run".into()));
    assert!(facts.cap_reason.unwrap().contains("scratch/tlc-run"));
}

#[test]
fn tlc_publication_retains_checkpoint_at_stop() {
    use crate::supervisor::{supervise, ExecFacts};
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir_all(root.path().join("state/scratch/tlc-run")).unwrap();
    fs::write(root.path().join("state/scratch/tlc-run/queue.chkpt"), "").unwrap();
    let mut short = request();
    short.engine = Engine::Tlc;
    short.cap_secs = 0;
    let mut command = Command::new("sh");
    command.args(["-c", "echo 'Checkpointing completed.'; exec sleep 5"]);
    supervise(&short, root.path(), &mut command).unwrap();
    let facts: ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
    assert!(facts.cap_exhausted);
    assert_eq!(facts.signal, Some(9));
    assert_eq!(facts.tla.checkpoint, Some("snapshot-1".into()));
    assert!(root.path().join("state/tlc-snapshot.json").exists());
    assert!(root.path().join("state/snapshot-1/queue.chkpt").exists());
}

#[test]
fn autosymmetry_flag_is_only_sent_to_tlx_when_disabled() {
    for (engine, enabled, expected) in [
        (Engine::Tlx, true, 0),
        (Engine::Tlx, false, 1),
        (Engine::Tlc, false, 0),
    ] {
        let mut wire = serde_json::to_value(request()).unwrap();
        wire["engine"] = serde_json::to_value(engine).unwrap();
        wire["autosymmetry"] = enabled.into();
        let exec = serde_json::from_value(wire).unwrap();
        let (_, args) = engine_command(&exec, Path::new("/job"), &[]);
        assert_eq!(
            args.iter().filter(|arg| *arg == "-noautosymmetry").count(),
            expected
        );
    }
}

#[test]
fn autosymmetry_omitted_preserves_the_legacy_tlx_command() {
    let wire = serde_json::json!({
        "engine": "tlx", "spec": "Tiny", "options": [], "cpus": 4,
        "memory_mib": 20480, "cap_secs": 300, "identity": "tlx pinned"
    });
    let exec = serde_json::from_value(wire).unwrap();
    let (program, args) = engine_command(&exec, Path::new("/job"), &[]);
    assert_eq!(program, "tlx");
    assert_eq!(
        args,
        [
            "check",
            "/job/model/Tiny.tla",
            "-config",
            "/job/model/job.cfg",
            "-workers",
            "4",
            "-maxmem",
            "20480M",
            "-metadir",
            "/job/state/scratch",
            "-checkpoint",
            "1",
            "-progress"
        ]
    );
}

#[test]
fn tla_command_matches_admitted_resources() {
    let request = ExecRequest {
        quint: None,
        prior_levels: Vec::new(),
        prior_running_ms: 0,
        recovery: None,
        engine: Engine::Tlx,
        autosymmetry: true,
        spec: "Tiny".into(),
        options: vec!["-deadlock".into()],
        cpus: 4,
        memory_mib: 20480,
        cap_secs: 300,
        disk_cap_bytes: None,
        identity: "tlx pinned".into(),
        simulate: None,
        continue_on_error: false,
        coverage: None,
        env: std::collections::BTreeMap::new(),
    };
    let (program, args) = engine_command(&request, Path::new("/job"), &["/job/lib/2".into()]);
    assert_eq!(program, "tlx");
    assert_eq!(
        args,
        [
            "check",
            "/job/model/Tiny.tla",
            "-config",
            "/job/model/job.cfg",
            "-workers",
            "4",
            "-maxmem",
            "20480M",
            "-metadir",
            "/job/state/scratch",
            "-checkpoint",
            "1",
            "-progress",
            "-I",
            "/job/lib/2",
            "-deadlock"
        ]
    );
    let mut resumed = request;
    resumed.recovery = Some(crate::Recovery {
        cpus: 2,
        fingerprint: Some(19),
    });
    resumed.engine = Engine::Tlc;
    let (_, args) = engine_command(&resumed, Path::new("/job"), &[]);
    assert!(args.windows(2).any(|pair| pair == ["-workers", "2"]));
    assert!(args.windows(2).any(|pair| pair == ["-fp", "19"]));
    assert!(args
        .windows(2)
        .any(|pair| pair == ["-recover", "/job/state/recover"]));
    resumed.engine = Engine::Tlx;
    let (_, args) = engine_command(&resumed, Path::new("/job"), &[]);
    assert!(args.windows(2).any(|pair| pair == ["-workers", "4"]));
    assert!(!args.contains(&"-fp".into()));
}

/// The minutes after `-checkpoint` in an engine command.
fn checkpoint_flag(cap_secs: u64) -> u64 {
    let request = ExecRequest {
        cap_secs,
        ..request()
    };
    let (_, args) = engine_command(&request, Path::new("/job"), &[]);
    let at = args.iter().position(|a| a == "-checkpoint").unwrap();
    args[at + 1].parse().unwrap()
}

#[test]
fn the_checkpoint_interval_follows_the_size_cap() {
    // The built-in sizes: small 5 minutes, medium 30, big 3 hours.
    for (cap_secs, minutes) in [
        (0, 1),
        (60, 1),
        (300, 1),
        (1800, 6),
        (3 * 3600, 10),
        // Rounded to whole minutes: a fifth of 7 minutes is 84 s, of 8 minutes 96 s.
        (7 * 60, 1),
        (8 * 60, 2),
    ] {
        assert_eq!(checkpoint_flag(cap_secs), minutes, "cap {cap_secs}s");
    }
    // tlc takes the same flag.
    let tlc = ExecRequest {
        engine: Engine::Tlc,
        cap_secs: 1800,
        ..request()
    };
    let (_, args) = engine_command(&tlc, Path::new("/job"), &[]);
    assert!(args.windows(2).any(|pair| pair == ["-checkpoint", "6"]));
}

#[test]
fn the_interval_never_exceeds_ten_minutes() {
    for cap_secs in [3000, 3600, 36 * 60, 24 * 3600, u64::MAX] {
        let minutes = checkpoint_flag(cap_secs);
        assert!((1..=10).contains(&minutes), "cap {cap_secs}s: {minutes}");
    }
    assert_eq!(checkpoint_flag(u64::MAX), 10);
}

#[test]
fn the_grace_is_one_interval_plus_a_minute_to_write() {
    use crate::supervisor::checkpoint_grace;
    use std::time::Duration;
    assert_eq!(checkpoint_grace(300), Duration::from_mins(2));
    assert_eq!(checkpoint_grace(1800), Duration::from_mins(7));
    assert_eq!(checkpoint_grace(10 * 3600), Duration::from_mins(11));
}

#[test]
fn a_small_job_gets_more_than_one_checkpoint_before_its_cap() {
    use crate::supervisor::{checkpoint_grace, checkpoint_interval};
    // A fake engine writes a checkpoint at each interval of its command line.
    let checkpoints_before = |cap_secs: u64| {
        let interval = checkpoint_flag(cap_secs) * 60;
        assert_eq!(interval, checkpoint_interval(cap_secs).as_secs());
        cap_secs / interval
    };
    assert!(checkpoints_before(300) >= 4, "small");
    assert!(checkpoints_before(1800) >= 4, "medium");
    assert!(checkpoints_before(3 * 3600) >= 4, "big");
    // And the wait after the cap covers the next one, written.
    assert!(checkpoint_grace(300) > checkpoint_interval(300));
}

#[test]
fn a_small_job_reaching_its_cap_pauses_with_a_retained_checkpoint() {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let engines = root.path().join("engines");
    let job = root.path().join("job");
    fs::create_dir_all(&engines).unwrap();
    fs::create_dir_all(job.join("model")).unwrap();
    fs::write(engines.join("tlx.rev"), "abc").unwrap();
    // The fake engine takes a checkpoint every `-checkpoint` "minutes", a minute lasting 0.3 s.
    fs::write(
        engines.join("tlx"),
        "#!/bin/sh\nwhile [ \"$1\" != -checkpoint ]; do shift; done\nwhile :; do\n  sleep \"$(( $2 * 3 ))e-1\"\n  rm -rf state/scratch/checkpoint\n  mkdir -p state/scratch/checkpoint\n  touch state/scratch/checkpoint/MANIFEST\n  echo 'Checkpointing completed.'\ndone\n",
    )
    .unwrap();
    fs::set_permissions(engines.join("tlx"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut request = request();
    request.identity = "tlx abc".into();
    request.cap_secs = 1;
    fs::write(job.join("exec.json"), serde_json::to_vec(&request).unwrap()).unwrap();
    crate::exec(&job, &engines).unwrap();
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(job.join("state/facts.json")).unwrap()).unwrap();
    assert!(facts.cap_exhausted, "{facts:?}");
    assert!(facts.tla.checkpoint.is_some(), "{facts:?}");
    // One "minute" is 0.3 s: the checkpoint right after the 1 s cap came before 2 s. A ten
    // minute interval would take 3 s.
    assert!(facts.elapsed_ms < 2000, "{facts:?}");
    assert!(
        !facts.cap_reason.unwrap().contains("no complete checkpoint"),
        "the engine checkpointed several times before the cap"
    );
}

#[test]
fn tlx_command_asks_for_progress_with_a_ten_second_heartbeat() {
    use crate::supervisor::{progress_resolution_ms, HEARTBEAT};
    let (_, args) = engine_command(&request(), Path::new("/job"), &[]);
    assert!(args.contains(&"-progress".into()), "{args:?}");
    let (_, tlc) = engine_command(
        &ExecRequest {
            engine: Engine::Tlc,
            ..request()
        },
        Path::new("/job"),
        &[],
    );
    assert!(!tlc.contains(&"-progress".into()), "{tlc:?}");
    // tlx prints progress every ten seconds with `-progress`, and the supervisor's heartbeat is
    // the same ten seconds, so a level time is known to about that.
    assert_eq!(HEARTBEAT, std::time::Duration::from_secs(10));
    assert_eq!(progress_resolution_ms(Engine::Tlx), 10_000);
    assert_eq!(progress_resolution_ms(Engine::Tlc), 60_000);
}

#[test]
fn tla_expansion_uses_admission_and_configuration_timeout() {
    use wrq_core::{Admission, JobFile, JobId, SizeSpec, TlaInput};
    let file = JobFile::parse("[jobs.check]\nkind='tla'\nspec='Tiny'\ntimeout='90s'\ncfgs=[{name='fail.cfg',engine='tlc',timeout='10s'}, {name='long.cfg',autosymmetry=false}]\n").unwrap();
    let expansion = crate::expand_tla(
        "check",
        file.tla("check").unwrap().unwrap(),
        &TlaInput {
            configuration: "fail.cfg".into(),
            size: None,
            identity: "tlc jars".into(),
        },
        &Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: JobId::new("a"),
            cpus: vec![3, 4],
            memory_mib: 512,
            borrowed: vec![],
            tests_pool: None,
        },
        &SizeSpec {
            cpus: 2,
            memory_mib: 512,
            time_cap_secs: 30,
            may_borrow: false,
            disk_cap_mib: None,
        },
    )
    .unwrap();
    assert!(expansion.job.scratch);
    assert_eq!(expansion.exec.engine, Engine::Tlc);
    assert_eq!(expansion.exec.cap_secs, 10);
    assert_eq!(expansion.job.resources.memory.bytes(), 512 << 20);
    assert_eq!(expansion.job.resources.cpus, 2);
    assert_eq!(
        expansion.job.command,
        ["wrq", "exec", "/job", "--engines", "/opt/wrq"]
    );
    assert!(expansion.compose.contains("working_dir: /job"));
    let mut request = expansion.exec;
    let (_, args) = engine_command(&request, Path::new("/job"), &[]);
    assert!(args.contains(&"-Xmx358m".into()));
    assert!(!args.contains(&"-stats".into()));
    request.engine = Engine::Tlx;
    let (program, args) = engine_command(&request, Path::new("/job"), &[]);
    assert_eq!(program, "tlx");
    assert!(!args.contains(&"-stats".into()), "{args:?}");
    let long = crate::expand_tla(
        "check",
        file.tla("check").unwrap().unwrap(),
        &TlaInput {
            configuration: "long.cfg".into(),
            size: None,
            identity: "tlx pinned".into(),
        },
        &Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: JobId::new("long"),
            cpus: vec![3, 4],
            memory_mib: 512,
            borrowed: vec![],
            tests_pool: None,
        },
        &SizeSpec {
            cpus: 2,
            memory_mib: 512,
            time_cap_secs: 30,
            may_borrow: false,
            disk_cap_mib: None,
        },
    )
    .unwrap();
    assert_eq!(
        long.exec.cap_secs, 90,
        "an explicit timeout overrides the size default"
    );
    let (_, args) = engine_command(&long.exec, Path::new("/job"), &[]);
    assert!(args.contains(&"-noautosymmetry".into()));
}

#[test]
fn a_pause_request_stops_the_engine_at_its_next_checkpoint() {
    use std::{fs, process::Command};
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut request = request();
    request.cap_secs = 3600;
    fs::create_dir_all(root.path().join("state")).unwrap();
    fs::write(
        root.path()
            .join("state")
            .join(crate::controls::PAUSE_REQUEST),
        "",
    )
    .unwrap();
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 0.2; mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; echo 'Checkpointing completed.'; exec sleep 5"]);
    crate::supervisor::supervise(&request, root.path(), &mut command).unwrap();
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap()).unwrap();
    assert!(
        facts.cap_exhausted,
        "a pause is a cap that is already reached"
    );
    assert!(facts.cap_reason.unwrap().starts_with("paused on request; "));
    assert_eq!(facts.pause_kind, Some(crate::PauseKind::Requested));
    assert!(facts.elapsed_ms < 3000, "it did not wait for the cap");
}

/// A run that reaches its cap and is asked to pause before its checkpoint, and one asked to pause
/// and then reaching its cap before its checkpoint, end as the first of the two that happened.
#[test]
fn the_first_of_a_pause_request_and_the_cap_names_the_stop() {
    use std::{fs, process::Command};
    let checkpoint = "mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; \
                      echo 'Checkpointing completed.'; exec sleep 5";
    for (cap_secs, script, kind, text) in [
        (
            0,
            format!("sleep 0.3; touch state/pause.request; sleep 0.3; {checkpoint}"),
            crate::PauseKind::Cap,
            "at its 0s cap; ",
        ),
        (
            1,
            format!("touch state/pause.request; sleep 1.6; {checkpoint}"),
            crate::PauseKind::Requested,
            "paused on request; ",
        ),
    ] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut request = request();
        request.cap_secs = cap_secs;
        fs::create_dir_all(root.path().join("state")).unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", &script]);
        crate::supervisor::supervise(&request, root.path(), &mut command).unwrap();
        let facts: crate::ExecFacts =
            serde_json::from_slice(&fs::read(root.path().join("state/facts.json")).unwrap())
                .unwrap();
        assert!(facts.cap_exhausted);
        assert_eq!(facts.pause_kind, Some(kind), "{script}");
        assert!(facts.cap_reason.unwrap().starts_with(text), "{script}");
    }
}

/// Run a Quint job through `expand_quint` and `exec` with a fake engine; return its settled outcome
/// and the facts. The fake `tlx` records its arguments in `state/args` and then runs `tlx_body`.
fn fake_quint_run(extra: &str, tlx_body: &str) -> (crate::Outcome, crate::ExecFacts, String) {
    use std::{fs, os::unix::fs::PermissionsExt};
    let file = wrq_core::JobFile::parse(&format!("[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']\n{extra}")).unwrap();
    let job = file.quint("q").unwrap().unwrap();
    let mut expansion = deadlock_expansion(extra);
    expansion.exec.identity =
        "tlx abc; quint 8f5ca049111972f3cb64e7b4e5c18e71275b4dd3; apalache 0.62.4".into();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let engines = root.path().join("engines");
    let dir = root.path().join("job");
    fs::create_dir_all(&engines).unwrap();
    fs::create_dir_all(dir.join("model")).unwrap();
    fs::write(engines.join("tlx.rev"), "abc").unwrap();
    fs::write(
        engines.join("quint.rev"),
        "8f5ca049111972f3cb64e7b4e5c18e71275b4dd3",
    )
    .unwrap();
    fs::write(engines.join("apalache.version"), "0.62.4").unwrap();
    fs::write(engines.join("quint"), "#!/bin/sh\nmkdir -p state/emit\ntouch state/emit/holder_Quint.tla\nprintf 'INIT q_init\\nINVARIANT q_inv_Safe\\n' > state/emit/holder_Quint.cfg\n").unwrap();
    fs::write(
        engines.join("tlx"),
        format!("#!/bin/sh\necho \"$@\" > state/args\n{tlx_body}\n"),
    )
    .unwrap();
    for program in ["quint", "tlx"] {
        fs::set_permissions(engines.join(program), fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(
        dir.join("exec.json"),
        serde_json::to_vec(&expansion.exec).unwrap(),
    )
    .unwrap();
    crate::exec(&dir, &engines).unwrap();
    let facts: crate::ExecFacts =
        serde_json::from_slice(&fs::read(dir.join("state/facts.json")).unwrap()).unwrap();
    let outcome =
        crate::tla_result::settle_tla(facts.exit_status, &job.checker_expectation(), &facts.tla);
    let args = fs::read_to_string(dir.join("state/args")).unwrap();
    (outcome, facts, args)
}

/// A fake `tlx` for a model that ends in a state with no step: it reports the deadlock (exit 11,
/// as tlx does) unless it is given `-deadlock`.
const DEADLOCKING_TLX: &str =
    "case \" $* \" in *\" -deadlock \"*) exit 0;; esac\necho 'Error: Deadlock reached.'\nexit 11";

#[test]
fn a_quint_job_without_tlc_opts_reports_the_deadlock() {
    let (outcome, facts, args) = fake_quint_run("", DEADLOCKING_TLX);
    assert!(!args.contains("-deadlock"), "{args}");
    assert_eq!(outcome, crate::Outcome::Unexpected);
    assert_eq!(facts.tla.errors, ["Error: Deadlock reached."]);
}

#[test]
fn tlc_opts_deadlock_passes_the_flag_to_the_checker() {
    let (outcome, facts, args) = fake_quint_run("tlc_opts=['-deadlock']", DEADLOCKING_TLX);
    assert_eq!(args.matches("-deadlock").count(), 1, "{args}");
    assert_eq!(outcome, crate::Outcome::Passed);
    assert_eq!(facts.tla.errors, [] as [String; 0]);
}

#[test]
fn an_invariant_violation_still_fails_with_tlc_opts_deadlock() {
    let violated = "echo 'Error: Invariant q_inv_Safe is violated.'\nexit 12";
    let (outcome, facts, args) = fake_quint_run("tlc_opts=['-deadlock']", violated);
    assert!(args.contains("-deadlock"), "{args}");
    assert_eq!(outcome, crate::Outcome::Unexpected);
    assert_eq!(
        facts.tla.errors,
        ["Error: Invariant q_inv_Safe is violated."]
    );
    // The violation is still the verdict a `must_fail` names.
    let (outcome, _, _) = fake_quint_run("tlc_opts=['-deadlock']\nmust_fail='Safe'", violated);
    assert_eq!(outcome, crate::Outcome::Passed);
}

fn deadlock_expansion(extra: &str) -> crate::TlaExpansion {
    let file = wrq_core::JobFile::parse(&format!("[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']\n{extra}")).unwrap();
    crate::expand_quint(
        "q",
        file.quint("q").unwrap().unwrap(),
        &wrq_core::TlaInput {
            configuration: "holder.qnt".into(),
            size: None,
            identity: String::new(),
        },
        &wrq_core::Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: wrq_core::JobId::new("q"),
            cpus: vec![0],
            borrowed: vec![],
            memory_mib: 512,
            tests_pool: None,
        },
        &wrq_core::SizeSpec {
            cpus: 1,
            memory_mib: 512,
            time_cap_secs: 30,
            may_borrow: false,
            disk_cap_mib: None,
        },
    )
    .unwrap()
}

#[test]
fn engine_command_emits_tlc_simulate_continue_and_coverage_flags() {
    let mut req = request();
    req.engine = wrq_core::Engine::Tlc;
    req.simulate = Some(wrq_core::Simulate {
        depth: Some(100),
        num: Some(5000),
        seed: Some(7),
    });
    req.continue_on_error = true;
    req.coverage = Some(5);
    let (program, args) = crate::engine_command(&req, Path::new("/job"), &[]);
    assert_eq!(program, "java");
    assert!(!args.iter().any(|a| a == "-checkpoint"), "args: {args:?}");
    assert!(args.windows(2).any(|w| w == ["-simulate", "num=5000"]));
    assert!(args.windows(2).any(|w| w == ["-depth", "100"]));
    assert!(args.windows(2).any(|w| w == ["-seed", "7"]));
    assert!(args.iter().any(|a| a == "-continue"));
    assert!(args.windows(2).any(|w| w == ["-coverage", "5"]));
}

#[test]
fn supervise_started_runs_tla_engine_in_model_dir_when_present() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("model")).unwrap();
    std::fs::write(dir.path().join("model/sample.ndjson"), "{}\n").unwrap();
    let req = request();
    let mut cmd = std::process::Command::new("pwd");
    crate::supervisor::supervise_started(
        &req,
        dir.path(),
        &mut cmd,
        std::time::Instant::now(),
        false,
        std::time::Duration::from_secs(1),
        std::time::Duration::from_secs(60),
    )
    .unwrap();
    let log = std::fs::read_to_string(dir.path().join("state/engine.log")).unwrap();
    assert!(
        log.trim().ends_with("/model"),
        "expected engine cwd to be model dir, got: {log:?}"
    );
}

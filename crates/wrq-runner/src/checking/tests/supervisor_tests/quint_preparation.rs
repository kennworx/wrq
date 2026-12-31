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

// r[verify jobs.quint-prepare]
#[test]
fn quint_expansion_uses_emitted_wrapper_and_prepare_inputs() {
    let file = wrq_core::JobFile::parse("[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']\nconstraint='now <= 6'").unwrap();
    let expansion = crate::expand_quint(
        "q",
        file.quint("q").unwrap().unwrap(),
        &wrq_core::TlaInput {
            configuration: "holder.qnt".into(),
            size: None,
            identity: "tlx abc; quint c61f2fe6b42eec930d917571e38c8efed1e55250; apalache 0.62.4"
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

// r[verify jobs.quint-prepare]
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

// r[verify jobs.quint-prepare]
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
    let pause = crate::lifecycle::cap_stop(&facts, std::time::Duration::from_secs(30));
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
        "c61f2fe6b42eec930d917571e38c8efed1e55250",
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
        "tlx abc; quint c61f2fe6b42eec930d917571e38c8efed1e55250; apalache 0.62.4".into();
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

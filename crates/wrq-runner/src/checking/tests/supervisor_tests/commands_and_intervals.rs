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

// r[verify jobs.resume-workers]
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

#[test]
fn exec_snapshot_keeps_ordered_inputs_and_rejects_missing_invariants() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("exec.sqlite");
    let input = ExecRequest {
        engine: Engine::Tlc,
        options: vec!["-config".into(), "two words".into(), "-config".into()],
        env: [
            ("NAME".into(), "a=b".into()),
            ("EMPTY".into(), String::new()),
        ]
        .into(),
        simulate: Some(wrq_core::Simulate {
            depth: Some(11),
            num: Some(u64::MAX),
            seed: Some(-7),
        }),
        continue_on_error: true,
        coverage: Some(3),
        disk_cap_bytes: Some(u64::MAX),
        quint: Some(crate::QuintPrepare {
            model: "model/main.qnt".into(),
            module: "Main".into(),
            init: "init".into(),
            step: "step".into(),
            invariants: vec!["Safe".into(), "Alive".into()],
            temporal: Some("Fair".into()),
            constraint: Some("Bound".into()),
        }),
        ..request()
    };
    input.publish(&path).unwrap();
    assert_eq!(ExecRequest::load(&path).unwrap(), input);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute("DELETE FROM invariants WHERE position = 1", [])
        .unwrap();
    assert!(ExecRequest::load(&path).is_err());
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
    assert_eq!(
        checkpoint_grace(Duration::from_mins(5)),
        Duration::from_mins(2)
    );
    assert_eq!(
        checkpoint_grace(Duration::from_mins(30)),
        Duration::from_mins(7)
    );
    assert_eq!(
        checkpoint_grace(Duration::from_hours(10)),
        Duration::from_mins(11)
    );
}

#[test]
fn a_small_job_gets_more_than_one_checkpoint_before_its_cap() {
    use crate::supervisor::{checkpoint_grace, checkpoint_interval};
    use std::time::Duration;
    // A fake engine writes a checkpoint at each interval of its command line.
    let checkpoints_before = |cap_secs: u64| {
        let interval = checkpoint_flag(cap_secs) * 60;
        assert_eq!(
            interval,
            checkpoint_interval(Duration::from_secs(cap_secs)).as_secs()
        );
        cap_secs / interval
    };
    assert!(checkpoints_before(300) >= 4, "small");
    assert!(checkpoints_before(1800) >= 4, "medium");
    assert!(checkpoints_before(3 * 3600) >= 4, "big");
    // And the wait after the cap covers the next one, written.
    let cap = Duration::from_mins(5);
    assert!(checkpoint_grace(cap) > checkpoint_interval(cap));
}

// r[verify jobs.model-time-cap]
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
    request.publish(&job.join("exec.sqlite")).unwrap();
    crate::exec(&job, &engines).unwrap();
    let facts = crate::ExecFacts::load(&job.join("state/facts.sqlite")).unwrap();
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
    use crate::supervisor::{progress_resolution, HEARTBEAT};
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
    assert_eq!(
        progress_resolution(Engine::Tlx),
        std::time::Duration::from_secs(10)
    );
    assert_eq!(
        progress_resolution(Engine::Tlc),
        std::time::Duration::from_secs(60)
    );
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

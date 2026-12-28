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
        "tlx abc; quint c61f2fe6b42eec930d917571e38c8efed1e55250; apalache 0.62.4".into();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let engines = root.path().join("engines");
    let dir = root.path().join("job");
    fs::create_dir_all(&engines).unwrap();
    fs::create_dir_all(dir.join("model")).unwrap();
    fs::write(engines.join("tlx.rev"), "abc").unwrap();
    fs::write(
        engines.join("quint.rev"),
        "c61f2fe6b42eec930d917571e38c8efed1e55250",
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

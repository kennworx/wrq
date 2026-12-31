// r[verify jobs.reboot-checkpoint]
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
        let pause = cap_stop(
            &facts(reason, kind),
            std::time::Duration::from_millis(60_999),
        );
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
            std::time::Duration::from_secs(1)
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
            std::time::Duration::from_secs(1),
        ),
        Outcome::Unexpected
    );
    assert_eq!(
        settle_tla_facts(
            &mk(true, true, vec![], true),
            &wrq_core::Expectation::Pass,
            std::time::Duration::from_secs(1)
        ),
        Outcome::Error("engine ran out of memory".into())
    );
    assert!(matches!(
        settle_tla_facts(
            &mk(true, false, vec![], false),
            &wrq_core::Expectation::Pass,
            std::time::Duration::from_secs(1)
        ),
        Outcome::Paused(_)
    ));
    assert_eq!(
        settle_tla_facts(
            &mk(false, false, vec![], false),
            &wrq_core::Expectation::Pass,
            std::time::Duration::from_secs(1)
        ),
        Outcome::Passed
    );
}

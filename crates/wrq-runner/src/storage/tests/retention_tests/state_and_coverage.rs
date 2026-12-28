/// An ended model check whose container's state directory was copied into the attempt.
fn copied_state(runner: &Runner, attempt: &mut crate::Attempt) -> std::path::PathBuf {
    attempt.id = "j1".into();
    attempt.host = "pve".into();
    attempt.phase = crate::Phase::Ended;
    attempt.expectation = Some(wrq_core::Expectation::Pass);
    let state = runner.directory("j1").join("outputs/state");
    for directory in ["scratch/checkpoint", "recover", "emit"] {
        std::fs::create_dir_all(state.join(directory)).unwrap();
        std::fs::write(state.join(directory).join("big"), "engine state").unwrap();
    }
    for file in ["engine.log", "facts.json", "series.facts.jsonl"] {
        std::fs::write(state.join(file), "small").unwrap();
    }
    state
}

#[test]
fn an_ended_model_checks_cleanup_drops_its_copied_engine_state_and_keeps_its_facts() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut attempt = attempt();
    let state = copied_state(&runner, &mut attempt);
    runner
        .cleanup_with(&Fake::new(true, Vec::new()), &mut attempt)
        .unwrap();
    assert!(attempt.cleaned);
    for directory in ["scratch", "recover", "emit"] {
        assert!(!state.join(directory).exists(), "{directory}");
    }
    for file in ["engine.log", "facts.json", "series.facts.jsonl"] {
        assert!(state.join(file).is_file(), "{file}");
    }
}

#[test]
fn cleanup_leaves_a_still_running_copys_partial_state() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut attempt = attempt();
    let state = copied_state(&runner, &mut attempt);
    attempt.diagnostics.push(
        "state not kept: over the 600 s limit; copy process still running; partial state retained"
            .into(),
    );
    runner
        .cleanup_with(&Fake::new(true, Vec::new()), &mut attempt)
        .unwrap();
    assert!(state.join("scratch/checkpoint/big").exists());
}

#[test]
fn maintenance_drops_the_engine_state_of_an_attempt_cleaned_before_it_existed() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut attempt = attempt();
    let state = copied_state(&runner, &mut attempt);
    attempt.cleaned = true;
    runner
        .cleanup_with(&Fake::new(true, Vec::new()), &mut attempt)
        .unwrap();
    assert!(!state.join("scratch").exists());
    assert!(state.join("facts.json").is_file());
}

#[test]
fn cleanup_keeps_a_container_jobs_declared_outputs_and_a_running_attempts_state() {
    let root = tempfile::tempdir().unwrap();
    let runner = runner_of(&root, ME);
    let mut container = attempt();
    let state = copied_state(&runner, &mut container);
    container.expectation = None;
    runner
        .cleanup_with(&Fake::new(true, Vec::new()), &mut container)
        .unwrap();
    assert!(state.join("scratch").is_dir(), "a container job's output");
    let mut running = attempt();
    copied_state(&runner, &mut running);
    running.phase = crate::Phase::Running;
    runner
        .cleanup_with(&Fake::new(true, Vec::new()), &mut running)
        .unwrap();
    assert!(state.join("scratch").is_dir(), "an attempt still running");
}

fn container(id: &'static str, labels: Value) -> Object {
    Object {
        kind: "container",
        id,
        labels,
    }
}

/// Six accepted starts numbered 1 to 6 in the order of `JOBS`, one old container each, and the
/// owner's `wrq-runner` container, which carries only `wrq.acceptance=33`.
const JOBS: [&str; 6] = ["older", "known", "kept", "stateful", "young", "newer"];

fn accepted_fixture(root: &tempfile::TempDir) -> Vec<Object> {
    for job in JOBS {
        crate::number_start(root.path(), job).unwrap();
    }
    std::fs::write(
        root.path().join("accepted-attempts.json"),
        serde_json::to_vec(&JOBS).unwrap(),
    )
    .unwrap();
    std::fs::write(root.path().join("live-attempts.json"), r#"["known"]"#).unwrap();
    std::fs::write(
        root.path().join("checkpoint-references.json"),
        r#"["kept"]"#,
    )
    .unwrap();
    let mut stateful = attempt();
    stateful.id = "stateful".into();
    crate::attempt_db::save_attempt_to_db(root.path(), &stateful).unwrap();
    let mut objects: Vec<Object> = JOBS
        .iter()
        .map(|job| {
            let id: &'static str = Box::leak(format!("container-{job}").into_boxed_str());
            let mut labels = labels(Some(ME), "pve", job);
            if *job == "young" {
                labels["wrq.created"] = u64::MAX.to_string().into();
            }
            container(id, labels)
        })
        .collect();
    objects.push(container(
        "wrq-runner",
        json!({"wrq.acceptance": "33", "wrq.managed": "true"}),
    ));
    objects
}

#[test]
fn an_unlisted_covered_attempt_without_state_is_swept_after_the_grace() {
    let root = tempfile::tempdir().unwrap();
    let objects = accepted_fixture(&root);
    // Covers numbers 1 to 5: everything but "newer".
    crate::save_coverage(
        root.path(),
        Some(&crate::Coverage {
            instance: ME.into(),
            number: 5,
        }),
    )
    .unwrap();
    let daemon = Fake::new(true, objects);
    runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
    // "newer" is above the coverage; "known" is live, "kept" a checkpoint reference, "stateful" has
    // state, "young" is inside the grace; the owner's container is never touched.
    assert_eq!(daemon.removed(), ["container container-older"]);
}

#[test]
fn without_a_trusted_coverage_every_accepted_attempt_stays_protected() {
    for coverage in [
        None,
        Some(crate::Coverage {
            instance: OTHER.into(),
            number: 100,
        }),
    ] {
        let root = tempfile::tempdir().unwrap();
        let objects = accepted_fixture(&root);
        crate::save_coverage(root.path(), coverage.as_ref()).unwrap();
        let daemon = Fake::new(true, objects);
        runner_of(&root, ME).sweep_with(&daemon, &[]).unwrap();
        assert!(daemon.removed().is_empty(), "{coverage:?}");
    }
}

#[test]
fn maintenance_does_not_evict_an_attempt_with_a_stuck_copy() {
    let _docker = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let runner = Runner {
        config: RunnerConfig {
            host: "pve".into(),
            retention_age: std::time::Duration::ZERO,
            disk_floor: 0,
            ..RunnerConfig::default()
        },
        ..runner_of(&root, ME)
    };
    let mut ended = attempt();
    ended.id = "old".into();
    ended.host = "pve".into();
    ended.phase = crate::Phase::Ended;
    ended.cleaned = true;
    ended.ended_ms = Some(1);
    ended
        .diagnostics
        .push(crate::lifecycle::COPY_STILL_RUNNING.into());
    std::fs::create_dir(root.path().join("old")).unwrap();
    runner.save(&ended).unwrap();
    assert!(runner.prune_attempt("old", 2, || true).unwrap().is_none());
    assert!(runner.has_attempt("old").unwrap());
}

#[test]
fn a_maintenance_pass_keeps_no_attempts_output_and_expiry_keeps_its_facts() {
    let _docker = crate::MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let runner = Runner {
        config: RunnerConfig {
            host: "pve".into(),
            retention_age: std::time::Duration::from_millis(1),
            disk_floor: 0,
            ..RunnerConfig::default()
        },
        ..runner_of(&root, ME)
    };
    let mut ended = attempt();
    ended.id = "old".into();
    ended.host = "pve".into();
    ended.phase = crate::Phase::Ended;
    ended.cleaned = true;
    ended.ended_ms = Some(1);
    ended.steps = vec![crate::Step {
        timestamp_ms: 1,
        depth: 0,
        name: "build".into(),
        status: "started".into(),
    }];
    ended.log = (1..=3)
        .map(|sequence| crate::LogLine {
            sequence,
            newline: true,
            timestamp_ms: sequence,
            service: "job".into(),
            stream: crate::Stream::Stdout,
            text: "output".into(),
        })
        .collect();
    std::fs::create_dir(root.path().join("old")).unwrap();
    runner.save(&ended).unwrap();
    let slim = ended.clone().without_output();
    assert!(slim.log.is_empty() && slim.steps.is_empty() && slim.seen.is_empty());
    assert_eq!(
        (slim.phase, slim.ended_ms, slim.cleaned),
        (ended.phase, ended.ended_ms, true)
    );
    runner.maintain().unwrap();
    assert!(
        runner.has_attempt("old").unwrap(),
        "runner-local Ended is not coordinator confirmation"
    );
    assert!(runner.prune_attempt("old", 1, || true).unwrap().is_none());
    assert!(runner.prune_attempt("old", 2, || false).unwrap().is_none());
    let checked = std::cell::Cell::new(false);
    assert!(runner
        .prune_attempt("old", 2, || !checked.replace(true))
        .unwrap()
        .is_none());
    assert!(runner.has_attempt("old").unwrap());
    assert!(
        !runner.expired_path("old").exists(),
        "a veto must leave no expiration marker"
    );
    assert!(runner.prune_attempt("old", 2, || true).unwrap().is_some());
    let expired = runner.recover_attempt("old").unwrap();
    assert_eq!(expired.steps.len(), 1, "the facts it keeps");
    assert!(expired.log.is_empty(), "the log it drops");
    assert!(!root.path().join("old").exists());
}

#[test]
fn quarantine_unreadable_handles_db_only_corrupt_row_without_directory() {
    let _fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::open(root.path().to_path_buf(), RunnerConfig::default()).unwrap();
    let _ = crate::SqliteAttemptDb::open(root.path()).unwrap();
    let conn = rusqlite::Connection::open(root.path().join("attempts.sqlite")).unwrap();
    conn.execute(
        "INSERT INTO attempts (id, phase, cleaned, next_log_sequence, omitted, updated_ms, log_count, record)
         VALUES ('db-only', 'Running', 0, 0, 0, 0, 0, 'not-json')",
        [],
    )
    .unwrap();
    drop(conn);
    assert!(!runner.directory("db-only").exists());
    runner.maintain_with(|| {}).unwrap();
    assert!(!runner.has_attempt("db-only").unwrap());
    assert!(runner
        .directory("db-only.unreadable")
        .join("unreadable-error.json")
        .is_file());
}

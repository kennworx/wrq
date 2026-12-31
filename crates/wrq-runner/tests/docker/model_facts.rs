use crate::*;

// r[verify jobs.supervisor-exit]
#[test]
fn docker_tla_missing_facts_settle_from_supervisor_exit() {
    tla_facts_cases(&["missing", "preparation-failed", "early-exit"]);
}

#[test]
fn docker_tla_missing_facts_and_copy_failure() {
    tla_facts_cases(&["signal-exit", "failed-state-copy"]);
}

#[test]
fn docker_tla_retries_transient_facts_copy() {
    tla_facts_cases(&["retry-once"]);
}

#[test]
fn docker_tla_reports_persistent_facts_copy_failure() {
    tla_facts_cases(&["retry-fail"]);
}

#[test]
fn docker_tla_reports_optional_copy_failure_despite_verified_facts() {
    tla_facts_cases(&["retry-optional"]);
}

#[test]
fn docker_tla_rejects_malformed_selected_archive_despite_verified_facts() {
    tla_facts_cases(&["malformed-optional"]);
}

#[test]
fn docker_tla_settles_with_delayed_missing_optional_path() {
    tla_facts_cases(&["delayed-missing"]);
}

#[test]
fn docker_tla_facts_expected_and_faults() {
    tla_facts_cases(&["expected", "engine-fault", "corrupt"]);
}

// r[verify jobs.model-no-checkpoint]
#[test]
fn docker_tla_facts_cap_and_missing_checkpoint() {
    tla_facts_cases(&["cap", "no-checkpoint"]);
}

#[test]
fn docker_tla_facts_copy_and_tlc_checkpoint() {
    tla_facts_cases(&["copy-fault", "tlc-checkpoint", "tlc-partial"]);
}

// r[verify jobs.model-oom]
#[test]
fn docker_tla_facts_memory_and_cancel_precedence() {
    tla_facts_cases(&["oom", "oom-series", "cancel"]);
}

#[expect(
    clippy::too_many_lines,
    reason = "one runner fixture covers checkpoint, fact and memory settlement precedence"
)]
fn tla_facts_cases(cases: &[&str]) {
    use wrq_runner::{ExecFacts, ExecRequest, TlaFacts};
    let fake = wrq_runner::MockEngine::install();
    let facts = ExecFacts {
        output_truncated: false,
        exit_status: Some(12),
        signal: None,
        elapsed_ms: 1,
        cap_exhausted: false,
        cap_reason: None,
        pause_kind: None,
        simulate_capped: false,
        tla: TlaFacts {
            errors: vec!["Error: Invariant Safety is violated.".into()],
            ..TlaFacts::default()
        },
    };
    for &case in cases {
        let mut envelope = facts.clone();
        if case == "engine-fault" {
            envelope.exit_status = Some(2);
            envelope.tla.errors = vec!["Error: evaluation failed".into()];
        }
        envelope.cap_exhausted = matches!(
            case,
            "cap" | "no-checkpoint" | "copy-fault" | "tlc-checkpoint" | "tlc-partial"
        );
        envelope.tla.checkpoint = match case {
            "cap" | "copy-fault" | "engine-fault" => Some("scratch".into()),
            "tlc-checkpoint" | "tlc-partial" => Some("scratch/tlc".into()),
            _ => None,
        };
        let payload = if case == "corrupt" {
            "bad".into()
        } else {
            serde_json::to_string(&envelope).unwrap()
        };
        let script = match case {
            "missing" => "mkdir -p state; touch state/other; exit 0".into(),
            "preparation-failed" => "mkdir -p state; touch state/other; echo 'Error [QNT200]: bad model at model.qnt:1'; echo 'error: typechecking failed'; echo 'wrq: Quint preparation failed: exit status: 1'; exit 1".into(),
            "early-exit" => "mkdir -p state; touch state/other; echo 'supervisor stopped'; exit 23".into(),
            "signal-exit" => "mkdir -p state; touch state/other; echo 'stopped'; exit 143".into(),
            "failed-state-copy" => format!("mkdir -p state; printf '%s' '{payload}' > state/facts.json; echo 'checker stopped'; exit 23"),
            // The test kills the `oom` case for memory, as the kernel would, and cancels the other.
            "oom" | "oom-series" | "cancel" => "mkdir -p state; while :; do sleep 1; done".into(),
            "cap" | "copy-fault" | "engine-fault" => format!("mkdir -p state/scratch/checkpoint; touch state/scratch/checkpoint/MANIFEST; printf '%s' '{payload}' > state/facts.json"),
            "tlc-checkpoint" | "tlc-partial" => format!("mkdir -p state/scratch/tlc; touch state/scratch/tlc/queue.chkpt; printf '%s' '{payload}' > state/facts.json; printf 'Running check with fp 19 and seed 0\\n{}\\n' > state/engine.log", if case == "tlc-checkpoint" { "Checkpointing completed." } else { "Checkpointing of run" }),
            _ => format!("mkdir -p state; printf '%s' '{payload}' > state/facts.json"),
        };
        let (dir, runner, mut job) = fixture(&script);
        job.timeout = Duration::from_secs(30);
        // The real TLA image has /job/state; make it in the fake container too,
        // before a recovery copy into the stopped container.
        fs::write(
            dir.path().join("tree/compose.yml"),
            "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job\n",
        )
        .unwrap();
        if case == "cap" {
            fs::create_dir_all(dir.path().join("attempts/checkpoints/acceptance.new")).unwrap();
        }
        job.outputs = vec!["state".into()];
        if case == "copy-fault" {
            job.outputs.push("missing-output".into());
        }
        // The TLA supervisor owns running time; container preparation must not consume its cap.
        if case == "expected" {
            job.timeout = Duration::ZERO;
        }
        let request = ExecRequest {
            quint: None,
            prior_levels: Vec::new(),
            prior_running_ms: 0,
            recovery: None,
            engine: wrq_core::Engine::Tlx,
            autosymmetry: true,
            spec: "Tiny".into(),
            options: vec![],
            cpus: 1,
            memory_mib: 32,
            cap_secs: 30,
            disk_cap_bytes: None,
            identity: "tlx fake".into(),
            simulate: None,
            continue_on_error: false,
            coverage: None,
            env: std::collections::BTreeMap::new(),
        };
        runner
            .start_tla(
                RunRequest {
                    id: "acceptance",
                    tree: &dir.path().join("tree"),
                    job: &job,
                    cpu_ids: &[0],
                    args: &[],
                    project: "fixture",
                    worktree: "/fixture",
                    owner: None,
                    tests_pool: None,
                },
                &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
                &request,
                &wrq_core::Expectation::Fail("Safety".into()),
            )
            .unwrap();
        if matches!(case, "oom" | "oom-series") {
            let project = runner.attempt("acceptance").unwrap().project_name;
            let container = format!("{project}-job-1");
            if case == "oom-series" {
                let record = wrq_runner::LevelRecord {
                    kind: "heartbeat".into(),
                    from_depth: 0,
                    to_depth: 0,
                    size: 0,
                    counts: wrq_runner::Counts::default(),
                    level_baseline: wrq_runner::Counts::default(),
                    counts_known: false,
                    running_ms: 100,
                    resolution_ms: 10_000,
                    coarse: false,
                    merged: false,
                    resumes: 0,
                    wall_ms: 0,
                    resources: wrq_runner::LevelResources::default(),
                };
                let heartbeat = wrq_runner::RunnerFact::Level {
                    sequence: 1,
                    record: record.clone(),
                };
                let mut level = record;
                level.kind = "level".into();
                level.from_depth = 1;
                level.to_depth = 1;
                level.counts.depth = 1;
                level.counts_known = true;
                let level = wrq_runner::RunnerFact::Level {
                    sequence: 2,
                    record: level,
                };
                let source = dir.path().join("committed-series");
                fs::write(
                    &source,
                    format!(
                        "{}\n{}\n",
                        serde_json::to_string(&heartbeat).unwrap(),
                        serde_json::to_string(&level).unwrap()
                    ),
                )
                .unwrap();
                assert_eq!(
                    fake.docker(&[
                        "cp",
                        source.to_str().unwrap(),
                        &format!("{container}:/job/state/series.facts.jsonl")
                    ])
                    .code,
                    0
                );
            }
            fake.kill_for_memory(&container);
        }
        let calls_before_finish = fake.calls().len();
        if case == "expected" {
            fake.on_call(|_engine, op| {
                if op.starts_with("cp ")
                    && (op.ends_with(":/job/state") || op.ends_with(":/job/state/scratch"))
                {
                    return Some(Err(std::io::Error::other("unexpected full state copy")));
                }
                None
            });
        }
        if case == "failed-state-copy" {
            fake.on_call(|_engine, op| {
                if op.starts_with("cp ") && op.contains(":/job/state") {
                    return Some(Err(std::io::Error::other("state copy failed")));
                }
                None
            });
        }
        if matches!(case, "retry-once" | "retry-fail" | "retry-optional") {
            let failures = if case == "retry-once" { 1 } else { 3 };
            let file = if case == "retry-optional" {
                "snapshot.json"
            } else {
                "facts.json"
            };
            let suffix = format!(":/job/state/{file}");
            let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            fake.on_call(move |_engine, op| {
                if op.starts_with("cp ") && op.ends_with(&suffix) {
                    let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    if n <= failures {
                        return Some(Err(std::io::Error::other("no output")));
                    }
                }
                None
            });
        }
        if case == "malformed-optional" {
            fake.on_copy(|_engine, _c, path| {
                if path == "/job/state/snapshot.json" {
                    return Some(Ok(b"x".to_vec()));
                }
                None
            });
        }
        if case == "delayed-missing" {
            fake.on_call(|_engine, op| {
                if op.starts_with("cp ") && op.ends_with(":/job/state/snapshot.json") {
                    return Some(Err(std::io::Error::other("no such file or directory")));
                }
                None
            });
        }
        if case == "cancel" {
            fake.on_call(|_engine, op| {
                if op.starts_with("cp ") && op.ends_with(":/job/state") {
                    return Some(Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "cancel copied state",
                    )));
                }
                None
            });
        }
        let started = std::time::Instant::now();
        let attempt = if case == "cancel" {
            cancel_patiently(&runner, "acceptance")
        } else {
            finish(&runner)
        };
        let copied_state = fake.calls()[calls_before_finish..].iter().any(|call| {
            call.starts_with("cp ")
                && (call.ends_with(":/job/state")
                    || call.ends_with(":/job/state/snapshot.json")
                    || call.ends_with(":/job/state/facts.json"))
        });
        fake.clear_hook();
        fake.clear_copy_hook();
        if case == "cancel" {
            assert!(started.elapsed() < Duration::from_secs(5));
            assert!(!copied_state, "cancel must not copy the state directory");
        } else if matches!(case, "cap" | "expected") {
            assert!(copied_state, "pause and a completed check still copy state");
            if case == "expected" {
                assert_eq!(
                    runner.cancel("acceptance").unwrap().outcome,
                    attempt.outcome
                );
            }
        }
        match case {
            "failed-state-copy" => assert!(
                matches!(&attempt.outcome, Some(Outcome::Error(note)) if note.contains("cannot read supervisor facts")),
                "{:?}",
                attempt.outcome
            ),
            "expected" | "retry-once" | "delayed-missing" => {
                assert_eq!(attempt.outcome, Some(Outcome::Passed))
            }
            "retry-optional" => {
                assert!(
                    matches!(attempt.outcome, Some(Outcome::Error(_))),
                    "{:?}",
                    attempt.outcome
                );
                assert!(attempt
                    .diagnostics
                    .iter()
                    .any(|note| note.contains("snapshot.json exited 1 after 3 attempts")));
                let calls = fake.calls();
                let first = calls[calls_before_finish..]
                    .iter()
                    .find(|line| {
                        line.starts_with("cp ")
                            && line.contains(":/job/state/")
                            && !line.ends_with("/series.facts.jsonl")
                    })
                    .unwrap();
                assert!(first.contains("/facts.json"), "{first}");
            }
            "malformed-optional" => assert!(
                matches!(attempt.outcome, Some(Outcome::Error(_))),
                "{:?}",
                attempt.outcome
            ),
            "retry-fail" => assert!(
                matches!(&attempt.outcome, Some(Outcome::Error(note)) if note.contains("/job/state/facts.json exited 1 after 3 attempts: no output")),
                "{:?}",
                attempt.outcome
            ),
            "preparation-failed" => {
                assert_eq!(attempt.outcome, Some(Outcome::Failed(1)));
                assert!(
                    attempt.diagnostics.iter().any(|note| note
                        .contains("Quint preparation failed: typechecking failed")
                        && note.contains("Error [QNT200]: bad model at model.qnt:1")),
                    "{:?}",
                    attempt.diagnostics
                );
            }
            "early-exit" => {
                assert_eq!(attempt.outcome, Some(Outcome::Failed(23)));
                assert!(attempt
                    .diagnostics
                    .iter()
                    .any(|note| note.contains("supervisor stopped")));
            }
            "signal-exit" => {
                assert_eq!(attempt.outcome, Some(Outcome::Failed(143)));
                assert!(attempt
                    .diagnostics
                    .iter()
                    .any(|note| note.contains("status 143")));
            }
            "missing" => {
                assert!(
                    matches!(&attempt.outcome, Some(Outcome::Error(note)) if note.contains("cannot read supervisor facts") && note.contains("/job/state/facts.json exited 1 after 1 attempt:")),
                    "{:?}",
                    attempt.outcome
                );
                assert!(
                    attempt
                        .diagnostics
                        .iter()
                        .any(|note| note.contains("no recoverable state")),
                    "{:?}",
                    attempt.diagnostics
                );
            }
            "engine-fault" => {
                assert_eq!(
                    attempt.outcome,
                    Some(Outcome::Error(
                        "checker did not complete: exit 2; Error: evaluation failed".into()
                    ))
                );
                assert_eq!(attempt.outcome.as_ref().unwrap().exit_code(), 70);
                assert!(attempt.checkpoint.is_some());
                assert_eq!(poll_patiently(&runner, "acceptance"), attempt);
            }
            "cap" | "tlc-checkpoint" => {
                assert_eq!(
                    attempt.outcome,
                    Some(Outcome::Paused("at its 30s cap".into()))
                );
                if case == "tlc-checkpoint" {
                    assert_eq!(
                        attempt.checkpoint.as_ref().unwrap().recovery.fingerprint,
                        Some(19)
                    );
                    let checkpoint = attempt.checkpoint.as_ref().unwrap();
                    let mut exec = request.clone();
                    exec.engine = wrq_core::Engine::Tlc;
                    exec.cpus = 4;
                    runner
                        .start_tla_from(
                            RunRequest {
                                id: "tlc-resumed",
                                tree: &dir.path().join("tree"),
                                job: &job,
                                cpu_ids: &[0],
                                args: &[],
                                project: "fixture",
                                worktree: "/fixture",
                                owner: None,
                                tests_pool: None,
                            },
                            &fs::read_to_string(dir.path().join("tree/compose.yml")).unwrap(),
                            &exec,
                            &wrq_core::Expectation::Pass,
                            Some(checkpoint),
                        )
                        .unwrap();
                    let resumed = finish_attempt(&runner, "tlc-resumed");
                    assert!(resumed.checkpoint.is_some(), "resumed attempt: {resumed:?}");
                    assert_eq!(
                        resumed.checkpoint.as_ref().unwrap().recovery,
                        checkpoint.recovery,
                        "TLC keeps its original thread count and fingerprint function"
                    );
                }
            }
            "oom" | "oom-series" => {
                assert_eq!(attempt.outcome, Some(Outcome::Oom));
                if case == "oom-series" {
                    assert_eq!(attempt.level_facts.len(), 2, "{:?}", attempt.diagnostics);
                    assert!(
                        matches!(attempt.level_facts.first(), Some(wrq_runner::RunnerFact::Level { sequence: 1, record }) if record.kind == "heartbeat")
                    );
                    assert!(
                        matches!(attempt.level_facts.get(1), Some(wrq_runner::RunnerFact::Level { sequence: 2, record }) if record.kind == "level" && record.counts.depth == 1)
                    );
                    assert!(attempt
                        .diagnostics
                        .iter()
                        .any(|note| note.contains("no recoverable state")));
                }
            }
            "cancel" => assert_eq!(attempt.outcome, Some(Outcome::Cancelled)),
            _ => assert!(matches!(attempt.outcome, Some(Outcome::Error(_)))),
        }
        if case == "copy-fault" {
            assert!(
                attempt.checkpoint.is_none(),
                "never publish a checkpoint after an incomplete output copy"
            );
        }
        assert_clean(&runner);
    }
}

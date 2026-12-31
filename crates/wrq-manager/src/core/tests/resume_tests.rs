use crate::{Manager, Request, Resume, SqliteStore, Store};
use wrq_core::{HostConfig, JobId, Size};
use wrq_runner::{Checkpoint, Outcome, Phase, Recovery};

// r[verify jobs.tla-resume]
#[test]
fn resume_request_keeps_model_kind() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        1000,
    )
    .unwrap();
    let mut job = coordinator
        .submit(&crate::manager_tests::tla_submission(), 0)
        .unwrap();
    coordinator.state.ledger.withdraw(&JobId::new(&job.id));
    let snapshot = root.path().join("attempts/checkpoints").join(&job.id);
    std::fs::create_dir_all(snapshot).unwrap();
    job.checkpoint = Some(Checkpoint {
        attempt: job.id.clone(),
        recovery: Recovery {
            cpus: 4,
            fingerprint: None,
        },
    });
    for (declaration, expected) in [
        ("[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']", wrq_core::JobKind::Tla),
        ("[jobs.model]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']", wrq_core::JobKind::Quint),
    ] {
        job.name = "model".into();
        job.job_file = declaration.into();
        assert_eq!(crate::resume::resume_request(&job, &Resume::default()).unwrap().kind, expected);
        job.phase = Phase::Paused;
        coordinator.state.jobs.insert(job.id.clone(), job.clone());
        let mut request = Request::new("resume");
        request.id = Some(job.id.clone());
        coordinator.handle(&request, 1).unwrap();
        assert_eq!(crate::resume::resume_request(&coordinator.state.jobs[&job.id], &Resume::default()).unwrap().kind, expected);
        let admission = coordinator.state.ledger.admit_next().unwrap();
        assert_eq!(admission.id, JobId::new(&job.id));
        let saved = &coordinator.state.jobs[&job.id];
        let file = wrq_core::JobFile::parse(&saved.job_file).unwrap();
        let input = saved.tla.as_ref().unwrap();
        let size = coordinator.state.ledger.config().size(Size::Small);
        let mut expansion = crate::service::model_expansion(saved, &file, input, &admission, size).unwrap();
        let engine_dir = root.path().join("engines");
        let attempt_dir = root.path().join(format!("attempt-{expected:?}"));
        std::fs::create_dir_all(&engine_dir).unwrap();
        std::fs::create_dir_all(attempt_dir.join("state/emit")).unwrap();
        std::fs::write(engine_dir.join("tlx.rev"), "abc").unwrap();
        std::fs::write(engine_dir.join("quint.rev"), "revision").unwrap();
        std::fs::write(engine_dir.join("apalache.version"), "version").unwrap();
        for program in ["tlx", "quint"] {
            let script = engine_dir.join(program);
            std::fs::write(&script, if program == "quint" { "#!/bin/sh\nexit 42\n" } else { "#!/bin/sh\nexit 0\n" }).unwrap();
            std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        if expected == wrq_core::JobKind::Quint {
            assert!(expansion.compose.contains("ghcr.io/martynovs/wrq-model-check:"));
            expansion.exec.identity = "tlx abc; quint revision; apalache version".into();
            std::fs::write(attempt_dir.join("state/emit/holder_Quint.tla"), "kept").unwrap();
            std::fs::write(attempt_dir.join("state/emit/holder_Quint.cfg"), "kept").unwrap();
        } else {
            assert!(expansion.compose.contains("ghcr.io/martynovs/wrq-model-check:"));
        }
        expansion.exec.cap_secs = 0;
        std::fs::write(attempt_dir.join("exec.json"), serde_json::to_vec(&expansion.exec).unwrap()).unwrap();
        wrq_runner::exec(&attempt_dir, &engine_dir).unwrap();
        let facts: wrq_runner::ExecFacts = serde_json::from_slice(&std::fs::read(attempt_dir.join("state/facts.json")).unwrap()).unwrap();
        assert_eq!(facts.exit_status, Some(0));
        coordinator.state.ledger.finish(&JobId::new(&job.id));
    }
    job.job_file = crate::manager_tests::submission().job_file;
    job.name = "gate".into();
    crate::resume::resume_request(&job, &Resume::default()).unwrap_err();
    job.job_file = "invalid".into();
    crate::resume::resume_request(&job, &Resume::default()).unwrap_err();
}

// r[verify jobs.tla-resume]
// r[verify jobs.resume-retry]
// r[verify jobs.resume-state]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one durable state fixture follows validation, restart and fresh attempt identities"
)]
fn resume_preserves_checkpoint_and_identity_across_failed_start_and_restart() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[8]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let database = root.path().join("state.sqlite");
    let mut coordinator = Manager::open(
        SqliteStore::open(&database).unwrap(),
        root.path().into(),
        config.clone(),
        1000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    submit.submission = Some(crate::manager_tests::tla_submission());
    let id = submit.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&submit, 1).unwrap();
    coordinator.state.ledger.withdraw(&JobId::new(&id));
    let checkpoint = Checkpoint {
        attempt: id.clone(),
        recovery: Recovery {
            cpus: 4,
            fingerprint: None,
        },
    };
    let snapshot = root.path().join("attempts/checkpoints").join(&id);
    std::fs::create_dir_all(&snapshot).unwrap();
    std::fs::write(snapshot.join("kept"), "original checkpoint").unwrap();
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.phase = Phase::Paused;
    job.outcome = Some(Outcome::Paused("at its 300s cap".into()));
    job.checkpoint = Some(checkpoint.clone());
    job.lease = Some("former-foreground-owner".into());
    job.lease_until = 0;
    job.attempt = Some(crate::AttemptStatus {
        timeout_ms: None,
        level_sequence: 0,
        level_series: vec![wrq_runner::LevelRecord {
            kind: "level".into(),
            from_depth: 1,
            to_depth: 1,
            size: 3,
            counts: wrq_runner::Counts {
                depth: 1,
                distinct: 3,
                generated: 4,
                queue: 1,
            },
            level_baseline: wrq_runner::Counts {
                depth: 1,
                distinct: 3,
                generated: 4,
                queue: 1,
            },
            counts_known: true,
            running_ms: 1500,
            resolution_ms: 10_000,
            coarse: false,
            merged: false,
            resumes: 0,
            wall_ms: 1,
            resources: wrq_runner::LevelResources::default(),
        }],
        host: "fixture".into(),
        started_ms: 1,
        ended_ms: Some(1_000_000),
        memory_limit: 1024,
        usage: wrq_runner::ResourceUse::default(),
        last_output_at: None,
        steps: vec![],
        diagnostics: vec![],
        series: vec![],
        cpu_history: crate::model::CpuHistory::default(),
        frozen: false,
        overload_freeze: None,
        runner_instance: None,
        pause_requested: false,
        facts: Some(wrq_runner::ExecFacts {
            output_truncated: false,
            exit_status: None,
            signal: Some(9),
            elapsed_ms: 2000,
            cap_exhausted: true,
            cap_reason: None,
            pause_kind: None,
            simulate_capped: false,
            tla: wrq_runner::TlaFacts::default(),
        }),
        oom_reason: None,
        scratch_dir: None,
        log_lines: None,
    });
    let mut resume = Request::new("resume");
    resume.id = Some(id.clone());
    assert_eq!(coordinator.expired(1_000_000), [] as [String; 0]);
    for options in [
        Resume {
            timeout_secs: Some(0),
            ..Resume::default()
        },
        Resume {
            timeout_secs: Some(2),
            ..Resume::default()
        },
        Resume {
            memory_mib: Some(0),
            ..Resume::default()
        },
        Resume {
            memory_mib: Some(100 * 1024),
            ..Resume::default()
        },
    ] {
        resume.resume = Some(options);
        coordinator.handle(&resume, 2).unwrap_err();
        assert_eq!(coordinator.state.jobs[&id].phase, Phase::Paused);
        assert_eq!(coordinator.state.ledger.waiting_ids(), []);
    }
    resume.resume = Some(Resume {
        size: Some(Size::Medium),
        timeout_secs: Some(7200),
        memory_mib: Some(2048),
    });
    let queued = coordinator.handle(&resume, 2).unwrap().jobs.remove(0);
    assert_eq!(coordinator.state.jobs[&id].prior_level_series.len(), 1);
    assert_eq!(queued.attempt_number, 1);
    assert_eq!(
        queued.prior_running_ms, 2000,
        "queue and pause wall time are excluded"
    );
    assert_eq!(queued.checkpoint, Some(checkpoint.clone()));
    assert_eq!(queued.size, Some(Size::Medium));
    coordinator.handle(&resume, 2).unwrap_err();
    drop(coordinator);
    let mut coordinator = Manager::open(
        SqliteStore::open(&database).unwrap(),
        root.path().into(),
        config,
        1000,
    )
    .unwrap();
    assert_eq!(coordinator.state.jobs[&id].attempt_id(), format!("{id}-1"));
    let admission = coordinator.state.ledger.admit_next().unwrap();
    assert_eq!(admission.cpus.len(), 8);
    assert_eq!(admission.memory_mib, 2048);
    coordinator
        .observed(&id, Err(anyhow::anyhow!("checkpoint refused")), true)
        .unwrap();
    assert_eq!(coordinator.state.ledger.running(), []);
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Paused);
    assert!(format!("{:?}", coordinator.state.jobs[&id].outcome).contains("checkpoint refused"));
    resume.resume = None;
    let queued = coordinator.handle(&resume, 3).unwrap().jobs.remove(0);
    assert_eq!(coordinator.state.jobs[&id].prior_level_series.len(), 1);
    assert_eq!(queued.attempt_number, 2);
    assert_eq!(
        queued.prior_running_ms, 2000,
        "a failed start consumes no running time"
    );
    assert_eq!(queued.resume.as_ref().unwrap().timeout_secs, Some(7200));
    assert_eq!(
        std::fs::read_to_string(snapshot.join("kept")).unwrap(),
        "original checkpoint"
    );
    coordinator.cancel(&id, 4).unwrap();
    let fresh = coordinator.handle(&submit, 5).unwrap().jobs.remove(0);
    assert_eq!(fresh.attempt_number, 3);
    assert!(fresh.checkpoint.is_none());
    assert!(fresh.resume.is_none());
    assert_eq!(fresh.prior_running_ms, 0);
    coordinator.retain_archives().unwrap();
    assert!(!snapshot.exists());
    coordinator.store.save(&coordinator.state).unwrap();
}

// r[verify jobs.tla-resume]
#[test]
fn resume_refuses_unknown_container_live_and_missing_checkpoints() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        crate::store_tests::state().ledger.config().clone(),
        1000,
    )
    .unwrap();
    let mut request = Request::new("resume");
    coordinator.handle(&request, 0).unwrap_err();
    request.id = Some("unknown".into());
    coordinator.handle(&request, 0).unwrap_err();
    let mut submit = Request::new("submit");
    submit.submission = Some(crate::manager_tests::submission());
    coordinator.handle(&submit, 0).unwrap();
    request.id = Some("job-1".into());
    coordinator.handle(&request, 0).unwrap_err();
    let job = coordinator.state.jobs.get_mut("job-1").unwrap();
    job.tla = Some(wrq_core::TlaInput {
        configuration: "Spec.cfg".into(),
        size: Some(Size::Small),
        identity: "tlx abc".into(),
    });
    coordinator.handle(&request, 0).unwrap_err();
    coordinator.state.jobs.get_mut("job-1").unwrap().phase = Phase::Paused;
    coordinator.handle(&request, 0).unwrap_err();
    coordinator.state.jobs.get_mut("job-1").unwrap().checkpoint = Some(Checkpoint {
        attempt: "gone".into(),
        recovery: Recovery {
            cpus: 1,
            fingerprint: None,
        },
    });
    coordinator.handle(&request, 0).unwrap_err();
}

// r[verify jobs.tla-resume]
// r[verify jobs.resume-workers]
#[test]
fn a_tlc_resume_holds_its_checkpoint_cpus_and_refuses_a_size_with_other_cpus() {
    // TLC recovers only with the threads that wrote its checkpoint; tlx takes any count.
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[8]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        1000,
    )
    .unwrap();
    let id = coordinator
        .submit(&crate::manager_tests::tla_submission(), 0)
        .unwrap()
        .id;
    coordinator.state.ledger.withdraw(&JobId::new(&id));
    std::fs::create_dir_all(root.path().join("attempts/checkpoints").join(&id)).unwrap();
    let mut resume = Request::new("resume");
    resume.id = Some(id.clone());
    for (job_file, tlc) in [
        ("[jobs.model]\nkind='tla'\nspec='Spec'\nengine='tlc'\ncfgs=['Spec.cfg']", true),
        ("[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=[{name='Spec.cfg', engine='tlc'}]", true),
        ("[jobs.model]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']\nengine='tlc'", true),
        ("[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']", false),
    ] {
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.job_file = job_file.into();
        job.phase = Phase::Paused;
        job.outcome = Some(Outcome::Paused("at its 300s cap".into()));
        // An earlier resume left the job at medium (8 CPUs) on a small (4-CPU) checkpoint.
        job.size = Some(Size::Medium);
        job.checkpoint = Some(Checkpoint {
            attempt: id.clone(),
            recovery: Recovery {
                cpus: 4,
                fingerprint: Some(55),
            },
        });
        resume.resume = Some(Resume {
            size: Some(Size::Medium),
            ..Resume::default()
        });
        if tlc {
            let refused = coordinator.handle(&resume, 1).unwrap_err().to_string();
            assert_eq!(
                refused,
                "this TLC checkpoint can only continue with 4 workers; resume with --size small, \
                 and --timeout for a longer cap or --memory for more memory"
            );
            assert_eq!(coordinator.state.jobs[&id].phase, Phase::Paused);
            assert_eq!(coordinator.state.ledger.waiting_ids(), []);
            resume.resume = None;
        }
        coordinator.handle(&resume, 1).unwrap();
        let admission = coordinator.state.ledger.admit_next().unwrap();
        assert_eq!(admission.cpus.len(), if tlc { 4 } else { 8 }, "{job_file}");
        assert_eq!(admission.memory_mib, coordinator.state.ledger.config().size(Size::Medium).memory_mib);
        coordinator.state.ledger.finish(&JobId::new(&id));
    }
    // A checkpoint whose CPU count no size has (sizes changed since) continues only at its own.
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.job_file = "[jobs.model]\nkind='tla'\nspec='Spec'\nengine='tlc'\ncfgs=['Spec.cfg']".into();
    job.phase = Phase::Paused;
    job.checkpoint.as_mut().unwrap().recovery.cpus = 6;
    resume.resume = Some(Resume {
        size: Some(Size::Small),
        ..Resume::default()
    });
    assert_eq!(
        coordinator.handle(&resume, 1).unwrap_err().to_string(),
        "this TLC checkpoint can only continue with 6 workers; resume without --size, \
         and --timeout for a longer cap or --memory for more memory"
    );
    resume.resume = None;
    coordinator.handle(&resume, 1).unwrap();
    assert_eq!(coordinator.state.ledger.admit_next().unwrap().cpus.len(), 6);
}

// r[verify jobs.resume-workers]
#[test]
fn replies_carry_the_workers_a_tlc_checkpoint_fixes_without_the_job_file() {
    // The CLI's notes read this: a reply drops the job file the engine is declared in.
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let config = HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    let mut coordinator = Manager::open(
        SqliteStore::open(&root.path().join("state.sqlite")).unwrap(),
        root.path().into(),
        config,
        1000,
    )
    .unwrap();
    let id = coordinator
        .submit(&crate::manager_tests::tla_submission(), 0)
        .unwrap()
        .id;
    coordinator.state.ledger.withdraw(&JobId::new(&id));
    for (engine, expected) in [("tlc", Some(4)), ("tlx", None)] {
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        job.job_file =
            format!("[jobs.model]\nkind='tla'\nspec='Spec'\nengine='{engine}'\ncfgs=['Spec.cfg']");
        job.phase = Phase::Paused;
        job.outcome = Some(Outcome::Paused("at its 300s cap".into()));
        job.checkpoint = Some(Checkpoint {
            attempt: id.clone(),
            recovery: Recovery {
                cpus: 4,
                fingerprint: Some(55),
            },
        });
        for verb in ["wait", "status"] {
            let mut request = Request::new(verb);
            request.id = Some(id.clone());
            let reply = coordinator.handle(&request, 1).unwrap();
            let job = reply.jobs.iter().find(|job| job.id == id).unwrap();
            assert_eq!(job.job_file, "", "{verb}");
            assert_eq!(job.checkpoint_workers, expected, "{verb} {engine}");
        }
    }
}

// r[verify jobs.resume-retry]
#[test]
fn failed_resumes_keep_the_checkpoint_and_report_the_cause() {
    for (outcome, reason) in [
        (Outcome::Timeout, "reached its time cap"),
        (
            Outcome::Error("checker disappeared".into()),
            "checker disappeared",
        ),
        (
            Outcome::Failed(137),
            "supervisor exited with status 137 without recording facts",
        ),
    ] {
        check_failed_resume(outcome, Some(reason));
    }
}

#[test]
fn a_recorded_checker_failure_on_resume_is_final() {
    check_failed_resume(Outcome::Failed(65), None);
}

fn check_failed_resume(outcome: Outcome, retry_cause: Option<&str>) {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::tla_service_tests::open(root.path());
    let mut submit = Request::new("submit");
    submit.submission = Some(crate::tla_service_tests::submission());
    let id = coordinator.handle(&submit, 1).unwrap().jobs.remove(0).id;
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let checkpoint = Checkpoint {
        attempt: id.clone(),
        recovery: Recovery {
            cpus: u32::try_from(admission.cpus.len()).unwrap(),
            fingerprint: None,
        },
    };
    let job = coordinator.state.jobs.get_mut(&id).unwrap();
    job.resume = Some(Resume::default());
    job.checkpoint = Some(checkpoint.clone());
    job.attempt_number = 1;
    let mut attempt = crate::pool_service_tests::ended_attempt();
    attempt.id = format!("{id}-1");
    attempt.cleaned = true;
    if let Outcome::Failed(code) = outcome {
        attempt.end = Some(wrq_runner::AttemptEnd {
            attempt: 1,
            exit_code: Some(i64::from(code)),
            signal: wrq_runner::Signal::None,
            oom_killed: false,
            error: None,
            reason: wrq_runner::EndReason::Exited,
            ran_s: 1,
            started_at: None,
            ended_at: None,
            waited_s: None,
        });
        if retry_cause.is_none() {
            attempt.facts = Some(
                serde_json::from_value(serde_json::json!({
                    "exit_status": code, "elapsed_ms": 1000, "cap_exhausted": false,
                    "tla": {"errors": [], "out_of_memory": false}
                }))
                .unwrap(),
            );
        }
    }
    attempt.outcome = Some(outcome.clone());
    coordinator.observed(&id, Ok(attempt), false).unwrap();
    let job = &coordinator.state.jobs[&id];
    if let Outcome::Failed(code) = outcome {
        assert_eq!(job.attempts[0].exit_code, Some(i64::from(code)));
    }
    let Some(cause) = retry_cause else {
        assert_eq!(job.phase, Phase::Ended);
        assert_eq!(job.outcome, Some(outcome));
        assert!(job.checkpoint.is_none());
        return;
    };
    assert_eq!(job.phase, Phase::Paused);
    assert_eq!(job.checkpoint, Some(checkpoint));
    let Some(Outcome::Paused(reason)) = &job.outcome else {
        panic!("lost supervisor must not erase a resumable job");
    };
    assert_eq!(reason.kind, wrq_runner::PauseKind::ResumeFailed);
    assert_eq!(reason.text, format!("after resume failed: {cause}"));
}

// r[verify jobs.resume-retry]
#[test]
fn a_resume_that_could_not_be_observed_stays_paused_as_resume_failed() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = crate::fixtures::basic(root.path()).unwrap();
    let id = "job-1";
    let job = coordinator.state.jobs.get_mut(id).unwrap();
    job.resume = Some(Resume::default());
    job.checkpoint = Some(Checkpoint {
        attempt: id.into(),
        recovery: Recovery {
            cpus: 4,
            fingerprint: None,
        },
    });
    coordinator
        .observed(id, Err(anyhow::anyhow!("docker went away")), true)
        .unwrap();
    let job = &coordinator.state.jobs[id];
    assert_eq!(job.phase, Phase::Paused);
    assert_eq!(
        job.outcome,
        Some(Outcome::Paused(wrq_runner::Pause::new(
            wrq_runner::PauseKind::ResumeFailed,
            "after resume failed: docker went away"
        )))
    );
}

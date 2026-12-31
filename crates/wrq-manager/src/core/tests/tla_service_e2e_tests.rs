//! The `e2e` set of the TLA service: maintenance keeps a pause the coordinator has not seen,
//! and the job resumes from it after a restart, with the real TLC's checkpoint and memory. Only
//! `just e2e` runs it, against a local Docker.
use super::{config, model_submission, open, Service};
use crate::Request;
use std::{
    fs,
    time::{Duration, Instant},
};
use wrq_core::JobFile;
use wrq_runner::{Outcome, Phase, RunRequest, Runner, RunnerConfig};

// r[verify storage.checkpoint-protection]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one coordinator fixture follows refusal, restart, recovery and cancellation"
)]
fn docker_tla_maintenance_preserves_unobserved_pause_then_resumes_after_restart() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let runner_config = RunnerConfig {
        host: format!("resume-{}", root.file_name().unwrap().to_string_lossy()),
        disk_floor: 0,
        retention_age: Duration::ZERO,
        ..RunnerConfig::default()
    };
    let _created = crate::docker_fixture_tests::Created {
        root: root.clone(),
        host: runner_config.host.clone(),
    };
    // The job id is a content hash, the same in every CI run: the kill below also names this runner and its host.
    let host = runner_config.host.clone();
    let mut coordinator = open(&root);
    let mut submit = Request::new("submit");
    submit.submission = Some(model_submission("Long", b"---- MODULE Long ----\nEXTENDS Naturals\nVARIABLE x\nInit == x = 0\nNext == /\\ x' = x + 1\n        /\\ \\A y \\in 1..1000 : x + y > x\n====\n", b"INIT Init\nNEXT Next\n"));
    let id = submit.submission.as_ref().unwrap().id.clone();
    coordinator.handle(&submit, 1).unwrap();
    let admission = coordinator.state.ledger.admit_next().unwrap();
    let job = coordinator.state.jobs[&id].clone();
    let file = JobFile::parse(&job.job_file).unwrap();
    let mut expansion = wrq_runner::expand_tla(
        "model",
        file.tla("model").unwrap().unwrap(),
        job.tla.as_ref().unwrap(),
        &admission,
        config().size(wrq_core::Size::Small),
    )
    .unwrap();
    expansion.exec.cap_secs = 12;
    expansion.job.timeout = Duration::from_secs(12);
    expansion
        .compose
        .push_str("    environment:\n      TLX_CHECKPOINT_SECS: '1'\n");
    let runner = Runner::new(root.join("attempts"), runner_config.clone()).unwrap();
    let running = runner
        .start_tla(
            RunRequest {
                id: &id,
                tree: &job.tree,
                job: &expansion.job,
                cpu_ids: &admission.cpus,
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &expansion.compose,
            &expansion.exec,
            job.expectation.as_ref().unwrap(),
        )
        .unwrap();
    coordinator.observed(&id, Ok(running), false).unwrap();
    let waited = std::process::Command::new("timeout")
        .args(["45", "docker", "wait"])
        .args(runner.resources(&id).unwrap())
        .output()
        .unwrap();
    assert!(waited.status.success(), "{waited:?}");
    runner.maintain().unwrap();
    let first = runner.recover_attempt(&id).unwrap();
    assert!(
        matches!(first.outcome, Some(Outcome::Paused(_))),
        "{first:?}"
    );
    let checkpoint = first.checkpoint.clone().unwrap();
    let first_rows: Vec<_> = first
        .level_facts
        .iter()
        .map(|fact| match fact {
            wrq_runner::RunnerFact::Level { record, .. } => record,
        })
        .collect();
    let first_level = first_rows
        .iter()
        .rfind(|row| row.kind == "level")
        .expect("a progress level before the cap");
    let first_depth = first_level.to_depth;
    let first_distinct = first_level.counts.distinct;
    assert!(first_rows
        .iter()
        .any(|row| row.resources.memory_current.unwrap_or(0) > 0
            && row.resources.memory_peak.unwrap_or(0) > 0
            && row.resources.engine_rss.unwrap_or(0) > 0));
    assert!(first_rows.iter().any(|row| row.resources.disk_bytes > 0));
    assert!(!runner
        .checkpoint_directory(&checkpoint)
        .unwrap()
        .join(".wrq-series.sqlite")
        .exists());
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Running);
    assert!(coordinator.state.jobs[&id].checkpoint.is_none());
    crate::runner_service::retain_archives(&root, &runner).unwrap();
    assert!(
        job.tree.is_dir(),
        "pruning before observation must retain resumable inputs"
    );
    coordinator.retain_archives().unwrap();
    assert!(
        runner.checkpoint_directory(&checkpoint).unwrap().is_dir(),
        "maintenance must retain the checkpoint until the coordinator observes it"
    );
    let manifest = runner
        .checkpoint_directory(&checkpoint)
        .unwrap()
        .join("checkpoint/MANIFEST");
    let original = fs::read(&manifest).unwrap();
    coordinator.observed(&id, Ok(first.clone()), false).unwrap();
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Paused);
    assert_eq!(coordinator.state.ledger.running(), []);
    let mut oom = first;
    oom.outcome = Some(Outcome::Oom);
    coordinator.observed(&id, Ok(oom), false).unwrap();
    assert_eq!(coordinator.state.jobs[&id].phase, Phase::Paused);
    assert_eq!(coordinator.state.jobs[&id].outcome, Some(Outcome::Oom));
    fs::write(&manifest, "refuse this checkpoint").unwrap();
    let mut resume = Request::new("resume");
    resume.id = Some(id.clone());
    resume.resume = Some(crate::Resume {
        size: Some(wrq_core::Size::Small),
        timeout_secs: Some(60),
        // The first attempt filled its 512 MiB and left a checkpoint of ~390 MB: the resume loads that and
        // then grows, so at 512 MiB the kernel killed it while recovering, on a loaded host.
        memory_mib: Some(1024),
    });
    coordinator.handle(&resume, 2).unwrap();
    drop(coordinator);
    drop(runner);
    let service = Service::start(&root, runner_config.clone());
    let mut wait = Request::new("wait");
    wait.id = Some(id.clone());
    let refused = service.ended(&wait);
    assert_eq!(refused.phase, Phase::Paused);
    assert_eq!(refused.attempt_number, 1);
    assert_eq!(refused.checkpoint, Some(checkpoint.clone()));
    assert_eq!(
        refused
            .attempt
            .as_ref()
            .unwrap()
            .level_series
            .iter()
            .map(|row| row.resumes)
            .sum::<u64>(),
        1
    );
    assert!(
        matches!(refused.outcome, Some(Outcome::Paused(ref reason)) if reason.text.contains("recover")),
        "{refused:?}"
    );
    let Some(Outcome::Paused(reason)) = &refused.outcome else {
        panic!("failed resume must stay paused")
    };
    assert_eq!(reason.kind, wrq_runner::PauseKind::ResumeFailed);
    assert!(
        reason
            .text
            .starts_with("after resume failed: checker did not complete: exit "),
        "{reason}"
    );
    assert!(
        !reason.text.contains("Some(") && !reason.text.contains("Error(\""),
        "{reason}"
    );
    drop(service);
    fs::write(&manifest, &original).unwrap();
    let service = Service::start(&root, runner_config);
    let queued = service.call(&resume).jobs.remove(0);
    assert_eq!(queued.attempt_number, 2);
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let reply = service.call(&wait);
        assert!(reply.jobs[0].outcome.is_none(), "{:?}", reply.jobs[0]);
        if reply
            .logs
            .iter()
            .any(|line| line.text.starts_with("Recovery completed."))
        {
            assert_eq!(
                reply.jobs[0].attempt.as_ref().unwrap().memory_limit,
                1024 << 20
            );
            break;
        }
        assert!(Instant::now() < deadline, "resume did not recover");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    }
    assert_eq!(fs::read(&manifest).unwrap(), original);
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let reply = service.call(&wait);
        assert!(
            reply.jobs[0].outcome.is_none(),
            "resumed attempt ended before progress: {:?}",
            reply.jobs[0].outcome
        );
        let series = &reply.jobs[0].attempt.as_ref().unwrap().level_series;
        if series.iter().any(|row| {
            row.kind == "level"
                && row.to_depth > first_depth
                && row.counts.distinct > first_distinct
        }) {
            assert_eq!(series.iter().map(|row| row.resumes).sum::<u64>(), 2);
            break;
        }
        assert!(Instant::now() < deadline, "resumed series did not advance");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    }
    let killed = crate::docker_fixture_tests::kill_job(&root, &host, &format!("{id}-2"));
    assert_eq!(killed, 1, "the resumed attempt's own container");
    let ended = service.ended(&wait);
    assert_eq!(ended.phase, Phase::Paused);
    assert!(ended
        .attempt
        .unwrap()
        .level_series
        .iter()
        .any(|row| row.kind == "resume"));
}

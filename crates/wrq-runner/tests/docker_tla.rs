//! Checker fixtures through the normal container lifecycle, on the fake Docker: its TLA image's
//! tlx and TLC under the supervisor just built. The real engines are the `e2e` set's.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures retain their call site"
)]
use std::{
    fs,
    time::{Duration, Instant},
};
use wrq_core::{Admission, JobFile, JobId, SizeSpec, TlaInput};
use wrq_runner::{expand_tla, Outcome, Phase, RunRequest, Runner, RunnerConfig};

#[path = "support/supervisor.rs"]
mod supervisor;

// r[verify jobs.model-time-cap]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one real checker fixture follows pause, refusal, retention, recovery and reboot"
)]
fn docker_tla_pauses_and_recovers_a_real_checkpoint_after_retention() {
    let fake = wrq_runner::MockEngine::install();
    fake.tla_image(None);
    fs::create_dir_all("../../tmp").unwrap();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = root.path().join("tree");
    fs::create_dir_all(tree.join("model")).unwrap();
    fs::write(tree.join("model/Long.tla"), "---- MODULE Long ----\nEXTENDS Naturals\nVARIABLE x\nInit == x = 0\nNext == x' = x + 1\n====\n").unwrap();
    fs::write(tree.join("model/job.cfg"), "INIT Init\nNEXT Next\n").unwrap();
    let file = JobFile::parse("[jobs.check]\nkind='tla'\nspec='Long'\ncfgs=['long.cfg']").unwrap();
    let input = TlaInput {
        configuration: "long.cfg".into(),
        size: None,
        identity: format!("tlx {}", include_str!("../../../just/deps/tlx.rev").trim()),
    };
    let mut expansion = expand_tla(
        "check",
        file.tla("check").unwrap().unwrap(),
        &input,
        &Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: JobId::new("pause"),
            cpus: vec![0],
            borrowed: vec![],
            memory_mib: 512,
            tests_pool: None,
        },
        &SizeSpec {
            cpus: 1,
            memory_mib: 512,
            time_cap_secs: 0,
            may_borrow: false,
            disk_cap_mib: None,
        },
    )
    .unwrap();
    // The pinned engine provides a seconds override for its own checkpoint tests.
    expansion
        .compose
        .push_str("    environment:\n      TLX_CHECKPOINT_SECS: '1'\n");
    let config = RunnerConfig {
        host: format!(
            "pause-{}",
            root.path().file_name().unwrap().to_string_lossy()
        ),
        disk_floor: 0,
        supervisor: supervisor::binary(),
        retention_age: Duration::ZERO,
        ..RunnerConfig::default()
    };
    let runner = Runner::new(root.path().join("attempts"), config.clone()).unwrap();
    let request = |id| RunRequest {
        id,
        tree: &tree,
        job: &expansion.job,
        cpu_ids: &[0],
        args: &[],
        project: "fixture",
        worktree: "/fixture",
        owner: None,
        tests_pool: None,
    };
    runner
        .start_tla(
            request("pause"),
            &expansion.compose,
            &expansion.exec,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    let first = finished(&runner, "pause");
    if cfg!(target_os = "linux") {
        assert!(first.facts.as_ref().unwrap().cap_reason.is_some());
    }
    assert!(
        matches!(first.outcome, Some(Outcome::Paused(_))),
        "{first:?}"
    );
    assert_eq!(runner.poll("pause").unwrap(), first);
    assert_eq!(runner.resources("pause").unwrap(), [] as [String; 0]);
    assert!(first.checkpoint_bytes.is_some_and(|bytes| bytes > 0));
    let checkpoint = first.checkpoint.unwrap();
    let manifest = runner
        .checkpoint_directory(&checkpoint)
        .unwrap()
        .join("checkpoint/MANIFEST");
    let original = fs::read(&manifest).unwrap();
    let refused = wrq_runner::Checkpoint {
        attempt: "refused".into(),
        recovery: checkpoint.recovery.clone(),
    };
    let bad = runner.checkpoint_directory(&refused).unwrap();
    fs::create_dir_all(bad.join("checkpoint")).unwrap();
    fs::write(bad.join("checkpoint/MANIFEST"), "not a checkpoint").unwrap();
    runner
        .start_tla_from(
            request("pause-refused"),
            &expansion.compose,
            &expansion.exec,
            &wrq_core::Expectation::Pass,
            Some(&refused),
        )
        .unwrap();
    let rejected = finished(&runner, "pause-refused");
    assert!(
        matches!(rejected.outcome, Some(Outcome::Error(ref reason)) if reason.contains("recover")),
        "{rejected:?}"
    );
    assert!(rejected.checkpoint.is_none());
    assert!(rejected.checkpoint_bytes.is_none());
    assert_eq!(fs::read(&manifest).unwrap(), original);
    runner.maintain().unwrap();
    assert!(runner.directory("pause").exists());
    drop(runner);
    let runner = Runner::new(root.path().join("attempts"), config).unwrap();
    let mut exec = expansion.exec.clone();
    exec.recovery = Some(checkpoint.recovery.clone());
    runner
        .start_tla_from(
            request("pause-1"),
            &expansion.compose,
            &exec,
            &wrq_core::Expectation::Pass,
            Some(&checkpoint),
        )
        .unwrap();
    let second = finished(&runner, "pause-1");
    assert!(
        matches!(second.outcome, Some(Outcome::Paused(_))),
        "{second:?}"
    );
    assert!(runner
        .logs("pause-1")
        .unwrap()
        .iter()
        .any(|line| line.text.starts_with("Recovery completed.")));
    assert_ne!(
        second.checkpoint.as_ref().unwrap().attempt,
        checkpoint.attempt
    );
    assert_eq!(
        fs::read(&manifest).unwrap(),
        original,
        "recovery must leave the original snapshot untouched"
    );
    assert_eq!(runner.resources("pause-1").unwrap(), [] as [String; 0]);
    // A reboot after a checkpoint but before settlement must leave that checkpoint resumable.
    let mut interrupted = serde_json::to_value(&second).unwrap();
    interrupted["phase"] = "Running".into();
    interrupted["boot_id"] = "previous-boot".into();
    interrupted["outcome"] = serde_json::Value::Null;
    interrupted["checkpoint"] = serde_json::Value::Null;
    interrupted["facts"] = serde_json::Value::Null;
    fs::remove_dir_all(runner.directory("pause-1").join("outputs")).unwrap();
    let interrupted: wrq_runner::Attempt = serde_json::from_value(interrupted).unwrap();
    runner.save_attempt(&interrupted).unwrap();
    let recovered = runner.poll("pause-1").unwrap();
    assert_eq!(
        recovered.facts, second.facts,
        "checkpoint settlement must preserve known running time after reboot"
    );
    assert_eq!(
        recovered.outcome,
        Some(Outcome::Paused("interrupted by a host restart".into()))
    );
    assert_eq!(runner.poll("pause-1").unwrap(), recovered);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercise publication, interruption and resume together"
)]
fn tlc_live_checkpoint_survives_restart_and_lost_scratch() {
    let fake = wrq_runner::MockEngine::install();
    let engines = fake.tla_image(None);
    // The fake TLC emits a complete checkpoint, and refuses recovery from any other bytes.
    let java = engines
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("usr/bin/java");
    fs::write(&java, "#!/bin/sh\nif [ -f state/recover/queue.chkpt ]; then\n  test \"$(cat state/recover/queue.chkpt)\" = retained || exit 1\n  echo 'Recovery completed.'\nfi\nmkdir -p state/scratch/tlc\nprintf retained > state/scratch/tlc/queue.chkpt\necho 'Running check with fp 19 and seed 0'\necho 'Checkpointing completed.'\nexec sleep 5\n").unwrap();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = root.path().join("tree");
    let pool = root.path().join("pool");
    fs::create_dir_all(tree.join("model")).unwrap();
    fs::create_dir_all(&pool).unwrap();
    fs::write(tree.join("model/Long.tla"), "---- MODULE Long ----\n====\n").unwrap();
    fs::write(tree.join("model/job.cfg"), "INIT Init\nNEXT Next\n").unwrap();
    let file =
        JobFile::parse("[jobs.check]\nkind='tla'\nspec='Long'\ncfgs=['long.cfg']\nengine='tlc'\n")
            .unwrap();
    let input = TlaInput {
        configuration: "long.cfg".into(),
        size: None,
        identity: format!(
            "tlc {}",
            wrq_core::jar_version(&engines.join("jars")).unwrap()
        ),
    };
    let expansion = expand_tla(
        "check",
        file.tla("check").unwrap().unwrap(),
        &input,
        &Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: JobId::new("crash"),
            cpus: vec![0],
            borrowed: vec![],
            memory_mib: 512,
            tests_pool: None,
        },
        &SizeSpec {
            cpus: 1,
            memory_mib: 512,
            time_cap_secs: 300,
            may_borrow: false,
            disk_cap_mib: None,
        },
    )
    .unwrap();
    let config = RunnerConfig {
        scratch_dir: Some(fs::canonicalize(&pool).unwrap()),
        supervisor: Some(env!("CARGO_BIN_EXE_tlc-publication-fixture").into()),
        ..RunnerConfig::default()
    };
    let runner = Runner::new(root.path().join("attempts"), config.clone()).unwrap();
    let request = |id| RunRequest {
        id,
        tree: &tree,
        job: &expansion.job,
        cpu_ids: &[0],
        args: &[],
        project: "fixture",
        worktree: "/fixture",
        owner: None,
        tests_pool: None,
    };
    let attempt = runner
        .start_tla(
            request("crash"),
            &expansion.compose,
            &expansion.exec,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    let container = attempt.main_container_id.unwrap();
    let scratch = attempt.scratch_dir.unwrap();
    drop(runner);
    let container_root = fake.container_dir(&container).unwrap().join("job/state");
    let deadline = Instant::now() + Duration::from_secs(2);
    let pointer = container_root.join("tlc-snapshot.sqlite");
    while !pointer.exists() {
        assert!(Instant::now() < deadline, "live publication timed out");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    assert_eq!(
        fs::read(scratch.join("scratch/tlc/queue.chkpt")).unwrap(),
        b"retained"
    );
    assert_eq!(fake.docker(&["kill", "-9", &container]).code, 0);
    let generation = wrq_runner::snapshot_db::load(&pointer, |db| {
        db.query_one("SELECT generation FROM checkpoint_pointer", [], |row| {
            row.get::<_, i64>(0)
        })
    })
    .unwrap()
    .cast_unsigned();
    let published =
        fs::read(container_root.join(format!("snapshot-{generation}/queue.chkpt"))).unwrap();
    fs::remove_dir_all(scratch.join("scratch")).unwrap();
    let runner = Runner::open(root.path().join("attempts"), config.clone()).unwrap();
    let mut saved = runner.attempt("crash").unwrap();
    saved.boot_id = "previous-boot".into();
    runner.save_attempt(&saved).unwrap();
    drop(runner);
    let runner = Runner::new(root.path().join("attempts"), config).unwrap();
    let first = runner.poll("crash").unwrap();
    assert_eq!(
        first.outcome,
        Some(Outcome::Paused("interrupted by a host restart".into())),
        "{first:?}"
    );
    let checkpoint = first.checkpoint.unwrap();
    assert_eq!(
        fs::read(
            runner
                .checkpoint_directory(&checkpoint)
                .unwrap()
                .join("queue.chkpt")
        )
        .unwrap(),
        published
    );
    let mut exec = expansion.exec.clone();
    exec.recovery = Some(checkpoint.recovery.clone());
    exec.cap_secs = 0;
    runner
        .start_tla_from(
            request("resume"),
            &expansion.compose,
            &exec,
            &wrq_core::Expectation::Pass,
            Some(&checkpoint),
        )
        .unwrap();
    let resumed = finished(&runner, "resume");
    assert!(
        matches!(resumed.outcome, Some(Outcome::Paused(_))),
        "{resumed:?}"
    );
    assert!(runner
        .logs("resume")
        .unwrap()
        .iter()
        .any(|line| line.text.contains("Recovery completed.")));
}

#[test]
fn docker_tla_refuses_autosymmetry_opt_out_without_an_installed_supervisor() {
    let fake = wrq_runner::MockEngine::install();
    fs::create_dir_all("../../tmp").unwrap();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::new(
        root.path().join("attempts"),
        RunnerConfig {
            disk_floor: 0,
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let file = JobFile::parse(
        "[jobs.check]\nkind='tla'\nspec='Tiny'\ncfgs=['Tiny.cfg']\nautosymmetry=false",
    )
    .unwrap();
    let expansion = expand_tla(
        "check",
        file.tla("check").unwrap().unwrap(),
        &TlaInput {
            configuration: "Tiny.cfg".into(),
            size: None,
            identity: "tlx pinned".into(),
        },
        &Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: JobId::new("opt-out"),
            cpus: vec![0],
            borrowed: vec![],
            memory_mib: 512,
            tests_pool: None,
        },
        &SizeSpec {
            cpus: 1,
            memory_mib: 512,
            time_cap_secs: 30,
            may_borrow: false,
            disk_cap_mib: None,
        },
    )
    .unwrap();
    let before = fake.calls();
    let error = runner
        .start_tla(
            RunRequest {
                id: "opt-out",
                tree: root.path(),
                job: &expansion.job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &expansion.compose,
            &expansion.exec,
            &wrq_core::Expectation::Pass,
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("autosymmetry = false") && error.contains("supervisor"),
        "{error}"
    );
    assert_eq!(fake.calls(), before);
}

fn finished(runner: &Runner, id: &str) -> wrq_runner::Attempt {
    let resources = runner.resources(id).unwrap();
    if let Some(fake) = wrq_runner::MockEngine::current() {
        let mut args: Vec<&str> = vec!["wait"];
        args.extend(resources.iter().map(String::as_str));
        let reply = fake.docker(&args);
        assert_eq!(reply.code, 0, "{id}: {}", reply.text());
    } else {
        let waited = std::process::Command::new("timeout")
            .args(["45", "docker", "wait"])
            .args(&resources)
            .output()
            .unwrap();
        assert!(waited.status.success(), "{id}: {waited:?}");
    }
    let attempt = runner.poll(id).unwrap();
    assert_eq!(attempt.phase, Phase::Ended, "{id} did not settle");
    attempt
}

#[test]
fn docker_tla_pass_and_named_failure_tlx() {
    pass_and_named_failure("tlx");
}

#[test]
fn docker_tla_pass_and_named_failure_tlc() {
    pass_and_named_failure("tlc");
}

#[expect(clippy::too_many_lines, reason = "the test compares the outcomes")]
fn pass_and_named_failure(selected_engine: &str) {
    let fake = wrq_runner::MockEngine::install();
    let engines = fake.tla_image(None);
    let tlc = wrq_core::jar_version(&engines.join("jars")).unwrap();
    fs::create_dir_all("../../tmp").unwrap();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = root.path().join("tree");
    fs::create_dir_all(tree.join("model")).unwrap();
    fs::write(
        tree.join("model/Tiny.tla"),
        include_str!("fixtures/tla/Tiny.tla"),
    )
    .unwrap();
    let runner = Runner::new(
        root.path().join("attempts"),
        RunnerConfig {
            host: format!("tla-{}", root.path().file_name().unwrap().to_string_lossy()),
            disk_floor: 0,
            supervisor: supervisor::binary(),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    {
        let engine = selected_engine;
        for (name, header, invariant, expected) in [
            ("pass", "", "Safe", Outcome::Passed),
            ("fail", "\\* must fail Bad\n", "Bad", Outcome::Passed),
            ("unexpected", "", "Bad", Outcome::Unexpected),
        ] {
            let id = format!("{engine}-{name}");
            fs::write(
                tree.join("model/job.cfg"),
                format!("{header}INIT Init\nNEXT Next\nINVARIANT {invariant}\n"),
            )
            .unwrap();
            let expectation =
                wrq_core::tla_expectation(&fs::read_to_string(tree.join("model/job.cfg")).unwrap());
            let file = JobFile::parse(&format!(
                "[jobs.check]\nkind='tla'\nspec='Tiny'\ncfgs=['tiny.cfg']\nengine='{engine}'\n"
            ))
            .unwrap();
            let version = if engine == "tlx" {
                include_str!("../../../just/deps/tlx.rev").trim()
            } else {
                &tlc
            };
            let input = TlaInput {
                configuration: "tiny.cfg".into(),
                size: None,
                identity: format!("{engine} {version}"),
            };
            let expansion = expand_tla(
                "check",
                file.tla("check").unwrap().unwrap(),
                &input,
                &Admission {
                    cpu_rounded_from: None,
                    tmpfs_mib: 0,
                    log_reserve_mib: 0,
                    tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
                    id: JobId::new(&id),
                    cpus: vec![0],
                    borrowed: vec![],
                    memory_mib: 512,
                    tests_pool: None,
                },
                &SizeSpec {
                    cpus: 1,
                    memory_mib: 512,
                    time_cap_secs: 30,
                    may_borrow: false,
                    disk_cap_mib: None,
                },
            )
            .unwrap();
            let mut attempt = runner
                .start_tla(
                    RunRequest {
                        id: &id,
                        tree: &tree,
                        job: &expansion.job,
                        cpu_ids: &[0],
                        args: &[],
                        project: "fixture",
                        worktree: "/fixture",
                        owner: None,
                        tests_pool: None,
                    },
                    &expansion.compose,
                    &expansion.exec,
                    &expectation,
                )
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(300);
            while attempt.phase != Phase::Ended {
                assert!(Instant::now() < deadline);
                wrq_runner::clock::sleep_blocking(Duration::from_millis(30));
                attempt = runner.poll(&id).unwrap();
            }
            assert_eq!(
                attempt.outcome,
                Some(expected),
                "{:?}",
                runner.logs(&id).unwrap()
            );
            let facts = attempt.facts.as_ref().unwrap();
            assert!(facts.tla.counts.unwrap().generated > 0);
            assert_eq!(attempt.memory_limit, 512 << 20);
            assert_eq!(attempt.cpu_ids, [0]);
            assert_eq!(runner.poll(&id).unwrap(), attempt);
            assert_eq!(runner.resources(&id).unwrap(), [] as [String; 0]);
        }
    }
}

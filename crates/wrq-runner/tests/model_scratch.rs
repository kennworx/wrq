//! Model-check scratch mounts use the ordinary disposable-volume lifecycle.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures retain their call site"
)]
use std::fs;
use wrq_core::{Admission, JobFile, JobId, SizeSpec, TlaInput};
use wrq_runner::{expand_quint, expand_tla, Phase, RunRequest, Runner, RunnerConfig};

// r[verify jobs.model-oom]
// r[verify jobs.checkpoint-retention]
#[test]
fn oom_tlc_settlement_recovers_published_checkpoint_when_diff_hides_scratch() {
    check_tlc_published_checkpoint(false);
}

#[test]
fn restarted_runner_recovers_tlc_published_checkpoint_after_scratch_loss() {
    check_tlc_published_checkpoint(true);
}

#[expect(
    clippy::too_many_lines,
    reason = "exercise checkpoint settlement through the configured runner"
)]
fn check_tlc_published_checkpoint(restart: bool) {
    use std::time::Duration;
    let fake = wrq_runner::MockEngine::install();
    fake.tla_image(None);
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let pool = root.path().join("pool");
    let tree = root.path().join("tree");
    fs::create_dir_all(&pool).unwrap();
    fs::create_dir_all(&tree).unwrap();
    let file =
        JobFile::parse("[jobs.c]\nkind='tla'\nspec='Tiny'\nengine='tlc'\ncfgs=['Tiny.cfg']\n")
            .unwrap();
    let admission = Admission {
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
        id: JobId::new("check"),
        cpus: vec![0],
        borrowed: vec![],
        memory_mib: 512,
        tests_pool: None,
    };
    let size = SizeSpec {
        cpus: 1,
        memory_mib: 512,
        time_cap_secs: 300,
        may_borrow: false,
        disk_cap_mib: None,
    };
    let input = TlaInput {
        configuration: "Tiny.cfg".into(),
        size: None,
        identity: "unused".into(),
    };
    let mut expanded = expand_tla(
        "c",
        file.tla("c").unwrap().unwrap(),
        &input,
        &admission,
        &size,
    )
    .unwrap();
    expanded.job.command = vec!["sleep".into(), "600".into()];
    let runner = Runner::new(
        root.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(fs::canonicalize(&pool).unwrap()),
            state_copy_retry_delays: [Duration::ZERO; 2],
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let attempt = runner
        .start_tla(
            RunRequest {
                id: "oom-tlc",
                tree: &tree,
                job: &expanded.job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &expanded.compose,
            &expanded.exec,
            &wrq_core::Expectation::Pass,
        )
        .unwrap();
    assert!(
        attempt.scratch_dir.is_some(),
        "configured TLC must mount scratch"
    );
    let container = attempt.main_container_id.unwrap();
    let state = root.path().join("state");
    fs::create_dir_all(state.join("snapshot-1")).unwrap();
    fs::create_dir_all(state.join("tlc-snapshot.new.2")).unwrap();
    fs::create_dir_all(state.join("scratch/run")).unwrap();
    fs::write(state.join("snapshot-1/queue.chkpt"), "complete").unwrap();
    fs::write(state.join("scratch/run/queue.chkpt"), "unpublished").unwrap();
    fs::write(state.join("tlc-snapshot.new.2/queue.chkpt"), "partial").unwrap();
    fs::write(
        state.join("tlc-snapshot.json"),
        r#"{"format":2,"generation":1,"elapsed_ms":1}"#,
    )
    .unwrap();
    fs::write(
        state.join("engine.log"),
        "Running check with fp 19 and seed 0\nCheckpointing completed.\n",
    )
    .unwrap();
    assert_eq!(
        fake.docker(&[
            "cp",
            state.to_str().unwrap(),
            &format!("{container}:/job/state")
        ])
        .code,
        0
    );
    let runner = if restart {
        // Simulate the runner disappearing without cleaning the running attempt. The engine's
        // mounted scratch is disposable; the generation named by the pointer is not.
        let scratch = attempt.scratch_dir.unwrap().join("scratch");
        fs::remove_dir_all(scratch).unwrap();
        drop(runner);
        let restarted = Runner::new(
            root.path().join("attempts"),
            RunnerConfig {
                scratch_dir: Some(fs::canonicalize(&pool).unwrap()),
                state_copy_retry_delays: [Duration::ZERO; 2],
                ..RunnerConfig::default()
            },
        )
        .unwrap();
        assert_eq!(restarted.attempt("oom-tlc").unwrap().phase, Phase::Running);
        restarted
    } else {
        runner
    };
    fake.kill_for_memory(&container);
    let settled = runner.poll("oom-tlc").unwrap();
    assert_eq!(settled.outcome, Some(wrq_runner::Outcome::Oom));
    let checkpoint = settled
        .checkpoint
        .expect("published checkpoint must survive OOM");
    assert_eq!(
        fs::read_to_string(
            runner
                .checkpoint_directory(&checkpoint)
                .unwrap()
                .join("queue.chkpt")
        )
        .unwrap(),
        "complete"
    );
}

#[test]
fn tla_configured_scratch_is_prepared_swept_and_released() {
    check_model_scratch("t", true);
}

#[test]
fn tlc_on_a_configured_host_uses_scratch_pool() {
    check_model_scratch("c", true);
}

#[test]
fn quint_with_tlc_on_a_configured_host_uses_scratch_pool() {
    check_model_scratch("d", true);
}

#[test]
fn quint_configured_scratch_is_prepared_swept_and_released() {
    check_model_scratch("q", true);
}

#[test]
fn tla_without_scratch_keeps_the_container_layer() {
    check_model_scratch("t", false);
}

#[test]
fn quint_without_scratch_keeps_the_container_layer() {
    check_model_scratch("q", false);
}

#[test]
fn tlc_without_scratch_keeps_the_container_layer() {
    check_model_scratch("c", false);
}

#[test]
fn quint_with_tlc_without_scratch_keeps_the_container_layer() {
    check_model_scratch("d", false);
}

#[expect(
    clippy::too_many_lines,
    reason = "one fixture checks the full model-check scratch lifecycle"
)]
fn check_model_scratch(kind: &str, configured: bool) {
    let fake = wrq_runner::MockEngine::install();
    fake.tla_image(None);
    fake.quint_image(None);
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let pool = root.path().join("pool");
    fs::create_dir(&pool).unwrap();
    let pool = fs::canonicalize(pool).unwrap();
    let files = JobFile::parse("[jobs.t]\nkind='tla'\nspec='Tiny'\ncfgs=['Tiny.cfg']\n[jobs.c]\nkind='tla'\nspec='Tiny'\nengine='tlc'\ncfgs=['Tiny.cfg']\n[jobs.q]\nkind='quint'\nmodel='tiny.qnt'\nmodule='tiny'\ninit='init'\nstep='step'\ninvariants=['Safe']\n[jobs.d]\nkind='quint'\nmodel='tiny.qnt'\nmodule='tiny'\nengine='tlc'\ninit='init'\nstep='step'\ninvariants=['Safe']\n").unwrap();
    let admission = Admission {
        cpu_rounded_from: None,
        tmpfs_mib: 0,
        log_reserve_mib: 0,
        tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
        id: JobId::new("check"),
        cpus: vec![0],
        borrowed: vec![],
        memory_mib: 512,
        tests_pool: None,
    };
    let size = SizeSpec {
        cpus: 1,
        memory_mib: 512,
        time_cap_secs: 300,
        may_borrow: false,
        disk_cap_mib: None,
    };
    {
        let case = format!("{kind}-{configured}");
        let tree = root.path().join(&case);
        fs::create_dir(&tree).unwrap();
        let input = TlaInput {
            configuration: if matches!(kind, "q" | "d") {
                "tiny.qnt"
            } else {
                "Tiny.cfg"
            }
            .into(),
            size: None,
            identity: "unused".into(),
        };
        let mut expanded = if matches!(kind, "t" | "c") {
            expand_tla(
                kind,
                files.tla(kind).unwrap().unwrap(),
                &input,
                &admission,
                &size,
            )
            .unwrap()
        } else {
            expand_quint(
                kind,
                files.quint(kind).unwrap().unwrap(),
                &input,
                &admission,
                &size,
            )
            .unwrap()
        };
        expanded.job.command = if kind == "q" && configured {
            vec!["true".into()]
        } else {
            vec!["sleep".into(), "600".into()]
        };
        let runner = Runner::new(
            root.path().join(format!("attempts-{case}")),
            RunnerConfig {
                scratch_dir: configured.then(|| pool.clone()),
                ..RunnerConfig::default()
            },
        )
        .unwrap();
        let attempt = runner
            .start_tla(
                RunRequest {
                    id: &case,
                    tree: &tree,
                    job: &expanded.job,
                    cpu_ids: &[0],
                    args: &[],
                    project: "fixture",
                    worktree: "/fixture",
                    owner: None,
                    tests_pool: None,
                },
                &expanded.compose,
                &expanded.exec,
                &wrq_core::Expectation::Pass,
            )
            .unwrap();
        assert_eq!(attempt.phase, Phase::Running, "{attempt:?}");
        let override_text =
            fs::read_to_string(runner.directory(&case).join("override.yml")).unwrap();
        let inspected = fake.docker(&["inspect", attempt.main_container_id.as_deref().unwrap()]);
        assert_eq!(inspected.code, 0);
        let inspected: serde_json::Value = serde_json::from_slice(&inspected.stdout).unwrap();
        let mounts = inspected
            .as_array()
            .unwrap()
            .first()
            .unwrap()
            .get("Mounts")
            .unwrap()
            .as_array()
            .unwrap();
        let mounted = mounts.iter().any(|mount| {
            mount.get("Destination").and_then(serde_json::Value::as_str)
                == Some("/job/state/scratch")
        });
        let on_pool = configured;
        assert_eq!(mounted, on_pool, "{inspected}");
        if on_pool {
            let path = attempt.scratch_dir.as_ref().unwrap();
            assert_eq!(
                path,
                &pool
                    .join(runner.instance())
                    .join(&attempt.project_name)
                    .join(&case)
            );
            assert!(path.join("scratch").is_dir());
            assert!(
                override_text.contains("/job/state/scratch"),
                "{override_text}"
            );
            assert!(override_text.contains(&path.join("scratch").to_string_lossy().to_string()));
            if kind == "t" {
                let orphan = path.parent().unwrap().join("crashed/scratch");
                fs::create_dir_all(&orphan).unwrap();
                runner.maintain().unwrap();
                assert!(!orphan.exists());
                assert!(path.join("scratch").is_dir());
            }
        } else {
            assert!(attempt.scratch_dir.is_none());
            assert!(!override_text.contains("/job/state/scratch"));
        }
        let path = attempt.scratch_dir.clone();
        if kind == "q" && configured {
            assert_eq!(runner.poll(&case).unwrap().phase, Phase::Ended);
        } else {
            runner.cancel(&case).unwrap();
        }
        if let Some(path) = path {
            assert!(!path.exists());
        }
    }
}

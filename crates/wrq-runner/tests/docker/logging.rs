use crate::*;

fn log_fixture(script: &str) -> (scratch::Scratch, Runner, wrq_core::ContainerJob) {
    let (dir, runner, mut job) = fixture(script);
    let mount = dir.path().join("job-logs");
    fs::create_dir(&mount).unwrap();
    std::env::set_var("WRQ_JOB_LOG_MOUNT", &mount);
    let mut config = runner.config().clone();
    config.orphan_grace = Duration::ZERO;
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    depends_on: [sidecar]\n    logging: {driver: none, options: {unrelated: discarded}}\n  sidecar:\n    image: alpine:3.20\n    command: ['sleep', '60']\n",
    )
    .unwrap();
    job.sidecars
        .insert("sidecar".into(), wrq_core::SidecarCap::default());
    (dir, runner, job)
}

fn log_configs(runner: &Runner) -> Vec<(String, serde_json::Value)> {
    runner
        .resources("acceptance")
        .unwrap()
        .iter()
        .map(|id| {
            let value: serde_json::Value = serde_json::from_str(&docker(&["inspect", id])).unwrap();
            let service = value
                .pointer("/0/Config/Labels/com.docker.compose.service")
                .and_then(serde_json::Value::as_str)
                .unwrap()
                .to_owned();
            (
                service,
                value.pointer("/0/HostConfig/LogConfig").unwrap().clone(),
            )
        })
        .collect()
}

// r[verify jobs.engine-logs]
#[test]
fn docker_logging_tmpfs_keeps_streams_observable_and_cleans_up() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("printf tail; printf error-tail >&2");
    start(&dir, &runner, &job);
    let configs = log_configs(&runner);
    let log_dir = dir
        .path()
        .join("job-logs")
        .join(runner.instance())
        .join("acceptance");
    let both_files_existed = log_dir.join("acceptance-job.log").is_file()
        && log_dir.join("acceptance-sidecar.log").is_file();
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_eq!(configs.len(), 2);
    assert!(both_files_existed);
    for (service, config) in configs {
        let path = format!("{}/acceptance/acceptance-{service}.log", runner.instance());
        assert_eq!(config["Type"], "k8s-file");
        assert_eq!(
            config["Config"],
            serde_json::json!({"path": format!("/dev/shm/wrq/{path}"), "max-size": "67108864"})
        );
        assert!(!dir.path().join("job-logs").join(path).exists());
    }
    let log = runner.logs("acceptance").unwrap();
    assert!(log
        .iter()
        .any(|l| l.text == "tail" && l.stream == wrq_runner::Stream::Stdout));
    assert!(log
        .iter()
        .any(|l| l.text == "error-tail" && l.stream == wrq_runner::Stream::Stderr));
    assert_clean(&runner);
}

#[test]
fn docker_logging_tmpfs_distinguishes_no_file_from_a_zero_length_file() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("true");
    start(&dir, &runner, &job);
    assert_eq!(finish(&runner).log_bytes, Some(0));
    assert_clean(&runner);
    // Compose creates no service log if its first image cannot be found.
    let (dir, runner, job) = log_fixture("true");
    let compose = dir.path().join("tree/compose.yml");
    let text = fs::read_to_string(&compose)
        .unwrap()
        .replace("alpine:3.20", "missing.invalid/alpine");
    fs::write(compose, text).unwrap();
    start(&dir, &runner, &job);
    let attempt = runner.attempt("acceptance").unwrap();
    assert!(matches!(attempt.outcome, Some(Outcome::Error(_))));
    assert!(attempt.cleaned);
    assert_eq!(attempt.log_bytes, None);
    assert_clean(&runner);
}

#[test]
fn docker_logging_tmpfs_sampling_error_does_not_block_cleanup() {
    let _fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("true");
    start(&dir, &runner, &job);
    edit_state(&runner, |state| state["phase"] = serde_json::json!("Ended"));
    let path = dir
        .path()
        .join("job-logs")
        .join(runner.instance())
        .join("acceptance");
    fs::remove_dir_all(&path).unwrap();
    // The log path can't be listed, but teardown can remove a directory symlink itself.
    std::os::unix::fs::symlink(dir.path().join("tree/compose.yml"), &path).unwrap();
    let attempt = runner.poll("acceptance").unwrap();
    assert!(attempt.cleaned);
    assert_eq!(attempt.log_bytes, None);
    assert!(attempt
        .diagnostics
        .iter()
        .any(|note| note.contains("engine log size")));
    assert_clean(&runner);
}

// r[verify jobs.engine-logs]
#[test]
fn docker_logging_tmpfs_rollover_replays_both_streams_at_exit() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("echo before; echo before-error >&2; sleep 60");
    start(&dir, &runner, &job);
    let first = poll_patiently(&runner, "acceptance");
    assert_eq!(first.phase, Phase::Running);
    let container = first.main_container_id.unwrap();
    assert_eq!(poll_patiently(&runner, "acceptance").phase, Phase::Running);

    let path = dir
        .path()
        .join("job-logs")
        .join(runner.instance())
        .join("acceptance/acceptance-job.log");
    // Replace the file, not just its contents. The new generation has already grown beyond
    // the old cursor in stdout and has exactly the old cursor's length in stderr.
    tempfile::NamedTempFile::new_in(path.parent().unwrap())
        .unwrap()
        .persist(&path)
        .unwrap();
    let marker = "[step 1 rollover: passed in 1s]";
    fake.replace_logs(&container, &format!("after\n{marker}\n"), "after-error\n");
    fake.mark_exited(&container);
    let config = runner.config().clone();
    drop(runner);
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();

    let ended = finish(&runner);
    assert_eq!(ended.outcome, Some(Outcome::Passed));
    let log = runner.logs("acceptance").unwrap();
    for (stream, texts) in [
        (wrq_runner::Stream::Stdout, vec!["before", "after", marker]),
        (
            wrq_runner::Stream::Stderr,
            vec!["before-error", "after-error"],
        ),
    ] {
        assert_eq!(
            log.iter()
                .filter(|line| line.stream == stream)
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            texts
        );
    }
    assert!(ended
        .steps
        .iter()
        .any(|step| step.name == "rollover" && step.status == "passed in 1s"));
    assert!(log
        .iter()
        .any(|line| line.stream == wrq_runner::Stream::Marker
            && line.text.contains("engine log rolled over")));
    assert_clean(&runner);
}

// r[verify jobs.engine-logs]
#[test]
fn docker_logging_tmpfs_cancel_and_restart_sweep() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("echo alive; sleep 60");
    start(&dir, &runner, &job);
    let instance = dir.path().join("job-logs").join(runner.instance());
    let active = instance.join("acceptance/acceptance-job.log");
    let orphan = instance.join("lost/lost-job.log");
    let foreign = dir.path().join("job-logs/foreign/lost/lost-job.log");
    for path in [&orphan, &foreign] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "orphaned log").unwrap();
    }
    let config = runner.config().clone();
    drop(runner);
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    let active_was_kept = active.exists();
    assert_eq!(
        cancel_patiently(&runner, "acceptance").outcome,
        Some(Outcome::Cancelled)
    );
    assert!(active_was_kept);
    assert!(!active.exists());
    assert!(!orphan.exists());
    assert!(foreign.exists());
    assert_clean(&runner);
}

#[test]
fn compose_image_receipt_keeps_a_retried_create_unknown() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, plain, job) = log_fixture("echo fallback");
    let runner = Runner::open_combined(dir.path(), plain.config().clone()).unwrap();
    let tree = dir.path().join("tree");
    let inspect = |tag| docker(&["image", "inspect", "--format", "{{.Id}}", tag]);
    fake.image("alpine:3.20", &tree);
    let old = inspect("alpine:3.20");
    fs::write(tree.join("next"), "new").unwrap();
    fake.image("local:next", &tree);
    let new = inspect("local:next");
    assert_ne!(old, new);
    let first = dir.path().join("first-image");
    let first_hook = first.clone();
    let failed_once = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    fake.on_compose(move |engine, args| {
        let joined = args.join(" ");
        if joined.contains(" create --")
            && joined.ends_with(" job")
            && !failed_once.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            engine.clear_compose_hook();
            let refs: Vec<&str> = std::iter::once("compose")
                .chain(args.iter().map(String::as_str))
                .collect();
            let _ = engine.docker(&refs);
            if let Some(project) = args
                .windows(2)
                .find(|w| w[0] == "-p" || w[0] == "--project-name")
                .map(|w| &w[1])
            {
                let job_c = format!("{project}-job-1");
                let img = engine.docker(&["inspect", "--format", "{{.Image}}", &job_c]);
                let _ = fs::write(&first_hook, img.text());
            }
            let _ = engine.docker(&["tag", "local:next", "alpine:3.20"]);
            #[cfg(unix)]
            let status = {
                use std::os::unix::process::ExitStatusExt as _;
                std::process::ExitStatus::from_raw(1 << 8)
            };
            #[cfg(not(unix))]
            let status = std::process::ExitStatus::default();
            return Some(Ok(std::process::Output {
                status,
                stdout: Vec::new(),
                stderr:
                    b"Error response from daemon: unknown log opt 'path' for k8s-file log driver\n"
                        .to_vec(),
            }));
        }
        None
    });
    start(&dir, &runner, &job);
    assert_eq!(fs::read_to_string(first).unwrap().trim(), old);
    let containers = runner.resources("acceptance").unwrap();
    assert_eq!(containers.len(), 2);
    for id in containers {
        assert_eq!(docker(&["inspect", "--format", "{{.Image}}", &id]), new);
    }
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_eq!(
        pending_image_uses(dir.path()),
        2,
        "create and launch both stay unknown"
    );
    assert_eq!(exact_use(dir.path(), &old), None);
    assert_eq!(exact_use(dir.path(), &new), None);
    for tag in ["alpine:3.20", "local:next", &old] {
        assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
    }
}

#[test]
fn docker_logging_tmpfs_refusal_recreates_partial_project_with_json_file() {
    let fake = wrq_runner::MockEngine::install();
    let (dir, runner, job) = log_fixture("echo fallback");
    std::env::set_var("FAKE_DOCKER_REFUSE_LOG_PATH", "sidecar");
    start(&dir, &runner, &job);
    let configs = log_configs(&runner);
    assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
    assert_eq!(configs.len(), 2);
    for (_, config) in configs {
        assert_eq!(
            config,
            serde_json::json!({"Type": "json-file", "Config": {}})
        );
    }
    let creates = || {
        fake.calls()
            .iter()
            .filter(|call| call.contains(" create --build "))
            .count()
    };
    assert_eq!(creates(), 2);
    assert!(runner
        .logs("acceptance")
        .unwrap()
        .iter()
        .any(|line| line.text == "fallback"));
    assert!(!dir
        .path()
        .join("job-logs")
        .join(runner.instance())
        .join("acceptance")
        .exists());
    assert_clean(&runner);

    runner
        .start(RunRequest {
            id: "next-job",
            tree: &dir.path().join("tree"),
            job: &job,
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    assert_eq!(
        finish_attempt(&runner, "next-job").outcome,
        Some(Outcome::Passed)
    );
    assert_eq!(creates(), 3);
}

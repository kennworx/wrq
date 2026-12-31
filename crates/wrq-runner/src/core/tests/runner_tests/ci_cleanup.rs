/// The end of a Forgejo one-job removes the task containers it can attribute to the job (its wrq
/// labels, or a task's name on the job's network), keeps other containers and reports retained
/// volume mounts once (the fake's form of the e2e kill test).
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario sets up every kind of task resource"
)]
fn docker_forgejo_cleanup_removes_only_attributable_task_containers_and_keeps_volumes() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: format!("forgejo-cleanup-{}", std::process::id()),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start_forgejo_with_files(
            RunRequest {
                id: "kill",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[],
        )
        .unwrap();
    let claim = runner
        .start_forgejo_with_files(
            RunRequest {
                id: "failed-claim",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[],
        )
        .unwrap();
    let main = runner.inspect(&claim.id).unwrap().pop().unwrap();
    fake.kill_for_memory(&main.id);
    assert_eq!(
        runner.set_frozen(&claim.id, true).unwrap().phase,
        crate::Phase::Ended
    );
    let network = format!("{}-default", attempt.project_name);
    let task = |job: &str| {
        format!(
            "--label wrq.managed=true --label wrq.component=ci-task --label wrq.job={job} --label wrq.runner={} --label wrq.source.project=sergey/demo --label wrq.source.commit=3a4b5c6d --label wrq.source.run=2739 --label wrq.name=gate",
            runner.instance()
        )
    };
    let create = |line: &str| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let made = fake.docker(&[&["create"][..], &words].concat());
        assert_eq!(made.code, 0, "{line}: {}", made.stderr);
    };
    let networks = fake
        .docker(&["network", "ls", "--format", "{{.Name}}"])
        .text();
    assert!(networks.lines().any(|name| name == network), "{networks}");
    let info = fake.docker(&["volume", "inspect", "wrq-tools"]);
    assert_eq!(info.code, 0, "{}", info.stderr);
    assert!(info.text().contains("wrq.persistent"));
    create(&format!(
        "--name FORGEJO-ACTIONS-TASK-1_job {} --network {network} -v wrq-tools:/opt/wrq/tools -v pair:/a -v pair-env:/b alpine:3.20",
        task("kill")
    ));
    create(&format!(
        "--name FORGEJO-ACTIONS-TASK-2_job {} -v shared:/a -v shared-env:/b -v alone:/c alpine:3.20",
        task("kill")
    ));
    create("--name outside -v shared:/x alpine:3.20");
    create(&format!(
        "--name FORGEJO-ACTIONS-TASK-3_step --network {network} alpine:3.20"
    ));
    create("--name FORGEJO-ACTIONS-TASK-4_elsewhere alpine:3.20");
    assert!(
        !runner.set_frozen("kill", true).unwrap().frozen,
        "one-job alone cannot confirm a task pause"
    );
    let task_file = tree.join("task.yml");
    fs::write(&task_file, format!("services:\n  task:\n    container_name: load-freeze-task\n    image: alpine:3.20\n    command: [sleep, '600']\n    labels:\n      wrq.managed: 'true'\n      wrq.component: ci-task\n      wrq.job: kill\n      wrq.host: {}\n      wrq.runner: {}\n", attempt.host, runner.instance())).unwrap();
    let compose = [
        "compose",
        "--project-name",
        "load-freeze",
        "--file",
        task_file.to_str().unwrap(),
    ];
    for verb in ["create", "start"] {
        let reply = fake.docker(&[compose.as_slice(), &[verb, "task"]].concat());
        assert_eq!(reply.code, 0, "{}", reply.stderr);
    }
    let main = runner
        .inspect("kill")
        .unwrap()
        .into_iter()
        .find(|c| crate::lifecycle::is_main(&attempt, c))
        .unwrap();
    let task_id = fake
        .docker(&[
            "ps",
            "--all",
            "--filter",
            "label=wrq.component=ci-task",
            "--filter",
            &format!("label=wrq.host={}", attempt.host),
            "--quiet",
            "--no-trunc",
        ])
        .text();
    let status = |id| {
        let observation = fake.docker(&["inspect", id]);
        assert_eq!(observation.code, 0, "{id}: {}", observation.stderr);
        serde_json::from_str::<serde_json::Value>(&observation.text()).unwrap()[0]["State"]
            ["Status"]
            .clone()
    };
    std::env::set_var("FAKE_DOCKER_FAIL_PAUSE", task_id.trim());
    let refused = runner.set_frozen("kill", true);
    let observed = runner.poll("kill");
    std::env::remove_var("FAKE_DOCKER_FAIL_PAUSE");
    refused.unwrap_err();
    assert!(!observed.unwrap().frozen);
    assert!(runner.attempt("kill").unwrap().freeze_intent.is_some());
    let restarted = Runner::open(dir.path().join("attempts"), runner.config.clone()).unwrap();
    let tracked = ["kill".to_owned()].into();
    restarted
        .maintain_recovering(
            &tracked,
            &tracked,
            std::num::NonZeroUsize::MIN,
            || {},
            |_| {},
        )
        .unwrap();
    assert!(restarted.attempt("kill").unwrap().freeze_intent.is_none());
    assert_eq!(
        status(task_id.trim()),
        "running",
        "startup must not replay the withdrawn pause"
    );
    assert!(!runner.poll("kill").unwrap().frozen);
    assert_eq!(status(task_id.trim()), "running");
    let mut frozen = runner.set_frozen("kill", true).unwrap();
    assert_eq!(status(task_id.trim()), "paused");
    assert_eq!(status(&main.id), "running", "one-job keeps reporting");
    let since = frozen.overload_freeze.since_ms.unwrap() - 310_000;
    frozen.overload_freeze.since_ms = Some(since);
    frozen.started_ms = since - 5_000;
    runner.save(&frozen).unwrap();
    assert_eq!(
        runner.poll("kill").unwrap().phase,
        crate::Phase::Running,
        "frozen time does not count against wrq's timeout"
    );
    create(&format!(
        "--name late-task {} --label wrq.host={} alpine:3.20",
        task("kill"),
        attempt.host
    ));
    fake.join_network("late-task", &network, &[]);
    let late = fake.docker(&["inspect", "late-task"]);
    let late: serde_json::Value = serde_json::from_slice(&late.stdout).unwrap();
    std::env::set_var("FAKE_DOCKER_FAIL_PAUSE", late[0]["Id"].as_str().unwrap());
    let thawed = runner.set_frozen("kill", false);
    std::env::remove_var("FAKE_DOCKER_FAIL_PAUSE");
    attempt = thawed.unwrap();
    assert_eq!(status("late-task"), "running");
    assert_eq!(status(task_id.trim()), "running");
    assert!(attempt.overload_freeze.since_ms.is_none());
    assert_eq!(
        fake.docker(&[compose.as_slice(), &["down"]].concat()).code,
        0
    );
    create(&format!(
        "--name another-job {} alpine:3.20",
        task("another")
    ));
    runner
        .end(&mut attempt, Outcome::Error("killed".into()))
        .unwrap();
    assert!(attempt.cleaned);
    let names = fake
        .docker(&["container", "ls", "--all", "--format", "{{.Names}}"])
        .text();
    let mut kept: Vec<&str> = names.lines().collect();
    kept.sort_unstable();
    assert_eq!(
        kept,
        ["FORGEJO-ACTIONS-TASK-4_elsewhere", "another-job", "outside"]
    );
    let volumes = fake.docker(&["volume", "ls", "--quiet"]).text();
    let mut volumes: Vec<&str> = volumes.lines().collect();
    volumes.sort_unstable();
    let retained_names = ["alone", "pair", "pair-env", "shared", "shared-env"];
    assert_eq!(volumes, [&retained_names[..], &["wrq-tools"]].concat());
    let report: Vec<_> = attempt
        .log
        .iter()
        .filter(|line| line.text.contains("task may remain claimed"))
        .map(|line| line.text.clone())
        .collect();
    assert_eq!(report.len(), 1, "{report:?}");
    assert!(!report[0].contains("wrq-tools"), "{:?}", report);
    let (removed, retained) = report[0].split_once("retained volumes").unwrap();
    assert!(removed.contains("removed volumes: none"), "{removed}");
    for name in retained_names {
        assert!(
            retained.contains(&format!("volume {name} created 20")),
            "{retained}"
        );
        assert!(retained.contains("mounted by FORGEJO-ACTIONS-TASK-2_job"));
    }
    runner
        .end(&mut attempt, Outcome::Error("again".into()))
        .unwrap();
    for args in [
        &[
            "rm",
            "--force",
            "outside",
            "FORGEJO-ACTIONS-TASK-4_elsewhere",
            "another-job",
        ][..],
        &[
            "volume",
            "rm",
            "alone",
            "pair",
            "pair-env",
            "shared",
            "shared-env",
            "wrq-tools",
        ],
    ] {
        assert_eq!(fake.docker(args).code, 0, "{args:?}");
    }
}

#[test]
fn forgejo_recovery_tolerates_a_task_removed_after_listing_but_not_an_inspect_refusal() {
    forgejo_recovery_with_vanished_task("");
}

#[test]
fn forgejo_recovery_tolerates_podmans_missing_task_response() {
    forgejo_recovery_with_vanished_task(
        "no container with name or ID \"{id}\" found: no such container",
    );
}

#[test]
fn forgejo_recovery_tolerates_podman_state_refresh_after_task_removal() {
    for message in [
        "no container with ID {id} found in database: no such container",
        "container {id} does not exist in database: no such container",
    ] {
        forgejo_recovery_with_vanished_task(message);
    }
}

fn forgejo_recovery_with_vanished_task(podman: &str) {
    use std::fs;
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let runner =
        crate::Runner::open(root.join("attempts"), crate::RunnerConfig::default()).unwrap();
    let mut attempt = crate::retention_tests::attempt();
    attempt.forgejo_cleanup = Some(crate::model::CiTaskCleanup::default());
    attempt.outcome = Some(crate::Outcome::Passed);
    fs::create_dir(runner.directory(&attempt.id)).unwrap();
    runner.save(&attempt).unwrap();
    let task = fake.docker(&[
        "create",
        "--name",
        "FORGEJO-ACTIONS-TASK-2_step",
        "alpine:3.20",
    ]);
    assert_eq!(task.code, 0);
    let id = task.text().trim().to_owned();
    let allow_remove = root.join("allow-remove");
    let podman = podman.replace("{id}", &id);
    // Reproduce another attempt's teardown between the engine-wide name listing and this
    // attempt's inspect. Return the captured listing, even though the container is now gone.
    let allow_remove_hook = allow_remove.clone();
    let id_hook = id.clone();
    let podman_hook = podman.to_owned();
    fake.on_call(move |engine, op| {
        if op == format!("inspect {id_hook}") {
            if !allow_remove_hook.exists() {
                return Some(Err(std::io::Error::other("permission denied")));
            }
            let _ = engine.docker(&["container", "rm", "--force", &id_hook]);
            if !podman_hook.is_empty() {
                return Some(Err(std::io::Error::other(format!(
                    "Error response from daemon: {podman_hook}"
                ))));
            }
        }
        None
    });
    let error = runner.cleanup_ci_tasks(&mut attempt).unwrap_err();
    assert!(error.to_string().contains("permission denied"), "{error}");
    assert!(!attempt.forgejo_cleanup.as_ref().unwrap().prepared);
    fs::write(allow_remove, "").unwrap();
    runner.cleanup_ci_tasks(&mut attempt).unwrap();
    fake.clear_hook();
    assert!(attempt.forgejo_cleanup.unwrap().prepared);
    assert_ne!(fake.docker(&["container", "inspect", &id]).code, 0);
}

fn container_status(runner: &Runner) -> String {
    let id = docker(&[
        "container",
        "ls",
        "--all",
        "--quiet",
        "--filter",
        &format!("label=wrq.host={}", runner.config().host),
        "--filter",
        "label=wrq.job=acceptance",
    ]);
    docker(&["inspect", "--format", "{{.State.Status}}", &id])
}

#[test]
fn docker_freeze_pauses_the_containers_and_unfreeze_runs_them_again() {
    let _docker = wrq_runner::MockEngine::install();
    // The job adds a line to a file that the test counts with `docker exec`. That the engine
    // really stops a frozen job's processes is in e2e.
    let (dir, runner, job) = fixture("while :; do echo tick >> count; sleep 0.2; done");
    start(&dir, &runner, &job);
    assert_eq!(poll_patiently(&runner, "acceptance").phase, Phase::Running);
    assert_eq!(container_status(&runner), "running");

    let frozen = runner.set_load_frozen("acceptance", true, 0).unwrap();
    assert_eq!(frozen.overload_freeze.control_revision, Some(1));
    assert!(frozen.frozen);
    assert_eq!(container_status(&runner), "paused");
    let count = |runner: &Runner| {
        let id = runner.resources("acceptance").unwrap().remove(0);
        docker(&["exec", &id, "cat", "/work/count"]).lines().count()
    };
    assert_eq!(
        runner.set_frozen("acceptance", true).unwrap(),
        frozen,
        "freezing twice is a no-op"
    );
    let polled = poll_patiently(&runner, "acceptance");
    assert!(
        polled.frozen && polled.phase == Phase::Running,
        "poll keeps the freeze"
    );

    let thawed = runner.set_load_frozen("acceptance", false, 1).unwrap();
    assert_eq!(thawed.overload_freeze.control_revision, Some(2));
    assert!(thawed.unfreeze_ack);
    let late = runner.set_load_frozen("acceptance", true, 0).unwrap();
    assert_eq!(late.overload_freeze.control_revision, Some(2));
    assert!(
        !late.frozen,
        "a delayed freeze cannot undo an acknowledged thaw"
    );
    assert_eq!(container_status(&runner), "running");
    let before = count(&runner);
    wrq_runner::clock::sleep_blocking(Duration::from_millis(700));
    assert!(count(&runner) > before, "it runs again");

    // Cancelling a frozen job runs it again first, then stops it.
    runner.set_frozen("acceptance", true).unwrap();
    let cancelled = cancel_patiently(&runner, "acceptance");
    assert_eq!(cancelled.phase, Phase::Ended);
    assert_eq!(cancelled.outcome, Some(Outcome::Cancelled));
    assert!(!cancelled.frozen);
    assert_clean(&runner);
}

#[test]
fn docker_pause_request_reaches_the_supervisor_state_directory() {
    let _docker = wrq_runner::MockEngine::install();
    // The fake engine ends when the request file appears where the real supervisor looks for it.
    let (dir, runner, job) = fixture("until test -e pause.request; do sleep 0.1; done");
    fs::write(
        dir.path().join("tree/compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    working_dir: /job/state\n",
    )
    .unwrap();
    start(&dir, &runner, &job);
    let requested = runner.request_pause("acceptance").unwrap();
    assert!(requested.pause_requested);
    assert_eq!(
        runner.request_pause("acceptance").unwrap(),
        requested,
        "twice is a no-op"
    );
    let attempt = finish(&runner);
    assert_eq!(attempt.outcome, Some(Outcome::Passed));
    assert!(attempt.pause_requested);
    assert_clean(&runner);
}

#[test]
fn docker_runners_starting_the_same_id_get_different_project_names() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir_a, runner_a, job) = fixture("sleep 300");
    let (dir_b, runner_b, _) = fixture("sleep 300");
    let mut names = Vec::new();
    for (dir, runner) in [(&dir_a, &runner_a), (&dir_b, &runner_b)] {
        let attempt = runner
            .start(RunRequest {
                id: "twin",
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
        assert_eq!(runner.resources("twin").unwrap().len(), 1);
        names.push(attempt.project_name);
    }
    cancel_patiently(&runner_a, "twin");
    cancel_patiently(&runner_b, "twin");
    assert_eq!(names.len(), 2);
    assert_ne!(names[0], names[1]);
    assert!(
        names.iter().all(|name| name.starts_with("wrq-twin")),
        "{names:?}"
    );
}

#[test]
fn docker_default_network_names_the_network_that_start_creates() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir_a, runner_a, job) = fixture("sleep 300");
    let (dir_b, runner_b, _) = fixture("sleep 300");
    let start = |dir: &scratch::Scratch, runner: &Runner| {
        runner
            .start(RunRequest {
                id: "alike",
                tree: &dir.path().join("tree"),
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/source/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap()
    };
    start(&dir_a, &runner_a);
    // The runner holds a leftover claim for the id before it starts: asking twice, and starting,
    // all agree, and the name is not the one the other runner's job has.
    let network = runner_b.default_network("alike").unwrap();
    assert_eq!(runner_b.default_network("alike").unwrap(), network);
    let attempt = start(&dir_b, &runner_b);
    assert_eq!(format!("{}-default", attempt.project_name), network);
    assert_ne!(network, runner_a.default_network("alike").unwrap());
    for runner in [&runner_a, &runner_b] {
        let found = docker(&[
            "network",
            "ls",
            "--quiet",
            "--filter",
            &format!("label=wrq.runner={}", runner.instance()),
        ]);
        assert_eq!(found.lines().count(), 1, "{found}");
    }
    cancel_patiently(&runner_a, "alike");
    cancel_patiently(&runner_b, "alike");
}

#[test]
fn docker_default_network_agrees_with_start_over_a_leftover_claim() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, job) = fixture("sleep 300");
    // A start that failed after it took the name leaves its claim volume behind.
    docker(&[
        "volume",
        "create",
        "--label",
        &format!("wrq.runner={}", runner.instance()),
        "--label",
        &format!("wrq.host={}", runner.config().host),
        "--label",
        "wrq.job=leftover",
        "wrq-leftover",
    ]);
    let network = runner.default_network("leftover").unwrap();
    assert_eq!(network, "wrq-leftover-default");
    let attempt = runner
        .start(RunRequest {
            id: "leftover",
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
    assert_eq!(format!("{}-default", attempt.project_name), network);
    cancel_patiently(&runner, "leftover");
}

#[test]
fn docker_runners_sharing_a_host_name_keep_each_others_resources() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir_a, runner_a, job) = fixture("sleep 300");
    let (dir_b, _, _) = fixture("sleep 300");
    let mut config = runner_a.config().clone();
    config.orphan_grace = Duration::ZERO;
    let runner_a = Runner::new(dir_a.path().join("attempts"), config.clone()).unwrap();
    let runner_b = Runner::new(dir_b.path().join("attempts"), config).unwrap();
    assert_eq!(runner_a.config().host, runner_b.config().host);
    assert_ne!(runner_a.instance(), runner_b.instance());
    for (dir, runner, id) in [
        (&dir_a, &runner_a, "shared-a"),
        (&dir_b, &runner_b, "shared-b"),
    ] {
        runner
            .start(RunRequest {
                id,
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
    }
    let config = runner_a.config().clone();
    let restarted = Runner::new(dir_b.path().join("attempts"), config).unwrap();
    runner_a.maintain().unwrap();
    restarted.maintain().unwrap();
    for (runner, id) in [(&runner_a, "shared-a"), (&restarted, "shared-b")] {
        let containers = runner.resources(id).unwrap();
        assert_eq!(containers.len(), 1, "{id} lost its container");
        assert_eq!(
            docker(&["inspect", "--format", "{{.State.Running}}", &containers[0]]),
            "true"
        );
        let filter = format!("label=wrq.job={id}");
        assert_ne!(
            docker(&["network", "ls", "--quiet", "--filter", &filter]),
            "",
            "{id} lost its network"
        );
        assert_eq!(
            docker(&[
                "inspect",
                "--format",
                "{{index .Config.Labels \"wrq.runner\"}}",
                &containers[0]
            ]),
            runner.instance()
        );
    }
    cancel_patiently(&runner_a, "shared-a");
    cancel_patiently(&restarted, "shared-b");
}

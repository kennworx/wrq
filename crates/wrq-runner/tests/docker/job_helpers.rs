fn start(dir: &scratch::Scratch, runner: &Runner, job: &wrq_core::ContainerJob) {
    runner
        .start(RunRequest {
            id: "acceptance",
            tree: &dir.path().join("tree"),
            job,
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/source/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
}

fn finish(runner: &Runner) -> wrq_runner::Attempt {
    finish_attempt(runner, "acceptance")
}

fn finish_attempt(runner: &Runner, id: &str) -> wrq_runner::Attempt {
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    loop {
        let attempt = poll_patiently(runner, id);
        if attempt.phase == Phase::Ended {
            return attempt;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "container job did not end"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(30));
    }
}

/// A removal is allowed only of an object whose inspected labels say `wrq.managed=true`: this test
/// file creates its fixtures with the wrq labels, and nothing else on the host may be removed.
fn assert_removal_is_labelled(args: &[&str]) {
    let Some(at) = args
        .iter()
        .position(|arg| *arg == "rm")
        .filter(|at| *at <= 1)
    else {
        return;
    };
    let kind = if at == 0 {
        "container"
    } else {
        args.first().copied().unwrap_or_default()
    };
    for target in args.iter().skip(at + 1).filter(|arg| !arg.starts_with('-')) {
        let stdout = if let Some(engine) = wrq_runner::MockEngine::current() {
            engine.docker(&[kind, "inspect", target]).stdout
        } else {
            std::process::Command::new("timeout")
                .args(["600", "docker", kind, "inspect", target])
                .output()
                .unwrap()
                .stdout
        };
        let value: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
        let labels = value
            .pointer("/0/Config/Labels")
            .or_else(|| value.pointer("/0/Labels"));
        assert_eq!(
            labels.and_then(|labels| labels["wrq.managed"].as_str()),
            Some("true"),
            "refusing to remove {kind} {target}: it does not carry wrq.managed=true"
        );
    }
}

fn docker(args: &[&str]) -> String {
    assert_removal_is_labelled(args);
    if let Some(engine) = wrq_runner::MockEngine::current() {
        let reply = engine.docker(args);
        assert_eq!(reply.code, 0, "docker {args:?}: {}", reply.stderr);
        return reply.text().trim().into();
    }
    let output = std::process::Command::new("timeout")
        .args(["600", "docker"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().into()
}

fn assert_clean(runner: &Runner) {
    for kind in ["container", "network", "volume"] {
        let mut args = vec![kind, "ls", "--quiet", "--filter"];
        let host = format!("label=wrq.host={}", runner.config().host);
        args.extend([&host, "--filter", "label=wrq.job=acceptance"]);
        if kind == "container" {
            args.push("--all");
        }
        let ids = docker(&args);
        if kind == "volume" {
            for id in ids.lines() {
                let value: serde_json::Value =
                    serde_json::from_str(&docker(&["volume", "inspect", id])).unwrap();
                assert_eq!(value.pointer("/0/Labels/wrq.persistent").unwrap(), "true");
            }
        } else {
            assert_eq!(ids, "", "leftover {kind}");
        }
    }
}

/// The containers, networks and volumes (`kind id`) the runner with the instance id `instance`
/// has on the Docker host.
fn leftovers(instance: &str) -> Vec<String> {
    let label = format!("label=wrq.runner={instance}");
    let mut found = Vec::new();
    for (kind, list) in [
        ("container", vec!["ps", "--all"]),
        ("network", vec!["network", "ls"]),
        ("volume", vec!["volume", "ls"]),
    ] {
        let mut args = list;
        args.extend(["--quiet", "--filter", &label]);
        found.extend(docker(&args).lines().map(|id| format!("{kind} {id}")));
    }
    found
}

fn edit_state(runner: &Runner, change: impl FnOnce(&mut serde_json::Value)) {
    let mut state = serde_json::to_value(runner.attempt("acceptance").unwrap()).unwrap();
    change(&mut state);
    let updated: wrq_runner::Attempt = serde_json::from_value(state).unwrap();
    runner.save_attempt(&updated).unwrap();
}

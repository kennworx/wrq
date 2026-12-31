use crate::*;
// r[verify jobs.bind-sources]
#[test]
fn docker_interpolated_bind_sources_are_checked_before_creating_resources() {
    let _docker = wrq_runner::MockEngine::install();
    for case in ["socket", "tree", "relative", "unresolved", "sidecar"] {
        let (dir, runner, mut job) = fixture("test -S /run/bound.sock");
        // A socket outside the tree, as a Docker host's socket is.
        let socket = fs::canonicalize(dir.path()).unwrap().join("bound.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let socket = socket.display();
        let tree = fs::canonicalize(dir.path().join("tree")).unwrap();
        let compose_dir = tree.join("docker.compose");
        fs::create_dir(&compose_dir).unwrap();
        let source = match case {
            "relative" => "${WRQ_TEST_BIND_PATH:-..}".into(),
            "unresolved" => "${WRQ_TEST_BIND_PATH:?missing bind source}".into(),
            _ => format!("${{WRQ_TEST_BIND_PATH:-{socket}}}"),
        };
        if matches!(case, "tree" | "sidecar") {
            fs::write(
                compose_dir.join(".env"),
                format!("WRQ_TEST_BIND_PATH={}\n", tree.display()),
            )
            .unwrap();
        }
        let service = if case == "sidecar" { "db" } else { "job" };
        let dependency = if case == "sidecar" {
            job.sidecars
                .insert("db".into(), wrq_core::SidecarCap::default());
            "  job:\n    image: alpine:3.20\n    depends_on: [db]\n"
        } else {
            ""
        };
        fs::write(compose_dir.join("ci.yml"), format!("services:\n{dependency}  {service}:\n    image: alpine:3.20\n    volumes: ['{source}:/run/bound.sock']\n")).unwrap();
        job.compose = "docker.compose/ci.yml".into();
        let attempt = runner
            .start(RunRequest {
                id: "acceptance",
                tree: &tree,
                job: &job,
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/source/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap();
        if case == "socket" {
            assert_eq!(finish(&runner).outcome, Some(Outcome::Passed));
        } else {
            let Some(Outcome::Error(message)) = attempt.outcome else {
                panic!("{case}: {attempt:?}")
            };
            assert_eq!(attempt.phase, Phase::Ended);
            if case == "unresolved" {
                assert!(message.contains("config"), "{message}");
            } else {
                assert!(
                    message.contains(&tree.to_string_lossy().to_string()),
                    "{message}"
                );
                assert!(
                    message.contains(&format!("service `{service}`")),
                    "{message}"
                );
            }
            assert_eq!(runner.resources("acceptance").unwrap().len(), 0);
        }
        assert_clean(&runner);
    }
}

/// A test that panics with its job running leaves nothing on the Docker host: the scratch
/// directory's `Drop` removes the job's container, network and volume while the panic unwinds.
#[test]
fn docker_a_test_that_panics_mid_way_leaves_nothing_on_the_host() {
    let _docker = wrq_runner::MockEngine::install();
    let mut instance = None;
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (dir, runner, job) = fixture("sleep 300");
        start(&dir, &runner, &job);
        instance = Some(runner.instance().to_owned());
        assert_ne!(
            leftovers(runner.instance()),
            Vec::<String>::new(),
            "the running job has a container to leave"
        );
        panic!("the test fails with its job running");
    }));
    assert!(panicked.is_err());
    let left = leftovers(&instance.unwrap());
    assert_eq!(left, Vec::<String>::new(), "left on the host");
}

/// Once a set of jobs has ended (passed, failed, cancelled, timeout) and the runner is idle, nothing
/// that carries `wrq.managed=true` and its runner id is left in Docker: no container, network or
/// volume, whatever the job made (a sidecar, a named volume, an anonymous volume) and whatever its
/// own processes made under its `wrq.ci.run` label (a network a CI job's test created).
#[test]
fn docker_nothing_is_left_once_a_job_set_ends_and_the_runner_is_idle() {
    let _docker = wrq_runner::MockEngine::install();
    let (dir, runner, mut job) = fixture("true");
    let yaml = "services:\n  job:\n    image: alpine:3.20\n    depends_on: [db]\n    volumes: ['scratch:/scratch', '/anon']\n  db:\n    image: alpine:3.20\n    command: ['sleep','300']\nvolumes:\n  scratch: {}\n";
    fs::write(dir.path().join("tree/compose.yml"), yaml).unwrap();
    job.sidecars
        .insert("db".into(), wrq_core::SidecarCap::default());
    for (id, script) in [
        ("passes", "true"),
        ("fails", "exit 7"),
        ("cancelled", "sleep 300"),
        ("times-out", "sleep 300"),
    ] {
        job.command = vec!["sh".into(), "-c".into(), script.into()];
        job.timeout = if id == "times-out" {
            Duration::from_millis(1)
        } else {
            Duration::from_secs(300)
        };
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
        // What the job's process made under its run label: it carries the labels of the test's own runner
        // (here this runner's id, so the test's `Scratch` removes it if the job's cleanup does not).
        docker(&[
            "network",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=test",
            "--label",
            &format!("wrq.ci.run={id}"),
            "--label",
            &format!("wrq.runner={}", runner.instance()),
            &format!("{}-made-by-{id}", runner.config().host),
        ]);
        if id == "cancelled" {
            cancel_patiently(&runner, id);
        }
        assert_eq!(finish_attempt(&runner, id).phase, Phase::Ended);
    }
    let all = format!("label=wrq.runner={}", runner.instance());
    // The name field is `Names` for containers and `Name` for networks and volumes: a wrong one fails
    // only on a listing with a row in it, which is the case that must show what was left.
    for (kind, name) in [
        (["ps", "--all"], "{{.Names}}"),
        (["network", "ls"], "{{.Name}}"),
        (["volume", "ls"], "{{.Name}}"),
    ] {
        let mut args = kind.to_vec();
        args.extend([
            "--filter",
            "label=wrq.managed=true",
            "--filter",
            &all,
            "--format",
            name,
        ]);
        assert_eq!(docker(&args), "", "{kind:?} left after the jobs ended");
    }
}

#[test]
fn docker_pass_fail_logs_outputs_and_cleanup() {
    let _docker = wrq_runner::MockEngine::install();
    for (script, expected) in [
        (
            "mkdir -p /work; echo report > result; echo '[step 0 test: started]'; echo err >&2; echo '[step 0 test: passed in 1s]'",
            Outcome::Passed,
        ),
        ("exit 23", Outcome::Failed(23)),
        ("exit 137", Outcome::Failed(137)),
    ] {
        let (dir, runner, mut job) = fixture(script);
        if expected == Outcome::Passed {
            job.outputs.push("result".into());
        }
        start(&dir, &runner, &job);
        let ended = finish(&runner);
        assert_eq!(ended.outcome, Some(expected.clone()));
        assert_eq!(
            poll_patiently(&runner, "acceptance"),
            ended,
            "settle is idempotent"
        );
        assert_eq!(runner.resources("acceptance").unwrap().len(), 0);
        assert_clean(&runner);
        if expected == Outcome::Passed {
            assert_eq!(
                fs::read_to_string(runner.directory("acceptance").join("outputs/result")).unwrap(),
                "report\n"
            );
            let logs = runner.logs("acceptance").unwrap();
            assert!(
                logs.iter()
                    .any(|line| line.stream == wrq_runner::Stream::Stderr && line.text == "err")
            );
            assert!(logs.iter().all(|line| line.timestamp_ms > 0));
            assert_eq!(ended.steps.len(), 2);
        }
    }
}

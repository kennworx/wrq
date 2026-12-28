#[test]
fn killed_log_reader_preserves_container_exit() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'exit 0']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let input = dir.path().join("input");
    fs::write(&input, "config").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "signal-reader",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[(input, "/input".into())],
        )
        .unwrap();
    let ids = runner.resources("signal-reader").unwrap();
    fake.docker(&["wait", &ids[0]]);
    fake.on_call(|_engine, op| {
        if op.starts_with("logs ") {
            return Some(Err(std::io::Error::other("signal: 9")));
        }
        None
    });
    let ended = runner.poll("signal-reader").unwrap();
    fake.clear_hook();
    assert_eq!(ended.outcome, Some(Outcome::Passed));
    assert!(ended
        .diagnostics
        .iter()
        .any(|note| note.starts_with("log capture failed: ") && note.contains("signal: 9")));
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fake one-job scenario covers the HTTP and exit combinations"
)]
fn docker_forgejo_http_log_failures_do_not_decide_the_exit() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path, time::Duration};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let input = dir.path().join("input");
    fs::write(&input, "config").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: "log-http-test".into(),
            stop_grace: Duration::from_secs(1),
            log_retry_interval: Duration::ZERO,
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    for (id, status, failures, code) in [
        ("pass-404", 404, 99, 0),
        ("pass-500", 500, 99, 0),
        ("fail-404", 404, 99, 7),
        ("fail-500", 500, 99, 7),
        ("transient", 500, 1, 0),
    ] {
        fs::write(tree.join("compose.yml"), format!("services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo task-finished; echo error-stream >&2; exit {code}']\n")).unwrap();
        runner
            .start_forgejo_with_files(
                RunRequest {
                    id,
                    tree: &tree,
                    job: file.job("ci").unwrap(),
                    cpu_ids: &[0],
                    args: &[],
                    project: "test",
                    worktree: "/test",
                    owner: None,
                    tests_pool: None,
                },
                &[(input.clone(), "/input".into())],
            )
            .unwrap();
        let ids = runner.resources(id).unwrap();
        assert_eq!(ids.len(), 1);
        fake.docker(&["wait", &ids[0]]);
        fake.fail_logs(&ids[0], status, failures, 1);
        let ended = runner.poll(id).unwrap();
        assert_eq!(
            ended.outcome,
            Some(if code == 0 {
                Outcome::Passed
            } else {
                Outcome::Failed(code)
            }),
            "{id}"
        );
        assert!(runner
            .logs(id)
            .unwrap()
            .iter()
            .any(|line| line.text == "error-stream"));
        if failures == 1 {
            assert!(ended.diagnostics.is_empty(), "{:?}", ended.diagnostics);
            assert!(runner
                .logs(id)
                .unwrap()
                .iter()
                .any(|line| line.text == "task-finished"));
        } else {
            assert!(
                ended
                    .diagnostics
                    .iter()
                    .any(|note| note.contains(&status.to_string())),
                "{:?}",
                ended.diagnostics
            );
        }
    }
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '300']\n",
    )
    .unwrap();
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "still-running",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[(input.clone(), "/input".into())],
        )
        .unwrap();
    let ids = runner.resources("still-running").unwrap();
    fake.fail_logs(&ids[0], 500, 99, 1);
    let running = runner.poll("still-running").unwrap();
    assert_eq!(running.phase, crate::Phase::Running);
    assert_eq!(running.outcome, None);
    assert_eq!(
        runner.cancel("still-running").unwrap().outcome,
        Some(Outcome::Cancelled)
    );
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "vanished",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[(input, "/input".into())],
        )
        .unwrap();
    let ids = runner.resources("vanished").unwrap();
    let round = runner.round();
    assert!(round
        .containers_of("vanished", false)
        .iter()
        .any(|c| c.state.running && c.id == ids[0]));
    assert_eq!(fake.docker(&["rm", "--force", &ids[0]]).code, 0);
    runner.poll_in("vanished", &round).unwrap();
    let ended = runner.poll("vanished").unwrap();
    assert_eq!(
        ended.diagnostics,
        [format!(
            "log capture failed: container {} was removed before its log was read (HTTP 404)",
            ids[0]
        )]
    );
    assert!(
        matches!(ended.outcome, Some(Outcome::Error(ref reason)) if reason.contains("host restart")),
        "{:?}",
        ended.outcome
    );
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn docker_forgejo_task_removed_after_round_inspect_leaves_one_job_log_intact() {
    use crate::{Outcome, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path, time::Duration};
    use wrq_core::JobFile;
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sh, -c, 'echo started; until test -f /release; do sleep 0.1; done; echo finished']\n",
    )
    .unwrap();
    let file = JobFile::parse("[jobs.ci]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: "ci-log-race".into(),
            log_retry_interval: Duration::ZERO,
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "ci-log-race",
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
    let main = runner.resources("ci-log-race").unwrap().remove(0);
    let reply = fake.docker(&[
        "create",
        "--label",
        "wrq.managed=true",
        "--label",
        "wrq.component=ci-task",
        "--label",
        "wrq.job=ci-log-race",
        "--label",
        "wrq.host=ci-log-race",
        "--label",
        &format!("wrq.runner={}", runner.instance()),
        "alpine:3.20",
        "true",
    ]);
    assert_eq!(reply.code, 0);
    let created = reply.text();
    let task = created.trim();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if let Ok((_, bytes)) = crate::ContainerEngine::container_logs(
            &*fake,
            &main,
            "stdout",
            None,
            std::time::Duration::from_secs(1),
        ) {
            if bytes.windows(7).any(|w| w == b"started") {
                break;
            }
        }
        crate::clock::sleep_blocking(std::time::Duration::from_millis(10));
    }
    let round = runner.round();
    assert!(round
        .containers_of("ci-log-race", false)
        .iter()
        .any(|c| c.id == task));
    // The one-job owns this task container and can remove it before the poll drains logs.
    assert_eq!(fake.docker(&["rm", task]).code, 0);
    let observed = runner.poll_in("ci-log-race", &round).unwrap();
    assert!(!observed.seen.contains_key(task));
    assert!(observed
        .log
        .iter()
        .any(|line| line.service == "job" && line.text == "started"));
    assert_eq!(fake.docker(&["exec", &main, "touch", "/release"]).code, 0);
    assert_eq!(fake.docker(&["wait", &main]).code, 0);
    let ended = runner.poll("ci-log-race").unwrap();
    assert_eq!(ended.outcome, Some(Outcome::Passed));
    assert!(ended.cleaned);
    let output = runner.logs("ci-log-race").unwrap();
    assert_eq!(
        output
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>(),
        ["started", "finished"]
    );
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
    assert!(ended.diagnostics.is_empty(), "{:?}", ended.diagnostics);
}

#[test]
fn docker_forgejo_log_fault_stops_a_running_one_job_before_cleanup() {
    use crate::{Outcome, Phase, RunRequest, Runner, RunnerConfig};
    use std::{fs, path::Path, time::Duration};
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
    let input = dir.path().join("input");
    fs::write(&input, "config").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: format!("forgejo-fault-{}", std::process::id()),
            stop_grace: Duration::from_secs(1),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let mut attempt = runner
        .start_forgejo_with_files(
            RunRequest {
                id: "fault",
                tree: &tree,
                job: file.job("ci").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            },
            &[(input, "/input".into())],
        )
        .unwrap();
    assert_eq!(attempt.phase, Phase::Running);
    assert!(crate::docker::inspect(&runner.resources("fault").unwrap())
        .unwrap()
        .iter()
        .any(|container| container.state.running));
    runner
        .end(&mut attempt, Outcome::Error("log fault".into()))
        .unwrap();
    assert_eq!(attempt.phase, Phase::Ended);
    assert_eq!(runner.resources("fault").unwrap(), Vec::<String>::new());
    assert!(attempt.cleaned);
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

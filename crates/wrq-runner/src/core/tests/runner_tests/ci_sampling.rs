// r[verify ci.task-sampling]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one CI lifecycle scenario checks usage, logs and cancellation"
)]
fn docker_ci_usage_counts_host_labelled_workflow_and_service_only() {
    use crate::{
        stats::{Reading, Sampled, Sampler},
        Outcome, Phase, RunRequest, Runner, RunnerConfig,
    };
    use std::{fmt::Write as _, fs, path::Path};
    use wrq_core::JobFile;
    struct Fixed;
    impl Sampler for Fixed {
        fn read(&self, ids: &[String], _: &mut crate::stats::Tree) -> Vec<(String, Reading)> {
            ids.iter()
                .map(|id| {
                    (
                        id.clone(),
                        Reading {
                            written: Some([("8:0".to_owned(), 7)].into()),
                            cpu_millis: 100,
                            cpu_sampled_at: Some(crate::clock::now_unix()),
                            cpu_usage_usec: None,
                            cpu_throttled_usec: None,
                            cpu_pressure_usec: None,
                            memory_peak: None,
                            memory: 1024,
                            quota_memory: None,
                            clean_file: None,
                            split: Some(crate::ContainerMemory {
                                anon_mib: 1,
                                file_mib: 2,
                                active_file_mib: 1,
                                current_mib: 4,
                                container_name: None,
                            }),
                        },
                    )
                })
                .collect()
        }
    }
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
    let mut runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: "test-host".into(),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    runner.sampled = Sampled::new(Box::new(Fixed));
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "ci-test",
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
    runner
        .start(RunRequest {
            id: "plain",
            tree: &tree,
            job: file.job("ci").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    runner.sample_stats();
    assert_eq!(runner.sampled.written_total("plain"), Some(7));
    let plain = runner.poll("plain").unwrap();
    assert_eq!(
        serde_json::to_value(&plain.usage).unwrap()["written_bytes"],
        7
    );
    assert_eq!(
        serde_json::to_value(&plain.usage).unwrap()["container_count"],
        1
    );
    let ended = runner.cancel("plain").unwrap();
    assert_eq!(ended.written_bytes, Some(7));
    assert_eq!(serde_json::to_value(&ended).unwrap()["written_bytes"], 7);
    assert_eq!(runner.attempt("plain").unwrap().written_bytes, Some(7));
    assert_eq!(runner.sampled.written_total("plain"), None);
    let workflow = tree.join("workflow.yml");
    let mut services = String::from("services:\n");
    for (name, host) in [("workflow", true), ("service", true), ("old", false)] {
        write!(services, "  {name}:\n    image: alpine:3.20\n    command: [sh, -c, 'echo {name}-log; sleep 600']\n    labels:\n      wrq.managed: 'true'\n      wrq.component: ci-task\n      wrq.job: ci-test\n      wrq.runner: '{}'\n", runner.instance()).unwrap();
        if host {
            services.push_str("      wrq.host: test-host\n");
        }
    }
    fs::write(&workflow, services).unwrap();
    let path = workflow.to_str().unwrap();
    for verb in ["create", "start"] {
        let result = fake.docker(&[
            "compose",
            "--project-name",
            "FORGEJO-ACTIONS-TASK-123_JOB-ci",
            "--file",
            path,
            verb,
            "workflow",
            "service",
            "old",
        ]);
        assert_eq!(result.code, 0, "{}", result.stderr);
    }
    runner.sample_stats();
    assert_eq!(runner.sampled.written_total("ci-test"), Some(28));
    let attempt = runner.poll("ci-test").unwrap();
    assert_eq!(
        (attempt.usage.cpu_millis, attempt.usage.peak_cpu_millis),
        (300, 300)
    );
    assert_eq!(
        (attempt.usage.memory, attempt.usage.peak_memory),
        (3072, 3072)
    );
    assert_eq!(
        serde_json::to_value(&attempt.usage).unwrap()["container_count"],
        3
    );
    assert_eq!(attempt.usage.containers.len(), 3);
    assert!(attempt
        .usage
        .containers
        .values()
        .all(|memory| memory.current_mib == 4));
    assert!(attempt
        .usage
        .containers
        .keys()
        .any(|name| name.contains("workflow")));
    // Sampling still includes the task containers, but log capture does not.
    assert!(attempt.log.is_empty(), "{:?}", attempt.log);
    let owned = runner.resources("ci-test").unwrap();
    assert_eq!(owned.len(), 3);
    let attempt = runner.cancel("ci-test").unwrap();
    assert_eq!(attempt.phase, Phase::Ended);
    assert_eq!(attempt.outcome, Some(Outcome::Cancelled));
    assert!(attempt.cleaned);
    assert_eq!(runner.sampled.written_total("ci-test"), None);
    let names = fake.docker(&["container", "ls", "--all", "--format", "{{.Names}}"]);
    assert!(names.text().is_empty(), "{}", names.text());
    let calls = fake.calls();
    assert!(
        owned.iter().all(|id| {
            calls.iter().any(|call| {
                call.starts_with("stop -t ") && call.split_whitespace().any(|word| word == id)
            })
        }),
        "{calls:?}"
    );
    assert_eq!(
        fake.docker(&[
            "compose",
            "--project-name",
            "FORGEJO-ACTIONS-TASK-123_JOB-ci",
            "--file",
            path,
            "down",
            "--volumes"
        ])
        .code,
        0
    );
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

#[test]
fn docker_ci_orphan_without_created_label_is_swept_only_after_grace_and_for_its_runner() {
    use crate::{docker::Local, Runner, RunnerConfig};
    use std::{fs, path::Path, time::Duration};
    let fake = crate::MockEngine::install();
    let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tmp");
    fs::create_dir_all(&scratch).unwrap();
    let dir = tempfile::tempdir_in(scratch).unwrap();
    let mut runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            host: "sweep-host".into(),
            orphan_grace: Duration::from_secs(3600),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let empty = std::collections::BTreeSet::new();
    runner
        .retention_store()
        .unwrap()
        .save_retention(&empty, &["ci-active".into()].into(), &empty, None)
        .unwrap();
    let instance = format!("wrq.runner={}", runner.instance());
    for (name, job, owner, host) in [
        (
            "FORGEJO-ACTIONS-TASK-1_JOB-ci",
            "ci-gone",
            instance.as_str(),
            "sweep-host",
        ),
        ("active", "ci-active", instance.as_str(), "sweep-host"),
        ("other-runner", "ci-gone", "wrq.runner=other", "sweep-host"),
        ("other-host", "ci-gone", instance.as_str(), "elsewhere"),
    ] {
        let result = fake.docker(&[
            "create",
            "--name",
            name,
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=ci-task",
            "--label",
            &format!("wrq.job={job}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            owner,
            "alpine:3.20",
        ]);
        assert_eq!(result.code, 0, "{}", result.stderr);
    }
    assert_eq!(
        fake.docker(&["create", "--name", "unlabelled", "alpine:3.20"])
            .code,
        0
    );
    runner.sweep_with(&Local, &[]).unwrap();
    assert!(fake
        .docker(&["container", "ls", "--all", "--format", "{{.Names}}"])
        .text()
        .contains("FORGEJO-ACTIONS-TASK-1_JOB-ci"));
    runner.config.orphan_grace = Duration::ZERO;
    runner.sweep_with(&Local, &[]).unwrap();
    let names = fake.docker(&["container", "ls", "--all", "--format", "{{.Names}}"]);
    let text = names.text();
    let mut names: Vec<_> = text.lines().collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["active", "other-host", "other-runner", "unlabelled"]
    );
    assert_eq!(
        fake.docker(&[
            "rm",
            "--force",
            "active",
            "other-host",
            "other-runner",
            "unlabelled"
        ])
        .code,
        0
    );
}

#[test]
fn docker_ci_service_oom_ends_and_cleans_the_job() {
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
            host: "ci-oom-host".into(),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    runner
        .start_forgejo_with_files(
            RunRequest {
                id: "ci-oom",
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
    let workflow = tree.join("workflow.yml");
    fs::write(&workflow, format!("services:\n  database:\n    image: alpine:3.20\n    command: [sleep, '600']\n    labels:\n      wrq.managed: 'true'\n      wrq.component: ci-task\n      wrq.job: ci-oom\n      wrq.host: ci-oom-host\n      wrq.runner: '{}'\n", runner.instance())).unwrap();
    let path = workflow.to_str().unwrap();
    for verb in ["create", "start"] {
        let result = fake.docker(&[
            "compose",
            "--project-name",
            "FORGEJO-ACTIONS-TASK-99_JOB-ci",
            "--file",
            path,
            verb,
            "database",
        ]);
        assert_eq!(result.code, 0, "{}", result.stderr);
    }
    fake.kill_for_memory("FORGEJO-ACTIONS-TASK-99_JOB-ci-database-1");
    let attempt = runner.poll("ci-oom").unwrap();
    assert_eq!(attempt.outcome, Some(Outcome::Oom));
    assert!(attempt.cleaned);
    assert_eq!(
        fake.docker(&["container", "ls", "--all", "--format", "{{.Names}}"])
            .text(),
        ""
    );
    assert_eq!(
        fake.docker(&[
            "compose",
            "--project-name",
            "FORGEJO-ACTIONS-TASK-99_JOB-ci",
            "--file",
            path,
            "down",
            "--volumes"
        ])
        .code,
        0
    );
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

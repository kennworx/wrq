#[test]
fn a_failed_start_releases_what_it_prepared() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: example.invalid/missing:latest\n    volumes: [target:/target]\nvolumes:\n  target: {}\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(scratch),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "failed",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    assert!(matches!(attempt.outcome, Some(crate::Outcome::Error(_))));
    assert!(!attempt.scratch_dir.unwrap().exists());
}

#[test]
fn scratch_does_not_redirect_persistent_or_external_volumes() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    fake.docker(&["volume", "create", "external"]);
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    volumes: [target:/target, kept:/kept, external:/external]\nvolumes:\n  target: {}\n  kept: {}\n  external: {external: true, name: external}\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\nvolumes=['kept']\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(scratch),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "mixed",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let path = attempt.scratch_dir.as_ref().unwrap();
    assert!(path.join("target").is_dir());
    assert!(!path.join("kept").exists());
    assert!(!path.join("external").exists());
    runner.cancel("mixed").unwrap();
    fake.docker(&["volume", "rm", "wrq-vol-test-kept", "external"]);
}

#[test]
fn a_finished_job_removes_its_disposable_volume_directory() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: ['true']\n    volumes: [target:/work/target]\nvolumes:\n  target: {}\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(scratch),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "finished",
            tree: dir.path(),
            job: file.job("probe").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "/test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let path = attempt.scratch_dir.unwrap();
    assert!(path.is_dir());
    let main = runner.resources("finished").unwrap().remove(0);
    assert_eq!(fake.docker(&["wait", &main]).code, 0);
    let ended = runner.poll("finished").unwrap();
    assert_eq!(ended.phase, crate::Phase::Ended);
    assert!(!path.exists());
    runner.maintain().unwrap();
    assert!(!path.exists());
}

#[test]
fn invalid_scratch_volume_names_are_refused_without_escaping_the_attempt() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    volumes: ['../escape:/work']\nvolumes:\n  '../escape': {}\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(scratch.clone()),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let result = runner.start(RunRequest {
        id: "unsafe",
        tree: dir.path(),
        job: file.job("probe").unwrap(),
        cpu_ids: &[0],
        args: &[],
        project: "test",
        worktree: "/test",
        owner: None,
        tests_pool: None,
    });
    assert!(result.is_err() || result.unwrap().outcome.is_some());
    assert!(!scratch.join(runner.instance()).join("escape").exists());
}

#[test]
fn no_scratch_config_or_job_opt_out_keeps_the_default_volume() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    volumes: [target:/work/target]\nvolumes:\n  target: {}\n").unwrap();
    for (id, setting, root) in [
        ("default", "", None),
        ("opt-out", "scratch=false\n", Some(scratch.clone())),
    ] {
        let file = wrq_core::JobFile::parse(&format!("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n{setting}")).unwrap();
        let runner = Runner::new(
            dir.path().join(format!("attempts-{id}")),
            RunnerConfig {
                scratch_dir: root,
                ..RunnerConfig::default()
            },
        )
        .unwrap();
        let attempt = runner
            .start(RunRequest {
                id,
                tree: dir.path(),
                job: file.job("probe").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "/test",
                owner: None,
                tests_pool: None,
            })
            .unwrap();
        assert_eq!(attempt.scratch_dir, None);
        let doc = std::fs::read_to_string(runner.directory(id).join("override.yml")).unwrap();
        assert!(!doc.contains("driver_opts"));
        runner.cancel(id).unwrap();
    }
}

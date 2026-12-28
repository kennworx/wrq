#[test]
fn model_scratch_override_rejects_malformed_documents_and_collisions() {
    for yaml in [
        "null",
        "{}",
        "services: {}",
        "services: {job: {}}",
        "services: {job: {labels: {}, volumes: bad}}",
        "services: {job: {labels: {}}}\nvolumes: bad",
        "services: {job: {labels: {}}}\nvolumes: {scratch: {}}",
    ] {
        let mut doc: serde_norway::Value = serde_norway::from_str(yaml).unwrap();
        assert!(
            crate::Runner::add_model_scratch(&mut doc, "job").is_err(),
            "{yaml}"
        );
    }
}

#[test]
fn disposable_volume_is_prepared_before_start_and_removed_on_cancel() {
    use crate::{RunRequest, Runner, RunnerConfig};
    let _fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).unwrap();
    let scratch = std::fs::canonicalize(scratch).unwrap();
    std::fs::write(dir.path().join("compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n    volumes: [target:/work/target]\nvolumes:\n  target:\n    driver_opts: {old: stale}\n").unwrap();
    let file = wrq_core::JobFile::parse("[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n").unwrap();
    let config = RunnerConfig {
        scratch_dir: Some(scratch.clone()),
        ..RunnerConfig::default()
    };
    let runner = Runner::new(dir.path().join("attempts"), config.clone()).unwrap();
    let attempt = runner
        .start(RunRequest {
            id: "scratch-test",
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
    let run_dir = attempt.scratch_dir.as_ref().unwrap();
    assert_eq!(
        runner.attempt("scratch-test").unwrap().scratch_dir.as_ref(),
        Some(run_dir)
    );
    assert!(run_dir.join("target").is_dir());
    let override_doc =
        std::fs::read_to_string(runner.directory("scratch-test").join("override.yml")).unwrap();
    assert!(override_doc.contains(&run_dir.join("target").to_string_lossy().to_string()));
    assert!(override_doc.contains("driver_opts: !override"));
    let output = runner
        .compose_output(&attempt, &["config", "--format", "json"])
        .unwrap();
    let resolved: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(resolved["volumes"]["target"]["driver_opts"]
        .get("old")
        .is_none());
    drop(runner);
    let orphan = run_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("orphan/run/target");
    std::fs::create_dir_all(&orphan).unwrap();
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    runner.maintain().unwrap();
    assert!(run_dir.join("target").is_dir());
    assert!(!orphan.exists());
    drop(runner);
    let replacement = dir.path().join("replacement");
    std::fs::create_dir(&replacement).unwrap();
    let runner = Runner::new(
        dir.path().join("attempts"),
        RunnerConfig {
            scratch_dir: Some(std::fs::canonicalize(replacement).unwrap()),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    runner.cancel("scratch-test").unwrap();
    assert!(!run_dir.exists());
    runner.maintain().unwrap();
    assert!(!run_dir.exists());
}

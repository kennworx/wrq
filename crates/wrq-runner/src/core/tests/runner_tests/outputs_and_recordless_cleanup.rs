#[test]
fn outputs_replaces_existing_root_and_reports_unreaped_and_other_errors() {
    use crate::{docker::Container, RunRequest, Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    std::fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n    command: [sleep, '600']\n",
    )
    .unwrap();
    let file = wrq_core::JobFile::parse(
        "[jobs.probe]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='64m'\ntimeout='300s'\n",
    )
    .unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "outputs-edge",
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
    attempt.outputs = vec!["state".into()];
    attempt.expectation = None;
    let main_id = attempt.main_container_id.clone().unwrap();
    let mut main: Container = crate::docker::inspect(&[main_id]).unwrap().pop().unwrap();
    main.config.working_dir = "/job".into();

    // Pre-create outputs root so root.exists branch removes it.
    let root = dir.path().join("attempts/outputs-edge/outputs");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("stale"), "old").unwrap();

    // Unreaped timeout on state copy retains partial state message.
    fake.on_call(|_engine, op| {
        if op.starts_with("cp ") {
            return Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                crate::bounded::Unreaped,
            )));
        }
        None
    });
    let err = runner.outputs(&attempt, &main).unwrap_err();
    assert!(
        err.to_string().contains("partial state retained"),
        "unexpected error: {err}"
    );

    // Non-timeout/size error propagates via Err(error) => return Err(error.into).
    fake.on_call(|_engine, op| {
        if op.starts_with("cp ") {
            return Some(Err(std::io::Error::other("copy boom")));
        }
        None
    });
    let err = runner.outputs(&attempt, &main).unwrap_err();
    fake.clear_hook();
    assert!(err.to_string().contains("copy boom"), "{err}");
}

// r[verify jobs.project-cleanup]
#[test]
fn cleanup_recordless_tears_down_owned_and_job_made_but_keeps_persistent_and_foreign() {
    use crate::{Runner, RunnerConfig};
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = Runner::new(dir.path().join("attempts"), RunnerConfig::default()).unwrap();
    let inst = runner.instance();
    let host = &runner.config().host;
    let id = "lost-record-job";

    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "lost-main",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            &format!("wrq.job={id}"),
            "alpine:3.20",
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&[
            "network",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            &format!("wrq.job={id}"),
            "lost-net",
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            &format!("wrq.job={id}"),
            "lost-vol",
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            &format!("wrq.job={id}"),
            "--label",
            "wrq.persistent=true",
            "lost-persist-vol",
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "lost-child",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.ci.run={id}"),
            "alpine:3.20",
        ])
        .code,
        0
    );
    assert_eq!(
        fake.docker(&[
            "create",
            "--name",
            "foreign-job",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            "wrq.job=other-job",
            "alpine:3.20",
        ])
        .code,
        0
    );

    assert_eq!(runner.resources(id).unwrap().len(), 1);
    assert!(runner.cleanup_recordless(id).unwrap());
    assert!(runner.resources(id).unwrap().is_empty());
    assert_ne!(fake.docker(&["inspect", "lost-main"]).code, 0);
    assert_ne!(fake.docker(&["network", "inspect", "lost-net"]).code, 0);
    assert_ne!(fake.docker(&["volume", "inspect", "lost-vol"]).code, 0);
    assert_ne!(fake.docker(&["inspect", "lost-child"]).code, 0);
    // Persistent volume and foreign job container must survive.
    assert_eq!(
        fake.docker(&["volume", "inspect", "lost-persist-vol"]).code,
        0
    );
    assert_eq!(fake.docker(&["inspect", "foreign-job"]).code, 0);

    // Deferred owned volume removal returns Ok(false) so caller retries instead of releasing.
    assert_eq!(
        fake.docker(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.runner={inst}"),
            "--label",
            &format!("wrq.host={host}"),
            "--label",
            &format!("wrq.job={id}"),
            "busy-owned-vol",
        ])
        .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op.starts_with("remove_volume busy-owned-vol") {
            return Some(Err(std::io::Error::other(
                "Error response from daemon: remove busy-owned-vol: volume is in use - [c1]",
            )));
        }
        None
    });
    assert!(!runner.cleanup_recordless(id).unwrap());
    fake.clear_hook();
    assert!(runner.cleanup_recordless(id).unwrap());

    // Deferred job-made volume removal also returns Ok(false) until retry succeeds.
    assert_eq!(
        fake.docker(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.ci.run={id}"),
            "busy-child-vol",
        ])
        .code,
        0
    );
    fake.on_call(|_engine, op| {
        if op.starts_with("remove_volume busy-child-vol") {
            return Some(Err(std::io::Error::other(
                "Error response from daemon: remove busy-child-vol: volume is in use - [c1]",
            )));
        }
        None
    });
    assert!(!runner.cleanup_recordless(id).unwrap());
    fake.clear_hook();
    assert!(runner.cleanup_recordless(id).unwrap());
}

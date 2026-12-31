#[test]
fn project_without_prepared_images_needs_no_name_claim() {
    let docker = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    assert!(runner
        .claim_prepared_project("new", &crate::PreparedImages::default())
        .unwrap());
    assert!(docker.calls().is_empty());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one staged deletion checks both starts against the same name fence"
)]
fn orphan_volume_deletion_excludes_only_starts_reusing_its_name() {
    use std::{fs, sync::mpsc, thread, time::Duration};
    const NAME: &str = "wrq-reused";
    const BOUND: Duration = Duration::from_secs(2);
    let docker = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut runner = runner_of(&root, ME);
    runner.config.shared_volumes = vec!["other-key".into()];
    assert_eq!(
        docker
            .docker(&[
                "volume",
                "create",
                "--label",
                &format!("wrq.runner={ME}"),
                "--label",
                "wrq.job=old",
                NAME,
            ])
            .code,
        0
    );
    let tree = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        tree.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine\n    command: ['true']\n",
    )
    .unwrap();
    let reused = tempfile::tempdir_in("../../tmp").unwrap();
    fs::write(
        reused.path().join("compose.yml"),
        format!("services:\n  job:\n    image: alpine\n    command: ['true']\n    volumes: ['other-key:/data']\nvolumes:\n  other-key:\n    external: true\n    name: {NAME}\n"),
    )
    .unwrap();
    let declaration = "[jobs.sample]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\n";
    let plain = wrq_core::JobFile::parse(declaration).unwrap();
    let mounted =
        wrq_core::JobFile::parse(&format!("{declaration}volumes=['other-key']\n")).unwrap();
    let (deleting, deletion) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (started, unrelated) = mpsc::channel();
    let (trying, trying_claim) = mpsc::channel();
    let (claimed, claim) = mpsc::channel();
    let runner = &runner;
    thread::scope(|scope| {
        let upkeep = scope.spawn(move || {
            let mut daemon = Fake::new(
                false,
                vec![Object {
                    kind: "volume",
                    id: NAME,
                    labels: labels(Some(ME), "host1", "old"),
                }],
            );
            daemon.remove_volume = Some(Box::new(move |name| {
                deleting.send(()).unwrap();
                released.recv_timeout(BOUND * 2).unwrap();
                // Use the engine's answer: creation may already have attached the old name
                // on the red path, in which case the engine refuses the attempted deletion.
                let _result = crate::docker::remove("volume", name);
            }));
            runner.sweep_with(&daemon, &[]).unwrap();
        });
        deletion.recv_timeout(BOUND).unwrap();
        let tree = tree.path();
        scope.spawn(move || {
            let result = runner.start(crate::RunRequest {
                id: "unrelated",
                tree,
                job: plain.job("sample").unwrap(),
                cpu_ids: &[0],
                args: &[],
                project: "test",
                worktree: "test",
                owner: None,
                tests_pool: None,
            });
            started.send(result).unwrap();
        });
        let start = unrelated.recv_timeout(BOUND);
        let reused = reused.path();
        scope.spawn(move || {
            trying.send(()).unwrap();
            claimed
                .send(runner.start(crate::RunRequest {
                    id: "new",
                    tree: reused,
                    job: mounted.job("sample").unwrap(),
                    cpu_ids: &[0],
                    args: &[],
                    project: "test",
                    worktree: "test",
                    owner: None,
                    tests_pool: None,
                }))
                .unwrap();
        });
        trying_claim.recv_timeout(BOUND).unwrap();
        let early = claim.recv_timeout(Duration::from_millis(250));
        release.send(()).unwrap();
        upkeep.join().unwrap();
        let (blocked, attached) = match early {
            Ok(attached) => (false, attached.unwrap()),
            Err(_) => (true, claim.recv_timeout(BOUND).unwrap().unwrap()),
        };
        assert_eq!(start.unwrap().unwrap().phase, crate::Phase::Running);
        let ended = runner.poll("unrelated").unwrap();
        assert!(ended.cleaned);
        assert_eq!(ended.outcome, Some(crate::Outcome::Passed));
        assert_eq!(attached.phase, crate::Phase::Running);
        let container = attached.main_container_id.as_deref().unwrap();
        let mounts: Value =
            serde_json::from_str(&docker.docker(&["inspect", container]).text()).unwrap();
        assert!(mounts
            .pointer("/0/Mounts")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .any(|mount| mount["Name"] == NAME));
        assert!(runner.poll("new").unwrap().cleaned);
        if docker
            .docker(&["volume", "ls", "--quiet"])
            .text()
            .lines()
            .any(|name| name == NAME)
        {
            assert_eq!(docker.docker(&["volume", "rm", NAME]).code, 0);
        }
        assert!(
            blocked,
            "resolved Compose attachment reused the name before deletion finished"
        );
    });
}

#[test]
fn uncertain_volume_removal_prevents_reuse_for_the_runner_process() {
    let docker = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let mut daemon = Fake::new(
        false,
        vec![Object {
            kind: "volume",
            id: "reused",
            labels: labels(Some(ME), "host1", "old"),
        }],
    );
    daemon.volume_error = Some("volume removal reply lost".into());
    assert!(runner
        .sweep_with(&daemon, &[])
        .unwrap_err()
        .to_string()
        .contains("reply lost"));
    // Later upkeep must not send another removal for the unsettled name either.
    runner.sweep_with(&daemon, &[]).unwrap();
    let prepared = crate::PreparedImages {
        project: "reused".into(),
        keys: BTreeMap::from([("job".into(), "key".into())]),
        ..Default::default()
    };
    let result = runner.claim_prepared_project("new", &prepared);
    if result.as_ref().is_ok_and(|&claimed| claimed) {
        assert_eq!(docker.docker(&["volume", "rm", "reused"]).code, 0);
    }
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("waiting for a volume removal to settle"));
}

#[test]
fn teardown_waits_for_volume_removal_to_settle() {
    assert!(!crate::docker::volume_in_use(
        "backing",
        &Error::Io(std::io::ErrorKind::TimedOut.into()),
    ));
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let mut ended = attempt();
    ended.phase = crate::Phase::Ended;
    std::fs::create_dir(runner.directory(&ended.id)).unwrap();
    let scratch = crate::ScratchDirs::new(root.path(), ME).unwrap();
    let backing = scratch
        .prepare(&ended.project_name, &ended.id, "data")
        .unwrap();
    ended.scratch_dir = backing.parent().map(std::path::Path::to_path_buf);
    runner.save(&ended).unwrap();
    let mut daemon = Fake::new(
        false,
        vec![Object {
            kind: "volume",
            id: "backing",
            labels: labels(Some(ME), &ended.host, &ended.id),
        }],
    );
    for refusal in [
        "docker volume rm backing: Error response from daemon: remove backing: volume is in use - [attached]",
        "docker volume rm backing: Error: volume backing is being used by the following container(s): attached: volume is being used",
    ] {
        daemon.volume_error = Some(refusal.into());
        runner.cleanup_with(&daemon, &mut ended).unwrap();
        assert!(backing.is_dir());
        assert!(!runner.attempt(&ended.id).unwrap().cleaned);
    }
    // Both in-use replies were settled: the runner tries removal again and sees the new loss.
    daemon.volume_error = Some("volume removal reply lost".into());
    let error = runner.cleanup_with(&daemon, &mut ended).unwrap_err();
    assert!(error.to_string().contains("reply lost"), "{error}");
    daemon.volume_error = None;
    runner.cleanup_with(&daemon, &mut ended).unwrap();
    assert!(backing.is_dir());
    assert!(!runner.attempt(&ended.id).unwrap().cleaned);
    assert!(daemon.removed().is_empty());
    // A subsequent inventory that proves the volume is gone permits the rest of teardown.
    runner.cleanup_with(&Fake::empty(), &mut ended).unwrap();
    assert!(!backing.exists());
    assert!(runner.attempt(&ended.id).unwrap().cleaned);
}

#[test]
fn reserved_compose_volume_name_is_redacted_from_the_saved_start_error() {
    const PRIVATE: &str = "private-cache-name";
    let fake = crate::MockEngine::install();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = runner_of(&root, ME);
    let mut daemon = Fake::new(
        false,
        vec![Object {
            kind: "volume",
            id: PRIVATE,
            labels: labels(Some(ME), "host1", "old"),
        }],
    );
    daemon.volume_error = Some("volume removal reply lost".into());
    runner.sweep_with(&daemon, &[]).unwrap_err();
    assert_eq!(fake.docker(&["volume", "create", PRIVATE]).code, 0);
    std::fs::write(tree.path().join("compose.yml"), "services:\n  job:\n    image: alpine\n    volumes: ['cache:/data']\nvolumes:\n  cache:\n    external: true\n    name: ${CACHE_NAME}\n").unwrap();
    let job = wrq_core::JobFile::parse(&format!("[jobs.sample]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\n[jobs.sample.env]\nCACHE_NAME='{PRIVATE}'\n")).unwrap();
    let start = runner
        .start(crate::RunRequest {
            id: "new",
            tree: tree.path(),
            job: job.job("sample").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "test",
            worktree: "test",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let saved = runner.attempt("new").unwrap();
    assert_eq!(fake.docker(&["volume", "rm", PRIVATE]).code, 0);
    for attempt in [start, saved] {
        let Some(crate::Outcome::Error(message)) = attempt.outcome else {
            panic!("expected a refused start")
        };
        assert!(message.contains("removal to settle"), "{message}");
        assert!(!message.contains(PRIVATE), "{message}");
    }
}

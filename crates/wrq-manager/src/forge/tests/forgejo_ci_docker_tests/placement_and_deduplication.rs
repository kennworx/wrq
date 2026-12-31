// r[verify ci.shared-ledger]
// r[verify ci.runner-limits]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario: place, queue behind a holder, dedupe, restart, run in order"
)]
fn docker_forgejo_ci_places_deduplicates_and_obeys_the_ledger() {
    let fake_docker = wrq_runner::MockEngine::install();
    let info: serde_json::Value =
        serde_json::from_str(&docker(&["info", "--format", "{{json .}}"])).unwrap();
    assert!(info["NCPU"].as_u64().unwrap() >= 4, "needs 4 Docker CPUs");
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let created = OnTheFake::new(&fake_docker, dir.path(), "forgejo-ci");

    // The config and the registration live where the service runs, which is also where it
    // copies them from; only the Docker socket is a path of the daemon's host.
    let registration = dir.path().join("registration");
    fs::write(&registration, runner_json()).unwrap();
    fs::set_permissions(
        &registration,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let fake = FakeForgejo::start(&[]);
    let mut config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let mut snapshot = serde_json::to_value(&config).unwrap();
    // Keep the CI cap assertion on the always-on tests pool.
    snapshot["container_memory_cap_mib"] = serde_json::json!(4096);
    snapshot["disk"] = serde_json::json!({"min_free_mib": 0, "min_free_percent": 0});
    config = serde_json::from_value(snapshot).unwrap();
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    // Poll on every service pass here so repeated-handle assertions do not wait on wall time.
    forgejo.poll_interval_secs = 0;
    forgejo.image.clone_from(&created.image);
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.docker_socket = created.socket();
    let ids: Vec<_> = ["handle-a", "handle-b"].map(ci_job_id).into();
    let files: Vec<_> = ["handle-a", "handle-b"]
        .map(|handle| {
            ci_job_request(handle, "owner/repo", CiProfile::DEFAULT, forgejo)
                .unwrap()
                .config_file
        })
        .into();
    let runner = wrq_runner::RunnerConfig {
        host: created.host.clone(),
        stop_grace: Duration::from_secs(1),
        ..wrq_runner::RunnerConfig::default()
    };

    // A test job holds all four CPUs; a second test job waits behind it.
    let service = Service::start(&root, config.clone(), runner.clone(), &stop);
    service.submit("hold");
    wait_for("the holder to run", || {
        service.phase("hold") == Some(Phase::Running)
    });
    service.submit("later");

    // Two handles become two CI jobs, queued ahead of the test job that was waiting first.
    *fake.handles.lock().unwrap() = vec!["handle-a".into(), "handle-b".into()];
    wait_for("both CI jobs to be queued", || {
        ids.iter()
            .all(|id| service.phase(id) == Some(Phase::Queued))
    });
    assert!(service.progress(&ids[0]).starts_with("queued, position 1"));
    assert!(service.progress(&ids[1]).starts_with("queued, position 2"));
    assert!(service.progress("later").starts_with("queued, position 3"));

    // The same handles polled again start nothing new.
    let polled = fake.requests.load(Ordering::SeqCst);
    wait_for("more polls", || {
        fake.requests.load(Ordering::SeqCst) >= polled + 3
    });
    assert_eq!(service.jobs().len(), 4);

    // Room appears: the first CI job runs with the profile's CPUs and the lower container cap.
    release(&created.host, "hold");
    wait_for("the first CI job to run", || {
        service.phase(&ids[0]) == Some(Phase::Running)
    });
    assert_eq!(
        service.phase(&ids[1]),
        Some(Phase::Queued),
        "no room for the second"
    );
    assert_eq!(service.phase("later"), Some(Phase::Queued));
    wait_for("the first CI job's container", || {
        !containers(&created.host, &ids[0]).is_empty()
    });
    let first = containers(&created.host, &ids[0]);
    assert_eq!(first.len(), 1);
    let state = wrq_runner::read_attempt_readonly(&root.join("attempts"), &ids[0])
        .unwrap()
        .unwrap();
    assert_eq!(state.timeout_ms, 10_920_000);
    let inspect: serde_json::Value =
        serde_json::from_str(&docker(&["inspect", &first[0]])).unwrap();
    let container = &inspect[0];
    assert_eq!(container["HostConfig"]["CpusetCpus"], "0-3");
    assert_eq!(container["HostConfig"]["Memory"], 4_u64 << 30);
    // The image says user 1000; the one-job overrides it to root, which is what lets it read the
    // private files and use the root-owned socket (the fake fails to start otherwise).
    assert_eq!(container["Config"]["User"], "0:0");
    assert_eq!(
        container["Config"]["Cmd"],
        serde_json::json!([
            "forgejo-runner",
            "--config",
            "/data/config.yaml",
            "one-job",
            "--handle",
            "handle-a"
        ])
    );
    // The container holds the generated config for its CPUs and the registration, copied in.
    let mounted = read_in(&first[0], "/data/config.yaml");
    assert_eq!(mounted, fs::read_to_string(&files[0]).unwrap().trim());
    assert!(mounted.contains("options: --memory 4096m"));
    assert!(!mounted.contains("--cpuset-cpus"));
    // The fake supplies no workflow metadata; the job starts without a workflow label.
    assert!(!mounted.contains("wrq.source.workflow="));
    let job = service
        .jobs()
        .into_iter()
        .find(|job| job.id == ids[0])
        .unwrap();
    assert!(job.figures_key().is_none());
    assert_eq!(job.admitted.unwrap().cpus, 4);
    let runner_config: serde_norway::Value = serde_norway::from_str(&mounted).unwrap();
    let network = runner_config["container"]["network"].as_str().unwrap();
    assert!(container["NetworkSettings"]["Networks"]
        .get(network)
        .is_some());
    assert_eq!(read_in(&first[0], "/data/.runner"), runner_json());
    assert_eq!(
        docker(&["exec", &first[0], "sh", "-c", "echo $DOCKER_HOST"]),
        "unix:///run/wrq-ci/docker.sock"
    );
    let filter = root
        .join("attempts/ci-sockets")
        .join(&ids[0])
        .join("socket");
    assert!(container["Mounts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| { m["Destination"] == "/run/wrq-ci" && m["Source"].as_str() == filter.to_str() }));
    created.assert_create(&first[0], "0,1,2,3");
    let orphan = root.join("attempts/ci-sockets/ci-orphan/socket");
    fs::create_dir_all(&orphan).unwrap();

    // A restart keeps the container, forgets nothing and starts nothing new, though Forgejo
    // still lists both handles as waiting.
    service.stop();
    let service = Service::start(&root, config.clone(), runner.clone(), &stop);
    let polled = fake.requests.load(Ordering::SeqCst);
    wait_for("polls after the restart", || {
        fake.requests.load(Ordering::SeqCst) >= polled + 3
    });
    assert_eq!(service.jobs().len(), 4);
    assert_eq!(containers(&created.host, &ids[0]), first);
    created.assert_create(&first[0], "0,1,2,3");
    assert!(!orphan.exists());
    assert_eq!(service.phase(&ids[1]), Some(Phase::Queued));

    // A stale upstream for a survivor must not stop recovery or the next job.
    service.stop();
    let saved_upstream = filter.parent().unwrap().join("ci-upstream");
    fs::write(
        saved_upstream,
        root.join("missing-upstream").to_str().unwrap(),
    )
    .unwrap();
    let service = Service::start(&root, config, runner, &stop);
    assert_eq!(containers(&created.host, &ids[0]), first);
    assert!(!filter.join("docker.sock").exists());

    // Each runs in turn, the CI jobs before the waiting test job, and all end cleanly.
    for (index, id) in [&ids[0], &ids[1], &"later".to_owned()]
        .into_iter()
        .enumerate()
    {
        if index == 1 {
            wait_for("the second CI job's container", || {
                !containers(&created.host, id).is_empty()
            });
            let second = containers(&created.host, id);
            assert_eq!(
                read_in(&second[0], "/data/config.yaml"),
                fs::read_to_string(&files[1]).unwrap().trim()
            );
        }
        if index == 0 {
            fake.hold_tasks.store(true, Ordering::SeqCst);
        } else if index == 1 {
            *fake.task_body.lock().unwrap() =
                r#"{"workflow_runs":[{"id":7,"status":"success"}]}"#.into();
        }
        release(&created.host, id);
        if index == 0 {
            wait_for("the delayed task read", || {
                fake.task_requests.load(Ordering::SeqCst) == 1
            });
            wait_for("the second admission during the read", || {
                service.phase(&ids[1]) == Some(Phase::Running)
            });
            let before = service
                .jobs()
                .into_iter()
                .find(|job| job.id == "later")
                .unwrap()
                .lease_until;
            let mut renew = Request::new("wait");
            renew.id = Some("later".into());
            renew.worktree = Some("/test".into());
            renew.lease = Some("fixture-lease".into());
            service.call(&renew);
            let after = service
                .jobs()
                .into_iter()
                .find(|job| job.id == "later")
                .unwrap()
                .lease_until;
            assert!(after > before);
            let finishing = service
                .jobs()
                .into_iter()
                .find(|job| &job.id == id)
                .unwrap();
            assert_eq!(finishing.phase, Phase::Stopping);
            assert!(finishing.cleaning_up);
            assert!(finishing.outcome.is_none());
            fake.hold_tasks.store(false, Ordering::SeqCst);
        }
        wait_for("the job to end", || service.phase(id) == Some(Phase::Ended));
        let job = service
            .jobs()
            .into_iter()
            .find(|job| &job.id == id)
            .unwrap();
        let expected = if index == 0 {
            Outcome::Failed(1)
        } else {
            Outcome::Passed
        };
        assert_eq!(job.outcome, Some(expected), "{id}");
        if index < 2 {
            let (status, exit) = if index == 0 {
                ("failure", 0)
            } else {
                ("success", 17)
            };
            assert_eq!(job.attempts[0].exit_code, Some(exit));
            assert!(job
                .attempt
                .unwrap()
                .diagnostics
                .contains(&format!("forgejo task 7: {status}; one-job exit {exit}")));
        }
    }
    assert!(!filter.exists());
    assert_eq!(
        docker(&[
            "ps",
            "--all",
            "--quiet",
            "--filter",
            &format!("label=wrq.host={}", created.host)
        ]),
        ""
    );
    service.stop();
    assert_eq!(fake_docker.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

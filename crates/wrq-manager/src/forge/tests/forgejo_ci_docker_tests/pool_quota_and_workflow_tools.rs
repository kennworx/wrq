// r[verify ci.runner-limits]
#[test]
fn pooled_ci_jobs_share_cpuset_and_keep_profile_quota() {
    let fake_docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let created = OnTheFake::new(&fake_docker, dir.path(), "forgejo-pool");
    let registration = dir.path().join("registration");
    fs::write(&registration, runner_json()).unwrap();
    fs::set_permissions(
        &registration,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let fake = FakeForgejo::start(&["pool-a", "pool-b", "pool-c"]);
    let base = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    let mut config = wrq_core::HostConfig::parse("[admit_by_history]\ncpu=true\n[cpus]\ngeneral=[0,1,2,3,4,5,6,7]\ntla=[]\n[memory]\ntotal='32GiB'\nreserve='1GiB'\n").unwrap();
    config.disk.min_free_mib = 0;
    config.disk.min_free_percent = 0;
    config.forges = base.forges;
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    forgejo.poll_interval_secs = 0;
    forgejo.image.clone_from(&created.image);
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.docker_socket = created.socket();
    let runner = wrq_runner::RunnerConfig {
        host: created.host.clone(),
        stop_grace: Duration::from_secs(1),
        ..wrq_runner::RunnerConfig::default()
    };
    let service = Service::start(&root, config, runner, &stop);
    let ids = [ci_job_id("pool-a"), ci_job_id("pool-b")];
    for id in &ids {
        wait_for("pooled CI container", || {
            service.phase(id) == Some(Phase::Running) && !containers(&created.host, id).is_empty()
        });
        let config = read_in(&containers(&created.host, id)[0], "/data/config.yaml");
        assert!(!config.contains("--cpuset-cpus"), "{config}");
        assert_eq!(
            fs::read_to_string(root.join("attempts/ci-sockets").join(id).join("ci-cpuset"))
                .unwrap(),
            "0,1,2,3,4,5,6,7"
        );
        assert!(config.contains("--cpus 4"), "{config}");
        assert!(!config.contains("wrq.source.workflow="));
        let job = service
            .jobs()
            .into_iter()
            .find(|job| &job.id == id)
            .unwrap();
        assert!(job.figures_key().is_none());
        assert_eq!(job.admitted.unwrap().cpus, 4);
    }
    let third = ci_job_id("pool-c");
    wait_for("third CI job queued at declared CPUs", || {
        service.phase(&third) == Some(Phase::Queued)
    });
    for id in &ids {
        release(&created.host, id);
        wait_for("pooled CI job to end", || {
            service.phase(id) == Some(Phase::Ended)
        });
    }
    release(&created.host, &third);
    wait_for("third CI job to end", || {
        service.phase(&third) == Some(Phase::Ended)
    });
    service.stop();
    assert_eq!(fake_docker.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

// r[verify ci.workflow-tools]
#[test]
fn forgejo_workflow_tools_mount_runner_scripts_read_only() {
    workflow_tools(false);
}

// r[verify ci.workflow-tools]
#[test]
fn forgejo_workflow_tools_refuse_create_when_scripts_cannot_be_mounted() {
    workflow_tools(true);
}

fn workflow_tools(block_source: bool) {
    let fake_docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let created = OnTheFake::new(&fake_docker, dir.path(), "workflow-tools");
    let fake = FakeForgejo::start(&["tools-handle"]);
    let registration = dir.path().join("registration");
    fs::write(&registration, runner_json()).unwrap();
    fs::set_permissions(
        &registration,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    let mut config = host(
        &fake.url,
        &token_file(dir.path()),
        dir.path().to_str().unwrap(),
    );
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    forgejo.image.clone_from(&created.image);
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.docker_socket = created.socket();
    let runner = wrq_runner::RunnerConfig {
        host: created.host.clone(),
        ..wrq_runner::RunnerConfig::default()
    };
    let service = Service::start(&root, config, runner, &Arc::new(AtomicBool::new(false)));
    let id = ci_job_id("tools-handle");
    wait_for("the tools workflow's one-job", || {
        !containers(&created.host, &id).is_empty()
    });
    let container = containers(&created.host, &id).remove(0);
    if block_source {
        fs::write(
            root.join("attempts/ci-sockets").join(&id).join("tools-bin"),
            "not a directory",
        )
        .unwrap();
    }
    docker(&[
        "exec",
        &container,
        "touch",
        "/create-result",
        "/create-tools",
    ]);
    if block_source {
        let mut result = String::new();
        wait_for("the create response", || {
            let reply = fake_docker.docker(&["exec", &container, "cat", "/create-result"]);
            if reply.code != 0 {
                return false;
            }
            result = reply.text().trim().into();
            result.lines().last().is_some_and(|line| line.len() == 3)
        });
        assert!(
            result.contains("cannot mount wrq tools scripts"),
            "{result}"
        );
        assert!(result.ends_with("502"), "{result}");
        while let Ok((stream, _)) = created.socket.1.accept() {
            stream
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            let mut request = String::new();
            // Only the socket's startup connection check can reach the engine.
            assert_eq!(
                BufReader::new(stream).read_line(&mut request).unwrap(),
                0,
                "{request}"
            );
        }
    } else {
        let json = created.answer_create();
        assert_eq!(json["Image"], "localhost/project:current");
        assert_eq!(json["Entrypoint"], serde_json::json!(["tail"]));
        assert_eq!(
            json["HostConfig"]["Binds"],
            serde_json::json!(["wrq-tools:/opt/wrq/tools"])
        );
        assert!(json["HostConfig"].get("binds").is_none());
        assert!(json["HostConfig"].get("mounts").is_none());
        assert_eq!(
            json["HostConfig"]["Mounts"][0],
            serde_json::json!({"Type": "volume", "Source": "project-cache", "Target": "/cache"})
        );
        let mount = &json["HostConfig"]["Mounts"][1];
        assert_eq!(mount["Target"], "/opt/wrq/bin");
        assert_eq!(mount["Type"], "bind");
        assert_eq!(mount["ReadOnly"], true);
        for script in ["wrq-tools-exec", "wrq-tools-install", "wrq-tools-env"] {
            assert!(Path::new(mount["Source"].as_str().unwrap())
                .join(script)
                .is_file());
        }
    }
    release(&created.host, &id);
    wait_for("the tools workflow to end", || {
        service.phase(&id) == Some(Phase::Ended)
    });
    service.stop();
    assert_eq!(fake_docker.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

// r[verify ci.registration-cleanup]
#[test]
fn docker_forgejo_instance_scope_runs_a_job_of_an_unlisted_repository() {
    let fake_docker = wrq_runner::MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let created = OnTheFake::new(&fake_docker, dir.path(), "forgejo-instance");
    let registration = dir.path().join("registration");
    fs::write(&registration, connections()).unwrap();
    fs::set_permissions(
        &registration,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    // Waiting handles are served only on the admin route for the unlisted repository.
    let fake = FakeForgejo::start_at(INSTANCE_ROUTE, &["instance-handle"]);
    *fake.task_body.lock().unwrap() = r#"{"workflow_runs":[{"id":7,"status":"success"}]}"#.into();
    let mut config = host(
        &fake.url,
        &token_file(dir.path()),
        &dir.path().join("cfg").to_string_lossy(),
    );
    config.disk.min_free_mib = 0;
    config.disk.min_free_percent = 0;
    let forgejo = config.forgejo_mut("forgejo").unwrap();
    forgejo.scope = wrq_core::ForgejoScope::Instance;
    forgejo.repositories = vec![];
    let ca = root.join("forge-ca.pem");
    let pem = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/ca.pem"));
    fs::write(&ca, pem).unwrap();
    forgejo.ca_file = Some(ca.display().to_string());
    forgejo.image.clone_from(&created.image);
    forgejo.registration_file = registration.to_string_lossy().into_owned();
    forgejo.docker_socket = created.socket();
    let id = ci_job_id("instance-handle");
    let runner = wrq_runner::RunnerConfig {
        log_cap: 1024,
        host: created.host.clone(),
        stop_grace: Duration::from_secs(1),
        ..wrq_runner::RunnerConfig::default()
    };
    let service_config = config.clone();
    let service = Service::start(&root, config, runner.clone(), &stop);
    wait_for("the CI job to run", || {
        service.phase(&id) == Some(Phase::Running)
    });
    let job = service.jobs().into_iter().find(|job| job.id == id).unwrap();
    assert_eq!(job.source.project, "repo-42");
    wait_for("the CI job's container", || {
        !containers(&created.host, &id).is_empty()
    });
    let container = containers(&created.host, &id);
    // A connections registration is in the container's config, announced with labels, and is no
    // `.runner`; the host's copy of the config (it holds the token) is gone and the token is in
    // no argument or environment of the container.
    let mounted: serde_norway::Value =
        serde_norway::from_str(&read_in(&container[0], "/data/config.yaml")).unwrap();
    let options = mounted["container"]["options"].as_str().unwrap();
    let staged_ca = root.join("attempts/ci-sockets").join(&id).join("ca.crt");
    assert_eq!(fs::read(&staged_ca).unwrap(), pem.as_slice());
    assert!(options.contains(staged_ca.to_str().unwrap()), "{options}");
    assert!(!options.contains(ca.to_str().unwrap()), "{options}");
    assert!(
        options.contains("--label wrq.source.project=repo-42"),
        "{options}"
    );
    assert!(
        options.contains("--label wrq.source.repo_id=42"),
        "{options}"
    );
    assert!(options.contains("--label wrq.name=gate"), "{options}");
    let connection = &mounted["server"]["connections"]["forgejo"];
    assert_eq!(connection["token"], TOKEN);
    assert_eq!(connection["uuid"], UUID);
    assert!(connection["labels"]
        .as_sequence()
        .is_some_and(|labels| !labels.is_empty()));
    if let Some(engine) = wrq_runner::MockEngine::current() {
        assert!(!engine
            .container_dir(&container[0])
            .is_some_and(|dir| dir.join("data/.runner").exists()));
    } else {
        assert!(!Command::new("docker")
            .args(["exec", &container[0], "test", "-e", "/data/.runner"])
            .status()
            .unwrap()
            .success());
    }
    let inspected = docker(&["inspect", "--format", "{{json .Config}}", &container[0]]);
    assert!(!inspected.contains(TOKEN), "{inspected}");
    let host_config = ci_job_request(
        "instance-handle",
        "repo-42",
        CiProfile::DEFAULT,
        service_config.only_forgejo().unwrap(),
    )
    .unwrap()
    .config_file;
    // The service removes it once the start returns, which is after the container is there.
    wait_for("the host's copy of the config to be removed", || {
        !host_config.exists()
    });
    service.stop();
    release(&created.host, &id);
    let mut retention = runner.clone();
    retention.retention_age = Duration::ZERO;
    let standalone = wrq_runner::Runner::open(root.join("attempts"), retention).unwrap();
    wait_for("maintenance to settle the attempt locally", || {
        standalone.maintain().unwrap();
        standalone
            .recover_attempt(&id)
            .is_ok_and(|attempt| attempt.cleaned)
    });
    assert!(
        standalone.directory(&id).exists(),
        "no coordinator confirmation yet"
    );
    let retained = standalone.recover_attempt(&id).unwrap();
    assert!(retained.replay_line_count().unwrap() >= 100);
    assert_eq!(fake.task_requests.load(Ordering::SeqCst), 0);
    drop(standalone);
    let service = Service::start(&root, service_config, runner, &stop);
    wait_for("the recovered job to settle from Forgejo", || {
        service.phase(&id) == Some(Phase::Ended)
    });
    let ended = service.jobs().into_iter().find(|job| job.id == id).unwrap();
    assert_eq!(ended.outcome, Some(Outcome::Passed));
    assert_eq!(ended.attempts[0].exit_code, Some(0));
    assert_eq!(fake.task_requests.load(Ordering::SeqCst), 1);
    service.stop();
    assert_eq!(fake_docker.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

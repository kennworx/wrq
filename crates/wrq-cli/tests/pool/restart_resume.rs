#[test]
fn pool_runner_restart_adopts_the_same_live_container() {
    let mut fixture = Fixture::start(None, true);
    fixture.job("until test -f /release; do sleep 0.05; done; exit 0");
    let id = fixture.submit();
    let job = fixture.running(&id);
    let mut address = Request::new("pool-runner-address");
    address.id.clone_from(&job.host);
    let reply = fixture.call(&address);
    assert_eq!(reply.error, None);
    assert_eq!(
        reply.pool_runner_address,
        Some(["a".into(), "wrq-runner".into()])
    );
    let mut unknown = address;
    unknown.id = Some("not-in-the-pool".into());
    assert!(fixture.call(&unknown).error.is_some());

    let filter = format!("label=wrq.job={id}");
    let list = ["ps", "--no-trunc", "--quiet", "--filter", &filter];
    let before = fixture.fake.docker(&list);
    assert_eq!(before.code, 0, "{}", before.stderr);
    let container = String::from_utf8(before.stdout).unwrap();
    assert_eq!(container.lines().count(), 1, "{container:?}");
    let container = container.trim();

    let held = fixture.call(&Request::new("queue-hold")).queue_hold;
    assert!(held.is_some());
    let mut runner = fixture.children.remove(0);
    assert!(Command::new("kill")
        .args(["-TERM", &runner.id().to_string()])
        .status()
        .unwrap()
        .success());
    assert!(runner.wait().unwrap().success());
    fixture.start_runner("a");
    let attempt = fixture.runner(
        "a",
        &serde_json::json!({
            "version": wrq_core::PROTOCOL_VERSION, "verb": "runner-poll", "id": id, "after": 0
        }),
    );
    assert_eq!(attempt["attempt"]["phase"], "Running", "{attempt}");
    assert_eq!(attempt["attempt"]["main_container_id"], container);
    let after = fixture.fake.docker(&list);
    assert_eq!(after.code, 0, "{}", after.stderr);
    assert_eq!(String::from_utf8(after.stdout).unwrap().trim(), container);
    assert_eq!(fixture.call(&Request::new("queue-status")).queue_hold, held);

    let release = fixture
        .fake
        .docker(&["exec", container, "touch", "/release"]);
    assert_eq!(release.code, 0, "{}", release.stderr);
    assert!(fixture.command(&["wait", &id]).status().unwrap().success());
    assert_eq!(
        fixture.status(&id).outcome,
        Some(wrq_runner::Outcome::Passed)
    );
}

#[test]
fn docker_pool_resume_checks_the_checkpoint_on_the_owning_host() {
    let mut fixture = Fixture::new();
    assert!(fixture.call(&Request::new("ls")).error.is_none());
    let server = fixture.children.last_mut().unwrap();
    server.kill().unwrap();
    server.wait().unwrap();
    fixture.children.pop();
    fs::remove_file(fixture.root().join("coordinator/coordinator.sock")).unwrap();
    let root = fixture.root();
    let pool_file = root.join("pool.toml");
    fs::write(
        &pool_file,
        fs::read_to_string(&pool_file)
            .unwrap()
            .replace("['container']", "['container','tla']"),
    )
    .unwrap();
    for name in ["a", "b"] {
        let config = root.join(format!("{name}.toml"));
        let cpus = fs::read_to_string(&config)
            .unwrap()
            .replace("tla=[]", "tla=[3]");
        fs::write(
            config,
            format!("{cpus}[sizes.small]\ncpus=1\nmemory='128MiB'\n"),
        )
        .unwrap();
    }
    let mut store = SqliteStore::open(&root.join("coordinator/state.sqlite")).unwrap();
    let mut state = store.load().unwrap().unwrap();
    let host = state
        .pool
        .as_ref()
        .unwrap()
        .hosts
        .keys()
        .find(|name| name.starts_with("b-"))
        .unwrap()
        .clone();
    let tree = root.join("coordinator/archives/input");
    fs::create_dir_all(&tree).unwrap();
    fs::write(
        tree.with_extension("tar.gz"),
        "invalid input forces a safe failed start",
    )
    .unwrap();
    let job: Job = serde_json::from_value(serde_json::json!({
        "id":"resume-job","host":host,"source":{"project":"fixture","worktree":"/fixture","agent":null},
        "name":"model","job_file":"[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']\n","args":[],"tree":tree,
        "phase":"Paused","outcome":{"Paused":"at cap"},"submitted_at":"1970-01-01T00:00:00.001Z","cpu_ids":[],
        "attempt":null,"fault":null,"lease_until":"1970-01-01T00:00:00.000Z","size":"Small",
        "tla":{"configuration":"Spec.cfg","size":"Small","identity":"tlx abc"},
        "checkpoint":{"attempt":"original","recovery":{"cpus":1,"fingerprint":null}}
    })).unwrap();
    state.jobs.insert(job.id.clone(), job);
    store.save(&state).unwrap();
    drop(store);
    // Neither a coordinator-local checkpoint nor one on another runner can satisfy the pin.
    for name in ["a", "coordinator"] {
        fs::create_dir_all(root.join(name).join("attempts/checkpoints/original")).unwrap();
    }
    fixture.start_coordinator();
    let mut request = Request::new("resume");
    request.id = Some("resume-job".into());
    let rejected = fixture.call(&request);
    assert!(
        rejected
            .error
            .as_ref()
            .is_some_and(|error| error.contains("checkpoint") && error.contains("missing")),
        "{rejected:?}"
    );
    assert_eq!(fixture.status("resume-job").attempt_number, 0);
    fs::remove_dir_all(root.join("coordinator/attempts/checkpoints")).unwrap();
    fs::create_dir_all(root.join("b/attempts/checkpoints/original")).unwrap();
    let queued = fixture.call(&request);
    assert!(queued.error.is_none(), "{queued:?}");
    let job = queued.jobs.first().unwrap();
    assert_eq!(job.host.as_ref(), Some(&host));
    assert_eq!(job.phase, wrq_runner::Phase::Queued);
    assert_eq!(job.attempt_number, 1);
    assert!(!root.join("coordinator/attempts/checkpoints").exists());
}

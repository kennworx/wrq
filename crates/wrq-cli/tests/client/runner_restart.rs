/// SIGHUP does the same as `wrq reload`; a bad file is logged and the service goes on.
#[test]
fn docker_sighup_reloads_the_host_config() {
    let fixture = Fixture::with_host(ONE_CPU);
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let first = fixture.submit();
    fixture.wait_running(&first);
    let second = fixture.submit();
    assert_eq!(fixture.phase(&second), "Queued");

    fs::write(fixture.root().join("host.toml"), "[cpus\n").unwrap();
    Fixture::signal(&fixture.server, "-HUP");
    let log = fixture.root().join("server.log");
    let started = Instant::now();
    while !fs::read_to_string(&log)
        .unwrap()
        .contains("host config reload failed")
    {
        assert!(started.elapsed() < Duration::from_secs(60));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    }
    assert_eq!(fixture.phase(&second), "Queued");

    fs::write(fixture.root().join("host.toml"), THREE_CPUS).unwrap();
    Fixture::signal(&fixture.server, "-HUP");
    fixture.wait_running(&second);
    assert_eq!(fixture.phase(&first), "Running");
}

/// SIGTERM of the built service while a job runs: it exits 0, the job's containers keep running as
/// siblings, and the next start adopts the job, which ends with its own outcome.
#[test]
fn docker_sigterm_exits_zero_and_the_running_job_survives_the_stop() {
    let mut fixture = Fixture::new();
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let id = fixture.submit();
    fixture.wait_running(&id);
    fixture.terminate();
    let running = fixture.job_containers();
    assert!(
        !running.is_empty(),
        "the job container was removed by the stop"
    );
    let mut inspect_args = vec!["inspect", "--format", "{{.State.Running}}"];
    inspect_args.extend(running.iter().map(String::as_str));
    let inspected = fixture.docker_ok(&inspect_args);
    assert!(
        inspected.contains("true"),
        "the job container stopped with the service"
    );
    fixture.start_server();
    fixture.wait_running(&id);
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        jobs.iter().find(|job| job["id"] == id).unwrap()["phase"],
        "Running"
    );
    assert!(fixture
        .cmd(&["cancel", &id])
        .output()
        .unwrap()
        .status
        .success());
    let output = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    fixture.assert_resources(false);
}

/// A host stop takes the job's containers with the runner. After SIGTERM and the loss of the
/// containers, the next start ends the job `interrupted by a runner stop` with its logs kept.
#[test]
fn docker_a_job_whose_containers_are_gone_after_a_stop_ends_interrupted() {
    let mut fixture = Fixture::new();
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let id = fixture.submit();
    fixture.wait_running(&id);
    fixture.terminate();
    let containers = fixture.job_containers();
    assert_ne!(containers.len(), 0);
    let mut rm_args = vec!["rm", "--force"];
    rm_args.extend(containers.iter().map(String::as_str));
    fixture.docker_ok(&rm_args);
    fixture.start_server();
    let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(70), "{stderr}");
    assert!(stderr.contains("interrupted by a runner stop"), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("ready"));
    fixture.assert_resources(false);
}

#[test]
fn fixture_client_does_not_inherit_the_production_coordinator() {
    let fixture = Fixture::new();
    std::env::set_var("WRQ_URL", "https://production.invalid");
    let mut command = fixture.cmd(&["ls"]);
    let env: std::collections::HashMap<_, _> = command.get_envs().collect();
    assert_eq!(env.get(std::ffi::OsStr::new("WRQ_URL")), Some(&None));
    assert_eq!(env.get(std::ffi::OsStr::new("WRQ_CONTEXT")), Some(&None));
    assert_eq!(
        env.get(std::ffi::OsStr::new("XDG_CONFIG_HOME")),
        Some(&Some(fixture.root().join("config-isolated").as_os_str()))
    );
    assert!(command.output().unwrap().status.success());
    std::env::remove_var("WRQ_URL");
}

/// A host restart takes the runner and the job containers with it and leaves no stop marker (here:
/// the service is killed and its containers removed). The next start closes both running jobs, a
/// container job and a Quint check without a checkpoint, as `interrupted by a host restart`: exit
/// code 70, logs kept, and the CPUs they held go back to the queue.
#[test]
fn docker_jobs_running_at_a_host_restart_end_interrupted_and_the_queue_goes_on() {
    let rev = include_str!("../../../../just/deps/tlx.rev").trim();
    let mut fixture = Fixture::with_host(&format!("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='384MiB'\ntime_cap='8s'\n[tla]\ntlx_rev='{rev}'"));
    let _ = fixture.docker.as_ref().unwrap().quint_image(None);
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    fs::write(
        fixture.root().join("slow.qnt"),
        include_str!("../../../wrq-runner/tests/fixtures/quint/slow.qnt"),
    )
    .unwrap();
    let jobs = fs::read_to_string(fixture.root().join(".wrq.toml")).unwrap();
    fs::write(
        fixture.root().join(".wrq.toml"),
        format!("{jobs}\n[jobs.slow]\nkind='quint'\nmodel='slow.qnt'\nmodule='slow'\ninit='init'\nstep='step'\ninvariants=['NonNegative']\n"),
    )
    .unwrap();
    let container = fixture.submit();
    let quint = {
        let output = fixture.cmd(&["submit", "slow"]).output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    fixture.wait_running(&container);
    fixture.wait_running(&quint);
    // A job waiting behind the running container job (one general CPU) must still run afterwards.
    let queued = fixture.submit();
    // Killed, not stopped: no marker is written. Then the containers go before the next start.
    Fixture::signal(&fixture.server, "-KILL");
    assert!(!fixture.server.wait().unwrap().success());
    let containers = fixture.job_containers();
    assert!(
        containers.len() >= 2,
        "both jobs left containers: {containers:?}"
    );
    let mut rm_args = vec!["rm", "--force"];
    rm_args.extend(containers.iter().map(String::as_str));
    fixture.docker_ok(&rm_args);
    fixture.start_server();
    for id in [&container, &quint] {
        let output = fixture.cmd(&["wait", id]).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(70), "{id}: {stderr}");
        assert!(stderr.contains("interrupted by a host restart"), "{stderr}");
    }
    let output = fixture
        .cmd(&["wait", &container, "--replay"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("ready"));
    // The queued container job took the freed CPU and runs.
    fixture.wait_running(&queued);
    assert!(fixture
        .cmd(&["cancel", &queued])
        .output()
        .unwrap()
        .status
        .success());
    let output = fixture.cmd(&["wait", &queued]).output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    fixture.assert_resources(false);
}

/// The runner alone restarts (a stop, then a start) while a job runs: the start adopts the job's
/// containers by label, replaces none, and the job ends with its own outcome and the output it
/// wrote after the restart. The job waits for `/tmp/go`, which the test creates once the runner is
/// back, so it is still running at the restart however long that takes and ends the moment it is over.
#[test]
fn a_running_job_survives_a_runner_restart_and_ends_truthfully() {
    let mut fixture = Fixture::new();
    fixture.job(
        "echo ready; until test -e /tmp/go; do sleep 0.1; done; echo finished; exit 3",
        "300s",
    );
    let id = fixture.submit();
    fixture.wait_running(&id);
    let before = fixture.job_containers();
    assert_ne!(before.len(), 0);
    fixture.terminate();
    fixture.start_server();
    assert_eq!(
        fixture.job_containers(),
        before,
        "the start replaced a container"
    );
    assert_eq!(fixture.phase(&id), "Running");
    fixture.docker_ok(&["exec", &before[0], "touch", "/tmp/go"]);
    let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("failed (exit 3)"), "{stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("ready") && stdout.contains("finished"),
        "{stdout}"
    );
    fixture.assert_resources(false);
}

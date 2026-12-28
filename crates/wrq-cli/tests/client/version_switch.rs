/// A newer version in the volume replaces the running service in the same process: `wrq reload`
/// says so, the pid stays, the file it runs changes, and no request made meanwhile fails.
#[test]
fn reload_switches_to_a_newer_version_in_place_and_no_request_fails() {
    let mut fixture = Fixture::start(
        Fixture::DEFAULT_HOST,
        "8",
        &[
            ("WRQ_STARTUP_TOKEN", "fixture"),
            ("WRQ_HANDOVER_SUPPORTED", "1"),
        ],
        Some(wrq_runner::MockSocketServer::start()),
        Some(Instant::now() + Duration::from_secs(9)),
    );
    let (pid, before) = (fixture.server.id(), fixture.running_binary());
    let (binary, reply) = fixture.request_during_switch(&Request::new("ls"));
    assert_eq!((reply.code, reply.error), (0, None));
    let call = |args: &[&str]| {
        let reply = fixture.cmd(args).output().unwrap();
        assert!(
            reply.status.success(),
            "{args:?}: {reply:?}\n{}",
            fixture.log()
        );
        String::from_utf8(reply.stdout).unwrap()
    };

    // The service writes the startup line before it starts answering, so this reply also
    // orders the log assertion. Now issue a fresh CLI request to the new version.
    let log = fixture.log();
    assert!(log.contains("wrq: switching to version 999.0.0"), "{log}");
    assert!(log.contains("wrq: running version 999.0.0"), "{log}");
    assert_eq!(fixture.server.id(), pid);
    assert_ne!(binary, before);
    assert_eq!(fixture.running_binary(), binary);
    call(&["ls", "--all", "--json"]);
    let root = fixture.root().join("state");
    let handover = wrq_manager::Handover::read(&root).unwrap().pop().unwrap();
    let startup = wrq_manager::Startup::read(&root).unwrap();
    assert_eq!(startup.handover_id.as_deref(), Some(handover.id.as_str()));
    assert_eq!(startup.pid, pid);
    assert_eq!(call(&["reload"]), "host config reloaded\n");
    let _ = fixture.remaining("finishing reload scenario");
}

/// The switch keeps a running container job and a running TLA job: their containers are the same
/// before and after, the new version goes on observing them, and a job submitted while it happens
/// is queued, not lost.
#[test]
fn docker_switch_keeps_running_jobs_and_loses_no_submission() {
    let rev = include_str!("../../../../just/deps/tlx.rev").trim();
    let config = format!("[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[sizes.small]\ncpus=1\nmemory='512MiB'\ntime_cap='300s'\n[tla]\ntlx_rev='{rev}'");
    let mut fixture = Fixture::start(
        &config,
        "8",
        &[],
        Some(wrq_runner::MockSocketServer::start()),
        Some(Instant::now() + Duration::from_secs(9)),
    );
    let engines = fixture.docker.as_ref().unwrap().tla_image(None);
    let tlx = engines.join("tlx");
    let script = fs::read_to_string(&tlx).unwrap();
    assert!(script.contains("sleep 1\n"));
    fs::write(&tlx, script.replace("sleep 1\n", "sleep 0.05\n")).unwrap();
    fs::create_dir(fixture.root().join("model")).unwrap();
    fs::write(
        fixture.root().join("model/Long.tla"),
        "---- MODULE Long ----\nEXTENDS Naturals, FiniteSets\nVARIABLE x\nInit == x = 0\n\\* Each state costs real work, so the unbounded model fills its memory limit slowly.\nCost == Cardinality({i \\in 1..20000 : (i + x) % 7 = 0})\nNext == /\\ Cost > 0 /\\ x' = x + 1\n====\n",
    )
    .unwrap();
    fs::write(
        fixture.root().join("model/long.cfg"),
        "INIT Init\nNEXT Next\n",
    )
    .unwrap();
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let mut jobs = fs::read_to_string(fixture.root().join(".wrq.toml")).unwrap();
    jobs.push_str("[jobs.model]\nkind='tla'\nmodel_dir='model'\nspec='Long'\ncfgs=['long.cfg']\n");
    fs::write(fixture.root().join(".wrq.toml"), jobs).unwrap();

    let container_job = fixture.submit();
    let output = fixture.cmd(&["submit", "model"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let tla_job = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    fixture.wait_running(&container_job);
    let generated = |fixture: &Fixture| -> u64 {
        let output = fixture.cmd(&["status", "--json"]).output().unwrap();
        let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
        jobs.iter()
            .find(|job| job["id"] == tla_job)
            .and_then(|job| job.pointer("/attempt/level_series"))
            .and_then(serde_json::Value::as_array)
            .and_then(|series| series.last())
            .and_then(|level| level.pointer("/counts/generated"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    while generated(&fixture) == 0 {
        wrq_runner::clock::sleep_blocking(
            fixture
                .remaining("the TLA job never ran")
                .min(Duration::from_millis(20)),
        );
    }
    let containers = fixture.job_containers();
    assert!(
        containers.len() >= 2,
        "both jobs run: {containers:?}\n{}",
        fixture.log()
    );

    let queued_before = fixture.submit();
    let request = fixture.handoff_submission();
    let (binary, reply) = fixture.request_during_switch(&request);
    assert_eq!((reply.code, reply.error), (0, None));
    assert_eq!(fixture.running_binary(), binary);
    let queued_during = request.submission.unwrap().id;
    assert_eq!(reply.jobs[0].id, queued_during);
    let seen = generated(&fixture);
    let queued_after = fixture.submit();

    assert_eq!(fixture.phase(&container_job), "Running");
    assert_eq!(fixture.phase(&tla_job), "Running");
    let after = fixture.job_containers();
    assert!(
        containers.iter().all(|id| after.contains(id)),
        "a running job's container was replaced: {containers:?} then {after:?}"
    );
    for id in [&queued_before, &queued_during, &queued_after] {
        assert_eq!(
            fixture.phase(id),
            "Queued",
            "one CPU runs one container job"
        );
    }
    while generated(&fixture) <= seen {
        wrq_runner::clock::sleep_blocking(
            fixture
                .remaining("the new version does not observe the TLA job")
                .min(Duration::from_millis(20)),
        );
    }
}

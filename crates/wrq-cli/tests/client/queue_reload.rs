/// `wrq reload` gives the jobs admitted afterwards the new host config and leaves the running job's
/// container alone; a bad file is refused with its line and the old config stays.
#[test]
fn docker_reload_applies_to_later_jobs_and_leaves_the_running_one_untouched() {
    let fixture = Fixture::with_host(ONE_CPU);
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let first = fixture.submit();
    fixture.wait_running(&first);
    let second = fixture.submit();
    assert_eq!(fixture.phase(&second), "Queued", "one CPU runs one job");
    let containers = fixture.job_containers();
    assert_eq!(containers.len(), 1);

    fs::write(fixture.root().join("host.toml"), "[cpus\ntla=[]\n").unwrap();
    let refused = fixture.cmd(&["reload"]).output().unwrap();
    assert_eq!(refused.status.code(), Some(64));
    let message = String::from_utf8_lossy(&refused.stderr);
    assert!(message.contains("line 1"), "{message}");
    assert!(message.contains("the running config stays"), "{message}");
    assert_eq!(
        fixture.phase(&second),
        "Queued",
        "a bad file changes nothing"
    );

    fs::write(fixture.root().join("host.toml"), TWO_CPUS).unwrap();
    let reloaded = fixture.cmd(&["reload"]).output().unwrap();
    assert!(
        reloaded.status.success(),
        "{}",
        String::from_utf8_lossy(&reloaded.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&reloaded.stdout),
        "host config reloaded\n"
    );
    fixture.wait_running(&second);
    assert_eq!(fixture.phase(&first), "Running");
    let after = fixture.job_containers();
    assert!(
        containers.iter().all(|id| after.contains(id)),
        "the running job's container was replaced: {containers:?} then {after:?}"
    );
}

/// `wrq queue hold` starts nothing more, takes a job submitted meanwhile and leaves the running one
/// alone; the hold is still there after the service restarts, `status` says since when and why, and
/// `wrq queue release` starts the waiting job.
#[test]
fn docker_a_held_queue_survives_a_restart_and_a_release_starts_the_waiting_job() {
    let mut fixture = Fixture::with_host(TWO_CPUS);
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let running = fixture.submit();
    fixture.wait_running(&running);

    let held = fixture
        .cmd(&["queue", "hold", "--reason", "deploying 3f2a9c1"])
        .output()
        .unwrap();
    assert!(
        held.status.success(),
        "{}",
        String::from_utf8_lossy(&held.stderr)
    );
    let said = String::from_utf8_lossy(&held.stdout).into_owned();
    assert!(said.contains("queue held since"), "{said}");
    assert!(said.contains("deploying 3f2a9c1"), "{said}");
    let waiting = fixture.submit();
    assert_eq!(
        fixture.phase(&waiting),
        "Queued",
        "a free CPU starts nothing"
    );

    fixture.restart();
    assert_eq!(
        fixture.phase(&running),
        "Running",
        "the running job goes on"
    );
    assert_eq!(
        fixture.phase(&waiting),
        "Queued",
        "the restart did not open the queue"
    );
    let status = fixture.cmd(&["status", "--all"]).output().unwrap();
    let note = String::from_utf8_lossy(&status.stderr).into_owned();
    assert!(note.contains("queue held since"), "{note}");
    assert!(note.contains("deploying 3f2a9c1"), "{note}");

    let released = fixture.cmd(&["queue", "release"]).output().unwrap();
    assert!(released.status.success());
    assert_eq!(
        String::from_utf8_lossy(&released.stdout),
        "queue released\n"
    );
    fixture.wait_running(&waiting);
    let status = fixture.cmd(&["status", "--all"]).output().unwrap();
    assert!(!String::from_utf8_lossy(&status.stderr).contains("queue held"));
}

/// `wrq queue status` says whether the queue is held and what a restart waits for; with nothing
/// running a restart loses no job. (On the fake Docker: no job runs here.)
#[test]
fn queue_status_says_the_hold_and_that_nothing_is_running() {
    let fixture = Fixture::new();
    let said = |args: &[&str]| {
        let output = fixture.cmd(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    assert_eq!(
        said(&["queue", "status"]),
        "queue not held\nnothing is running: a restart loses no job\n"
    );
    said(&["queue", "hold", "--reason", "deploying 3f2a9c1"]);
    let held = said(&["queue", "status"]);
    assert!(held.starts_with("queue held since"), "{held}");
    assert!(
        held.ends_with("deploying 3f2a9c1\nnothing is running: a restart loses no job\n"),
        "{held}"
    );
    said(&["queue", "release"]);
    assert!(said(&["queue", "status"]).starts_with("queue not held\n"));

    let mut request = Request::new("deploy-hold");
    request.reason = Some("deploying test".into());
    request.hold_limit_minutes = Some(30);
    let mut child = fixture
        .cmd(&["vm", "deploy-hold"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &request).unwrap();
    let output = child.wait_with_output().unwrap();
    let reply: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["code"], 0, "{reply}");
    assert!(said(&["queue", "status"]).contains("deploy hold limit: 30m;"));
    said(&["queue", "release"]);
}

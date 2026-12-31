use crate::*;

#[test]
fn docker_reconnect_resumes_logs_after_retry() {
    reconnect_resumes_logs(false);
}

pub(crate) fn reconnect_resumes_logs(long_window: bool) {
    let mut fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
        "300",
    );
    fixture.job(
        "echo first; until test -f /release; do sleep 0.1; done; echo second",
        "300s",
    );
    let mut run = fixture
        .cmd(&["run", "gate"])
        .env("WRQ_RECONNECT_SECS", "300")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 6];
    run.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
    assert_eq!(&first, b"first\n");
    fs::write(fixture.root().join("state/disconnect"), "").unwrap();
    Fixture::signal(&fixture.server, "-KILL");
    assert!(!fixture.server.wait().unwrap().success());
    let mut stderr = BufReader::new(run.stderr.take().unwrap());
    loop {
        let mut line = String::new();
        assert_ne!(stderr.read_line(&mut line).unwrap(), 0);
        if line.contains("reconnecting") {
            break;
        }
    }
    let drain = std::thread::spawn(move || {
        let mut remaining = String::new();
        stderr.read_to_string(&mut remaining).unwrap();
        remaining
    });
    if long_window {
        // The old 8–10 second windows must not limit reconnection.
        wrq_runner::clock::sleep_blocking(Duration::from_secs(11));
    } else {
        let start = Instant::now();
        loop {
            let attempts = fs::read_to_string(fixture.root().join("state/reconnect-attempts"))
                .unwrap_or_default();
            if attempts.lines().count() >= 2 {
                break;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "no retry observed"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
        }
    }
    fs::remove_file(fixture.root().join("state/disconnect")).unwrap();
    fixture.start_server();
    let host = format!(
        "label=wrq.host=client-{}",
        fixture.root().file_name().unwrap().to_string_lossy()
    );
    let id = fixture.docker_ok(&["ps", "--quiet", "--filter", &host]);
    fixture.docker_ok(&["exec", id.trim(), "touch", "/release"]);
    let output = run.wait_with_output().unwrap();
    let stderr = drain.join().unwrap();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert_eq!(output.stdout, b"second\n");
}

// Slow connection failures (not call deadlines) still let a foreground client reconnect.
#[test]
fn slow_connection_failures_keep_the_foreground_job_alive() {
    // This test concerns slow calls, not the host's free-disk admission floor.
    let fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
        "4",
    );
    fixture.job(
        "echo first; until test -f /release; do sleep 0.1; done; echo second",
        "300s",
    );
    let mut run = fixture
        .cmd(&["run", "gate"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 6];
    run.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
    assert_eq!(&first, b"first\n");
    fixture.enable_slow_client();
    fixture.wait_for_slow_calls(3);
    fixture.disable_slow_client();
    let fake = fixture.docker.as_ref().unwrap();
    let host = format!(
        "label=wrq.host=client-{}",
        fixture.root().file_name().unwrap().to_string_lossy()
    );
    let ids = fake.docker(&["ps", "--quiet", "--filter", &host]).text();
    assert_ne!(ids.trim(), "");
    assert_eq!(
        fake.docker(&["exec", ids.trim(), "touch", "/release"]).code,
        0
    );
    let output = run.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"second\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("reconnecting"));
}

#[test]
fn missed_foreground_wait_reply_leaves_the_job_running() {
    let fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
        "30",
    );
    fixture.job("echo first; while :; do sleep 1; done", "300s");
    let bin = fixture.root().join("wait-shim");
    fs::create_dir(&bin).unwrap();
    let shim = bin.join("docker");
    fs::write(&shim, format!("#!/bin/sh\nif [ \"$8\" = wait ] && rm miss-wait 2>/dev/null; then exec sleep 3; fi\nif [ \"$8\" = cancel ]; then touch sent-cancel; fi\nexec '{}/docker' \"$@\"\n", fixture.root().join("bin").display())).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let mut run = fixture
        .cmd(&["run", "gate"])
        .env("PATH", format!("{}:{}", bin.display(), fixture.bin_path))
        .env("WRQ_CALL_SECS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 6];
    run.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
    assert_eq!(&first, b"first\n");
    fs::write(fixture.root().join("miss-wait"), "").unwrap();
    let output = run.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(69), "{stderr}");
    assert!(
        stderr.contains("Docker exec did not answer within 1 s"),
        "{stderr}"
    );
    assert!(
        !fixture.root().join("sent-cancel").exists(),
        "the next exec could cancel the Job"
    );
    let listed = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&listed.stdout).unwrap();
    let id = jobs[0]["id"].as_str().unwrap();
    assert_eq!(fixture.phase(id), "Running");
    assert!(fixture
        .cmd(&["cancel", id])
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn failed_calls_outlast_the_reconnect_window_and_cancel_the_job() {
    let fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
        "1",
    );
    fixture.job("echo first; while :; do sleep 1; done", "300s");
    // Exercise expiry using the fixture's short service grace, as with a legacy submission.
    let mut run = fixture
        .cmd(&["run", "gate"])
        .env("WRQ_TEST_SHORT_LEASE", "1")
        .env("WRQ_RECONNECT_SECS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    run.stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut [0; 6])
        .unwrap();
    fs::write(fixture.root().join("state/disconnect"), "").unwrap();
    let output = run.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(69));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("disconnected"), "{stderr}");
    let count = stderr
        .split(" failed calls")
        .next()
        .unwrap()
        .split_whitespace()
        .last()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!(count >= 2, "{stderr}");
    fs::remove_file(fixture.root().join("state/disconnect")).unwrap();
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = jobs[0]["id"].as_str().unwrap();
    let output = fixture.cmd(&["wait", id]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(130),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// r[verify jobs.lease-expiry]
#[test]
fn docker_abandoned_foreground_lease_expires() {
    let fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
        "2",
    );
    let mut first = [0; 6];
    fixture.job("echo first; while :; do sleep 1; done", "300s");
    let mut run = fixture
        .cmd(&["run", "gate"])
        .env("WRQ_TEST_SHORT_LEASE", "1")
        .env("WRQ_RECONNECT_SECS", "0")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    run.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
    Fixture::signal(&run, "-KILL");
    run.wait().unwrap();
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = jobs
        .as_array()
        .unwrap()
        .iter()
        .find(|job| job["outcome"].is_null())
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let output = fixture.cmd(&["wait", id]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(130),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn docker_interrupt_while_disconnected_keeps_interrupt_code_and_expires_lease() {
    // Use the short service grace so we can observe expiry after a failed cancel.
    let fixture = Fixture::with_host_and_reconnect(
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[disk]\nmin_free='1MiB'\nmin_free_percent=0",
        "2",
    );
    fixture.job("echo first; while :; do sleep 1; done", "300s");
    let mut run = fixture
        .cmd(&["run", "gate"])
        .env("WRQ_TEST_SHORT_LEASE", "1")
        .env("WRQ_RECONNECT_SECS", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    run.stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut [0; 6])
        .unwrap();
    fs::write(fixture.root().join("state/disconnect"), "").unwrap();
    let mut stderr = BufReader::new(run.stderr.take().unwrap());
    loop {
        let mut line = String::new();
        assert_ne!(stderr.read_line(&mut line).unwrap(), 0);
        if line.contains("reconnecting") {
            break;
        }
    }
    Fixture::signal(&run, "-INT");
    assert_eq!(run.wait().unwrap().code(), Some(130));
    fs::remove_file(fixture.root().join("state/disconnect")).unwrap();
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let id = jobs[0]["id"].as_str().unwrap();
    assert_eq!(
        fixture.cmd(&["wait", id]).output().unwrap().status.code(),
        Some(130)
    );
}

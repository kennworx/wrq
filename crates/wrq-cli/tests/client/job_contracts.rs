use crate::*;

#[test]
fn commands_are_available_and_usage_faults_are_64() {
    for verb in [
        "run", "submit", "wait", "status", "ls", "cancel", "priority", "queue", "vm", "serve",
        "reload",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args([verb, "--help"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{verb}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .arg("unknown")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64));
}

// r[verify jobs.container-id]
#[test]
fn docker_priority_updates_queued_job_and_survives_restart() {
    let mut fixture = Fixture::new();
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let path = fixture.root().join(".wrq.toml");
    fs::write(
        &path,
        fs::read_to_string(&path)
            .unwrap()
            .replace("cpus=1", "cpus=2"),
    )
    .unwrap();
    let first = fixture.submit();
    let started = Instant::now();
    loop {
        let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
        let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
        if jobs.iter().find(|job| job["id"] == first).unwrap()["attempt"]["last_output_at"]
            .is_string()
        {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(120));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    }
    let second = fixture.submit();
    assert_ne!(first, second);
    let output = fixture.cmd(&["priority", &second, "75"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{second} priority 75\n")
    );
    fixture.restart();
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        jobs.iter().find(|job| job["id"] == second).unwrap()["priority"],
        75
    );
    for id in [first, second] {
        assert!(fixture
            .cmd(&["cancel", &id])
            .output()
            .unwrap()
            .status
            .success());
        let output = fixture.cmd(&["wait", &id]).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(130),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

// r[verify client.exit-status]
#[test]
fn docker_acceptance_2_failure_replay_and_scope() {
    let fixture = Fixture::with_host(TWO_CPUS);
    fixture.per_run_volume();
    fixture.job("echo hello; echo problem >&2; exit 23", "30s");
    let id = fixture.submit();
    for _ in 0..2 {
        let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(23),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"hello\n");
        assert!(String::from_utf8_lossy(&output.stderr).contains("problem\n"));
        assert!(String::from_utf8_lossy(&output.stderr).contains("failed (exit 23)"));
        fixture.assert_resources(false);
    }
    let output = fixture.cmd(&["status", "--json"]).output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(fixture.cmd(&["ls"]).output().unwrap().status.success());
    let attempts = fixture.root().join("state/attempts");
    let db = wrq_runner::SqliteAttemptDb::open(&attempts).unwrap();
    wrq_runner::AttemptStore::delete_attempt(&db, &id).unwrap();
    wrq_runner::AttemptLogStore::delete_logs(&db, &id).unwrap();
    assert_eq!(
        fixture.cmd(&["wait", &id]).output().unwrap().status.code(),
        Some(70)
    );
    let output = fixture.cmd(&["wait", "unknown-job"]).output().unwrap();
    assert_eq!(output.status.code(), Some(64));
}

// r[verify client.exit-status]
#[test]
fn docker_acceptance_2_exit_codes_and_output() {
    let fixture = Fixture::with_host(TWO_CPUS);
    fixture.per_run_volume();
    fixture.job("echo ok", "30s");
    let output = fixture
        .cmd(&["run", "gate", "--", "extra"])
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"ok\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("passed"));
    fixture.assert_resources(false);
    fixture.job("exit 137", "30s");
    let output = fixture.cmd(&["run", "gate"]).output().unwrap();
    assert_eq!(output.status.code(), Some(137));
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed (exit 137)"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("resubmit with a higher limit"));
    fixture.assert_resources(false);
    fixture.job("printf no-newline; printf err >&2", "30s");
    let output = fixture.cmd(&["run", "gate"]).output().unwrap();
    assert_eq!(output.stdout, b"no-newline");
    assert!(String::from_utf8_lossy(&output.stderr).contains("err\nwrq: job"));
    fixture.assert_resources(false);
}

// r[verify client.exit-status]
#[test]
fn docker_acceptance_2_memory_and_timeout() {
    let fixture = Fixture::with_host(TWO_CPUS);
    fixture.per_run_volume();
    // The test kills the job for memory, as the kernel would; the kernel's own kill is in e2e.
    fixture.job("while :; do sleep 1; done", "30s");
    let run = fixture
        .cmd(&["run", "gate"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    fixture.kill_for_memory();
    let output = run.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(137),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("resubmit with a higher limit"));
    fixture.assert_resources(false);
    // This case exercises the timeout; the sleeping job cannot finish before its short limit.
    fixture.job("sleep 20", "1s");
    let id = fixture.submit();
    let output = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(124),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("timeout"));
    fixture.assert_resources(false);
}

#[test]
fn docker_acceptance_2_cancel_error_and_version_skew() {
    let fixture = Fixture::with_host(TWO_CPUS);
    fixture.per_run_volume();
    fixture.job("while :; do sleep 1; done", "300s");
    let id = fixture.submit();
    assert!(fixture.cmd(&["cancel"]).output().unwrap().status.success());
    let output = fixture.cmd(&["wait", &id]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(130),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("cancelled"));
    fixture.assert_resources(false);
    fixture.job("echo unused", "30s");
    fs::write(
        fixture.root().join("compose.yml"),
        "services:\n  job:\n    image: invalid.invalid/wrq/no-such-image:missing\n",
    )
    .unwrap();
    let output = fixture.cmd(&["run", "gate"]).output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(70),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("error:"));
    fixture.assert_resources(false);
    // vm rejects version skew and malformed requests without killing the service.
    let mut request = Request::new("ls");
    request.version = 99;
    let mut child = fixture
        .cmd(&["vm", "ls"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    write!(
        child.stdin.take().unwrap(),
        "{}",
        serde_json::to_string(&request).unwrap()
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("update the coordinator"));
}

#[test]
fn source_and_declaration_faults_are_usage_errors() {
    let fixture = Fixture::new();
    for (text, name, expected) in [
        (
            "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']",
            "model",
            "use submit and wait",
        ),
        ("[jobs.model]\nkind='quint'\nmodel='model.qnt'\nmodule='Model'\ninit='init'\nstep='step'\ninvariants=['Safe']", "model", "use submit and wait"),
        (
            "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']",
            "unknown",
            "no job",
        ),
        ("[jobs.bad]\nkind='container'", "bad", "missing"),
    ] {
        fs::write(fixture.root().join(".wrq.toml"), text).unwrap();
        let output = fixture.cmd(&["run", name]).output().unwrap();
        assert_eq!(output.status.code(), Some(64));
        assert!(String::from_utf8_lossy(&output.stderr).contains(expected));
    }
    fs::remove_file(fixture.root().join(".wrq.toml")).unwrap();
    let output = fixture.cmd(&["run", "gate"]).output().unwrap();
    assert_eq!(output.status.code(), Some(64));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no .wrq.toml"));
    fixture.job("echo explicit", "30s");
    fs::rename(
        fixture.root().join(".wrq.toml"),
        fixture.root().join("explicit.toml"),
    )
    .unwrap();
    let output = fixture
        .cmd(&["run", "-f", "explicit.toml", "gate"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"explicit\n");
    fs::write(fixture.root().join("compose.yml"), "services: {}\n").unwrap();
    let output = fixture
        .cmd(&["run", "-f", "explicit.toml", "gate"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(64));
    assert!(String::from_utf8_lossy(&output.stderr).contains("no service `job`"));
    // A declared sidecar the job does not start is a fault in the declaration.
    let mut declaration = fs::read_to_string(fixture.root().join("explicit.toml")).unwrap();
    declaration.push_str("\n[jobs.gate.sidecars.db]\n");
    fs::write(fixture.root().join("explicit.toml"), declaration).unwrap();
    fs::write(fixture.root().join("compose.yml"), "services: {job: {}}\n").unwrap();
    let output = fixture
        .cmd(&["run", "-f", "explicit.toml", "gate"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(70));
    assert!(String::from_utf8_lossy(&output.stderr).contains("sidecars.db"));
    // No wait: the fault, not the retry for the coordinator, is what this call checks.
    let output = fixture
        .cmd(&["ls", "--all"])
        .env("WRQ_CONTEXT", "unused")
        .env("WRQ_ROOT", fixture.root().join("absent"))
        .env("WRQ_RECONNECT_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(69));
}

// r[verify client.wait-interrupt]
#[test]
fn docker_acceptance_2_interrupt_cancels_run_and_cleans_by_label() {
    let fixture = Fixture::new();
    fixture.per_run_volume();
    fixture.job("echo first; while :; do sleep 1; done", "300s");
    let mut run = fixture
        .cmd(&["run", "gate"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut first = [0; 6];
    run.stdout.as_mut().unwrap().read_exact(&mut first).unwrap();
    assert_eq!(&first, b"first\n");
    fixture.assert_resources(true);
    Fixture::signal(&run, "-INT");
    assert_eq!(run.wait_with_output().unwrap().status.code(), Some(130));
    // Interrupt delivers cancellation; wait observes its asynchronous stop and cleanup.
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    assert!(output.status.success());
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let interrupted = jobs[0]["id"].as_str().unwrap();
    let output = fixture.cmd(&["wait", interrupted]).output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    assert!(String::from_utf8_lossy(&output.stderr).contains("cancelled"));
    fixture.assert_resources(false);
    let id = fixture.submit();
    let mut wait = fixture
        .cmd(&["wait", &id])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait.stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut first)
        .unwrap();
    Fixture::signal(&wait, "-TERM");
    assert_eq!(wait.wait_with_output().unwrap().status.code(), Some(130));
    let output = fixture.cmd(&["ls", "--all", "--json"]).output().unwrap();
    let jobs: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(jobs
        .as_array()
        .unwrap()
        .iter()
        .any(|job| job["id"] == id && job["outcome"].is_null()));
    assert!(fixture
        .cmd(&["cancel", &id])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(
        fixture.cmd(&["wait", &id]).output().unwrap().status.code(),
        Some(130)
    );
    fixture.assert_resources(false);
}

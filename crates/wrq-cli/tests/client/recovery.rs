use crate::*;

#[test]
fn recovery_publishes_exit_before_retention_finishes() {
    let mut fixture = Fixture::new();
    fixture.job(
        "echo ready; until test -e /tmp/go; do sleep 0.1; done; echo finished; exit 3",
        "300s",
    );
    let id = fixture.submit();
    fixture.wait_running(&id);
    let container = fixture.job_containers().pop().unwrap();
    fixture.terminate();
    let fake = fixture.docker.as_ref().unwrap();
    fake.docker(&["exec", &container, "touch", "/tmp/go"]);
    assert_eq!(fake.docker(&["wait", &container]).text().trim(), "3");

    // Hold the orphan network sweep after the attempt check, even if the client is delayed.
    // The hold file is removed on unwinding; the PID check also releases it if nextest kills us.
    let state = fixture.root().join("state");
    let hold = tempfile::Builder::new()
        .prefix("retention-hold-")
        .tempfile_in(&state)
        .unwrap();
    let hold_path = hold.path().to_path_buf();
    let entered_path = state.join("retention-entered");
    let server_log = fixture.root().join("server.log");
    fixture
        .docker
        .as_ref()
        .unwrap()
        .on_call(move |_engine, op| {
            if op == "list_networks"
                && fs::read_to_string(&server_log)
                    .unwrap_or_default()
                    .contains("teardown_end")
            {
                let _ = fs::write(&entered_path, "");
                while hold_path.exists() {
                    wrq_runner::clock::sleep_blocking(Duration::from_millis(25));
                }
            }
            None
        });
    fixture.spawn_server();
    let start = Instant::now();
    let mut seen = None;
    while start.elapsed() < Duration::from_secs(3) {
        if state.join("retention-entered").exists() {
            let output = fixture
                .cmd(&["ls", "--json"])
                .env("WRQ_CALL_SECS", "1")
                .env("WRQ_RECONNECT_SECS", "0")
                .output()
                .unwrap();
            // Settlement can publish before the coordinator copies the checked count. Wait for
            // both in the same reply while the sweep is still held.
            if output.status.success()
                && String::from_utf8_lossy(&output.stderr).contains("1 of 1 checked")
            {
                let jobs: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
                let job = jobs.iter().find(|job| job["id"] == id).unwrap();
                if job["phase"] == "Ended" {
                    seen = job["ended_at"]
                        .as_str()
                        .and_then(wrq_core::UnixMillis::from_utc_text)
                        .map(wrq_core::UnixMillis::as_millis);
                    break;
                }
            }
        }
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    }
    hold.close().unwrap();
    let ended = seen.unwrap_or_else(|| {
        panic!(
            "exit not published while retention was blocked: {}",
            fs::read_to_string(fixture.root().join("server.log")).unwrap()
        )
    });
    fixture.wait_ready();
    let output = fixture.cmd(&["wait", &id, "--replay"]).output().unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&output.stdout).contains("finished"));
    let listed = fixture.cmd(&["ls", "--json"]).output().unwrap();
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&listed.stdout).unwrap();
    let job = jobs.iter().find(|job| job["id"] == id).unwrap();
    assert_eq!(
        job["ended_at"]
            .as_str()
            .and_then(wrq_core::UnixMillis::from_utc_text)
            .map(wrq_core::UnixMillis::as_millis),
        Some(ended)
    );
    fixture.assert_resources(false);
}

/// While the start reconciles the running jobs with Docker (slowed here: every Docker call of the
/// service takes half a second), `wrq status` answers at once with the ledger's jobs and says
/// "recovering" on stderr, exit 0; once reconciled it says nothing of the kind.
// r[verify jobs.recovery-status]
#[test]
fn status_says_recovering_while_the_runner_reconciles() {
    let mut fixture = Fixture::new();
    // The fake's stop ends the job at once, as the `trap 'exit 0' TERM` a real Docker needs here
    // (a shell that is process 1 ignores SIGTERM).
    fixture.job("echo ready; while :; do sleep 1; done", "300s");
    let id = fixture.submit();
    fixture.wait_running(&id);
    fixture.terminate();
    let slow = fixture.root().join("state/slow-docker");
    fs::write(&slow, "").unwrap();
    let slow_hook = slow.clone();
    fixture
        .docker
        .as_ref()
        .unwrap()
        .on_call(move |_engine, _op| {
            if slow_hook.exists() {
                wrq_runner::clock::sleep_blocking(Duration::from_millis(500));
            }
            None
        });
    let started = Instant::now();
    fixture.spawn_server();
    let recovering = loop {
        let output = fixture.cmd(&["status", "--all"]).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if output.status.success() && stderr.contains("recovering") {
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(&id),
                "the ledger's jobs are listed while recovering"
            );
            break stderr;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "no recovering answer: {stderr}"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    };
    assert!(recovering.contains("1 running job"), "{recovering}");
    assert!(recovering.contains("0 of 1 checked"), "{recovering}");
    fs::remove_file(&slow).unwrap();
    fixture.wait_ready();
    loop {
        let output = fixture.cmd(&["status", "--all"]).output().unwrap();
        assert!(output.status.success());
        if !String::from_utf8_lossy(&output.stderr).contains("recovering") {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(120));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(200));
    }
    assert_eq!(fixture.phase(&id), "Running");
    assert!(fixture
        .cmd(&["cancel", &id])
        .output()
        .unwrap()
        .status
        .success());
}

/// A client that calls while the service starts retries for the wait it states
/// (`WRQ_RECONNECT_SECS`) and gets its answer; exit 69 comes only after that wait, and the message
/// names it.
#[test]
fn a_client_retries_during_the_start_before_exit_69() {
    let mut fixture = Fixture::new();
    fixture.terminate();
    let client = fixture
        .cmd(&["status", "--all"])
        .env("WRQ_RECONNECT_SECS", "60")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wrq_runner::clock::sleep_blocking(Duration::from_secs(1));
    fixture.spawn_server();
    let output = client.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fixture.terminate();
    let started = Instant::now();
    let output = fixture
        .cmd(&["status", "--all"])
        .env("WRQ_RECONNECT_SECS", "1")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(69));
    assert!(started.elapsed() >= Duration::from_secs(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("after waiting 1 s"), "{stderr}");
    // The fixture stops a running service when it is dropped.
    fixture.start_server();
}

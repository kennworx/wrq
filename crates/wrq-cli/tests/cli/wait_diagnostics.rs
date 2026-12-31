#[test]
fn cleanup_client_signal_ends_observation_without_replay() {
    use std::{
        io::{BufRead as _, BufReader, Read as _},
        os::unix::fs::PermissionsExt as _,
        process::Stdio,
    };
    let fake = DockerStub::empty();
    let shim = fake.bin().join("docker");
    std::fs::remove_file(&shim).unwrap();
    std::fs::write(
        &shim,
        "#!/bin/sh\nread -r request\nprintf 'wrq: batch dispatched\\n'\nexec sleep 5\n",
    )
    .unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["images", "clean-job-images", "--yes", "--engine-quiescent"])
        .env("PATH", fake.path())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    stderr.read_line(&mut line).unwrap();
    assert_eq!(line, "wrq: batch dispatched\n");
    assert!(Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap()
        .success());
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(69));
    assert!(
        rest.contains("outcome unknown")
            && rest.contains("observation interrupted")
            && rest.contains("not retrying"),
        "{rest}"
    );
}

fn service_failure(args: &[&str]) -> (String, std::path::PathBuf) {
    let fake = DockerStub::empty();
    let root = fake.bin().join("state");
    std::fs::create_dir(&root).unwrap();
    // Reject even fully configured runner links before Docker or a manager connection.
    let blocked = root.join("attempts");
    std::fs::write(&blocked, "not a directory").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
    command.args(args);
    if args[0] != "manager" {
        let config = fake.bin().join("host.toml");
        std::fs::write(
            &config,
            "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
        )
        .unwrap();
        command.args(["--host", "test", "--config"]).arg(config);
    }
    let output = command
        .env("PATH", fake.path())
        .env("WRQ_ROOT", &root)
        .env("WRQ_LAUNCHER_CHILD", "1")
        .env_remove("WRQ_LISTEN_RUNNERS")
        .env_remove("WRQ_MANAGER_ADDR")
        .env_remove("WRQ_MANAGER_IROH")
        .env_remove("WRQ_MANAGER_CERT_SHA256")
        .env_remove("WRQ_RUNNER_QUIC_TOKEN_FILE")
        .env_remove("WRQ_RUNNER_QUIC_TOKEN_OPENBAO")
        .env_remove("WRQ_RUNNER_QUIC_TOKEN")
        .env_remove("WRQ_IROH_KEY_FILE")
        .env_remove("WRQ_ENROLLMENT_CREDENTIAL_FILE")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!root.join("state.sqlite").exists(), "{stderr}");
    assert!(!root.join("runner-events.sqlite").exists(), "{stderr}");
    (stderr, blocked)
}

#[test]
fn service_requires_pool_or_listener_and_runner_auth() {
    let (stderr, _) = service_failure(&["manager"]);
    assert!(
        stderr.contains("requires --pool and/or --listen-runners"),
        "{stderr}"
    );
    let (stderr, _) = service_failure(&["runner", "--manager", "127.0.0.1:1"]);
    assert!(
        stderr.contains("--manager requires --auth-token-file"),
        "{stderr}"
    );
}

#[test]
fn serve_failure_reports_step_and_path() {
    let (stderr, blocked) = service_failure(&["serve"]);
    assert!(stderr.contains("runner service"), "{stderr}");
    assert!(stderr.contains("check runner directory"), "{stderr}");
    assert!(stderr.contains(&blocked.display().to_string()), "{stderr}");
}

#[test]
fn managed_runner_links_check_storage_before_starting() {
    let manager = wrq_manager::IrohSecretKey::generate().public().to_string();
    for args in [
        &["runner", "--manager", "127.0.0.1:1", "--auth-token", "tok"][..],
        &[
            "runner",
            "--manager-iroh",
            manager.as_str(),
            "--iroh-relay",
            "disabled",
            "--auth-token",
            "tok",
        ],
    ] {
        let (stderr, blocked) = service_failure(args);
        assert!(stderr.contains("check runner directory"), "{stderr}");
        assert!(stderr.contains(&blocked.display().to_string()), "{stderr}");
    }
}

#[test]
fn failed_run_and_wait_emit_one_timing_summary_only_when_enabled() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    for verb in ["run", "wait"] {
        for enabled in [false, true] {
            let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
            command
                .current_dir(dir.path())
                .args([verb, "missing"])
                .env("XDG_CONFIG_HOME", dir.path())
                .env("WRQ_RECONNECT_SECS", "0")
                .env("WRQ_CALL_SECS", "invalid");
            if enabled {
                command.env("WRQ_TIMING", "1");
            } else {
                command.env_remove("WRQ_TIMING");
            }
            let output = command.output().unwrap();
            assert!(!output.status.success());
            assert_eq!(output.stdout, [] as [u8; 0]);
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(
                stderr
                    .lines()
                    .filter(|line| line.contains("calls=")
                        && line.contains("longest_ms=")
                        && line.contains("job_ms="))
                    .count(),
                usize::from(enabled),
                "{stderr}"
            );
            if enabled {
                assert!(
                    stderr
                        .lines()
                        .last()
                        .unwrap()
                        .ends_with("job_ms=unavailable"),
                    "{stderr}"
                );
            }
        }
    }
}

#[test]
fn completed_http_wait_reports_record_job_time() {
    let output = ended_http_wait(false);
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(output.stdout, [] as [u8; 0]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    let summary = stderr.lines().last().unwrap();
    assert!(summary.contains("calls=1 longest_ms="), "{stderr}");
    assert!(summary.ends_with("job_ms=4000"), "{stderr}");
}

#[test]
fn completed_http_wait_explains_oom_with_compact_job_details() {
    let output = ended_http_wait(true);
    assert_eq!(output.status.code(), Some(137));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("wrq: job abc oom: killed at its memory limit"),
        "{stderr}"
    );
    assert!(stderr.contains("logs expired"), "{stderr}");
    assert!(stderr.contains("calls=1 longest_ms="), "{stderr}");
}

fn ended_http_wait(oom: bool) -> std::process::Output {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let job: wrq_manager::Job = serde_json::from_value(serde_json::json!({
        "id":"abc", "name":"job", "source":{"project":"test","worktree":"/a","agent":null},
        "job_file":"", "args":[], "tree":"", "phase":"Ended", "outcome":if oom { "Oom" } else { "Passed" },
        "submitted_at":"1970-01-01T00:00:01.000Z", "ended_at":"1970-01-01T00:00:05.000Z", "cpu_ids":[], "attempt":null, "fault":null, "lease_until":"1970-01-01T00:00:00.000Z"
    })).unwrap();
    let serving = std::thread::spawn(move || {
        let body = serde_json::json!({"next":{"seq":u64::from(oom),"offset":0},
            "text":if oom { "wrq: job abc logs expired by host retention\n" } else { "" },
            "stream":oom.then_some("marker"), "service":null,
            "gap":false, "ended":true, "exit_code":if oom { 137 } else { 0 }, "phase":"ended", "more":false,
            "wait_job":{"main_service":null,"job":job}});
        let request = server
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert!(request.url().starts_with("/api/v1/client/replay?"));
        assert!(request
            .headers()
            .iter()
            .any(|header| header.field.equiv("wrq-verdict-only") && header.value.as_str() == "1"));
        request
            .respond(wrq_runner::test_http::Response::from_string(
                body.to_string(),
            ))
            .unwrap();
    });
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .current_dir(home.path())
        .args(["wait", "abc"])
        .env("XDG_CONFIG_HOME", home.path())
        .env("WRQ_TIMING", "1")
        .output()
        .unwrap();
    serving.join().unwrap();
    output
}

#[test]
fn failed_http_wait_counts_its_call_and_finishes_on_stderr() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let serving = std::thread::spawn(move || {
        server
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap()
            .respond(
                wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&wrq_manager::Response {
                        version: wrq_core::PROTOCOL_VERSION,
                        code: 64,
                        error: Some("unknown job id".into()),
                        ..Default::default()
                    })
                    .unwrap(),
                )
                .with_status_code(404),
            )
            .unwrap();
    });
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .current_dir(home.path())
        .args(["wait", "missing"])
        .env("XDG_CONFIG_HOME", home.path())
        .env("WRQ_TIMING", "1")
        .output()
        .unwrap();
    serving.join().unwrap();
    assert!(!output.status.success());
    assert_eq!(output.stdout, [] as [u8; 0]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("server_timing="), "{stderr}");
    assert!(
        stderr
            .lines()
            .last()
            .unwrap()
            .contains("calls=1 longest_ms="),
        "{stderr}"
    );
    assert_eq!(
        stderr
            .lines()
            .filter(|line| line.contains("job_ms="))
            .count(),
        1,
        "{stderr}"
    );
}

use crate::*;

#[test]
fn exec_deadline_kills_a_local_docker_that_ignores_term() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let shim = fake.bin().join("docker");
    std::fs::remove_file(&shim).unwrap();
    std::fs::write(&shim, "#!/bin/sh\ntrap '' TERM\nsleep 3\ntouch survived\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = configured(home.path(), &fake, &["version", "--runner"])
        .current_dir(home.path())
        .env("WRQ_CALL_SECS", "1")
        .output()
        .unwrap();
    assert!(
        !home.path().join("survived").exists(),
        "Docker ignored TERM and was not killed"
    );
    assert_eq!(out.status.code(), Some(69));
    let stderr = text(&out.stderr);
    assert_eq!(stderr, "wrq: Docker exec did not answer within 1 s\n");
}

#[test]
fn exec_deadline_keeps_a_partial_docker_diagnostic() {
    let out = run_docker_script("#!/bin/sh\nprintf 'partial stderr' >&2\nexec sleep 3\n");
    assert_eq!(out.status.code(), Some(69));
    assert_eq!(
        text(&out.stderr),
        "wrq: Docker exec did not answer within 1 s: partial stderr\n"
    );
}

#[test]
fn exec_deadline_kills_the_child_holding_the_pipes_after_docker_exits() {
    let out =
        run_docker_script("#!/bin/sh\n(trap '' TERM; sleep 4; echo survived >&2) &\nexit 0\n");
    assert_eq!(out.status.code(), Some(69));
    assert_eq!(
        text(&out.stderr),
        "wrq: Docker exec did not answer within 1 s\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn exec_deadline_does_not_wait_for_stderr_in_another_session() {
    let out = run_docker_script(
        "#!/bin/sh\nprintf 'early diagnostic' >&2\nsetsid sh -c 'sleep 4; printf late >&2' </dev/null >/dev/null &\nexit 0\n",
    );
    assert_eq!(out.status.code(), Some(69));
    assert_eq!(
        text(&out.stderr),
        "wrq: Docker exec did not answer within 1 s: early diagnostic\n"
    );
}

fn run_docker_script(script: &str) -> std::process::Output {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let shim = fake.bin().join("docker");
    std::fs::remove_file(&shim).unwrap();
    std::fs::write(&shim, script).unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    configured(home.path(), &fake, &["version", "--runner"])
        .current_dir(home.path())
        .env("WRQ_CALL_SECS", "1")
        .output()
        .unwrap()
}

#[test]
fn docker_exit_124_without_a_timer_is_a_connection_failure() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let shim = fake.bin().join("docker");
    std::fs::remove_file(&shim).unwrap();
    std::fs::write(&shim, "#!/bin/sh\nexit 124\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = configured(home.path(), &fake, &["version", "--runner"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(69));
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("docker exec ended with status 124"),
        "{stderr}"
    );
    assert!(stderr.contains("reconnecting"), "{stderr}");
    assert!(!stderr.contains("did not answer within"), "{stderr}");
}

// r[verify client.exec-deadline]
#[test]
fn exec_deadline_retries_a_read_once_over_http() {
    let out = exec_deadline_with_http_reply(200);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("runner test-version"));
    assert_eq!(text(&out.stderr).lines().count(), 1);
}

// r[verify client.exec-deadline]
#[test]
fn exec_deadline_does_not_reconnect_if_http_fallback_fails() {
    let out = exec_deadline_with_http_reply(502);
    assert_eq!(out.status.code(), Some(69));
    let stderr = text(&out.stderr);
    assert!(stderr.contains("HTTP fallback failed"), "{stderr}");
    assert!(!stderr.contains("reconnecting"), "{stderr}");
}

#[test]
fn exec_deadline_preserves_an_http_refusal() {
    let out = exec_deadline_with_http_reply(403);
    assert_eq!(out.status.code(), Some(64), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("test refusal"));
}

fn exec_deadline_with_http_reply(status: u16) -> std::process::Output {
    use std::{os::unix::fs::PermissionsExt, time::Duration};
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    // Reserve the port but refuse the first connection, until the exec shim is invoked.
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    socket
        .bind(&std::net::SocketAddr::from(([127, 0, 0, 1], 0)).into())
        .unwrap();
    let address = socket.local_addr().unwrap().as_socket().unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = 'http://{address}'\n"),
    )
    .unwrap();
    let shim = fake.bin().join("docker");
    std::fs::remove_file(&shim).unwrap();
    std::fs::write(&shim, "#!/bin/sh\ntouch exec-started\nexec sleep 4\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut command = configured(home.path(), &fake, &["version", "--runner"]);
    let child = command
        .current_dir(home.path())
        .env("WRQ_RECONNECT_SECS", "1")
        .env("WRQ_CALL_SECS", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while !home.path().join("exec-started").exists() {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "exec was not tried"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    socket.listen(4).unwrap();
    let server =
        wrq_runner::test_http::Server::from_listener(std::net::TcpListener::from(socket)).unwrap();
    let request = server
        .recv_timeout(Duration::from_secs(3))
        .unwrap()
        .expect("HTTP retry");
    assert_eq!(request.url(), "/api/v1/client/version");
    let response = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("test-version".into()),
        error: (status == 403).then(|| "test refusal".into()),
        code: if status == 403 { 64 } else { 0 },
        ..Default::default()
    };
    request
        .respond(
            wrq_runner::test_http::Response::from_string(serde_json::to_string(&response).unwrap())
                .with_status_code(status),
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stderr = text(&out.stderr);
    assert_eq!(
        stderr.matches("Docker exec did not answer within").count(),
        1,
        "{stderr}"
    );
    assert!(server.try_recv().unwrap().is_none());
    out
}

#[test]
fn runner_version_reports_http_status_without_exec() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
        request
            .respond(wrq_runner::test_http::Response::from_string("broken").with_status_code(500))
            .unwrap();
    });
    let out = configured(home.path(), &fake, &["version", "--runner"])
        .output()
        .unwrap();
    thread.join().unwrap();
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("500"));
    assert_eq!(fake.calls(), Vec::<String>::new());
}

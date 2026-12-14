//! The built binary, end to end: this is what covers `main`.

use std::process::Command;

struct DockerStub {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
}

impl DockerStub {
    fn empty() -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{0}/calls.log'\n\
             case \" $* \" in\n\
             *' context inspect '*) printf 'unix:///fake/docker.sock\\n'; exit 0;;\n\
             *' container inspect '*)\n\
               name=\"$(echo \"$*\" | awk '{{print $NF}}')\"\n\
               if grep -qx \"$name\" '{0}/containers.txt' 2>/dev/null; then exit 0; fi\n\
               echo \"Error: No such container: $name\" >&2; exit 1;;\n\
             *' exec '*)\n\
               echo \"Error: No such container: wrq-runner\" >&2; exit 1;;\n\
             *' ps '*)\n\
               cat '{0}/containers.txt' 2>/dev/null || true; exit 0;;\n\
             esac\n\
             exit 0\n",
            root.display()
        );
        let bin = root.join("docker");
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { _dir: dir, root }
    }

    fn bin(&self) -> &std::path::Path {
        &self.root
    }

    fn path(&self) -> std::ffi::OsString {
        let existing = std::env::var_os("PATH").unwrap_or_default();
        let mut combined = std::ffi::OsString::from(self.root.as_os_str());
        if !existing.is_empty() {
            combined.push(":");
            combined.push(existing);
        }
        combined
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }

    fn add_container(&self, name: &str) {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("containers.txt"))
            .unwrap();
        writeln!(f, "{name}").unwrap();
    }

    fn clear_containers(&self) {
        let _ = std::fs::remove_file(self.root.join("containers.txt"));
    }
}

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

#[test]
fn serve_failure_reports_step_and_path() {
    let fake = DockerStub::empty();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let config = dir.path().join("host.toml");
    std::fs::write(
        &config,
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let root = dir.path().join("state");
    std::fs::create_dir(&root).unwrap();
    let blocked = root.join("attempts");
    std::fs::write(&blocked, "not a directory").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["serve", "--config"])
        .arg(&config)
        .env("PATH", fake.path())
        .env("WRQ_ROOT", &root)
        .env("WRQ_LAUNCHER_CHILD", "1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("runner service"), "{stderr}");
    assert!(stderr.contains("create runner directory"), "{stderr}");
    assert!(stderr.contains(&blocked.display().to_string()), "{stderr}");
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
    let job: wrq_coordinator::Job = serde_json::from_value(serde_json::json!({
        "id":"abc", "name":"job", "source":{"project":"test","worktree":"/a","agent":null},
        "job_file":"", "args":[], "tree":"", "phase":"Ended", "outcome":if oom { "Oom" } else { "Passed" },
        "submitted_ms":1000, "ended_ms":5000, "cpu_ids":[], "attempt":null, "fault":null, "lease_until":0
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
                    serde_json::to_string(&wrq_coordinator::Response {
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

fn wrq(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(args)
        .output()
        .expect("the built wrq binary runs")
}

#[test]
fn version_prints_the_version_and_the_protocol_version() {
    let out = wrq(&["version"]);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let build =
        option_env!("WRQ_BUILD_ID").unwrap_or("unknown build (reinstall with just install)");
    assert_eq!(
        text,
        format!(
            "wrq {} (protocol {}, build {build})\n",
            wrq_core::short_version(&wrq_coordinator::built_version()),
            wrq_core::PROTOCOL_VERSION
        )
    );
}

#[test]
fn http_server_errors_and_dropped_connections_follow_retry_policy() {
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};
    for first in ["500", "503", "drop"] {
        let home = tempfile::tempdir_in("../../tmp").unwrap();
        let fake = DockerStub::empty();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::create_dir(home.path().join("wrq")).unwrap();
        std::fs::write(
            home.path().join("wrq/config.toml"),
            format!("url = \"http://{}\"\n", listener.local_addr().unwrap()),
        )
        .unwrap();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = [0; 4096];
            let _ = stream.read(&mut request).unwrap();
            if first != "drop" {
                write!(
                    stream,
                    "HTTP/1.1 {first} Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
            drop(stream);
            if first != "500" {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.read(&mut request).unwrap();
                let body = format!(
                    r#"{{"version":{},"jobs":[],"logs":[],"cursor":0,"progress":"","error":null,"code":0,"tla_policy":null,"runs":null,"series":null,"recovering":null,"queue_hold":null,"drain":null,"switching_to":null,"runner_version":"test-version","runner_usage":null,"runner_sha256":null}}"#,
                    wrq_core::PROTOCOL_VERSION
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let start = Instant::now();
        let out = configured(home.path(), &fake, &["version", "--runner"])
            .env("WRQ_POLL_MS", "10")
            .env("WRQ_RECONNECT_SECS", "2")
            .output()
            .unwrap();
        thread.join().unwrap();
        if first == "500" {
            assert!(!out.status.success());
            assert!(start.elapsed() < Duration::from_secs(1));
            let error = text(&out.stderr);
            assert!(
                error.contains("500") && error.contains("/api/v1/client/version"),
                "{error}"
            );
        } else {
            assert!(out.status.success(), "{}", text(&out.stderr));
        }
    }
}

#[test]
fn runner_version_uses_the_configured_http_route() {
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
            .expect("HTTP version request");
        assert_eq!(request.url(), "/api/v1/client/version");
        let body = format!(
            r#"{{"version":{},"jobs":[],"logs":[],"cursor":0,"progress":"","error":null,"code":0,"tla_policy":null,"runs":null,"series":null,"recovering":null,"queue_hold":null,"drain":null,"switching_to":null,"runner_version":"test-version","runner_usage":null,"runner_sha256":null}}"#,
            wrq_core::PROTOCOL_VERSION
        );
        request
            .respond(wrq_runner::test_http::Response::from_string(body))
            .unwrap();
    });
    let out = configured(home.path(), &fake, &["version", "--runner"])
        .output()
        .unwrap();
    thread.join().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        format!(
            "runner test-version (protocol {})\n",
            wrq_core::PROTOCOL_VERSION
        )
    );
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn runner_version_uses_exec_when_url_absent_or_unreachable() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let program = bin.join("docker");
    let response = wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("test-version".into()),
        ..Default::default()
    };
    let json = serde_json::to_string(&response).unwrap();
    std::fs::write(
        &program,
        format!("#!/bin/sh\nIFS= read -r ignored\nprintf '%s\\n' '{json}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = || {
        configured(home.path(), &fake, &["version", "--runner"])
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    let no_url = run();
    assert!(no_url.status.success(), "{}", text(&no_url.stderr));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{address}\"\n"),
    )
    .unwrap();
    let unreachable = run();
    assert!(
        unreachable.status.success(),
        "{}",
        text(&unreachable.stderr)
    );
    assert_eq!(unreachable.stdout, no_url.stdout);
    assert_eq!(
        text(&no_url.stdout),
        format!(
            "runner test-version (protocol {})\n",
            wrq_core::PROTOCOL_VERSION
        )
    );
}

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

#[test]
fn exec_deadline_retries_a_read_once_over_http() {
    let out = exec_deadline_with_http_reply(200);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("runner test-version"));
    assert_eq!(text(&out.stderr).lines().count(), 1);
}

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
    let response = wrq_coordinator::Response {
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

#[test]
fn job_controls_send_the_callers_worktree_and_report_refusals() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let trees: Vec<_> = ["one", "two"]
        .iter()
        .map(|name| {
            let path = home.path().join(name);
            std::fs::create_dir(&path).unwrap();
            assert!(Command::new("git")
                .args(["init", "-q"])
                .current_dir(&path)
                .status()
                .unwrap()
                .success());
            std::fs::canonicalize(path).unwrap()
        })
        .collect();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    for args in [
        vec!["cancel", "other"],
        vec!["priority", "other", "7"],
        vec!["tla", "pause", "other"],
        vec!["tla", "resume", "other"],
    ] {
        for own in [true, false] {
            let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
            std::fs::write(
                home.path().join("wrq/config.toml"),
                format!("url = \"http://{}\"\n", server.server_addr()),
            )
            .unwrap();
            let caller = trees[usize::from(!own)].clone();
            let expected = trees[0].clone();
            let thread = std::thread::spawn(move || {
                let mut req = server
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap()
                    .unwrap();
                let mut body = String::new();
                req.as_reader().read_to_string(&mut body).unwrap();
                let input: serde_json::Value = serde_json::from_str(&body).unwrap();
                let allowed = input["worktree"] == expected.to_str().unwrap();
                let mut response = wrq_coordinator::Response {
                    version: wrq_core::PROTOCOL_VERSION,
                    ..Default::default()
                };
                if !allowed {
                    response.code = 64;
                    response.error = Some(format!(
                        "job other belongs to worktree {}",
                        expected.display()
                    ));
                }
                let status = if allowed { 200 } else { 400 };
                req.respond(
                    wrq_runner::test_http::Response::from_string(
                        serde_json::to_string(&response).unwrap(),
                    )
                    .with_status_code(status),
                )
                .unwrap();
            });
            let out = configured(home.path(), &fake, &args)
                .current_dir(caller)
                .output()
                .unwrap();
            thread.join().unwrap();
            if own {
                assert!(out.status.success(), "{:?}: {}", args, text(&out.stderr));
            } else {
                assert_eq!(
                    out.status.code(),
                    Some(64),
                    "{:?}: {}",
                    args,
                    text(&out.stderr)
                );
                assert!(text(&out.stderr).contains(&format!(
                    "job other belongs to worktree {}",
                    trees[0].display()
                )));
            }
        }
    }
    let out = configured(home.path(), &fake, &["cancel", "--all"])
        .current_dir(&trees[0])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert!(text(&out.stderr).contains("cancel --all requires a Manager credential"));
}

#[test]
fn bulk_cancel_does_not_retry_a_lost_reply() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let credential = home.path().join("credential");
    std::fs::write(&credential, uuid::Uuid::new_v4().to_string()).unwrap();
    std::fs::set_permissions(&credential, std::fs::Permissions::from_mode(0o600)).unwrap();
    let shim = home.path().join("docker");
    std::fs::write(&shim, "#!/bin/sh\nIFS= read -r request\ncase \"$request\" in *'\"verb\":\"cancel-all\"'*) ;; *) exit 2;; esac\nif [ ! -e committed ]; then\n  touch committed new-job\n  exit 1\nfi\nrm new-job\nprintf '%s\\n' '{\"version\":5,\"jobs\":[],\"logs\":[],\"cursor\":0,\"progress\":\"\",\"code\":0}'\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = configured(
        home.path(),
        &fake,
        &["cancel", "--all", "--project", "test"],
    )
    .current_dir(home.path())
    .env(
        "PATH",
        format!(
            "{}:{}",
            home.path().display(),
            fake.path().to_string_lossy()
        ),
    )
    .env("WRQ_MANAGER_CREDENTIAL_FILE", &credential)
    .env("WRQ_RECONNECT_SECS", "1")
    .env("WRQ_POLL_MS", "10")
    .output()
    .unwrap();
    assert!(home.path().join("committed").exists());
    assert!(
        home.path().join("new-job").exists(),
        "a retry cancelled the new arrival"
    );
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("bulk cancellation outcome unknown"));
}

#[test]
fn read_commands_render_the_same_over_http_and_exec() {
    use std::os::unix::fs::PermissionsExt;
    use wrq_coordinator::{Reference, RunKey, RunList, RunSeries};
    let key = RunKey {
        project: "p".into(),
        job: "model".into(),
        configuration: "Spec.cfg".into(),
    };
    for (verb, args) in [
        ("ls", vec!["ls", "--all", "--json"]),
        ("ls", vec!["ls", "--all", "--all-pages", "--json"]),
        ("status", vec!["status", "--all", "--json"]),
        ("status", vec!["status"]),
        ("cancel", vec!["cancel", "job-1"]),
        ("priority", vec!["priority", "job-1", "42"]),
        ("pause", vec!["tla", "pause", "job-1"]),
        ("freeze", vec!["tla", "freeze", "job-1"]),
        ("unfreeze", vec!["tla", "unfreeze", "job-1"]),
        (
            "hold",
            vec!["tla", "hold", "job-1", "--reason", "maintenance"],
        ),
        ("release", vec!["tla", "release", "job-1"]),
        (
            "resume",
            vec![
                "tla",
                "resume",
                "job-1",
                "--size",
                "medium",
                "--timeout",
                "2h",
                "--memory",
                "2GiB",
            ],
        ),
        ("queue-status", vec!["queue", "status"]),
        (
            "queue-hold",
            vec!["queue", "hold", "--reason", "maintenance"],
        ),
        ("queue-release", vec!["queue", "release"]),
        ("reload", vec!["reload"]),
        (
            "runs",
            vec![
                "tla",
                "runs",
                "model",
                "--project",
                "p",
                "--configuration",
                "Spec.cfg",
                "--json",
            ],
        ),
        ("series", vec!["tla", "series", "run1"]),
    ] {
        let home = tempfile::tempdir_in("../../tmp").unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .current_dir(home.path())
            .status()
            .unwrap()
            .success());
        let fake = DockerStub::empty();
        let mut response = wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            ..Default::default()
        };
        if verb == "runs" {
            response.runs = Some(RunList {
                key: key.clone(),
                reference: Reference::default(),
                runs: vec![],
            });
        }
        if verb == "series" {
            response.series = Some(RunSeries {
                run: "run1".into(),
                series: vec![],
            });
        }
        let body = serde_json::to_string(&response).unwrap();
        let bin = home.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let program = bin.join("docker");
        std::fs::write(
            &program,
            format!("#!/bin/sh\nIFS= read -r ignored\nprintf '%s\\n' '{body}'\n"),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let exec = configured(home.path(), &fake, &args)
            .current_dir(home.path())
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(exec.status.success(), "{verb}: {}", text(&exec.stderr));
        let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
        std::fs::create_dir(home.path().join("wrq")).unwrap();
        let config = home.path().join("wrq/config.toml");
        std::fs::write(
            &config,
            format!("url = \"http://{}\"\n", server.server_addr()),
        )
        .unwrap();
        let expected_path = format!("/api/v1/client/{verb}");
        let thread = std::thread::spawn(move || {
            let req = server
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(req.url().split('?').next().unwrap(), expected_path);
            req.respond(wrq_runner::test_http::Response::from_string(body))
                .unwrap();
        });
        let http = configured(home.path(), &fake, &args)
            .current_dir(home.path())
            .output()
            .unwrap();
        thread.join().unwrap();
        assert!(http.status.success(), "{verb}: {}", text(&http.stderr));
        assert_eq!(http.stdout, exec.stdout, "{verb}");
        assert_eq!(fake.calls(), Vec::<String>::new());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        std::fs::write(&config, format!("url = \"http://{address}\"\n")).unwrap();
        let fallback = configured(home.path(), &fake, &args)
            .current_dir(home.path())
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(
            fallback.status.success(),
            "{verb}: {}",
            text(&fallback.stderr)
        );
        assert_eq!(fallback.stdout, exec.stdout, "{verb}");
    }
}

#[test]
fn ls_http_and_exec_list_the_same_records_with_different_order() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(home.path())
        .status()
        .unwrap()
        .success());
    let fake = DockerStub::empty();
    let jobs: Vec<wrq_coordinator::Job> = ["older", "newer"].into_iter().enumerate().map(|(index, id)| serde_json::from_value(serde_json::json!({"id":id,"name":"job","source":{"project":"p","worktree":"/w","agent":null},"job_file":"","args":[],"tree":"","phase":"Ended","outcome":null,"submitted_ms":index,"cpu_ids":[],"attempt":null,"fault":null,"lease_until":0})).unwrap()).collect();
    let response = |jobs| wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        jobs,
        ..Default::default()
    };
    let exec_body = serde_json::to_string(&response(jobs.clone())).unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let program = bin.join("docker");
    std::fs::write(
        &program,
        format!("#!/bin/sh\nIFS= read -r ignored\nprintf '%s\\n' '{exec_body}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let exec = configured(home.path(), &fake, &["ls"])
        .current_dir(home.path())
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(exec.status.success(), "{}", text(&exec.stderr));
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", server.server_addr()),
    )
    .unwrap();
    let mut reversed = jobs;
    reversed.reverse();
    let http_body = serde_json::to_string(&response(reversed)).unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert_eq!(
            request.url().split('?').next().unwrap(),
            "/api/v1/client/ls"
        );
        request
            .respond(wrq_runner::test_http::Response::from_string(http_body))
            .unwrap();
    });
    let http = configured(home.path(), &fake, &["ls"])
        .current_dir(home.path())
        .output()
        .unwrap();
    thread.join().unwrap();
    assert!(http.status.success(), "{}", text(&http.stderr));
    assert_ne!(http.stdout, exec.stdout);
    let mut exec_lines: Vec<_> = text(&exec.stdout).lines().map(str::to_owned).collect();
    let mut http_lines: Vec<_> = text(&http.stdout).lines().map(str::to_owned).collect();
    exec_lines.sort();
    http_lines.sort();
    assert_eq!(exec_lines, http_lines);
    assert_eq!(exec.stderr, http.stderr);
}

#[test]
fn ls_all_pages_over_http_without_socket() {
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
        assert_eq!(request.url(), "/api/v1/client/ls?limit=17&before=abc");
        let response = wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            next: Some("def".into()),
            ..Default::default()
        };
        let mut response = serde_json::to_value(response).unwrap();
        response["snapshot_age_ms"] = serde_json::json!(27_500);
        request
            .respond(wrq_runner::test_http::Response::from_string(
                response.to_string(),
            ))
            .unwrap();
    });
    let out = configured(
        home.path(),
        &fake,
        &["ls", "--all", "--limit", "17", "--before", "abc", "--json"],
    )
    .output()
    .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    thread.join().unwrap();
    assert!(text(&out.stderr).contains("more: wrq ls --all --json --limit 17 --before def"));
    assert!(text(&out.stderr).contains("queue snapshot: 27s old"));
    assert_eq!(text(&out.stdout).trim(), "[]");
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn ls_following_next_visits_each_job_once() {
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
        for (path, id, next) in [
            ("/api/v1/client/ls", "a", Some("a")),
            ("/api/v1/client/ls?before=a", "b", Some("b")),
            ("/api/v1/client/ls?before=b", "c", None),
        ] {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(request.url(), path);
            let job = serde_json::from_value(serde_json::json!({"id":id,"name":"job","source":{"project":"p","worktree":"/w","agent":null},"job_file":"","args":[],"tree":"","phase":"Queued","outcome":null,"submitted_ms":0,"cpu_ids":[],"attempt":null,"fault":null,"lease_until":0})).unwrap();
            let response = wrq_coordinator::Response {
                version: wrq_core::PROTOCOL_VERSION,
                jobs: vec![job],
                next: next.map(str::to_owned),
                ..Default::default()
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                ))
                .unwrap();
        }
    });
    let mut ids = Vec::new();
    for before in [None, Some("a"), Some("b")] {
        let mut args = vec!["ls", "--all", "--json"];
        if let Some(id) = before {
            args.extend(["--before", id]);
        }
        let out = configured(home.path(), &fake, &args).output().unwrap();
        assert!(out.status.success(), "{}", text(&out.stderr));
        let jobs: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        ids.push(jobs[0]["id"].as_str().unwrap().to_owned());
        if let Some(id) = (ids.len() < 3).then(|| ids.last().unwrap()) {
            assert!(
                text(&out.stderr).ends_with(&format!("more: wrq ls --all --json --before {id}\n"))
            );
        } else {
            assert!(!text(&out.stderr).contains("more:"));
        }
    }
    thread.join().unwrap();
    assert_eq!(ids, ["a", "b", "c"]);
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn status_reports_when_counts_exceed_listed_jobs() {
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
        let response = wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            job_counts: Some([("ended".into(), 5000)].into_iter().collect()),
            ..Default::default()
        };
        request
            .respond(wrq_runner::test_http::Response::from_string(
                serde_json::to_string(&response).unwrap(),
            ))
            .unwrap();
    });
    let out = configured(home.path(), &fake, &["status", "--all"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("status is truncated: showing 0 of 5000 jobs"));
    thread.join().unwrap();
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn ls_prints_one_page_and_a_working_more_command() {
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
        for page in 0..2 {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
            assert_eq!(
                request.url(),
                if page == 0 {
                    "/api/v1/client/ls"
                } else {
                    "/api/v1/client/ls?before=job-0049"
                }
            );
            let jobs: Vec<wrq_coordinator::Job> = (page * 50..page * 50 + 50).map(|n| serde_json::from_value(serde_json::json!({"id":format!("job-{n:04}"),"name":"job","source":{"project":"p","worktree":"/w","agent":null},"job_file":"","args":[],"tree":"","phase":"Queued","outcome":null,"submitted_ms":0,"cpu_ids":[],"attempt":null,"fault":null,"lease_until":0})).unwrap()).collect();
            let response = wrq_coordinator::Response {
                version: wrq_core::PROTOCOL_VERSION,
                jobs,
                next: Some(format!("job-{:04}", page * 50 + 49)),
                ..Default::default()
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                ))
                .unwrap();
        }
    });
    let out = configured(home.path(), &fake, &["ls", "--all"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let lines: Vec<_> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    assert_eq!(lines.len(), 51);
    assert_eq!(lines[50], "more: wrq ls --all --before job-0049");
    let next = configured(home.path(), &fake, &["ls", "--all", "--before", "job-0049"])
        .output()
        .unwrap();
    assert!(next.status.success(), "{}", text(&next.stderr));
    assert!(text(&next.stdout).starts_with("job-0050 "));
    thread.join().unwrap();
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn ls_all_pages_collects_5050_jobs() {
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
        for n in 0..202 {
            let page = n % 101;
            let request = server
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
            let expected = if page == 0 {
                "/api/v1/client/ls".to_owned()
            } else {
                format!("/api/v1/client/ls?before=job-{:04}", page * 50 - 1)
            };
            assert_eq!(request.url(), expected);
            let jobs: Vec<wrq_coordinator::Job> = (page * 50..page * 50 + 50).map(|n| serde_json::from_value(serde_json::json!({"id":format!("job-{n:04}"),"name":"job","source":{"project":"p","worktree":"/w","agent":null},"job_file":"","args":[],"tree":"","phase":if n < 50 { "Running" } else { "Ended" },"outcome":null,"submitted_ms":0,"cpu_ids":[],"attempt":null,"fault":null,"lease_until":0})).unwrap()).collect();
            let response = wrq_coordinator::Response {
                version: wrq_core::PROTOCOL_VERSION,
                jobs,
                next: (page < 100).then(|| format!("job-{:04}", page * 50 + 49)),
                ..Default::default()
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                ))
                .unwrap();
        }
    });
    let out = configured(
        home.path(),
        &fake,
        &["ls", "--all", "--all-pages", "--json"],
    )
    .output()
    .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(jobs.len(), 5050);
    for (n, job) in jobs.iter().enumerate() {
        assert_eq!(job["id"], format!("job-{n:04}"));
    }
    assert!(!text(&out.stderr).contains("more:"));
    let plain = configured(home.path(), &fake, &["ls", "--all", "--all-pages"])
        .output()
        .unwrap();
    assert!(plain.status.success(), "{}", text(&plain.stderr));
    let lines: Vec<_> = std::str::from_utf8(&plain.stdout)
        .unwrap()
        .lines()
        .collect();
    assert_eq!(lines.len(), 5050);
    for (n, line) in lines.iter().enumerate() {
        assert!(line.starts_with(&format!("job-{n:04} ")));
    }
    assert!(!text(&plain.stderr).contains("more:"));
    thread.join().unwrap();
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn ls_all_pages_refuses_a_repeated_cursor() {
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
        for _ in 0..2 {
            let request = server
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap()
                .unwrap();
            let response = wrq_coordinator::Response {
                version: wrq_core::PROTOCOL_VERSION,
                next: Some("same".into()),
                ..Default::default()
            };
            request
                .respond(wrq_runner::test_http::Response::from_string(
                    serde_json::to_string(&response).unwrap(),
                ))
                .unwrap();
        }
    });
    let out = configured(home.path(), &fake, &["ls", "--all", "--all-pages"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("job-list cursor repeated: same"));
    thread.join().unwrap();
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn ls_clamps_large_limit_and_says_so() {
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
        assert_eq!(request.url(), "/api/v1/client/ls?limit=200");
        let response = wrq_coordinator::Response {
            version: wrq_core::PROTOCOL_VERSION,
            ..Default::default()
        };
        request
            .respond(wrq_runner::test_http::Response::from_string(
                serde_json::to_string(&response).unwrap(),
            ))
            .unwrap();
    });
    let out = configured(home.path(), &fake, &["ls", "--all", "--limit", "500"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    thread.join().unwrap();
    assert!(text(&out.stderr).contains("limit 500 capped at 200"));
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn ls_paging_requires_http_when_runner_is_unreachable() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let out = configured(home.path(), &fake, &["ls", "--all", "--before", "abc"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("pagination requires an available HTTP runner"));
    assert_eq!(fake.calls(), Vec::<String>::new());
    assert!(!wrq(&["ls", "--limit", "0"]).status.success());
}

#[test]
fn http_read_retries_a_broken_response_then_succeeds() {
    use std::io::{Read, Write};
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", listener.local_addr().unwrap()),
    )
    .unwrap();
    let body = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("retry-test".into()),
        ..Default::default()
    })
    .unwrap();
    listener.set_nonblocking(true).unwrap();
    let thread = std::thread::spawn(move || {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
        for index in 0..3 {
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < end =>
                    {
                        wrq_runner::clock::sleep_blocking(std::time::Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept: {error}"),
                }
            };
            let mut buf = [0; 2048];
            assert!(socket.read(&mut buf).unwrap() > 0);
            if index < 2 {
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{",
                    )
                    .unwrap();
            } else {
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
        }
    });
    let out = configured(home.path(), &fake, &["version", "--runner"])
        .env("WRQ_RECONNECT_SECS", "2")
        .env("WRQ_POLL_MS", "5")
        .output()
        .unwrap();
    thread.join().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("runner retry-test"));
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn http_read_exhaustion_names_last_failure_and_count() {
    use std::io::{Read, Write};
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        format!("url = \"http://{}\"\n", listener.local_addr().unwrap()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut buf = [0; 2048];
        assert!(socket.read(&mut buf).unwrap() > 0);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{")
            .unwrap();
    });
    let out = configured(home.path(), &fake, &["version", "--runner"])
        .env("WRQ_RECONNECT_SECS", "1")
        .env("WRQ_POLL_MS", "200")
        .output()
        .unwrap();
    thread.join().unwrap();
    let error = text(&out.stderr);
    assert_eq!(out.status.code(), Some(69), "{error}");
    assert!(error.contains("HTTP request failed"), "{error}");
    assert!(error.contains("Connection Failed"), "{error}");
    assert!(error.contains("gave up after waiting 1 s"), "{error}");
    let count: u64 = error
        .split(" failed calls")
        .next()
        .unwrap()
        .split_whitespace()
        .last()
        .unwrap()
        .parse()
        .unwrap();
    assert!(count >= 2, "{error}");
    assert_eq!(fake.calls(), Vec::<String>::new());
}

#[test]
fn an_unknown_command_exits_with_a_usage_error() {
    let out = wrq(&["no-such-command"]);
    assert_eq!(out.status.code(), Some(64));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no-such-command"));
}

#[test]
fn help_exits_successfully() {
    let out = wrq(&["--help"]);
    assert!(out.status.success());
}

#[test]
fn a_call_executes_in_the_container_named_by_the_environment() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let log = dir.path().join("args");
    let docker = dir.path().join("docker");
    std::fs::write(
        &docker,
        "#!/bin/sh\necho \"$@\" >> \"$FAKE_DOCKER_LOG\"\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    for (name, expected) in [
        (None, "wrq-runner"),
        (Some("wrq-acceptance"), "wrq-acceptance"),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
        command
            .args(["ls", "--all"])
            .env("PATH", &path)
            .env("FAKE_DOCKER_LOG", &log)
            .env("WRQ_CONTEXT", "pve")
            .env("XDG_CONFIG_HOME", dir.path())
            .env("WRQ_RECONNECT_SECS", "0")
            .env_remove("WRQ_RUNNER_CONTAINER");
        if let Some(name) = name {
            command.env("WRQ_RUNNER_CONTAINER", name);
        }
        command.output().unwrap();
        let text = std::fs::read_to_string(&log).unwrap();
        assert!(
            text.lines()
                .last()
                .unwrap()
                .starts_with(&format!("--context pve exec -i {expected} wrq vm ")),
            "{text}"
        );
    }
}

/// A `wrq` whose config file is `home/wrq/config.toml` and whose `docker` is `fake`'s.
fn configured(home: &std::path::Path, fake: &DockerStub, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
    command
        .args(args)
        .env("XDG_CONFIG_HOME", home)
        .env("PATH", fake.path())
        .env("WRQ_RECONNECT_SECS", "0")
        .env_remove("WRQ_CONTEXT")
        .env_remove("WRQ_RUNNER_CONTAINER");
    command
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn config_show_names_where_each_value_came_from() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let show = |args: &[&str], env: &[(&str, &str)]| {
        let mut command = configured(home.path(), &fake, args);
        command.env("USER", "client-user").envs(env.iter().copied());
        text(&command.output().unwrap().stdout)
    };
    assert_eq!(
        show(&["config", "show"], &[]),
        "context = pve (from default)\nrunner = wrq-runner (from default)\nurl =  (from default)\nowner = client-user (from default)\n"
    );
    let set = configured(home.path(), &fake, &["config", "set", "context", "filed"])
        .output()
        .unwrap();
    assert!(set.status.success(), "{}", text(&set.stderr));
    let file = home.path().join("wrq/config.toml");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "context = \"filed\"\n"
    );
    let from_file = format!(
        "context = filed (from file {})\nrunner = wrq-runner (from default)\nurl =  (from default)\nowner = client-user (from default)\n",
        file.display()
    );
    assert_eq!(show(&["config", "show"], &[]), from_file);
    assert!(show(&["config", "show"], &[("WRQ_CONTEXT", "envy")])
        .starts_with("context = envy (from env)\n"));
    assert!(show(
        &["--context", "flagged", "config", "show"],
        &[("WRQ_CONTEXT", "envy")]
    )
    .starts_with("context = flagged (from flag)\n"));
    let json: serde_json::Value =
        serde_json::from_str(&show(&["config", "show", "--json"], &[])).unwrap();
    assert_eq!(json["context"]["value"], "filed");
    assert_eq!(json["runner"]["source"], "default");
    // The CI scripts read the first line's shape with sed: `value` first.
    assert!(
        show(&["config", "show", "--json"], &[]).starts_with("{\"context\":{\"value\":\"filed\"")
    );
}

#[test]
fn config_owner_defaults_to_the_client_account_without_login_variables() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let account = Command::new("id").arg("-un").output().unwrap();
    assert!(account.status.success());
    let account = text(&account.stdout);
    assert!(!account.trim().is_empty());
    let output = configured(home.path(), &fake, &["config", "show", "--json"])
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env_remove("USER")
        .env_remove("LOGNAME")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["owner"]["value"], account.trim());
    assert_eq!(json["owner"]["source"], "default");
}

#[test]
fn a_malformed_config_file_is_refused_naming_its_line() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    std::fs::create_dir(home.path().join("wrq")).unwrap();
    std::fs::write(
        home.path().join("wrq/config.toml"),
        "context = \"pve\"\nrunner =\n",
    )
    .unwrap();
    let out = configured(home.path(), &fake, &["config", "show"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert!(
        text(&out.stderr).contains("line 2"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_missing_runner_is_explained_with_the_context_its_source_and_the_daemon() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let out = configured(home.path(), &fake, &["ls", "--all"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(69));
    let said = text(&out.stderr);
    assert!(
        said.contains("context `pve` (from default) points at unix:///fake/docker.sock and has no container wrq-runner; set it with `wrq config set context <name>`"),
        "{said}"
    );
    let out = configured(home.path(), &fake, &["--context", "far", "ls", "--all"])
        .output()
        .unwrap();
    assert!(text(&out.stderr).contains("context `far` (from flag) points at"));
}

#[test]
fn config_check_says_in_words_whether_the_runner_was_found() {
    let home = tempfile::tempdir_in("../../tmp").unwrap();
    let fake = DockerStub::empty();
    let out = configured(home.path(), &fake, &["config", "check"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(69));
    let said = text(&out.stdout);
    assert!(said.contains("has no container wrq-runner"), "{said}");
    assert!(said.contains("sees no containers at all"), "{said}");
    fake.add_container("other");
    let said = text(
        &configured(home.path(), &fake, &["config", "check"])
            .output()
            .unwrap()
            .stdout,
    );
    assert!(said.contains("that context sees: other"), "{said}");
    fake.add_container("wrq-runner");
    let out = configured(home.path(), &fake, &["config", "check"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        text(&out.stdout),
        "found container wrq-runner on context `pve` (from default)\n"
    );
    fake.clear_containers();
}

#[test]
fn config_check_reports_a_daemon_that_does_not_answer_and_set_needs_a_home() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let docker = dir.path().join("docker");
    std::fs::write(
        &docker,
        "#!/bin/sh\necho 'Cannot connect to the Docker daemon' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["--context", "far", "config", "check"])
        .env("PATH", &path)
        .env("XDG_CONFIG_HOME", dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(69));
    assert_eq!(
        text(&out.stdout),
        "cannot ask context `far` (from flag): Cannot connect to the Docker daemon\n"
    );
    // No docker program at all: words, not the OS error.
    let none = tempfile::tempdir_in("../../tmp").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["config", "check"])
        .env("PATH", none.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(69));
    assert_eq!(
        text(&out.stdout),
        "cannot run docker: is it installed and on PATH?\n"
    );
    // Neither XDG_CONFIG_HOME nor HOME: there is no file to write.
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["config", "set", "context", "pve"])
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HOME")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert!(text(&out.stderr).contains("XDG_CONFIG_HOME or HOME"));
}

#[test]
fn cli_login_and_logout_save_verify_and_clear_token() {
    use std::io::Write as _;
    use std::process::Stdio;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();

    // Missing WRQ_URL -> error
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["login"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env_remove("WRQ_URL")
        .output()
        .unwrap();
    assert!(!out.status.success());

    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let handle = std::thread::spawn(move || {
        // 1. Valid token -> 200
        let req = server.recv().unwrap();
        assert_eq!(req.url(), "/auth/me");
        req.respond(
            wrq_runner::test_http::Response::from_string(r#"{"email":"dev@example.com"}"#)
                .with_status_code(200),
        )
        .unwrap();
        // 2. Rejected token -> 401
        let req = server.recv().unwrap();
        req.respond(
            wrq_runner::test_http::Response::from_string("unauthorized").with_status_code(401),
        )
        .unwrap();
        // 3. Server error -> 500
        let req = server.recv().unwrap();
        req.respond(wrq_runner::test_http::Response::from_string("boom").with_status_code(500))
            .unwrap();
    });

    // Configure URL via `wrq config set url`
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["config", "set", "url", &base])
        .env("XDG_CONFIG_HOME", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));

    // Empty token on stdin -> error
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["login", "--provider", "github"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env("WRQ_URL", &base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"   \n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());

    // Valid token -> saves auth token
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["login", "--provider", "github"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env("WRQ_URL", &base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"tok-good\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("signed in as dev@example.com"));

    // 401 token -> error
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["login"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env("WRQ_URL", &base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"tok-bad\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());

    // 500 error -> error
    let mut child = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["login"])
        .env("XDG_CONFIG_HOME", dir.path())
        .env("WRQ_URL", &base)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"tok-500\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());

    handle.join().unwrap();

    // Logout removes saved token, then reports already signed out.
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["logout"])
        .env("XDG_CONFIG_HOME", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(text(&out.stdout).contains("signed out"));

    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["logout"])
        .env("XDG_CONFIG_HOME", dir.path())
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(text(&out.stdout).contains("already signed out"));

    // Logout without XDG_CONFIG_HOME or HOME returns already signed out.
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["logout"])
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("HOME")
        .output()
        .unwrap();
    assert!(out.status.success());
}

#[test]
fn wrqd_binary_reports_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_wrqd"))
        .args(["version"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(text(&out.stdout).contains("wrq "));
}

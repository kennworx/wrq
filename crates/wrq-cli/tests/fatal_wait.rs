//! Foreground cancellation after a fatal wait error.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "test failures carry their call site"
)]
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::Command,
    time::{Duration, Instant},
};

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    assert!(Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .unwrap()
        .success());
    fs::write(dir.path().join(".wrq.toml"), "[jobs.gate]\nkind='container'\ncpus=1\nmemory='32MiB'\ntimeout='2m'\ncompose='compose.yml'\nservice='job'\n").unwrap();
    fs::write(
        dir.path().join("compose.yml"),
        "services:\n  job:\n    image: alpine:3.20\n",
    )
    .unwrap();
    dir
}

fn scenario(
    run: bool,
    cancel_status: u16,
    stall_git: bool,
) -> (std::process::Output, Vec<String>, String) {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let repo = repo();
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir(config.path().join("wrq")).unwrap();
    fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = 'http://{}'\n", server.server_addr()),
    )
    .unwrap();
    let marker = config.path().join("stall-git");
    if stall_git {
        let bin = config.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let script = bin.join("git");
        fs::write(&script, "#!/bin/sh\nif [ -e \"$STALL_GIT\" ]; then sleep 3; exit 1; fi\nexec /usr/bin/git \"$@\"\n").unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let signal = marker.clone();
    let reply = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Default::default()
    })
    .unwrap();
    let thread = std::thread::spawn(move || {
        let mut submitted = String::new();
        let mut cancels = Vec::new();
        while let Some(mut request) = server.recv_timeout(Duration::from_millis(500)).unwrap() {
            let path = request.url().to_owned();
            let (status, body) = if path.contains("/submit?") {
                path.split('?')
                    .nth(1)
                    .unwrap()
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("id="))
                    .unwrap()
                    .clone_into(&mut submitted);
                (200, reply.clone())
            } else if path.contains("/lease?") {
                (200, r#"{"renewed":true}"#.to_owned())
            } else if path.contains("/replay?") {
                if stall_git {
                    fs::write(&signal, "").unwrap();
                }
                (503, "unavailable".to_owned())
            } else if path.ends_with("/cancel") {
                let body: serde_json::Value = serde_json::from_reader(request.as_reader()).unwrap();
                cancels.push(body.get("id").unwrap().as_str().unwrap().to_owned());
                (
                    cancel_status,
                    if cancel_status == 200 {
                        reply.clone()
                    } else {
                        "cancel unavailable".to_owned()
                    },
                )
            } else {
                panic!("unexpected request {path}");
            };
            request
                .respond(
                    wrq_runner::test_http::Response::from_string(body).with_status_code(status),
                )
                .unwrap();
        }
        (cancels, submitted)
    });
    let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
    if run {
        command.args(["run", "gate", "--sidecars"]);
    } else {
        command.args(["wait", "someone-else", "--sidecars"]);
    }
    if stall_git {
        command.env("STALL_GIT", marker).env(
            "PATH",
            format!("{}:/usr/bin:/bin", config.path().join("bin").display()),
        );
    }
    let output = command
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", config.path())
        .env("WRQ_RECONNECT_SECS", "0")
        .output()
        .unwrap();
    let (cancels, submitted) = thread.join().unwrap();
    (output, cancels, submitted)
}

#[test]
fn a_fatal_wait_error_cancels_the_runs_own_queued_job() {
    let (output, cancels, submitted) = scenario(true, 200, false);
    assert_eq!(
        output.status.code(),
        Some(69),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_ne!(submitted, "");
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(err.contains("gave up after waiting"), "{err}");
    assert!(!err.contains("receiving on a closed channel"));
    assert_eq!(cancels, [submitted], "{err}");
}

#[test]
fn a_failed_cancel_after_a_fatal_wait_error_keeps_the_original_exit() {
    let (output, cancels, submitted) = scenario(true, 503, false);
    assert_eq!(output.status.code(), Some(69));
    assert_eq!(cancels, [submitted]);
    let err = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        err.matches("cancellation could not be delivered").count(),
        1,
        "{err}"
    );
    assert!(err.contains("gave up after waiting"));
}

#[test]
fn cancellation_does_not_rerun_git_after_wait_fails() {
    let start = Instant::now();
    let (output, cancels, submitted) = scenario(true, 200, true);
    assert_eq!(output.status.code(), Some(69));
    assert_eq!(cancels, [submitted]);
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[test]
fn a_fatal_wait_error_cancels_over_exec_once() {
    exec_fatal_wait(false);
}

#[test]
fn cancellation_uses_exec_when_configured_http_cannot_open() {
    exec_fatal_wait(true);
}

fn exec_fatal_wait(unreachable_http: bool) {
    use std::os::unix::fs::PermissionsExt as _;
    let fake_dir = tempfile::tempdir_in("../../tmp").unwrap();
    let fake_root = fake_dir.path().canonicalize().unwrap();
    let fake_docker = fake_root.join("docker");
    fs::write(
        &fake_docker,
        format!(
            "#!/bin/sh\nread -r req\nprintf '%s\\n' \"$req\" >> '{0}/vm_requests.log'\n\
             verb=\"$(echo \"$*\" | awk '{{print $NF}}')\"\n\
             cat '{0}/reply_'\"$verb\"'.json'\n",
            fake_root.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&fake_docker, fs::Permissions::from_mode(0o755)).unwrap();
    let fake_path = format!(
        "{}:{}",
        fake_root.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let repo = repo();
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir(config.path().join("wrq")).unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    drop(socket);
    fs::write(
        config.path().join("wrq/config.toml"),
        if unreachable_http {
            format!("url = 'http://{address}'\n")
        } else {
            String::new()
        },
    )
    .unwrap();
    let reply = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        ..Default::default()
    })
    .unwrap();
    let failure = serde_json::to_string(&wrq_coordinator::Response {
        version: wrq_core::PROTOCOL_VERSION,
        code: 70,
        error: Some("wait failed".into()),
        ..Default::default()
    })
    .unwrap();
    fs::write(fake_root.join("reply_submit.json"), &reply).unwrap();
    fs::write(fake_root.join("reply_wait.json"), &failure).unwrap();
    fs::write(fake_root.join("reply_cancel.json"), &reply).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["run", "gate", "--sidecars"])
        .current_dir(repo.path())
        .env("XDG_CONFIG_HOME", config.path())
        .env("PATH", &fake_path)
        .env("WRQ_RECONNECT_SECS", "0")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(70),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let calls: Vec<serde_json::Value> = fs::read_to_string(fake_root.join("vm_requests.log"))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let [submit, wait, cancel] = calls.as_slice() else {
        panic!("expected submit, wait and cancel, got {calls:?}");
    };
    assert_eq!(submit.get("verb").unwrap(), "submit");
    assert_eq!(wait.get("verb").unwrap(), "wait");
    assert_eq!(cancel.get("verb").unwrap(), "cancel");
    assert_eq!(
        cancel.get("id"),
        submit.get("submission").unwrap().get("id")
    );
}

#[test]
fn a_fatal_wait_error_never_cancels_a_job_it_did_not_submit() {
    let (output, cancels, _) = scenario(false, 200, false);
    assert_eq!(output.status.code(), Some(69));
    assert_eq!(cancels, Vec::<String>::new());
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(err.contains("gave up after waiting"), "{err}");
    assert!(!err.contains("receiving on a closed channel"));
}

#[test]
fn a_job_that_failed_with_exit_70_still_exits_70() {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let config = tempfile::tempdir_in("../../tmp").unwrap();
    fs::create_dir(config.path().join("wrq")).unwrap();
    fs::write(
        config.path().join("wrq/config.toml"),
        format!("url = 'http://{}'\n", server.server_addr()),
    )
    .unwrap();
    let thread = std::thread::spawn(move || {
        let request = server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        request.respond(wrq_runner::test_http::Response::from_string(r#"{"next":{"seq":0,"offset":0},"text":"","stream":null,"service":null,"gap":false,"ended":true,"exit_code":70}"#)).unwrap();
        if let Some(request) = server.recv_timeout(Duration::from_millis(500)).unwrap() {
            request
                .respond(
                    wrq_runner::test_http::Response::from_string("not found").with_status_code(404),
                )
                .unwrap();
        }
    });
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["wait", "abc", "--replay", "--sidecars"])
        .env("XDG_CONFIG_HOME", config.path())
        .output()
        .unwrap();
    thread.join().unwrap();
    assert_eq!(output.status.code(), Some(70));
}

#[test]
fn coordinator_unavailable_exit_is_in_help() {
    let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stdout)
        .contains("69: coordinator unavailable after retries"));
}

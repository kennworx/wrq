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
            wrq_core::short_version(&wrq_manager::built_version()),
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
    let response = wrq_manager::Response {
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

//! `wrq install` and `wrq self-update`, end to end: the built binary against a fake runner that
//! serves `/download/wrq` over HTTP, or, with no HTTP route, a fake `docker`.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures identify their call site"
)]
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// A client that runs and says what it is, as `wrq version` does.
fn client_saying(line: &str) -> Vec<u8> {
    format!("#!/bin/sh\necho '{line}'\n").into_bytes()
}

const NEW_LINE: &str = "wrq 9.9.9 (protocol 9)";
const OLD_LINE: &str = "wrq 0.0.1 (protocol 1)";

fn executable(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn sum(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// A runner's HTTP side: the binary and the checksum it answers with.
fn runner(bytes: &[u8], claimed_sum: &str) -> String {
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let address = format!("http://{}", server.server_addr());
    let (bytes, claimed) = (bytes.to_vec(), format!("{claimed_sum}  wrq\n").into_bytes());
    std::thread::spawn(move || {
        for request in server.incoming_requests() {
            let body = match request.url() {
                "/download/wrq" => bytes.clone(),
                "/download/wrq.sha256" => claimed.clone(),
                _ => vec![],
            };
            let version =
                wrq_runner::test_http::Header::from_bytes("X-Wrq-Version", "0.1.0-1763500000");
            let _sent = request.respond(
                wrq_runner::test_http::Response::from_data(body).with_header(version.unwrap()),
            );
        }
    });
    address
}

fn wrq(program: &Path, args: &[&str], url: &str, home: &Path) -> Output {
    Command::new(program)
        .args(args)
        .env("WRQ_URL", url)
        .env("HOME", home)
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn scratch() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let to = dir.path().join("bin");
    fs::create_dir(&to).unwrap();
    (dir, to)
}

#[test]
fn install_writes_the_runners_client_and_keeps_the_previous_one_as_wrq_old() {
    let (dir, to) = scratch();
    let new = client_saying(NEW_LINE);
    executable(&to.join("wrq"), &client_saying(OLD_LINE));
    let url = runner(&new, &sum(&new));

    let out = wrq(
        Path::new(env!("CARGO_BIN_EXE_wrq")),
        &["install", "--to", to.to_str().unwrap()],
        &url,
        dir.path(),
    );

    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read(to.join("wrq")).unwrap(), new);
    assert_eq!(
        fs::metadata(to.join("wrq")).unwrap().permissions().mode() & 0o111,
        0o111
    );
    assert_eq!(
        fs::read(to.join("wrq.old")).unwrap(),
        client_saying(OLD_LINE)
    );
    assert_eq!(names(&to), ["wrq", "wrq.old"], "no temporary file is left");
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(said.contains(OLD_LINE) && said.contains(NEW_LINE), "{said}");
    assert!(said.contains("0.1.0-1763500000"), "{said}");
}

// r[verify client.update-checksum]
#[test]
fn a_checksum_that_does_not_match_is_refused_and_the_old_client_stays() {
    let (dir, to) = scratch();
    executable(&to.join("wrq"), &client_saying(OLD_LINE));
    let url = runner(&client_saying(NEW_LINE), &sum(b"something else"));

    let out = wrq(
        Path::new(env!("CARGO_BIN_EXE_wrq")),
        &["install", "--to", to.to_str().unwrap()],
        &url,
        dir.path(),
    );

    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("checksum"));
    assert_eq!(fs::read(to.join("wrq")).unwrap(), client_saying(OLD_LINE));
    assert_eq!(names(&to), ["wrq"], "no wrq.old and no temporary file");
}

// r[verify client.update-checksum]
#[test]
fn an_identified_download_with_wrong_bytes_is_refused() {
    let (dir, to) = scratch();
    executable(&to.join("wrq"), &client_saying(OLD_LINE));
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let calls = std::thread::spawn(move || {
        for request in server.incoming_requests().take(2) {
            let reply = if request.url() == "/download/wrq.sha256" {
                wrq_runner::test_http::Response::from_string(format!("{}  wrq\n", sum(b"expected")))
                    .with_header(
                        wrq_runner::test_http::Header::from_bytes(
                            "X-Wrq-Client-Identity",
                            sum(b"expected"),
                        )
                        .unwrap(),
                    )
            } else {
                wrq_runner::test_http::Response::from_data(client_saying(NEW_LINE))
            };
            request.respond(reply).unwrap();
        }
    });
    let out = wrq(
        Path::new(env!("CARGO_BIN_EXE_wrq")),
        &["install", "--to", to.to_str().unwrap()],
        &url,
        dir.path(),
    );
    calls.join().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("checksum mismatch"));
    assert_eq!(fs::read(to.join("wrq")).unwrap(), client_saying(OLD_LINE));
    assert_eq!(names(&to), ["wrq"]);
}

// r[verify client.update-checksum]
#[test]
fn a_switch_between_http_requests_retries_the_pair_once() {
    let (dir, to) = scratch();
    let server = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.server_addr());
    let new = client_saying(NEW_LINE);
    let bytes = new.clone();
    let calls = std::thread::spawn(move || {
        let mut paths = Vec::new();
        for request in server.incoming_requests().take(4) {
            paths.push(request.url().to_owned());
            let reply = match paths.len() {
                1 => {
                    wrq_runner::test_http::Response::from_string(format!("{}  wrq\n", sum(b"old")))
                        .with_header(
                            wrq_runner::test_http::Header::from_bytes(
                                "X-Wrq-Client-Identity",
                                sum(b"old"),
                            )
                            .unwrap(),
                        )
                }
                2 => wrq_runner::test_http::Response::from_string("changed").with_status_code(412),
                3 => {
                    wrq_runner::test_http::Response::from_string(format!("{}  wrq\n", sum(&bytes)))
                        .with_header(
                            wrq_runner::test_http::Header::from_bytes(
                                "X-Wrq-Client-Identity",
                                sum(&bytes),
                            )
                            .unwrap(),
                        )
                }
                _ => wrq_runner::test_http::Response::from_data(bytes.clone()),
            };
            request.respond(reply).unwrap();
        }
        paths
    });
    let out = wrq(
        Path::new(env!("CARGO_BIN_EXE_wrq")),
        &["install", "--to", to.to_str().unwrap()],
        &url,
        dir.path(),
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(to.join("wrq")).unwrap(), new);
    assert_eq!(
        calls.join().unwrap(),
        [
            "/download/wrq.sha256".to_owned(),
            format!("/download/wrq?identity={}", sum(b"old")),
            "/download/wrq.sha256".to_owned(),
            format!("/download/wrq?identity={}", sum(&new))
        ]
    );
}

#[test]
fn a_download_that_does_not_run_is_not_installed() {
    let (dir, to) = scratch();
    let broken = b"not a program".to_vec();
    let url = runner(&broken, &sum(&broken));
    let out = wrq(
        Path::new(env!("CARGO_BIN_EXE_wrq")),
        &["install", "--to", to.to_str().unwrap()],
        &url,
        dir.path(),
    );
    assert!(!out.status.success());
    assert_eq!(names(&to), Vec::<String>::new());
}

#[test]
fn self_update_replaces_the_running_client_in_its_own_directory() {
    let (dir, to) = scratch();
    let running = to.join("wrq");
    fs::copy(env!("CARGO_BIN_EXE_wrq"), &running).unwrap();
    let was = fs::read(&running).unwrap();
    let new = client_saying(NEW_LINE);
    let url = runner(&new, &sum(&new));

    let out = wrq(&running, &["self-update"], &url, dir.path());

    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read(&running).unwrap(), new);
    assert_eq!(fs::read(to.join("wrq.old")).unwrap(), was);
    let said = String::from_utf8(out.stdout).unwrap();
    assert!(
        said.contains(&format!("wrq {} (protocol", env!("CARGO_PKG_VERSION"))),
        "the old version: {said}"
    );
    assert!(said.contains(NEW_LINE), "the new version: {said}");
}

#[test]
fn without_an_http_route_the_client_comes_through_the_docker_context() {
    let (dir, to) = scratch();
    let new = client_saying(NEW_LINE);
    fs::write(dir.path().join("client"), &new).unwrap();
    let reply = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("0.1.0-1763500000".into()),
        runner_sha256: Some(sum(&new)),
        ..wrq_manager::Response::default()
    };
    fs::write(
        dir.path().join("reply.json"),
        serde_json::to_vec(&reply).unwrap(),
    )
    .unwrap();
    fs::create_dir(dir.path().join("fake")).unwrap();
    executable(
        &dir.path().join("fake/docker"),
        b"#!/bin/sh\ncase \"$*\" in\n  *'exec wrq-runner cat /proc/1/exe') cat \"$FAKE_DIR/client\" ;;\n  *) cat >/dev/null; cat \"$FAKE_DIR/reply.json\" ;;\nesac\n",
    );

    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["install", "--to", to.to_str().unwrap()])
        .env_remove("WRQ_URL")
        .env("HOME", dir.path())
        .env("FAKE_DIR", dir.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                dir.path().join("fake").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .output()
        .unwrap();

    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read(to.join("wrq")).unwrap(), new);
    assert!(String::from_utf8(out.stdout)
        .unwrap()
        .contains("0.1.0-1763500000"));
}

// The launcher remains PID 1 while its child runs the selected volume version.
#[test]
fn docker_fallback_downloads_the_running_service_not_the_launcher() {
    let (dir, to) = scratch();
    let running = client_saying(NEW_LINE);
    let launcher = client_saying(OLD_LINE);
    fs::write(dir.path().join("launcher"), &launcher).unwrap();
    fs::write(dir.path().join("running"), &running).unwrap();
    let reply = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        runner_version: Some("selected".into()),
        runner_sha256: Some(sum(&running)),
        runner_client_path: Some("/var/lib/wrq/versions/selected/wrq".into()),
        ..wrq_manager::Response::default()
    };
    fs::write(
        dir.path().join("reply.json"),
        serde_json::to_vec(&reply).unwrap(),
    )
    .unwrap();
    fs::create_dir(dir.path().join("fake")).unwrap();
    executable(
        &dir.path().join("fake/docker"),
        b"#!/bin/sh\ncase \"$*\" in\n  *'exec wrq-runner cat /proc/1/exe') cat \"$FAKE_DIR/launcher\" ;;\n  *'exec wrq-runner cat /var/lib/wrq/versions/selected/wrq') cat \"$FAKE_DIR/running\" ;;\n  *'exec -i wrq-runner'*) cat >/dev/null; cat \"$FAKE_DIR/reply.json\" ;;\n  *) echo 'unexpected docker call' >&2; exit 1 ;;\nesac\n",
    );
    let accessible = Command::new(dir.path().join("fake/docker"))
        .args([
            "exec",
            "wrq-runner",
            "cat",
            "/var/lib/wrq/versions/selected/wrq",
        ])
        .env("FAKE_DIR", dir.path())
        .output()
        .unwrap();
    assert!(accessible.status.success());
    assert_eq!(accessible.stdout, running);
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["self-update", "--to", to.to_str().unwrap()])
        .env("WRQ_URL", "http://127.0.0.1:1")
        .env("HOME", dir.path())
        .env("FAKE_DIR", dir.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                dir.path().join("fake").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read(to.join("wrq")).unwrap(), running);
}

#[test]
fn self_update_into_a_directory_replaces_the_wrq_there() {
    let (dir, to) = scratch();
    executable(&to.join("wrq"), &client_saying(OLD_LINE));
    let new = client_saying(NEW_LINE);
    let url = runner(&new, &sum(&new));
    let out = wrq(
        Path::new(env!("CARGO_BIN_EXE_wrq")),
        &["self-update", "--to", to.to_str().unwrap()],
        &url,
        dir.path(),
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read(to.join("wrq")).unwrap(), new);
    assert_eq!(
        fs::read(to.join("wrq.old")).unwrap(),
        client_saying(OLD_LINE)
    );
}

#[test]
fn when_both_routes_fail_the_error_names_each_and_nothing_is_written() {
    let (dir, to) = scratch();
    fs::create_dir(dir.path().join("fake")).unwrap();
    executable(
        &dir.path().join("fake/docker"),
        b"#!/bin/sh\necho 'no such daemon' >&2\nexit 1\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_wrq"))
        .args(["install", "--to", to.to_str().unwrap()])
        .env("WRQ_URL", "http://127.0.0.1:1")
        .env("WRQ_RECONNECT_SECS", "0")
        .env("HOME", dir.path())
        .env(
            "PATH",
            format!(
                "{}:{}",
                dir.path().join("fake").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .output()
        .unwrap();
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(
        said.contains("over HTTP") && said.contains("no such daemon"),
        "{said}"
    );
    assert_eq!(names(&to), Vec::<String>::new());
}

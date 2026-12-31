//! Exercise the actual combined service at the launcher's publication boundary.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures retain their locations"
)]

use rusqlite::Connection;
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command},
    time::{Duration, Instant},
};
use wrq_manager::{Request, Response, Startup, LEDGER_SCHEMA};

const CONFIG: &str = "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n";

struct Service(Child);

impl Drop for Service {
    fn drop(&mut self) {
        let _killed = self.0.kill();
        let _reaped = self.0.wait();
    }
}

fn wait_step(root: &Path, child: &mut Child, step: &str) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Startup::read(root).is_none_or(|report| report.step != step) {
        assert!(
            child.try_wait().unwrap().is_none(),
            "service exited before {step}"
        );
        assert!(
            Instant::now() < deadline,
            "waiting for {step}: {:?}",
            Startup::read(root)
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}

fn passive(stream: &mut impl Read) {
    let error = stream.read(&mut [0]).unwrap_err();
    assert!(matches!(
        error.kind(),
        ErrorKind::TimedOut | ErrorKind::WouldBlock
    ));
}

#[test]
fn working_ledger_defers_both_transports_until_closed_and_published() {
    publication_boundary("publish");
}

#[test]
fn working_ledger_stop_while_awaiting_publication_preserves_original() {
    publication_boundary("stop");
}

#[test]
fn working_ledger_resumed_apply_obeys_its_health_deadline() {
    publication_boundary("timeout");
}

fn empty_docker_path() -> (tempfile::TempDir, std::ffi::OsString) {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let bin = root.join("docker");
    fs::write(
        &bin,
        "#!/bin/sh\ncase \"$1\" in info) printf 'linux/amd64\\n';; esac\nexit 0\n",
    )
    .unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = std::ffi::OsString::from(root.as_os_str());
    if let Some(existing) = std::env::var_os("PATH") {
        path.push(":");
        path.push(existing);
    }
    (dir, path)
}

fn publication_boundary(mode: &str) {
    let (_fake_dir, fake_path) = empty_docker_path();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let final_path = root.join("state.sqlite");
    let staging = root.join(".schema-work-fixture");
    fs::create_dir(&staging).unwrap();
    let working = staging.join("state.sqlite");
    drop(wrq_manager::SqliteStore::open(&final_path).unwrap());
    let original = fs::read(&final_path).unwrap();
    fs::copy(&final_path, &working).unwrap();
    fs::create_dir_all(root.join("versions/2.0.0")).unwrap();
    fs::write(
        root.join("update-switch.json"),
        serde_json::json!({
            "previous": "1.0.0", "target": "2.0.0", "schema": LEDGER_SCHEMA, "admitted": []
        })
        .to_string(),
    )
    .unwrap();
    let config = root.join("host.toml");
    let mut text = CONFIG.to_owned();
    if mode == "timeout" {
        text.push_str("[update]\nrepository='https://fixture.invalid/owner/repo'\nbranch='main'\ntoken_file='/unused'\nhealth_secs=1\n");
    }
    fs::write(&config, text).unwrap();
    let reserved = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = reserved.local_addr().unwrap();
    drop(reserved);
    let mut service = Service(
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config"])
            .arg(config)
            .env("PATH", &fake_path)
            .env("WRQ_CONTAINER_SOCKET", "")
            .env("WRQ_ROOT", &root)
            .env("WRQ_HTTP_ADDR", address.to_string())
            .env("WRQ_VERSION", "2.0.0")
            .env("WRQ_LAUNCHER_CHILD", "1")
            .env("WRQ_HANDOVER_SUPPORTED", "1")
            .env("WRQ_STARTUP_TOKEN", "fixture-token")
            .env("WRQ_WORKING_LEDGER", &working)
            .spawn()
            .unwrap(),
    );
    wait_step(&root, &mut service.0, "ledger ready for publication");

    let short = Some(Duration::from_millis(100));
    let mut http = TcpStream::connect(address).unwrap();
    http.set_read_timeout(short).unwrap();
    http.write_all(
        b"POST /api/v1/queue/hold HTTP/1.0\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n",
    )
    .unwrap();
    let mut socket = UnixStream::connect(root.join("coordinator.sock")).unwrap();
    socket.set_read_timeout(short).unwrap();
    socket.write_all(b"queue-hold\n").unwrap();
    serde_json::to_writer(&socket, &Request::new("queue-hold")).unwrap();
    socket.shutdown(Shutdown::Write).unwrap();
    passive(&mut http);
    passive(&mut socket);
    assert_eq!(fs::read(&final_path).unwrap(), original);
    if mode == "timeout" {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(status) = service.0.try_wait().unwrap() {
                assert_eq!(status.code(), Some(70));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "resumed apply ignored its health deadline"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
        }
        assert_eq!(fs::read(&final_path).unwrap(), original);
        assert!(root.join("update-switch.json").exists());
        assert!(!root.join("versions/2.0.0/failed").exists());
        return;
    }
    if mode == "stop" {
        assert!(Command::new("kill")
            .args(["-TERM", &service.0.id().to_string()])
            .status()
            .unwrap()
            .success());
        assert!(service.0.wait().unwrap().success());
        assert_eq!(fs::read(&final_path).unwrap(), original);
        assert!(root.join("update-switch.json").exists());
        return;
    }

    // A lingering WAL connection would make the launcher's journal conversion fail.
    let db = Connection::open(&working).unwrap();
    db.busy_timeout(Duration::ZERO).unwrap();
    let mode: String = db
        .query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "delete");
    drop(db);
    fs::rename(&working, &final_path).unwrap();
    // The rename alone is not the launcher's confirmation that publication succeeded.
    passive(&mut http);
    passive(&mut socket);
    fs::write(staging.join("published"), "").unwrap();
    wait_step(&root, &mut service.0, "service up");

    let long = Some(Duration::from_secs(2));
    http.set_read_timeout(long).unwrap();
    socket.set_read_timeout(long).unwrap();
    let mut response = String::new();
    http.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.0 200"), "{response}");
    let reply: Response = serde_json::from_reader(socket).unwrap();
    assert_eq!(reply.code, 0, "{:?}", reply.error);
    let store = wrq_manager::SqliteStore::open(&final_path).unwrap();
    assert!(matches!(
        store
            .runner_version("2.0.0")
            .unwrap()
            .unwrap()
            .applied_outcome,
        wrq_manager::AppliedOutcome::Applied
    ));
    let state = wrq_manager::Store::load(&store).unwrap().unwrap();
    assert!(
        state.ledger.queue_hold().is_some(),
        "mutations should write to the published ledger"
    );
    assert!(!working.exists());
}

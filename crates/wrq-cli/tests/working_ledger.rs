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
use wrq_coordinator::{Request, Response, Startup, LEDGER_SCHEMA};

const CONFIG: &str = "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n";

const FIXTURE_SCHEMA: u32 = 8;

fn seed(path: &Path) {
    // Seed the old layout, not a current ledger with a lowered version number.
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE state (id INTEGER PRIMARY KEY CHECK(id=1), json TEXT NOT NULL);
         CREATE TABLE ended_jobs (id TEXT PRIMARY KEY, json TEXT NOT NULL);
         CREATE TABLE runner_versions (version TEXT PRIMARY KEY, json TEXT NOT NULL);
         CREATE TABLE runner_version_inventory (id INTEGER PRIMARY KEY CHECK(id=1));
         CREATE TABLE run_history (run TEXT PRIMARY KEY, project TEXT NOT NULL, job TEXT NOT NULL,
             configuration TEXT NOT NULL, ended_ms INTEGER NOT NULL, json TEXT NOT NULL);
         CREATE INDEX run_history_key ON run_history(project, job, configuration, ended_ms);
         CREATE TABLE run_series (run TEXT PRIMARY KEY REFERENCES run_history(run) ON DELETE CASCADE,
             data BLOB NOT NULL);",
    )
    .unwrap();
    db.pragma_update(None, "user_version", FIXTURE_SCHEMA)
        .unwrap();
}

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

fn schema(path: &Path) -> u32 {
    Connection::open(path)
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap()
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
    seed(&final_path);
    fs::copy(&final_path, &working).unwrap();
    fs::create_dir_all(root.join("versions/2.0.0")).unwrap();
    fs::write(
        root.join("update-switch.json"),
        serde_json::json!({
            "previous": "1.0.0", "target": "2.0.0", "schema": FIXTURE_SCHEMA, "admitted": []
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
    assert_eq!(schema(&final_path), FIXTURE_SCHEMA);
    assert_eq!(schema(&working), LEDGER_SCHEMA);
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
        assert_eq!(schema(&final_path), FIXTURE_SCHEMA);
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
        assert_eq!(schema(&final_path), FIXTURE_SCHEMA);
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
    let store = wrq_coordinator::SqliteStore::open(&final_path).unwrap();
    assert!(matches!(
        store
            .runner_version("2.0.0")
            .unwrap()
            .unwrap()
            .applied_outcome,
        wrq_coordinator::AppliedOutcome::Applied
    ));
    let state = wrq_coordinator::Store::load(&store).unwrap().unwrap();
    assert!(
        state.ledger.queue_hold().is_some(),
        "mutations should write to the published ledger"
    );
    assert!(!working.exists());
}

#[test]
fn working_ledger_launcher_publishes_once_before_real_service_is_ready() {
    launcher_publication(false);
}

#[test]
fn working_ledger_image_fallback_publishes_with_live_switching_disabled() {
    launcher_publication(true);
}

fn launcher_publication(marker_failure: bool) {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let (_fake_dir, fake_path) = empty_docker_path();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let final_path = root.join("state.sqlite");
    seed(&final_path);
    if marker_failure {
        let volume = root.join("versions/9.0.0");
        fs::create_dir_all(&volume).unwrap();
        fs::write(
            volume.join("manifest.toml"),
            format!(
                "version='9.0.0'\nprotocol={}\nledger_schema={LEDGER_SCHEMA}\n",
                wrq_core::PROTOCOL_VERSION
            ),
        )
        .unwrap();
        let binary = volume.join("wrq");
        fs::write(&binary, "#!/bin/sh\nexit 38\n").unwrap();
        fs::set_permissions(binary, fs::Permissions::from_mode(0o755)).unwrap();
        symlink("missing", volume.join("failed")).unwrap();
    }
    let config = root.join("host.toml");
    fs::write(&config, CONFIG).unwrap();
    let mut launcher = Service(
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["serve", "--config"])
            .arg(config)
            .env("PATH", &fake_path)
            .env("WRQ_CONTAINER_SOCKET", "")
            .env("WRQ_ROOT", &root)
            .env("WRQ_HTTP_ADDR", "127.0.0.1:0")
            .env("WRQ_READY_MAX_SECS", "4")
            .spawn()
            .unwrap(),
    );
    wait_step(&root, &mut launcher.0, "service up");
    assert_eq!(schema(&final_path), LEDGER_SCHEMA);
    let backup = root.join("backup-pre-schema-1/state.sqlite");
    assert!(backup.is_file());
    assert_eq!(schema(&backup), FIXTURE_SCHEMA);
    assert!(!root.join("backup-pre-schema-2").exists());
    assert!(Command::new("kill")
        .args(["-TERM", &launcher.0.id().to_string()])
        .status()
        .unwrap()
        .success());
    assert!(launcher.0.wait().unwrap().success());
    assert!(fs::read_dir(root).unwrap().all(|entry| !entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".schema-work-")));
}

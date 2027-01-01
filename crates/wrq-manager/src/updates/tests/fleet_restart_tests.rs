use super::*;
use crate::{
    runner_transport::{RunnerClient, RunnerReply, RunnerRequest, Runners},
    Manager, SqliteStore,
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, Weak,
};
use tempfile::TempDir;
use wrq_core::{HostConfig, JobId, JobKind, JobRequest, Ledger, Pool, PoolHost};

struct MockRunner {
    verbs: Arc<Mutex<Vec<String>>>,
}

impl RunnerClient for MockRunner {
    fn call(&self, request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
        self.verbs.lock().unwrap().push(request.verb.clone());
        Ok(RunnerReply {
            host: Some("host1".into()),
            version: wrq_core::PROTOCOL_VERSION,
            ..Default::default()
        })
    }
}

fn make_tar_gz(script: &str) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    {
        let mut tar = tar::Builder::new(&mut enc);
        let bytes = script.as_bytes();
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "wrq", bytes).unwrap();
        let ui_bytes = b"<html>ok</html>";
        let mut ui_header = tar::Header::new_gnu();
        ui_header.set_size(ui_bytes.len() as u64);
        ui_header.set_mode(0o644);
        ui_header.set_cksum();
        tar.append_data(&mut ui_header, "ui/index.html", &ui_bytes[..])
            .unwrap();
        tar.finish().unwrap();
    }
    enc.finish().unwrap()
}

fn fake_wrq_script(schema: u32) -> String {
    format!(
        "#!/bin/sh\nif [ \"$1\" = \"version\" ] && [ \"$2\" = \"--check\" ]; then\n  printf '{{\"protocol\":{},\"ledger_schema\":{schema},\"handover\":true,\"working_ledger\":true,\"retention_pins\":true}}\\n'\n  exit 0\nfi\nexit 0\n",
        wrq_core::PROTOCOL_VERSION
    )
}

fn test_pool(available: bool) -> Pool {
    let cfg = HostConfig::parse(
        r#"
[cpus]
tla = [0, 1]
general = [2, 3]
[memory]
total = "8GiB"
reserve = "1GiB"
"#,
    )
    .unwrap();
    let host = PoolHost {
        name: "host1".into(),
        context: "host1".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(cfg),
        volumes: Default::default(),
        available,
    };
    Pool::new(vec![host], 0).unwrap()
}

#[test]
fn platform_arch_maps_known_platforms_and_rejects_unknown() {
    assert_eq!(platform_arch("linux/amd64").unwrap(), "x86_64");
    assert_eq!(platform_arch("linux/arm64").unwrap(), "aarch64");
    assert_eq!(platform_arch("linux/arm64/v8").unwrap(), "aarch64");
    assert!(platform_arch("windows/amd64").is_err());
}

#[test]
fn graceful_restart_holds_drains_waits_for_reply_and_clears_hold_on_shutdown() {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let pool = test_pool(true);
    let mut coordinator = Manager::open_pool(store, dir.path().into(), pool, 1000).unwrap();
    let pending = Mutex::new(None);
    let shutdown = AtomicBool::new(false);

    // No active restart -> cancel fails.
    assert!(handle_action(&mut coordinator, &pending, FleetAction::CancelRestart, 100).is_err());

    // Add a running job to host1 so restart stays in draining state.
    let job_id = JobId::new("job-1");
    let host = coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("host1")
        .unwrap();
    let req = JobRequest {
        id: job_id.clone(),
        kind: JobKind::Container,
        priority: Some(1),
        size: None,
        cpus: Some(2),
        memory_mib: Some(1024),
    };
    host.ledger.submit(req).unwrap();
    host.ledger.admit_next().unwrap();
    assert_eq!(coordinator_running_jobs(&coordinator), 1);

    let msg = handle_action(
        &mut coordinator,
        &pending,
        FleetAction::Restart {
            reason: "graceful restart".into(),
            target_version: None,
            reply_guard: Weak::new(),
        },
        100,
    )
    .unwrap();
    assert!(msg.contains("waiting for 1 running job"));
    assert!(coordinator.state.queue_hold().is_some());

    // Duplicate restart is rejected.
    assert!(handle_action(
        &mut coordinator,
        &pending,
        FleetAction::Restart {
            reason: "again".into(),
            target_version: None,
            reply_guard: Weak::new(),
        },
        101,
    )
    .is_err());

    // Still running -> step_restart does not shut down.
    step_restart(&mut coordinator, &pending, None, &shutdown);
    assert!(!shutdown.load(Ordering::Relaxed));

    // Cancel clears pending and releases queue hold.
    let cancel_msg =
        handle_action(&mut coordinator, &pending, FleetAction::CancelRestart, 102).unwrap();
    assert!(cancel_msg.contains("cancelled"));
    assert!(coordinator.state.queue_hold().is_none());
    assert!(pending.lock().unwrap().is_none());

    // Finish the job, then request restart with an active HTTP reply guard.
    assert!(coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("host1")
        .unwrap()
        .ledger
        .finish(&job_id));
    let reply_in_flight = Arc::new(());
    let msg = handle_action(
        &mut coordinator,
        &pending,
        FleetAction::Restart {
            reason: "config reload".into(),
            target_version: None,
            reply_guard: Arc::downgrade(&reply_in_flight),
        },
        201,
    )
    .unwrap();
    assert!(msg.contains("restarting now"));

    // While HTTP reply is still flushing, step_restart waits.
    step_restart(&mut coordinator, &pending, None, &shutdown);
    assert!(!shutdown.load(Ordering::Relaxed));

    // Once HTTP reply finishes, step_restart clears deploy_hold, persists, and sets shutdown.
    drop(reply_in_flight);
    step_restart(&mut coordinator, &pending, None, &shutdown);
    assert!(shutdown.load(Ordering::Relaxed));
    assert!(coordinator.state.queue_hold().is_none());
    // Reopening state.sqlite confirms the queue hold is not persisted across restart.
    let reopened = SqliteStore::open(&dir.path().join("state.sqlite"))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert!(reopened.queue_hold().is_none());
    // Once restarting, cancel is rejected.
    assert!(handle_action(&mut coordinator, &pending, FleetAction::CancelRestart, 202).is_err());
}

#[test]
fn activation_recovers_after_marker_removal_without_a_history_row() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("state.sqlite");
    drop(SqliteStore::open(&path).unwrap());
    let version = "0.2.0-abcdef0-20261224T120000Z";
    fs::create_dir_all(dir.path().join("versions").join(version)).unwrap();
    activate_staged_version(dir.path(), version).unwrap();
    let store = SqliteStore::open(&path).unwrap();
    let record = store.runner_version(version).unwrap().unwrap();
    assert!(matches!(record.applied_outcome, AppliedOutcome::Applied));
    assert!(record.applied_ms.is_some());
    assert_eq!(record.replaces, Some(crate::switch::running_version()));
}

#[test]
fn stage_pool_bundle_and_apply_to_mock_runner_and_activate() {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    drop(store);
    let version = "0.2.0-abcdef0-20261224T120000Z";
    let commit = "abcdef0123456789abcdef0123456789abcdef01";
    let bundle = make_tar_gz(&fake_wrq_script(crate::LEDGER_SCHEMA));
    stage_pool_bundle_bytes(dir.path(), version, commit, "x86_64", &bundle, 1000).unwrap();

    let vdir = dir.path().join("versions").join(version);
    assert!(crate::version_history::is_staged(&vdir));
    assert!(vdir.join("ui/index.html").is_file());
    assert!(vdir.join("bundle-x86_64.tar.gz").is_file());

    let seen_verbs = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut remotes = Runners::new();
    remotes.insert(
        "host1".into(),
        Arc::new(MockRunner {
            verbs: Arc::clone(&seen_verbs),
        }),
    );
    let pool = test_pool(true);
    let cfg: UpdateConfig = toml::from_str(
        r#"
source = "github-release"
repository = "https://github.com/martynovs/wrq"
"#,
    )
    .unwrap();
    let pending = Mutex::new(None);

    let (target, skipped) =
        prepare_pool_apply(dir.path(), &cfg, None, &pool, &remotes, &pending).unwrap();
    assert_eq!(target, version);
    assert!(skipped.is_empty());

    // Offline-only pool fails cleanly.
    let offline_pool = test_pool(false);
    assert!(prepare_pool_apply(dir.path(), &cfg, None, &offline_pool, &remotes, &pending).is_err());

    activate_staged_version(dir.path(), version).unwrap();
    assert!(!vdir.join(crate::switch::FAILED).exists());

    restart_runners(&remotes);
    assert_eq!(
        *seen_verbs.lock().unwrap(),
        vec![STAGE_UPDATE.to_owned(), RUNNER_RESTART.to_owned()]
    );
}

#[test]
fn open_pool_syncs_update_config_into_persisted_pool() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("state.sqlite");
    let first = Manager::open_pool(
        SqliteStore::open(&db).unwrap(),
        dir.path().into(),
        test_pool(true),
        1000,
    )
    .unwrap();
    assert!(first.state.pool.as_ref().unwrap().update.is_none());
    drop(first);

    let mut updated_pool = test_pool(true);
    let cfg: UpdateConfig = toml::from_str(
        r#"
source = "github-release"
repository = "https://github.com/martynovs/wrq"
"#,
    )
    .unwrap();
    updated_pool.update = Some(cfg.clone());
    let reopened = Manager::open_pool(
        SqliteStore::open(&db).unwrap(),
        dir.path().into(),
        updated_pool,
        1000,
    )
    .unwrap();
    assert_eq!(
        reopened.state.pool.as_ref().unwrap().update.as_ref(),
        Some(&cfg)
    );
}

#[test]
fn stage_pool_release_downloads_verifies_and_caches_release_bundle() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let dir = TempDir::new().unwrap();
    drop(SqliteStore::open(&dir.path().join("state.sqlite")).unwrap());
    let commit = "1234567890abcdef1234567890abcdef12345678";
    let tag = "v0.3.0";
    let arch = std::env::consts::ARCH;
    let (other_arch, other_platform) = match arch {
        "x86_64" => ("aarch64", "linux/arm64"),
        "aarch64" => ("x86_64", "linux/amd64"),
        other => panic!("unexpected test arch {other}"),
    };
    let asset = format!("wrqd-{tag}-{arch}-unknown-linux-gnu.tar.gz");
    let other_asset = format!("wrqd-{tag}-{other_arch}-unknown-linux-gnu.tar.gz");
    let bundle = make_tar_gz(&fake_wrq_script(crate::LEDGER_SCHEMA));
    let digest = format!("{:x}", Sha256::digest(&bundle));
    let sums = format!("{digest}  {asset}\n{digest}  {other_asset}\n");
    let expected_bundle = bundle.clone();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let release_json = serde_json::json!({
        "tag_name": tag,
        "target_commitish": commit,
        "assets": [
            { "name": asset, "browser_download_url": format!("{base}/dl/{asset}") },
            { "name": other_asset, "browser_download_url": format!("{base}/dl/{other_asset}") },
            { "name": "SHA256SUMS", "browser_download_url": format!("{base}/dl/SHA256SUMS") }
        ]
    })
    .to_string();

    let server = std::thread::spawn(move || {
        for _ in 0..6 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("/");
            let (ctype, body): (&str, Vec<u8>) = if path.ends_with("/releases/latest") {
                ("application/json", release_json.as_bytes().to_vec())
            } else if path.ends_with("/SHA256SUMS") {
                ("text/plain", sums.as_bytes().to_vec())
            } else {
                ("application/octet-stream", bundle.clone())
            };
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
        }
    });

    let cfg: UpdateConfig = toml::from_str(&format!(
        "source = \"github-release\"\nrepository = \"{base}/martynovs/wrq\"\n"
    ))
    .unwrap();
    let mut pool = test_pool(true);
    pool.hosts.get_mut("host1").unwrap().platform = other_platform.into();
    let version = stage_pool_release(dir.path(), &cfg, commit, "0.3.0", &pool).unwrap();
    server.join().unwrap();
    assert!(version.starts_with("0.3.0-1234567-"));
    let staged = dir.path().join("versions").join(&version);
    assert!(crate::version_history::is_staged(&staged));
    assert_eq!(
        fs::read(staged.join(format!("bundle-{other_arch}.tar.gz"))).unwrap(),
        expected_bundle
    );
}

#[test]
fn runner_stage_update_and_restart_rpcs_install_idempotently_and_trigger_restart() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::RwLock;

    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let version = "0.4.0-abcdef0-20261224T120000Z";
    let bundle = make_tar_gz(&fake_wrq_script(crate::LEDGER_SCHEMA));
    let encoded = STANDARD.encode(&bundle);

    // Also test replacing an existing failed version directory via install_verified_bundle.
    let existing = root.join("versions").join(version);
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join(crate::switch::FAILED), "old failure\n").unwrap();

    let runner = wrq_runner::Runner::open(
        root.join("attempts"),
        wrq_runner::RunnerConfig {
            host: "host1".into(),
            ..wrq_runner::RunnerConfig::default()
        },
    )
    .unwrap();
    let locks = crate::runner_service::AttemptLocks::default();
    let maintenance = RwLock::new(());
    let restart = AtomicBool::new(false);
    let (wake, receive) = std::sync::mpsc::channel();

    let send_rpc = |req: &RunnerRequest| -> RunnerReply {
        let (mut client, server) = UnixStream::pair().unwrap();
        let line = format!("{}\n{}\n", req.verb, serde_json::to_string(req).unwrap());
        client.write_all(line.as_bytes()).unwrap();
        crate::runner_service::respond_with_wake(
            root,
            &runner,
            &locks,
            &maintenance,
            server,
            crate::ArchiveLimits::default(),
            Some((&restart, &wake)),
        );
        let mut resp = String::new();
        BufReader::new(client).read_line(&mut resp).unwrap();
        serde_json::from_str(&resp).unwrap()
    };

    // First STAGE_UPDATE replaces the existing failed directory.
    let mut stage = RunnerRequest::new(STAGE_UPDATE, "");
    stage.update_version = Some(version.into());
    stage.update_bundle = Some(encoded);
    let reply = send_rpc(&stage);
    assert_eq!(reply.error, None);
    assert!(crate::handover::check_version_layout(root, version).is_ok());
    assert!(!restart.load(Ordering::Relaxed));

    // Second STAGE_UPDATE hits the idempotent fast path.
    let reply2 = send_rpc(&stage);
    assert_eq!(reply2.error, None);
    assert!(receive.try_recv().is_err());

    // RUNNER_RESTART replies cleanly and sets the restart flag.
    let restart_reply = send_rpc(&RunnerRequest::new(RUNNER_RESTART, ""));
    assert_eq!(restart_reply.error, None);
    assert!(restart.load(Ordering::Relaxed));
    receive.try_recv().expect("restart must wake the runner");
}

#[test]
fn pool_growth_refresh_skips_orphaned_running_ledger_entry_without_panicking() {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coordinator =
        Manager::open_pool(store, dir.path().into(), test_pool(true), 1000).unwrap();
    let orphan_id = JobId::new("orphaned-job");
    let host = coordinator
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("host1")
        .unwrap();
    host.ledger
        .submit(JobRequest {
            id: orphan_id,
            kind: JobKind::Container,
            priority: Some(1),
            size: None,
            cpus: Some(2),
            memory_mib: Some(512),
        })
        .unwrap();
    host.ledger.admit_next().unwrap();
    assert!(!coordinator.state.jobs.contains_key("orphaned-job"));

    let mut remotes = Runners::new();
    remotes.insert(
        "host1".into(),
        Arc::new(MockRunner {
            verbs: Arc::new(Mutex::new(Vec::new())),
        }),
    );
    coordinator.coverage.insert(
        "host1".into(),
        wrq_runner::Coverage {
            instance: "inst-1".into(),
            number: 1,
        },
    );
    let mut tasks = crate::pool_service::Tasks::new();
    crate::pool_growth::refresh(&mut coordinator, &remotes, &mut tasks, 2000).unwrap();
    assert!(tasks.is_empty());
}

struct FailingRunner {
    transport_err: bool,
}

impl RunnerClient for FailingRunner {
    fn call(&self, _request: &RunnerRequest) -> anyhow::Result<RunnerReply> {
        if self.transport_err {
            anyhow::bail!("connection reset");
        }
        Ok(RunnerReply {
            host: Some("host2".into()),
            version: wrq_core::PROTOCOL_VERSION,
            error: Some("busy".into()),
            ..Default::default()
        })
    }
}

#[test]
fn step_restart_recovers_from_activation_error_and_restart_runners_logs_errors() {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut coordinator =
        Manager::open_pool(store, dir.path().into(), test_pool(true), 1000).unwrap();
    let version = "0.5.0-abcdef0-20261224T120000Z";
    // Make `failed` a non-empty directory so `fs::remove_file` fails cleanly.
    let bad_marker = dir
        .path()
        .join("versions")
        .join(version)
        .join(crate::switch::FAILED);
    fs::create_dir_all(bad_marker.join("nested")).unwrap();

    let pending = Mutex::new(None);
    let shutdown = AtomicBool::new(false);
    handle_action(
        &mut coordinator,
        &pending,
        FleetAction::Restart {
            reason: "updating".into(),
            target_version: Some(version.into()),
            reply_guard: Weak::new(),
        },
        100,
    )
    .unwrap();
    assert!(step_restart(&mut coordinator, &pending, None, &shutdown));
    assert!(!shutdown.load(Ordering::Relaxed));
    assert!(pending.lock().unwrap().is_none());
    assert!(coordinator.state.queue_hold().is_none());

    // Exercise both runner error and transport failure paths in restart_runners.
    let mut remotes = Runners::new();
    remotes.insert(
        "host1".into(),
        Arc::new(FailingRunner {
            transport_err: true,
        }),
    );
    remotes.insert(
        "host2".into(),
        Arc::new(FailingRunner {
            transport_err: false,
        }),
    );
    restart_runners(&remotes);
}

// r[verify jobs.reservation-recovery]
#[test]
fn open_pool_reaps_orphaned_running_ledger_entries_on_restart() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("state.sqlite");
    let make_pool = || {
        let cfg = HostConfig::parse(
            r#"
[cpus]
tla = [0, 1]
general = [2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
[memory]
total = "16GiB"
reserve = "1GiB"
"#,
        )
        .unwrap();
        let host = PoolHost {
            name: "host1".into(),
            context: "host1".into(),
            container: "wrq-runner".into(),
            platform: "linux/amd64".into(),
            kinds: vec![JobKind::Container],
            accept: None,
            ledger: Ledger::new(cfg),
            volumes: Default::default(),
            available: true,
        };
        Pool::new(vec![host], 0).unwrap()
    };
    let mut first = Manager::open_pool(
        SqliteStore::open(&db).unwrap(),
        dir.path().into(),
        make_pool(),
        1000,
    )
    .unwrap();
    let admit_on_host1 = |coord: &mut Manager<SqliteStore>, id: &str| {
        let host = coord
            .state
            .pool
            .as_mut()
            .unwrap()
            .hosts
            .get_mut("host1")
            .unwrap();
        host.ledger
            .submit(JobRequest {
                id: JobId::new(id),
                kind: JobKind::Container,
                priority: Some(1),
                size: None,
                cpus: Some(1),
                memory_mib: Some(256),
            })
            .unwrap();
        host.ledger.admit_next().unwrap();
    };
    // 1. Orphan with no job in state.jobs.
    admit_on_host1(&mut first, "ghost-container-job");
    // 2. Ended job still in state.jobs without any hold.
    let make_job = |id: &str, phase: &str, host: &str, host_lost_cpu_hold: bool| {
        let mut job: crate::Job = serde_json::from_value(serde_json::json!({
            "id": id,
            "source": { "project": "p", "worktree": "/tmp/p" },
            "name": "test",
            "job_file": "",
            "args": [],
            "tree": "/tmp/p",
            "phase": phase,
            "outcome": if phase == "Ended" { serde_json::json!("Passed") } else { serde_json::Value::Null },
            "submitted_at":"1970-01-01T00:00:00.001Z",
            "ended_at": if phase == "Ended" { serde_json::json!("1970-01-01T00:00:00.010Z") } else { serde_json::Value::Null },
            "cpu_ids": [],
            "attempt": null,
            "fault": null,
            "host": host,
            "lease_until":"1970-01-01T00:00:00.000Z"
        }))
        .unwrap();
        job.host_lost_cpu_hold = host_lost_cpu_hold;
        job
    };
    first.state.jobs.insert(
        "ended-no-hold".into(),
        make_job("ended-no-hold", "Ended", "host1", false),
    );
    admit_on_host1(&mut first, "ended-no-hold");
    // 2b. Live Running job on host1 and Ended job with host_lost_cpu_hold on host1 (must be retained).
    first.state.jobs.insert(
        "live-running".into(),
        make_job("live-running", "Running", "host1", false),
    );
    admit_on_host1(&mut first, "live-running");
    first.state.jobs.insert(
        "ended-with-hold".into(),
        make_job("ended-with-hold", "Ended", "host1", true),
    );
    admit_on_host1(&mut first, "ended-with-hold");
    // 2c. Running job whose host is host2 (stale reservation on host1 must be reaped without touching pool queue).
    first.state.jobs.insert(
        "running-on-host2".into(),
        make_job("running-on-host2", "Running", "host2", false),
    );
    admit_on_host1(&mut first, "running-on-host2");
    // 3. Stale synthetic entries (no matching placeholder / retired placement, or wrong host).
    admit_on_host1(&mut first, "steal:stale-ph");
    admit_on_host1(&mut first, "!lost:stale-att");
    admit_on_host1(&mut first, "!lost:wrong-host");
    first
        .state
        .pool
        .as_mut()
        .unwrap()
        .retired_placements
        .insert(
            "wrong-host".into(),
            wrq_core::RetiredPlacement {
                host: "host2".into(),
                instance: "inst-2".into(),
                deadline_ms: 99_999,
            },
        );
    // 4. Live steal placeholder that must NOT be reaped on restart.
    first
        .state
        .pool
        .as_mut()
        .unwrap()
        .reserve_steal_placeholder("host1", "ph-1", JobKind::Container, "linux/amd64", 1, 256)
        .unwrap();
    first.state.peer_executor.placeholders.insert(
        "ph-1".into(),
        crate::peer_executor::StealPlaceholder {
            placeholder_id: "ph-1".into(),
            peer_id: "peer-1".into(),
            peer_name: "peer".into(),
            entry_id: "entry-1".into(),
            project: "proj".into(),
            job_name: "test".into(),
            branch: None,
            kind: wrq_api::peer::types::Kind::Container,
            platform: "linux/amd64".into(),
            host: "host1".into(),
            cpus: 1,
            memory_mib: 256,
            timeout_secs: 60,
            stage: crate::peer_executor::StealPlaceholderStage::Running,
            claim_id: None,
            attempt: None,
            claimed_at_ms: None,
            cpu_ids: vec![2],
        },
    );
    // 5. Live retired placement (`!lost:att-1`) on host1 that must NOT be reaped on restart.
    admit_on_host1(&mut first, "!lost:att-1");
    first
        .state
        .pool
        .as_mut()
        .unwrap()
        .retired_placements
        .insert(
            "att-1".into(),
            wrq_core::RetiredPlacement {
                host: "host1".into(),
                instance: "inst-1".into(),
                deadline_ms: 99_999,
            },
        );
    first.save_now(1000, "test").unwrap();
    drop(first);

    let reopened = Manager::open_pool(
        SqliteStore::open(&db).unwrap(),
        dir.path().into(),
        make_pool(),
        1000,
    )
    .unwrap();
    assert!(!reopened.unsaved);
    let mut remaining: Vec<String> = reopened.state.pool.as_ref().unwrap().hosts["host1"]
        .ledger
        .running()
        .iter()
        .map(|a| a.id.to_string())
        .collect();
    remaining.sort();
    assert_eq!(
        remaining,
        vec![
            "!lost:att-1",
            "ended-with-hold",
            "live-running",
            "steal:ph-1"
        ]
    );
    drop(reopened);

    // Reopening a third time confirms the reaped state was persisted to SQLite.
    let persisted = Manager::open_pool(
        SqliteStore::open(&db).unwrap(),
        dir.path().into(),
        make_pool(),
        1000,
    )
    .unwrap();
    let mut persisted_ids: Vec<String> = persisted.state.pool.as_ref().unwrap().hosts["host1"]
        .ledger
        .running()
        .iter()
        .map(|a| a.id.to_string())
        .collect();
    persisted_ids.sort();
    assert_eq!(
        persisted_ids,
        vec![
            "!lost:att-1",
            "ended-with-hold",
            "live-running",
            "steal:ph-1"
        ]
    );
}

// r[verify jobs.reservation-recovery]
#[test]
fn open_single_host_reaps_orphaned_running_ledger_entries_on_restart() {
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("state.sqlite");
    let cfg = HostConfig::parse(
        r#"
[cpus]
tla = [0, 1]
general = [2, 3]
[memory]
total = "8GiB"
reserve = "1GiB"
"#,
    )
    .unwrap();
    let mut first = Manager::open(
        SqliteStore::open(&db).unwrap(),
        dir.path().into(),
        cfg.clone(),
        1000,
    )
    .unwrap();
    let live_job: crate::Job = serde_json::from_value(serde_json::json!({
        "id": "single-host-live",
        "source": { "project": "p", "worktree": "/tmp/p" },
        "name": "test",
        "job_file": "",
        "args": [],
        "tree": "/tmp/p",
        "phase": "Running",
        "outcome": null,
        "submitted_at":"1970-01-01T00:00:00.001Z",
        "ended_at": null,
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": null,
        "lease_until":"1970-01-01T00:00:00.000Z"
    }))
    .unwrap();
    first.state.jobs.insert("single-host-live".into(), live_job);
    for id in ["single-host-ghost", "single-host-live"] {
        first
            .state
            .ledger
            .submit(JobRequest {
                id: JobId::new(id),
                kind: JobKind::Container,
                priority: Some(1),
                size: None,
                cpus: Some(1),
                memory_mib: Some(256),
            })
            .unwrap();
        first.state.ledger.admit_next().unwrap();
    }
    first.save_now(1000, "test").unwrap();
    drop(first);

    let reopened = Manager::open(
        SqliteStore::open(&db).unwrap(),
        dir.path().into(),
        cfg,
        1000,
    )
    .unwrap();
    assert!(reopened.unsaved && reopened.urgent_unsaved);
    let remaining: Vec<String> = reopened
        .state
        .ledger
        .running()
        .iter()
        .map(|a| a.id.to_string())
        .collect();
    assert_eq!(remaining, vec!["single-host-live"]);
}

// r[verify jobs.ledger-ownership]
#[test]
fn forget_ended_beyond_retains_ended_job_still_holding_running_ledger_entry() {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::open(&dir.path().join("state.sqlite")).unwrap();
    let mut c = Manager::open_pool(store, dir.path().into(), test_pool(true), 1000).unwrap();
    let id = "ended-still-running";
    let mut job: crate::Job = serde_json::from_value(serde_json::json!({
        "id": id,
        "source": { "project": "p", "worktree": "/tmp/p" },
        "name": "test",
        "job_file": "",
        "args": [],
        "tree": "/tmp/p",
        "phase": "Ended",
        "outcome": "Passed",
        "submitted_at":"1970-01-01T00:00:00.001Z",
        "ended_at": "1970-01-01T00:00:00.010Z",
        "cpu_ids": [],
        "attempt": null,
        "fault": null,
        "host": "host1",
        "lease_until":"1970-01-01T00:00:00.000Z"
    }))
    .unwrap();
    job.host_lost_cpu_hold = false;
    c.state.jobs.insert(id.into(), job);
    let host = c
        .state
        .pool
        .as_mut()
        .unwrap()
        .hosts
        .get_mut("host1")
        .unwrap();
    host.ledger
        .submit(JobRequest {
            id: JobId::new(id),
            kind: JobKind::Container,
            priority: Some(1),
            size: None,
            cpus: Some(1),
            memory_mib: Some(256),
        })
        .unwrap();
    host.ledger.admit_next().unwrap();

    // Must not forget the ended job while its reservation is still in host.ledger.running().
    assert_eq!(c.state.forget_ended_beyond(0, None), 0);
    assert!(c.state.jobs.contains_key(id));

    // Once released from the ledger, forget_ended_beyond can prune it.
    assert!(c.state.pool.as_mut().unwrap().finish(&JobId::new(id)));
    assert_eq!(c.state.forget_ended_beyond(0, None), 1);
    assert!(!c.state.jobs.contains_key(id));
}

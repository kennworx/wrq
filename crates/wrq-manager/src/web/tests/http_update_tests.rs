use super::*;
use crate::Manager;
use crate::SqliteStore;
use std::{sync::atomic::Ordering, thread, time::Duration};

fn fixture() -> (tempfile::TempDir, HttpServer, Manager<SqliteStore>) {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    // Nextest isolates the environment of each case.
    std::env::set_var("WRQ_VERSION", "1.0.0");
    let store = crate::update_apply::public_tests::fixture(&root, crate::LEDGER_SCHEMA);
    let mut config = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let (_forge_root, _forge, mut update) = crate::update_check::tests::fixture();
    update.autoupdate = true;
    config.update = Some(update);
    let mut coordinator = Manager::open(store, root.clone(), config, 0).unwrap();
    let mut http = HttpServer::bind("127.0.0.1:0", &root, "fixture").unwrap();
    http.publish_list_snapshot(&mut coordinator);
    (dir, http, coordinator)
}

#[test]
fn update_hold_status_is_public_without_disclosing_config_credentials() {
    let (_dir, http, coordinator) = fixture();
    let context = &http.context;
    let command = |verb: &str| {
        context
            .update_command(
                serde_json::from_value(serde_json::json!({"verb": verb})).unwrap(),
                std::sync::Weak::new(),
            )
            .unwrap()
    };
    command("hold");
    let status = context
        .update_status::<wrq_api::types::UpdateStatus>(None)
        .unwrap();
    assert_eq!(status.autoupdate_status.as_deref(), Some("held"));
    let page = config_view(&coordinator.state, context);
    assert_eq!(page["config"]["autoupdate"], true);
    assert_eq!(page["config"]["autoupdate_max_failures"], 3);
    assert!(page["config"].get("update").is_none());
    command("unhold");
    assert!(
        !context
            .update_status::<wrq_api::types::UpdateStatus>(None)
            .unwrap()
            .held
    );
}

fn apply(context: &ContextData) -> String {
    let input = serde_json::from_str(r#"{"verb":"apply"}"#).unwrap();
    context
        .update_command(input, std::sync::Weak::new())
        .unwrap_err()
        .to_string()
}

#[test]
fn update_switch_refuses_a_full_queue() {
    let (_dir, http, _coordinator) = fixture();
    let prepared = crate::PreparedApply::prepare(&http.context.root, None, false).unwrap();
    let (reply, _receive) = mpsc::sync_channel(1);
    assert!(http
        .context
        .update_switch
        .try_send((prepared, reply, std::sync::Weak::new()))
        .is_ok());
    assert_eq!(apply(&http.context), "an update switch is already queued");
}

#[test]
fn update_switch_reports_shutdown_before_and_after_enqueue() {
    let (_dir, mut http, _coordinator) = fixture();
    let wake = http.take_wake();
    let context = Arc::clone(&http.context);
    thread::scope(|scope| {
        let pending = scope.spawn(|| apply(&context));
        wake.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(http);
        assert_eq!(
            pending.join().unwrap(),
            "runner stopped before replying; check update status"
        );
    });
    assert_eq!(apply(&context), "runner is stopping");
}

struct PoolMockRunner;

impl crate::runner_transport::RunnerClient for PoolMockRunner {
    fn call(
        &self,
        _request: &crate::runner_transport::RunnerRequest,
    ) -> anyhow::Result<crate::runner_transport::RunnerReply> {
        Ok(crate::runner_transport::RunnerReply {
            host: Some("host1".into()),
            version: wrq_core::PROTOCOL_VERSION,
            ..Default::default()
        })
    }
}

#[test]
fn pool_update_apply_and_restart_work_end_to_end() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let cfg = wrq_core::HostConfig::parse(
        "[cpus]\ntla=[0]\ngeneral=[1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let mut pool = wrq_core::Pool::new(
        vec![
            wrq_core::PoolHost {
                name: "host1".into(),
                context: "host1".into(),
                container: "wrq-runner".into(),
                platform: "linux/amd64".into(),
                kinds: vec![wrq_core::JobKind::Container],
                accept: None,
                ledger: wrq_core::Ledger::new(cfg.clone()),
                volumes: Default::default(),
                available: true,
            },
            wrq_core::PoolHost {
                name: "host2".into(),
                context: "host2".into(),
                container: "wrq-runner".into(),
                platform: "linux/amd64".into(),
                kinds: vec![wrq_core::JobKind::Container],
                accept: None,
                ledger: wrq_core::Ledger::new(cfg),
                volumes: Default::default(),
                available: false,
            },
        ],
        0,
    )
    .unwrap();
    pool.update = Some(
        toml::from_str(
            "source = \"github-release\"\nrepository = \"https://github.com/martynovs/wrq\"\n",
        )
        .unwrap(),
    );
    let store = SqliteStore::open(&root.join("state.sqlite")).unwrap();
    let mut coordinator = Manager::open_pool(store, root.clone(), pool, 0).unwrap();
    let mut http = HttpServer::bind("127.0.0.1:0", &root, "mgr").unwrap();
    let mut remotes = crate::runner_transport::Runners::new();
    remotes.insert("host1".into(), Arc::new(PoolMockRunner));
    http.sync_pool_remotes(&remotes);
    http.publish_list_snapshot(&mut coordinator);

    // Stage a valid version bundle on disk.
    let version = "0.9.0-abcdef0-20261224T120000Z";
    let commit = "abcdef0123456789abcdef0123456789abcdef01";
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"version\" ] && [ \"$2\" = \"--check\" ]; then\n  printf '{{\"protocol\":{},\"ledger_schema\":{},\"handover\":true,\"working_ledger\":true,\"retention_pins\":true}}\\n'\n  exit 0\nfi\nexit 0\n",
        wrq_core::PROTOCOL_VERSION,
        crate::LEDGER_SCHEMA
    );
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    {
        let mut tar = tar::Builder::new(&mut enc);
        let bytes = script.as_bytes();
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "wrq", bytes).unwrap();
        tar.finish().unwrap();
    }
    let bundle = enc.finish().unwrap();
    crate::fleet_restart::stage_pool_bundle_bytes(&root, version, commit, "x86_64", &bundle, 100)
        .unwrap();

    // Rollback in pool mode is refused cleanly.
    let rollback_err = http
        .context
        .update_command(
            serde_json::from_str(r#"{"verb":"rollback"}"#).unwrap(),
            std::sync::Weak::new(),
        )
        .unwrap_err()
        .to_string();
    assert!(rollback_err.contains("rollback in pool mode is not supported"));

    // Apply stages to host1, skips offline host2, and schedules graceful restart.
    let context = Arc::clone(&http.context);
    let shutdown = AtomicBool::new(false);
    let reply = thread::scope(|scope| {
        let handle = scope.spawn(|| {
            context
                .update_command(
                    serde_json::from_str(r#"{"verb":"apply"}"#).unwrap(),
                    std::sync::Weak::new(),
                )
                .unwrap()
        });
        while !handle.is_finished() {
            http.poll_fleet_restart(&mut coordinator, Some(&remotes), &shutdown);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
        }
        handle.join().unwrap()
    });
    assert_eq!(reply.version.as_deref(), Some(version));
    assert!(reply.message.contains("skipped offline: host2"));
    assert!(shutdown.load(Ordering::Relaxed));

    let status = http
        .context
        .update_status::<wrq_api::types::UpdateStatus>(None)
        .unwrap();
    assert_eq!(status.hosts.as_ref().map(Vec::len), Some(3));
    assert!(status.restart.is_some());
}

#[test]
fn restart_and_cancel_restart_work_via_update_command() {
    let (_dir, mut http, mut coordinator) = fixture();
    // Submit and admit a job so restart stays in draining state long enough to cancel.
    let job_id = wrq_core::JobId::new("job-drain");
    coordinator
        .state
        .ledger
        .submit(wrq_core::JobRequest {
            id: job_id,
            kind: wrq_core::JobKind::Container,
            priority: Some(1),
            size: None,
            cpus: Some(1),
            memory_mib: Some(256),
        })
        .unwrap();
    coordinator.state.ledger.admit_next().unwrap();
    http.publish_list_snapshot(&mut coordinator);

    let context = Arc::clone(&http.context);
    let shutdown = AtomicBool::new(false);
    let reply = thread::scope(|scope| {
        let handle = scope.spawn(|| {
            context
                .update_command(
                    serde_json::from_str(r#"{"verb":"restart"}"#).unwrap(),
                    std::sync::Weak::new(),
                )
                .unwrap()
        });
        while !handle.is_finished() {
            http.poll_fleet_restart(&mut coordinator, None, &shutdown);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
        }
        handle.join().unwrap()
    });
    assert!(reply.message.contains("waiting for 1 running job"));
    assert!(!shutdown.load(Ordering::Relaxed));
    let draining = http
        .context
        .update_status::<wrq_api::types::UpdateStatus>(None)
        .unwrap();
    assert_eq!(draining.restart.as_ref().map(|r| r.running_jobs), Some(1));

    let cancel = thread::scope(|scope| {
        let handle = scope.spawn(|| {
            context
                .update_command(
                    serde_json::from_str(r#"{"verb":"cancel-restart"}"#).unwrap(),
                    std::sync::Weak::new(),
                )
                .unwrap()
        });
        while !handle.is_finished() {
            http.poll_fleet_restart(&mut coordinator, None, &shutdown);
            wrq_runner::clock::sleep_blocking(Duration::from_millis(5));
        }
        handle.join().unwrap()
    });
    assert!(cancel.message.contains("cancelled"));
    assert!(coordinator.state.queue_hold().is_none());
}

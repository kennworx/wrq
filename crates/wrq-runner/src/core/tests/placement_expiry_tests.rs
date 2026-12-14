use super::*;
use crate::engine::container_engine::ContainerEngine as _;
use crate::engine::mock_engine::InspectOverride;
use crate::MockEngine;
use std::os::unix::fs::symlink;

#[test]
fn placement_review_podman_volatile_id_keeps_the_same_store_ready() {
    let engine = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    engine.set_daemon_info(serde_json::json!({
        "ID": "volatile-1",
        "DockerRootDir": dir.path().to_string_lossy(),
    }));
    let _ready = announce(dir.path()).unwrap();
    engine.set_daemon_info(serde_json::json!({
        "ID": "volatile-2",
        "DockerRootDir": dir.path().to_string_lossy(),
    }));
    assert!(
        ready_engine(dir.path()).unwrap().is_some(),
        "the store is unchanged when Podman changes its compatibility ID"
    );
}

#[test]
fn placement_lease_missing_engine_identity_does_not_publish_readiness() {
    let engine = MockEngine::install();
    engine.set_daemon_info(serde_json::json!({ "DockerRootDir": "" }));
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    run_placement_expiry(dir.path(), false, &AtomicBool::new(true)).unwrap();
    assert!(!dir.path().join("settlement-ready").exists());
}

#[test]
fn placement_settlement_requires_a_fresh_retention_safe_stop() {
    let engine = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner =
        crate::Runner::open(dir.path().join("attempts"), crate::RunnerConfig::default()).unwrap();
    let expiry = runner.lease_dir();
    fs::create_dir(&expiry).unwrap();
    let ready = announce(&expiry).unwrap();
    for (id, restart, running) in [
        ("restarts", "always", false),
        ("running", "no", true),
        ("inspect-error", "no", false),
        ("bad-inspect", "no", false),
        ("wrong-engine", "no", false),
        ("gone", "no", false),
        ("stopped", "no", false),
        ("revoked", "no", false),
    ] {
        let deadline = now() + 60_000;
        runner
            .install_placement_grant(id, runner.instance(), deadline, false)
            .unwrap();
        let container_id = format!("ctr-{id}");
        let inspect = serde_json::json!({
            "Id": container_id,
            "Name": format!("/{id}-job-1"),
            "State": {
                "Running": running,
                "Paused": false,
                "Status": if running { "running" } else { "exited" },
                "FinishedAt": "",
                "OOMKilled": false,
                "ExitCode": 0,
                "Error": ""
            },
            "Config": {
                "Labels": {
                    "com.docker.compose.project": id,
                    "com.docker.compose.service": "job",
                    "wrq.runner": runner.instance(),
                    "wrq.host": runner.config().host,
                    "wrq.job": id
                },
                "WorkingDir": ""
            },
            "HostConfig": {
                "RestartPolicy": { "Name": restart, "MaximumRetryCount": 0 }
            }
        });
        engine.insert_container(&container_id, serde_json::to_vec(&inspect).unwrap(), 0);
        let resources = runner.resources(id).unwrap();
        let [container] = resources.as_slice() else {
            panic!("expected one owned container, got {resources:?}");
        };
        let path = runner.lease_path(id).unwrap();
        if id == "wrong-engine" {
            let mut lease = Lease::read(&path).unwrap();
            lease.engine = Some("/wrong/engine".into());
            lease.write(&path).unwrap();
        }
        let result = settlement_check(&runner, &engine, id);
        let mut lease = Lease::read(&path).unwrap();
        let safe = matches!(id, "stopped" | "revoked" | "gone");
        assert_eq!(lease.sealed, safe, "{id}: {result:?}");
        assert_eq!(runner.placement_deadline(id).is_err(), safe, "{id}");
        if safe {
            let grant = runner.placement_settlement(id).unwrap().unwrap();
            runner.begin_placement_settlement(id).unwrap();
            assert_eq!(runner.placement_settlement(id).unwrap(), Some(grant));
        }
        if id == "gone" {
            run_placement_expiry(&expiry, true, &AtomicBool::new(false)).unwrap();
            let calls = engine.calls();
            run_placement_expiry(&expiry, true, &AtomicBool::new(false)).unwrap();
            assert_eq!(
                engine.calls(),
                calls,
                "absent sealed attempt must not rescan Docker"
            );
            assert!(runner.placement_settlement(id).unwrap().is_some());
        }
        if matches!(id, "stopped" | "revoked") {
            runner
                .install_placement_grant(id, runner.instance(), deadline + 1, true)
                .unwrap_err();
            run_placement_expiry(&expiry, true, &AtomicBool::new(false)).unwrap();
            assert_eq!(runner.resources(id).unwrap().len(), 1);
            if id == "revoked" {
                engine.set_restart_policy(container, serde_json::json!({"Name": "always"}));
            } else {
                lease.settlement_stop_ms = Some(1);
                lease.write(&path).unwrap();
                runner.placement_settlement(id).unwrap_err();
            }
            run_placement_expiry(&expiry, true, &AtomicBool::new(false)).unwrap();
            assert_eq!(runner.resources(id).unwrap().len(), 0);
            assert!(runner.placement_settlement(id).unwrap().is_none());
        }
        let _ = engine.remove_container(&container_id, true, false, Duration::from_secs(1));
    }
    drop(ready);
}

fn settlement_check(runner: &crate::Runner, engine: &MockEngine, id: &str) -> Result<()> {
    let mode = match id {
        "inspect-error" => Some(InspectOverride::Error("simulated inspect failure".into())),
        "bad-inspect" => Some(InspectOverride::Raw(b"{}".to_vec())),
        "gone" => Some(InspectOverride::RemoveAndMiss),
        _ => None,
    };
    engine.set_inspect_override(mode);
    let result = runner.begin_placement_settlement(id);
    engine.set_inspect_override(None);
    result
}

#[test]
fn placement_lease_refuses_to_launch_after_enforcer_stops() {
    let _engine = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let runner = crate::Runner::open(dir.path().join("attempts"), Default::default()).unwrap();
    let expiry = runner.lease_dir();
    fs::create_dir(&expiry).unwrap();
    let bad_ready = expiry.join("settlement-ready");
    symlink("ready", &bad_ready).unwrap();
    assert!(!runner.placement_lease_ready());
    fs::remove_file(&bad_ready).unwrap();
    let ready = announce(&expiry).unwrap();
    let deadline = now() + 60_000;
    runner
        .install_placement_grant("leased", runner.instance(), deadline, false)
        .unwrap();
    let path = runner.lease_path("leased").unwrap();
    let mut lease = Lease::read(&path).unwrap();
    let engine = lease.engine.replace("wrong engine".into());
    lease.write(&path).unwrap();
    assert!(runner
        .install_placement_grant("leased", runner.instance(), deadline + 1, true)
        .unwrap_err()
        .to_string()
        .contains("engine mismatch"));
    lease.engine = engine;
    lease.write(&path).unwrap();
    runner.check_placement_launch("leased", true).unwrap();
    drop(ready);
    assert!(runner.check_placement_launch("leased", true).is_err());
}
